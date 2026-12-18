use crate::{
    Kind, Span, Transaction, Value,
    bytecode::{Closure, Code, Op, Place},
    source::Result,
    vm,
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

pub(crate) fn submit(tx: &mut Transaction, form: Value) -> Result<Value> {
    let at = form.span().unwrap().clone();
    let mut compiler = Compiler {
        tx,
        scopes: Vec::new(),
        depth: 0,
    };
    compiler.top(form, &at)
}

#[derive(Default)]
struct Scope {
    code: Code,
    bindings: HashMap<Rc<str>, Place>,
    // Unwind lexical locals only. Captures added while compiling an inner
    // let or catch belong to this entire function.
    locals: Vec<(Rc<str>, Option<Place>)>,
}

impl Scope {
    fn new(name: &str) -> Self {
        let mut scope = Self::default();
        scope.code.name = name.into();
        scope.code.depth = 1;
        scope
    }
    fn local(&mut self, name: &str) -> usize {
        let i = self.code.locals;
        self.code.locals += 1;
        let name: Rc<str> = name.into();
        let previous = self.bindings.insert(name.clone(), Place::Local(i));
        self.locals.push((name, previous));
        i
    }
    fn restore(&mut self, start: usize) {
        for (name, previous) in self.locals.drain(start..).rev() {
            if let Some(place) = previous {
                self.bindings.insert(name, place);
            } else {
                self.bindings.remove(&name);
            }
        }
    }
    fn lookup(&self, name: &str) -> Option<Place> {
        self.bindings.get(name).copied()
    }
}

struct Compiler<'a, 'image> {
    tx: &'a mut Transaction<'image>,
    scopes: Vec<Scope>,
    depth: usize,
}

fn symbol<'a>(form: &'a Value, at: &Span) -> Result<&'a str> {
    form.as_symbol()
        .ok_or_else(|| form.span().unwrap_or(at).error("expected a symbol"))
}

fn binding<'a>(form: &'a Value, at: &Span) -> Result<&'a str> {
    let name = symbol(form, at)?;
    if name.contains('/') || name == "&" {
        return Err(form
            .span()
            .unwrap_or(at)
            .error("expected an unqualified binding name"));
    }
    Ok(name)
}

fn single<'a>(args: &'a [Value], at: &Span) -> Result<&'a Value> {
    let [arg] = args else {
        return Err(at.error("expected exactly one argument"));
    };
    Ok(arg)
}

impl Compiler<'_, '_> {
    fn current(&mut self) -> &mut Scope {
        self.scopes.last_mut().unwrap()
    }
    fn emit(&mut self, op: Op, at: &Span) {
        if self.tx.strict {
            match &op {
                Op::Global(g, _) | Op::Set(g) => {
                    self.tx.references.push((g.index, false, at.clone()))
                }
                Op::Transformer(g) => self.tx.references.push((g.index, true, at.clone())),
                _ => {}
            }
        }
        let code = &mut self.current().code;
        let child_depth = match &op {
            Op::Constant(value) => value.depth,
            Op::Closure(inner) => inner.depth,
            _ => 0,
        };
        code.depth = code.depth.max(child_depth.saturating_add(1));
        code.ops.push((op, at.clone()));
    }
    fn finish(&mut self, at: &Span) -> Result<Rc<Code>> {
        self.emit(Op::Return, at);
        let code = self.scopes.pop().unwrap().code;
        // Reserve one level for the closure owning this prototype.
        if code.depth >= crate::value::MAX_DEPTH {
            return Err(at.limit("compiled code nesting limit exceeded"));
        }
        Ok(Rc::new(code))
    }

    // Forward a free variable through each intervening closure, once per scope.
    fn resolve(&mut self, name: &str, at: &Span) -> Result<Option<Place>> {
        let Some((level, mut from)) = self
            .scopes
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, s)| s.lookup(name).map(|p| (i, p)))
        else {
            return Ok(None);
        };
        for scope in &mut self.scopes[level + 1..] {
            self.tx.charge(
                name.len() + size_of::<Place>() + size_of::<(Rc<str>, Place)>(),
                at,
            )?;
            scope.code.captures.push(from);
            from = Place::Capture(scope.code.captures.len() - 1);
            scope.bindings.insert(name.into(), from);
        }
        Ok(Some(from))
    }

    fn expand(&mut self, mut form: Value, at: &Span) -> Result<Value> {
        while let Some(name) = form.head() {
            if self.scopes.iter().any(|s| s.lookup(name).is_some()) {
                break;
            }
            let qualified = self.tx.qualify(name, at)?;
            let Some(&i) = self.tx.image.indices.get(qualified.as_str()) else {
                break;
            };
            let Some(transformer) = self.tx.image.slots[i].transformer.clone() else {
                break;
            };
            self.tx.expansions = self
                .tx
                .expansions
                .checked_sub(1)
                .ok_or_else(|| at.error("macro expansion limit exceeded"))?;
            self.tx.charge(form.weight, at)?;
            let args = &form.as_list().unwrap()[1..];
            form = vm::run(self.tx, transformer, args, at).map_err(|mut e| {
                e.trace
                    .push((format!("expansion of {qualified}").into(), at.clone()));
                e
            })?;
        }
        Ok(form)
    }

    fn top(&mut self, form: Value, at: &Span) -> Result<Value> {
        let form = self.expand(form, at)?;
        let mut label = "<eval>".to_owned();
        let mut def = None;
        let mut expr = &form;
        match form.head() {
            Some("ns") => {
                let name = binding(single(&form.as_list().unwrap()[1..], at)?, at)?;
                if name == "core" && self.tx.image.standard_end != 0 {
                    return Err(at.error("core is reserved for the standard library"));
                }
                self.tx.ns = name.to_owned().into();
                return Ok(Value::symbol(name));
            }
            Some(op @ ("def" | "defonce" | "defmacro")) => {
                let [_, key, rest @ ..] = form.as_list().unwrap() else {
                    return Err(at.error("definition requires a name"));
                };
                let name = binding(key, at)?;
                label = self.tx.qualify(name, at)?;
                if self.tx.ns != "core" && label.starts_with("core/") {
                    return Err(at.error(format!("{name} is reserved by core")));
                }
                let i = self.tx.image.intern(&label);
                self.tx.writable(i, key.span().unwrap_or(at))?;
                if op == "defmacro" {
                    let code = self.lambda(&label, rest, at)?;
                    self.tx.edit(i).transformer = Some(Closure::closed(code));
                    return Ok(Value::symbol(&label));
                }
                expr = single(rest, at)?;
                if op == "defonce"
                    && let Some(v) = &self.tx.image.slots[i].value
                {
                    return Ok(v.clone());
                }
                def = Some(i);
            }
            _ => {}
        }
        self.scopes.push(Scope::new(&label));
        self.expr(expr, true, at)?;
        let code = self.finish(at)?;
        let value = vm::run(self.tx, Closure::closed(code), &[], at)?;
        if let Some(i) = def {
            self.tx.edit(i).value = Some(value.clone());
        }
        Ok(value)
    }

    fn lambda(&mut self, name: &str, args: &[Value], at: &Span) -> Result<Rc<Code>> {
        let [params, body @ ..] = args else {
            return Err(at.error("missing parameter list"));
        };
        let params = params
            .as_list()
            .ok_or_else(|| at.error("expected parameter list"))?;
        let mut scope = Scope::new(name);
        for (i, p) in params.iter().enumerate() {
            if p.as_symbol() == Some("&") {
                if i + 2 != params.len() || scope.code.rest {
                    return Err(at.error("expected (& rest) at end of parameters"));
                }
                scope.code.rest = true;
                continue;
            }
            let name = binding(p, at)?;
            self.visit(p.span().unwrap_or(at))?;
            self.tx.charge(name.len(), at)?;
            if scope.lookup(name).is_some() {
                return Err(at.error(format!("duplicate parameter {name}")));
            }
            scope.local(name);
            if !scope.code.rest {
                scope.code.arity += 1;
            }
        }
        self.scopes.push(scope);
        self.body(body, true, at)?;
        self.finish(at)
    }

    fn body(&mut self, forms: &[Value], tail: bool, at: &Span) -> Result<()> {
        let Some((last, init)) = forms.split_last() else {
            return Err(at.error("expected a body"));
        };
        for form in init {
            self.expr(form, false, at)?;
            self.emit(Op::Pop, at);
        }
        self.expr(last, tail, at)
    }

    fn visit(&mut self, at: &Span) -> Result<()> {
        self.tx.nodes = self
            .tx
            .nodes
            .checked_sub(1)
            .ok_or_else(|| at.limit("compiler work limit exceeded"))?;
        if self.tx.nodes.is_multiple_of(1024) {
            self.tx.poll(at)?;
        }
        Ok(())
    }

    fn expr(&mut self, input: &Value, tail: bool, fallback: &Span) -> Result<()> {
        let at = input.span().unwrap_or(fallback);
        self.visit(at)?;
        if self.depth >= 96 {
            return Err(at.error("compiler nesting limit exceeded"));
        }
        self.depth += 1;
        let form = self.expand(input.clone(), at)?;
        let at = form.span().unwrap_or(at);
        match &form.kind {
            Kind::Symbol(name) => {
                let op = match self.resolve(name, at)? {
                    Some(p) => Op::Load(p),
                    None => Op::Global(self.tx.global(name, at)?, None),
                };
                self.emit(op, at);
            }
            Kind::List(xs) if !xs.is_empty() => self.application(xs, tail, at)?,
            _ => self.emit(Op::Constant(Value::new(form.kind.clone())), at),
        }
        self.depth -= 1;
        Ok(())
    }

    fn application(&mut self, xs: &[Value], tail: bool, at: &Span) -> Result<()> {
        let args = &xs[1..];
        match xs[0].as_symbol() {
            Some("quote") => self.emit(Op::Constant(single(args, at)?.clone()), at),
            Some("quasiquote") => self.quasi(single(args, at)?, 1, at)?,
            Some("unquote" | "unquote-splicing") => {
                return Err(at.error("unquote outside quasiquote"));
            }
            Some("if") => {
                let [test, yes, no] = args else {
                    return Err(at.error("expected (if test then else)"));
                };
                self.expr(test, false, at)?;
                let branch = self.current().code.ops.len();
                self.emit(Op::JumpIfFalse(0), at);
                self.expr(yes, tail, at)?;
                let jump = self.current().code.ops.len();
                self.emit(Op::Jump(0), at);
                self.current().code.ops[branch].0 = Op::JumpIfFalse(jump + 1);
                self.expr(no, tail, at)?;
                let end = self.current().code.ops.len();
                self.current().code.ops[jump].0 = Op::Jump(end);
            }
            Some("do") => self.body(args, tail, at)?,
            Some("fn") => {
                let label = if self.depth == 1 {
                    self.current().code.name.clone()
                } else {
                    "<lambda>".into()
                };
                let code = self.lambda(&label, args, at)?;
                self.emit(Op::Closure(code), at);
            }
            Some("let") => self.let_expr(args, tail, at)?,
            Some("try") => self.try_expr(args, tail, at)?,
            Some("macro-function") => {
                let name = symbol(single(args, at)?, at)?;
                let slot = self.tx.global(name, at)?;
                self.emit(Op::Transformer(slot), at);
            }
            Some("set!") => {
                let [key, value] = args else {
                    return Err(at.error("expected (set! global value)"));
                };
                let name = symbol(key, at)?;
                if self.resolve(name, at)?.is_some() {
                    return Err(at.error("lexical bindings are immutable"));
                }
                let i = self.tx.global(name, at)?;
                self.tx.writable(i.index, key.span().unwrap_or(at))?;
                self.expr(value, false, at)?;
                self.emit(Op::Set(i), at);
            }
            Some("def" | "ns" | "defonce" | "defmacro") => {
                return Err(at.error("definitions and ns require top level"));
            }
            _ => {
                let start = self.current().code.ops.len();
                for x in xs {
                    self.expr(x, false, at)?;
                }
                // Keep the ordinary instruction stream as the fallback for rebindings,
                // non-integers, overflow, and exact budget errors.
                if args.len() == 2
                    && let [
                        (Op::Global(_, hint), _),
                        (Op::Load(Place::Local(i)), _),
                        (Op::Constant(rhs), _),
                    ] = &mut self.current().code.ops[start..]
                {
                    *hint = rhs.as_int().map(|n| (*i, n));
                }
                self.emit(
                    Op::Call {
                        argc: args.len(),
                        tail,
                    },
                    at,
                );
            }
        }
        Ok(())
    }

    fn try_expr(&mut self, args: &[Value], tail: bool, at: &Span) -> Result<()> {
        let [protected, clause] = args else {
            return Err(at.error("expected (try expr (catch name body ...))"));
        };
        let Some([catch, name, body @ ..]) = clause.as_list() else {
            return Err(at.error("expected catch clause"));
        };
        if catch.as_symbol() != Some("catch") {
            return Err(at.error("expected catch clause"));
        }
        let name = binding(name, at)?;
        let guard = self.current().code.ops.len();
        self.emit(Op::Guard(0), at);
        // Keep this frame until the protected call has returned.
        self.expr(protected, false, at)?;
        self.emit(Op::Unguard, at);
        let jump = self.current().code.ops.len();
        self.emit(Op::Jump(0), at);
        self.current().code.ops[guard].0 = Op::Guard(jump + 1);
        let start = self.current().locals.len();
        let local = self.current().local(name);
        self.emit(Op::StoreLocal(local), at);
        self.body(body, tail, at)?;
        self.current().restore(start);
        let end = self.current().code.ops.len();
        self.current().code.ops[jump].0 = Op::Jump(end);
        Ok(())
    }

    fn let_expr(&mut self, args: &[Value], tail: bool, at: &Span) -> Result<()> {
        let [pairs, body @ ..] = args else {
            return Err(at.error("expected let bindings"));
        };
        let pairs = pairs
            .as_list()
            .ok_or_else(|| at.error("expected list of bindings"))?;
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for pair in pairs {
            let Some([key, value]) = pair.as_list() else {
                return Err(at.error("expected (name value) binding"));
            };
            let name = binding(key, at)?;
            if !seen.insert(name) {
                return Err(at.error(format!("duplicate binding {name}")));
            }
            names.push(name);
            self.expr(value, false, at)?;
        }
        let start = self.current().locals.len();
        for name in names.into_iter().rev() {
            let i = self.current().local(name);
            self.emit(Op::StoreLocal(i), at);
        }
        self.body(body, tail, at)?;
        self.current().restore(start);
        Ok(())
    }

    fn quasi(&mut self, form: &Value, level: usize, fallback: &Span) -> Result<()> {
        let at = form.span().unwrap_or(fallback);
        self.visit(at)?;
        if self.depth >= 96 {
            return Err(at.error("quasiquote nesting limit exceeded"));
        }
        let Some(items) = form.as_list() else {
            self.emit(Op::Constant(Value::new(form.kind.clone())), at);
            return Ok(());
        };
        let inner = match form.head() {
            Some(op @ ("unquote" | "unquote-splicing")) => {
                let arg = single(&items[1..], at)?;
                if level == 1 {
                    if op == "unquote-splicing" {
                        return Err(at.error("splice requires a list context"));
                    }
                    return self.expr(arg, false, at);
                }
                level - 1
            }
            Some("quasiquote") => {
                single(&items[1..], at)?;
                level + 1
            }
            _ => level,
        };
        self.depth += 1;
        let mut splices = Vec::new();
        for (i, item) in items.iter().enumerate() {
            if inner == 1 && item.head() == Some("unquote-splicing") {
                let arg = single(&item.as_list().unwrap()[1..], at)?;
                self.expr(arg, false, at)?;
                splices.push(i);
            } else {
                self.quasi(item, inner, at)?;
            }
        }
        self.depth -= 1;
        self.emit(
            Op::BuildList {
                count: items.len(),
                splices,
            },
            at,
        );
        Ok(())
    }
}
