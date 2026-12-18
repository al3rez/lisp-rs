//! A single-owner, transactional Lisp image. Each eval is one reload boundary.
mod builtins;
mod bytecode;
mod compiler;
mod data;
mod reader;
mod source;
mod value;
mod vm;

use bytecode::Closure;
pub use data::escape_html;
pub use reader::read;
use source::Result;
pub use source::{Error, Span};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::{collections::HashMap, rc::Rc};
use value::Kind;

/// A thread-safe capability to interrupt the current evaluation. Later
/// transactions sample a fresh epoch and are unaffected by earlier interrupts.
#[derive(Clone, Default)]
pub struct Interrupt(Arc<AtomicU64>);

impl Interrupt {
    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn epoch(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}
pub use value::{Native, Value};

#[derive(Clone, Default)]
struct Slot {
    host: Option<Span>,
    integer: Option<fn(i64, i64) -> Option<Value>>,
    value: Option<Value>,
    transformer: Option<Rc<Closure>>,
}

/// Forking an image shares immutable code and copies its binding table.
#[derive(Clone)]
pub struct Image {
    interrupt: Interrupt,
    scratch: vm::Scratch,
    // Slots installed during bootstrap are host-owned. `register` and `bind`
    // may replace them, but a Lisp submission may not.
    standard_end: usize,
    indices: HashMap<Rc<str>, usize>,
    names: Vec<Rc<str>>,
    slots: Vec<Slot>,
}

impl Default for Image {
    fn default() -> Self {
        Self::new()
    }
}

impl Image {
    pub fn new() -> Self {
        Self::with_interrupt(Interrupt::default())
    }

    pub fn interrupt(&self) -> Interrupt {
        self.interrupt.clone()
    }

    pub fn with_interrupt(interrupt: Interrupt) -> Self {
        let mut image = Self {
            interrupt: Interrupt::default(),
            scratch: Default::default(),
            standard_end: 0,
            indices: HashMap::new(),
            names: Vec::new(),
            slots: Vec::new(),
        };
        for &(name, f) in builtins::BUILTINS {
            image.register(&format!("core/{name}"), f);
            image.slots.last_mut().unwrap().integer = match name {
                "+" => Some(|a, b| a.checked_add(b).map(Value::int)),
                "-" => Some(|a, b| a.checked_sub(b).map(Value::int)),
                "*" => Some(|a, b| a.checked_mul(b).map(Value::int)),
                "=" => Some(|a, b| Some(Value::boolean(a == b))),
                "<" => Some(|a, b| Some(Value::boolean(a < b))),
                _ => None,
            };
        }
        for &(name, f) in data::BUILTINS {
            image.register(name, f);
        }
        image.bind("fs/files", Value::object(Default::default()));
        image
            .eval("<prelude>", include_str!("prelude.lisp"))
            .expect("valid embedded prelude");
        image.standard_end = image.slots.len();
        image.interrupt = interrupt;
        image
    }

    fn intern(&mut self, name: &str) -> usize {
        if let Some(&index) = self.indices.get(name) {
            return index;
        }
        let index = self.slots.len();
        let name: Rc<str> = name.into();
        self.indices.insert(name.clone(), index);
        self.names.push(name);
        self.slots.push(Slot::default());
        index
    }

    /// Install a host function by qualified name, e.g. "host/clock".
    pub fn register(&mut self, name: &str, f: Native) {
        self.bind(name, Value::new(Kind::Native(f)));
    }

    /// Evaluate one batch. Errors leave the image's bindings unchanged.
    pub fn eval(&mut self, name: &str, text: &str) -> Result<Value> {
        self.compile(name, text, false)
    }

    /// Resolve all referenced globals at the end of the batch, including
    /// references in dormant functions. Forward declarations still work.
    pub fn eval_strict(&mut self, name: &str, text: &str) -> Result<Value> {
        self.compile(name, text, true)
    }

    pub fn lookup(&self, name: &str) -> Option<&Value> {
        self.slots[*self.indices.get(name)?].value.as_ref()
    }

    pub fn accepts(&self, name: &str, arity: usize) -> bool {
        matches!(self.lookup(name).map(|v| &v.kind), Some(Kind::Function(f))
            if f.code.arity == arity && !f.code.rest)
    }

    /// Bind a data value provided by the host, without evaluating source.
    pub fn bind(&mut self, name: &str, value: Value) {
        let index = self.intern(name);
        self.slots[index].integer = None;
        self.slots[index].value = Some(value);
    }

    /// Give Lisp a named, immutable UTF-8 file snapshot. The host selects
    /// the exact path. Lisp can never resolve paths or open descriptors.
    pub fn mount_text(
        &mut self,
        key: &str,
        path: impl AsRef<std::path::Path>,
    ) -> std::io::Result<()> {
        use std::io::{self, Read};
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        let mut text = String::new();
        file.take(1_048_577).read_to_string(&mut text)?;
        if text.len() > 1_048_576 {
            return Err(io::Error::other("file exceeds 1 MiB"));
        }
        let mut files = self
            .lookup("fs/files")
            .and_then(Value::as_object)
            .ok_or_else(|| io::Error::other("missing filesystem registry"))?
            .clone();
        files.insert(key.to_owned(), Value::string(&text));
        let registry = Value::object(files);
        if registry.weight > value::MAX_WEIGHT {
            return Err(io::Error::other("file registry full"));
        }
        self.bind("fs/files", registry);
        Ok(())
    }

    fn compile(&mut self, name: &str, text: &str, strict: bool) -> Result<Value> {
        let forms = read(name, text)?;
        self.transaction(|tx| {
            tx.strict = strict;
            let mut value = Value::nil();
            for form in forms {
                value = compiler::submit(tx, form)?;
            }
            for (i, transformer, at) in &tx.references {
                let slot = &tx.image.slots[*i];
                let missing = if *transformer {
                    slot.transformer.is_none()
                } else {
                    slot.value.is_none()
                };
                if missing {
                    return Err(at.error(format!("unbound global {}", tx.image.names[*i])));
                }
            }
            Ok(value)
        })
    }

    /// Invoke the current version of a qualified global without compiling source.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        self.invoke(name, args, None)
    }

    /// Reject successful calls that wrote any global outside the allowlist.
    pub fn call_restricted(
        &mut self,
        name: &str,
        args: &[Value],
        writable: &[&str],
    ) -> Result<Value> {
        self.invoke(name, args, Some(writable))
    }

    fn invoke(&mut self, name: &str, args: &[Value], writable: Option<&[&str]>) -> Result<Value> {
        let location = || source::Source::new("<host>", name).span(0, name.len());
        let slot = self
            .indices
            .get(name)
            .and_then(|&i| self.slots.get_mut(i))
            .filter(|s| s.value.is_some())
            .ok_or_else(|| location().error(format!("unbound global {name}")))?;
        let at = slot.host.get_or_insert_with(location).clone();
        let target = slot.value.clone().unwrap();
        self.transaction(|tx| {
            target.validate(&at)?;
            for arg in args {
                arg.validate(&at)?;
                tx.charge(arg.weight, &at)?;
            }
            let result = match target.kind {
                Kind::Function(f) => vm::run(tx, f, args, &at),
                Kind::Native(f) => f(args).map_err(|msg| at.error(msg))?.checked(&at),
                _ => Err(at.error(format!("{name} is not callable"))),
            }?;
            if let Some(allowed) = writable {
                for i in tx.undo.keys() {
                    let key = tx.image.names[*i].as_ref();
                    if !allowed.contains(&key) {
                        return Err(at.error(format!("write to {key} is forbidden in this call")));
                    }
                }
            }
            Ok(result)
        })
    }

    fn transaction(
        &mut self,
        work: impl FnOnce(&mut Transaction) -> Result<Value>,
    ) -> Result<Value> {
        let mut tx = Transaction {
            initial: self.slots.len(),
            epoch: self.interrupt.epoch(),
            image: self,
            undo: HashMap::new(),
            ns: "user".into(),
            fuel: 10_000_000,
            expansions: 1024,
            nodes: 150_000,
            work: 64 * 1024 * 1024,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(2),
            strict: false,
            references: Vec::new(),
            committed: false,
        };
        let result = work(&mut tx);
        if result.is_ok()
            && (tx.epoch != tx.image.interrupt.epoch() || std::time::Instant::now() >= tx.deadline)
        {
            tx.poll(&source::Source::new("<image>", "").span(0, 0))?;
        }
        tx.committed = result.is_ok();
        result
    }
}

struct Transaction<'a> {
    image: &'a mut Image,
    initial: usize,
    epoch: u64,
    undo: HashMap<usize, Slot>,
    ns: std::borrow::Cow<'static, str>,
    fuel: usize,
    expansions: usize,
    nodes: usize,
    work: usize,
    deadline: std::time::Instant,
    strict: bool,
    references: Vec<(usize, bool, Span)>,
    committed: bool,
}

impl Transaction<'_> {
    fn edit(&mut self, i: usize) -> &mut Slot {
        let slot = &mut self.image.slots[i];
        if i < self.initial {
            self.undo.entry(i).or_insert_with(|| slot.clone());
        }
        slot
    }
    fn poll(&self, at: &Span) -> Result<()> {
        if self.image.interrupt.epoch() != self.epoch {
            return Err(at.limit("evaluation interrupted"));
        }
        if std::time::Instant::now() >= self.deadline {
            return Err(at.limit("evaluation deadline exceeded"));
        }
        Ok(())
    }
    fn charge(&mut self, weight: usize, at: &Span) -> Result<()> {
        self.work = self
            .work
            .checked_sub(weight)
            .ok_or_else(|| at.limit("value work budget exceeded"))?;
        Ok(())
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for (i, slot) in self.undo.drain() {
            self.image.slots[i] = slot;
        }
        for name in self.image.names.drain(self.initial..) {
            self.image.indices.remove(name.as_ref());
        }
        self.image.slots.truncate(self.initial);
    }
}
impl Transaction<'_> {
    fn qualify(&mut self, name: &str, at: &Span) -> Result<String> {
        // A short input can reuse one long namespace prefix thousands of times.
        // Account for it before allocating or interning the expanded path.
        self.charge(name.len(), at)?;
        if name != "/" && name.contains('/') {
            return Ok(name.to_owned());
        }
        let core = format!("core/{name}");
        if self.image.indices.get(core.as_str()).is_some_and(|&i| {
            let slot = &self.image.slots[i];
            slot.value.is_some() || slot.transformer.is_some()
        }) {
            Ok(core)
        } else {
            self.charge(self.ns.len(), at)?;
            Ok(format!("{}/{name}", self.ns))
        }
    }
    fn global(&mut self, name: &str, at: &Span) -> Result<Global> {
        let qualified = self.qualify(name, at)?;
        let index = self.image.intern(&qualified);
        Ok(Global {
            index,
            name: self.image.names[index].clone(),
        })
    }

    fn writable(&self, index: usize, at: &Span) -> Result<()> {
        if index < self.image.standard_end {
            return Err(at.error(format!(
                "{} is a read-only standard binding",
                self.image.names[index]
            )));
        }
        Ok(())
    }
}

// The allocation identifies a slot even if a host retains a closure from a
// different image or a rolled-back batch and later passes it back into Lisp.
struct Global {
    index: usize,
    name: Rc<str>,
}
impl Global {
    fn resolve(&self, image: &Image, at: &Span) -> Result<usize> {
        if image
            .names
            .get(self.index)
            .is_some_and(|name| Rc::ptr_eq(name, &self.name))
        {
            Ok(self.index)
        } else {
            Err(at.error(format!("stale or foreign global {}", self.name)))
        }
    }
}
