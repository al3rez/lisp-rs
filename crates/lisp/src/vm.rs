use crate::{
    Kind, Span, Transaction, Value,
    bytecode::{Closure, Op, Place},
    source::Result,
};
use std::rc::Rc;

struct Frame {
    function: Rc<Closure>,
    base: usize,
    ip: usize,
    handlers: Vec<(usize, usize)>,
}

impl Frame {
    fn enter(
        function: Rc<Closure>,
        stack: &mut Vec<Value>,
        base: usize,
        at: &Span,
    ) -> Result<Self> {
        let code = &function.code;
        if base.saturating_add(code.locals) > 262_144 {
            return Err(at.limit("VM stack limit exceeded"));
        }
        let argc = stack.len() - base;
        if argc < code.arity || (!code.rest && argc != code.arity) {
            let noun = if code.arity == 1 {
                "argument"
            } else {
                "arguments"
            };
            let qualifier = if code.rest { "at least " } else { "" };
            return Err(at.error(format!(
                "{} expected {qualifier}{} {noun}, got {argc}",
                code.name, code.arity
            )));
        }
        if code.rest {
            let rest = stack.split_off(base + code.arity);
            stack.push(Value::list(rest).checked(at)?);
        }
        stack.resize_with(base + code.locals, Value::nil);
        Ok(Self {
            function,
            base,
            ip: 0,
            handlers: Vec::new(),
        })
    }
    fn load(&self, stack: &[Value], from: Place) -> Value {
        match from {
            Place::Local(i) => stack[self.base + i].clone(),
            Place::Capture(i) => self.function.captures[i].clone(),
        }
    }
}

pub(crate) fn run(
    tx: &mut Transaction,
    function: Rc<Closure>,
    mut stack: Vec<Value>,
    at: &Span,
) -> Result<Value> {
    let mut frames = vec![Frame::enter(function, &mut stack, 0, at)?];
    loop {
        let mut e = match execute(tx, &mut frames, &mut stack) {
            Ok(value) => return Ok(value),
            Err(e) => e,
        };
        if !e.fatal
            && let Some(i) = frames.iter().rposition(|f| !f.handlers.is_empty())
        {
            frames.truncate(i + 1);
            let frame = &mut frames[i];
            let (ip, height) = frame.handlers.pop().unwrap();
            frame.ip = ip;
            stack.truncate(height);
            stack.push(Value::string(&e.message).checked(&e.span)?);
            continue;
        }
        for frame in frames.iter().rev().take(32) {
            let code = &frame.function.code;
            let site = &code.ops[frame.ip.saturating_sub(1)].1;
            e.trace.push((code.name.clone(), site.clone()));
        }
        return Err(e);
    }
}

fn execute(tx: &mut Transaction, frames: &mut Vec<Frame>, stack: &mut Vec<Value>) -> Result<Value> {
    // The compiler owns all stack effects. A frame's locals precede its operands.
    loop {
        let depth = frames.len();
        let frame = frames.last_mut().unwrap();
        let (op, at) = &frame.function.code.ops[frame.ip];
        frame.ip += 1;
        tx.fuel = tx
            .fuel
            .checked_sub(1)
            .ok_or_else(|| at.limit("instruction budget exceeded"))?;
        if tx.fuel.is_multiple_of(1024) {
            tx.poll(at)?;
        }
        if stack.len() > 262_144 {
            return Err(at.limit("VM stack limit exceeded"));
        }
        match op {
            Op::Guard(target) => frame.handlers.push((*target, stack.len())),
            Op::Unguard => {
                frame.handlers.pop().unwrap();
            }
            Op::Constant(value) => stack.push(value.clone()),
            Op::Load(place) => stack.push(frame.load(stack, *place)),
            Op::StoreLocal(i) => stack[frame.base + i] = stack.pop().unwrap(),
            Op::Global(slot) => {
                let i = slot.resolve(tx.image, at)?;
                let value = tx.image.slots[i]
                    .value
                    .as_ref()
                    .ok_or_else(|| at.error(format!("unbound global {}", slot.name)))?;
                value.validate(at)?;
                stack.push(value.clone());
            }
            Op::Transformer(slot) => {
                let i = slot.resolve(tx.image, at)?;
                let f = tx.image.slots[i]
                    .transformer
                    .clone()
                    .ok_or_else(|| at.error(format!("unbound macro {}", slot.name)))?;
                stack.push(Value::new(Kind::Function(f)).checked(at)?);
            }
            Op::Set(slot) => {
                let i = slot.resolve(tx.image, at)?;
                if tx.image.slots[i].value.is_none() {
                    return Err(at.error(format!("cannot set unbound global {}", slot.name)));
                }
                tx.edit(i).value = stack.last().cloned();
            }
            Op::Closure(code) => {
                tx.charge(code.captures.len() * size_of::<Value>(), at)?;
                let captures = code
                    .captures
                    .iter()
                    .map(|&p| frame.load(stack, p))
                    .collect();
                stack.push(
                    Value::new(Kind::Function(Rc::new(Closure {
                        code: code.clone(),
                        captures,
                    })))
                    .checked(at)?,
                );
            }
            Op::Pop => {
                stack.pop().unwrap();
            }
            Op::JumpIfFalse(target) => {
                if !stack.pop().unwrap().truthy() {
                    frame.ip = *target;
                }
            }
            Op::Jump(target) => frame.ip = *target,
            Op::BuildList { count, splices } => {
                let start = stack.len() - count;
                let mut items = Vec::with_capacity(*count);
                let mut next = splices.iter().copied().peekable();
                for (i, x) in stack.drain(start..).enumerate() {
                    if next.peek() == Some(&i) {
                        next.next();
                        let part = x
                            .as_list()
                            .ok_or_else(|| at.error("unquote-splicing expects a list"))?;
                        if items.len() + part.len() > crate::value::MAX_WEIGHT / size_of::<Value>()
                        {
                            return Err(at.limit("spliced list size limit exceeded"));
                        }
                        items.extend_from_slice(part);
                    } else {
                        items.push(x);
                    }
                }
                let list = Value::list(items).checked(at)?;
                tx.charge(list.weight, at)?;
                stack.push(list);
            }
            Op::Call { argc, tail } => {
                let pos = stack.len() - argc - 1;
                match &stack[pos].kind {
                    Kind::Native(f) => {
                        for arg in &stack[pos + 1..] {
                            tx.charge(arg.weight, at)?;
                        }
                        let result = f(&stack[pos + 1..]).map_err(|msg| at.error(msg))?;
                        tx.charge(result.weight, at)?;
                        stack.truncate(pos);
                        stack.push(result.checked(at)?);
                    }
                    Kind::Function(function) => {
                        let function = function.clone();
                        if function.code.rest {
                            tx.charge(argc * size_of::<Value>(), at)?;
                        }
                        if *tail {
                            // Discard caller locals and callee, keeping evaluated arguments.
                            stack.drain(frame.base..=pos);
                            *frame = Frame::enter(function, stack, frame.base, at)?;
                        } else {
                            if depth >= 4096 {
                                return Err(at.error("call depth limit exceeded"));
                            }
                            stack.remove(pos);
                            let next = Frame::enter(function, stack, pos, at)?;
                            frames.push(next);
                        }
                    }
                    _ => return Err(at.error(format!("{} is not callable", stack[pos]))),
                }
            }
            Op::Return => {
                let value = stack.pop().unwrap();
                stack.truncate(frame.base);
                frames.pop();
                if frames.is_empty() {
                    return Ok(value);
                }
                stack.push(value);
            }
        }
    }
}
