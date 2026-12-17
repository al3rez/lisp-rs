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
    Global(crate::Global),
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

pub struct Code {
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
