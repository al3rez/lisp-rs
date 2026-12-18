use crate::{Span, Value};
use std::rc::Rc;

#[derive(Clone, Copy)]
pub enum Place {
    Local(usize),
    Capture(usize),
}

pub enum Op {
    Constant(Value),
    Load(Place),
    StoreLocal(usize),
    Global(crate::Global, Option<(usize, i64)>),
    Transformer(crate::Global),
    Set(crate::Global),
    Closure(Rc<Code>),
    Pop,
    JumpIfFalse(usize),
    Jump(usize),
    Guard(usize),
    Unguard,
    BuildList { count: usize, splices: Vec<usize> },
    Call { argc: usize, tail: bool },
    Return,
}

#[derive(Default)]
pub struct Code {
    // Longest owning path through nested prototypes and constant values. A
    // transformer can embed a closure from a previous compilation as a literal.
    pub depth: u16,
    pub name: Rc<str>,
    pub arity: usize,
    pub rest: bool,
    pub locals: usize,
    pub captures: Vec<Place>,
    pub ops: Vec<(Op, Span)>,
}

pub struct Closure {
    pub code: Rc<Code>,
    pub captures: Vec<Value>,
}

impl Closure {
    pub fn closed(code: Rc<Code>) -> Rc<Self> {
        debug_assert!(code.captures.is_empty());
        Rc::new(Self {
            code,
            captures: Vec::new(),
        })
    }
}
