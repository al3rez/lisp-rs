use crate::{Span, bytecode::Closure};
use std::{fmt, rc::Rc};

pub type Native = fn(&[Value]) -> Result<Value, String>;

/// A value may also carry reader provenance when passed through a macro.
#[derive(Clone)]
pub struct Value {
    pub(crate) kind: Kind,
    origin: Option<Rc<Span>>,
    // Bound recursive formatting, equality and destruction even when a tail
    // loop constructs a deeply nested list or chain of captured closures.
    depth: u16,
}

#[derive(Clone)]
pub(crate) enum Kind {
    Nil,
    Bool(bool),
    Int(i64),
    Str(Rc<str>),
    Symbol(Rc<str>),
    List(Rc<[Value]>),
    Function(Rc<Closure>),
    Native(Native),
}

impl Value {
    pub(crate) fn new(kind: Kind) -> Self {
        let children: &[Value] = match &kind {
            Kind::List(items) => items,
            Kind::Function(f) => &f.captures,
            _ => &[],
        };
        let depth = children
            .iter()
            .map(|v| v.depth)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        Self {
            kind,
            origin: None,
            depth,
        }
    }
    pub(crate) fn checked(self, at: &Span) -> crate::source::Result<Self> {
        if self.depth > 256 {
            return Err(at.error("value nesting limit exceeded"));
        }
        Ok(self)
    }
    pub(crate) fn at(mut self, span: Span) -> Self {
        self.origin = Some(Rc::new(span));
        self
    }
    pub fn span(&self) -> Option<&Span> {
        self.origin.as_deref()
    }
    pub fn nil() -> Self {
        Self::new(Kind::Nil)
    }
    pub fn int(n: i64) -> Self {
        Self::new(Kind::Int(n))
    }
    pub fn boolean(b: bool) -> Self {
        Self::new(Kind::Bool(b))
    }
    pub fn string(s: &str) -> Self {
        Self::new(Kind::Str(s.into()))
    }
    pub fn symbol(s: &str) -> Self {
        Self::new(Kind::Symbol(s.into()))
    }
    pub fn list(xs: Vec<Self>) -> Self {
        Self::new(Kind::List(xs.into()))
    }
    pub fn as_int(&self) -> Option<i64> {
        if let Kind::Int(n) = self.kind {
            Some(n)
        } else {
            None
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Kind::Str(s) = &self.kind {
            Some(s)
        } else {
            None
        }
    }
    pub fn as_symbol(&self) -> Option<&str> {
        if let Kind::Symbol(s) = &self.kind {
            Some(s)
        } else {
            None
        }
    }
    pub fn as_list(&self) -> Option<&[Value]> {
        if let Kind::List(xs) = &self.kind {
            Some(xs)
        } else {
            None
        }
    }
    pub(crate) fn truthy(&self) -> bool {
        !matches!(self.kind, Kind::Nil | Kind::Bool(false))
    }
    pub(crate) fn head(&self) -> Option<&str> {
        self.as_list()?.first()?.as_symbol()
    }
}

impl PartialEq for Value {
    fn eq(&self, rhs: &Self) -> bool {
        match (&self.kind, &rhs.kind) {
            (Kind::Nil, Kind::Nil) => true,
            (Kind::Bool(a), Kind::Bool(b)) => a == b,
            (Kind::Int(a), Kind::Int(b)) => a == b,
            (Kind::Str(a), Kind::Str(b)) | (Kind::Symbol(a), Kind::Symbol(b)) => a == b,
            (Kind::List(a), Kind::List(b)) => a == b,
            (Kind::Function(a), Kind::Function(b)) => Rc::ptr_eq(a, b),
            (Kind::Native(a), Kind::Native(b)) => std::ptr::fn_addr_eq(*a, *b),
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Nil => f.write_str("nil"),
            Kind::Bool(b) => write!(f, "{b}"),
            Kind::Int(n) => write!(f, "{n}"),
            Kind::Str(s) => write!(f, "{s:?}"),
            Kind::Symbol(s) => f.write_str(s),
            Kind::List(xs) => {
                f.write_str("(")?;
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{x}")?;
                }
                f.write_str(")")
            }
            Kind::Function(c) => write!(f, "#<fn {}>", c.code.name),
            Kind::Native(_) => f.write_str("#<native>"),
        }
    }
}
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
