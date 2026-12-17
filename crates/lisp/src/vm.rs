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
}

impl Frame {
    fn enter(
        function: Rc<Closure>,
        stack: &mut Vec<Value>,
        base: usize,
        at: &Span,
    ) -> Result<Self> {
        let code = &function.code;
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
    execute(tx, &mut frames, &mut stack).map_err(|mut e| {
        for frame in frames.iter().rev().take(32) {
            let code = &frame.function.code;
            let site = &code.ops[frame.ip.saturating_sub(1)].1;
            e.trace.push((code.name.clone(), site.clone()));
        }
        e
    })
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
            .ok_or_else(|| at.error("instruction budget exceeded"))?;
        match op {
            Op::Constant(value) => stack.push(value.clone()),
            Op::Load(place) => stack.push(frame.load(stack, *place)),
            Op::StoreLocal(i) => stack[frame.base + i] = stack.pop().unwrap(),
            Op::Global(slot) => {
                let i = slot.resolve(tx.image, at)?;
                stack.push(
                    tx.image.slots[i]
                        .value
                        .clone()
                        .ok_or_else(|| at.error(format!("unbound global {}", slot.name)))?,
                );
            }
            Op::Transformer(slot) => {
                let i = slot.resolve(tx.image, at)?;
                let f = tx.image.slots[i]
                    .transformer
                    .clone()
                    .ok_or_else(|| at.error(format!("unbound macro {}", slot.name)))?;
                stack.push(Value::new(Kind::Function(f)));
            }
            Op::Set(slot) => {
                let i = slot.resolve(tx.image, at)?;
                if tx.image.slots[i].value.is_none() {
                    return Err(at.error(format!("cannot set unbound global {}", slot.name)));
                }
                tx.edit(i).value = stack.last().cloned();
            }
            Op::Closure(code) => {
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
                        items.extend_from_slice(
                            x.as_list()
                                .ok_or_else(|| at.error("unquote-splicing expects a list"))?,
                        );
                    } else {
                        items.push(x);
                    }
                }
                stack.push(Value::list(items).checked(at)?);
            }
            Op::Call { argc, tail } => {
                let pos = stack.len() - argc - 1;
                match &stack[pos].kind {
                    Kind::Native(f) => {
                        let result = f(&stack[pos + 1..]).map_err(|msg| at.error(msg))?;
                        stack.truncate(pos);
                        stack.push(result.checked(at)?);
                    }
                    Kind::Function(function) => {
                        let function = function.clone();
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
