use crate::{Span, bytecode::Closure};
use std::{collections::BTreeMap, fmt, rc::Rc};

pub(crate) const MAX_DEPTH: u16 = 256;
pub(crate) const MAX_WEIGHT: usize = 4 * 1024 * 1024;

pub type Native = fn(&[Value]) -> Result<Value, String>;

/// A value may also carry reader provenance when passed through a macro.
#[derive(Clone)]
pub struct Value {
    pub(crate) kind: Kind,
    origin: Option<Rc<Span>>,
    // Bound recursive formatting, equality and destruction even when a tail
    // loop constructs a deeply nested list or chain of captured closures.
    pub(crate) depth: u16,
    pub(crate) weight: usize,
}

#[derive(Clone)]
pub(crate) enum Kind {
    Nil,
    Bool(bool),
    Int(i64),
    Str(Rc<str>),
    Symbol(Rc<str>),
    List(Rc<[Value]>),
    Object(Rc<BTreeMap<String, Value>>),
    Function(Rc<Closure>),
    Native(Native),
}

impl Value {
    pub(crate) fn new(kind: Kind) -> Self {
        // Count repeated references too. A small shared tree can take
        // exponential time and space to print, compare or encode.
        let mut depth = match &kind {
            Kind::Function(f) => f.code.depth.saturating_add(1),
            _ => 1,
        };
        let mut weight = size_of::<Value>();
        let mut child = |v: &Value, key: usize| {
            depth = depth.max(v.depth.saturating_add(1));
            weight = weight.saturating_add(v.weight).saturating_add(key);
        };
        match &kind {
            Kind::List(items) => items.iter().for_each(|v| child(v, 0)),
            Kind::Function(f) => f.captures.iter().for_each(|v| child(v, 0)),
            Kind::Object(map) => map.iter().for_each(|(k, v)| child(v, k.len())),
            Kind::Str(s) | Kind::Symbol(s) => weight += s.len(),
            _ => {}
        }
        Self {
            kind,
            origin: None,
            depth,
            weight,
        }
    }
    pub(crate) fn checked(self, at: &Span) -> crate::source::Result<Self> {
        self.validate(at)?;
        Ok(self)
    }

    pub(crate) fn validate(&self, at: &Span) -> crate::source::Result<()> {
        if self.depth > MAX_DEPTH {
            return Err(at.error("value nesting limit exceeded"));
        }
        if self.weight > MAX_WEIGHT {
            return Err(at.error("value size limit exceeded"));
        }
        Ok(())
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
    pub fn object(map: BTreeMap<String, Self>) -> Self {
        Self::new(Kind::Object(Rc::new(map)))
    }
    pub fn as_object(&self) -> Option<&BTreeMap<String, Self>> {
        if let Kind::Object(map) = &self.kind {
            Some(map)
        } else {
            None
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Kind::Bool(b) = self.kind {
            Some(b)
        } else {
            None
        }
    }
    pub fn is_nil(&self) -> bool {
        matches!(self.kind, Kind::Nil)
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
            (Kind::Object(a), Kind::Object(b)) => a == b,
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
            Kind::Object(map) => {
                f.write_str("(object")?;
                for (key, value) in map.iter() {
                    write!(f, " {key:?} {value}")?;
                }
                f.write_str(")")
            }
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
