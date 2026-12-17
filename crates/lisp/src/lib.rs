//! A single-owner, transactional Lisp image. Each eval is one reload boundary.
mod builtins;
mod bytecode;
mod compiler;
mod reader;
mod source;
mod value;
mod vm;

use bytecode::Closure;
pub use reader::read;
use source::Result;
pub use source::{Error, Span};
use std::{collections::HashMap, rc::Rc};
use value::Kind;
pub use value::{Native, Value};

#[derive(Clone, Default)]
struct Slot {
    value: Option<Value>,
    transformer: Option<Rc<Closure>>,
}

pub struct Image {
    indices: HashMap<String, usize>,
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
        let mut image = Self {
            indices: HashMap::new(),
            names: Vec::new(),
            slots: Vec::new(),
        };
        for &(name, f) in builtins::BUILTINS {
            image.register(&format!("core/{name}"), f);
        }
        image
            .eval("<prelude>", include_str!("prelude.lisp"))
            .expect("valid embedded prelude");
        image
    }

    fn intern(&mut self, name: &str) -> usize {
        if let Some(&index) = self.indices.get(name) {
            return index;
        }
        let index = self.slots.len();
        self.indices.insert(name.to_owned(), index);
        self.names.push(name.into());
        self.slots.push(Slot::default());
        index
    }

    /// Install a host function by qualified name, e.g. "host/clock".
    pub fn register(&mut self, name: &str, f: Native) {
        let index = self.intern(name);
        self.slots[index].value = Some(Value::new(Kind::Native(f)));
    }

    /// Evaluate one batch. Errors leave the image's bindings unchanged.
    pub fn eval(&mut self, name: &str, text: &str) -> Result<Value> {
        let forms = read(name, text)?;
        self.transaction(|tx| {
            let mut value = Value::nil();
            for form in forms {
                value = compiler::submit(tx, form)?;
            }
            Ok(value)
        })
    }

    /// Invoke the current version of a qualified global without compiling source.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        let at = source::Source::new("<host>", name).span(0, name.len());
        self.transaction(|tx| {
            let target = tx
                .image
                .indices
                .get(name)
                .and_then(|&i| tx.image.slots[i].value.clone())
                .ok_or_else(|| at.error(format!("unbound global {name}")))?;
            match target.kind {
                Kind::Function(f) => vm::run(tx, f, args.to_vec(), &at),
                Kind::Native(f) => f(args).map_err(|msg| at.error(msg))?.checked(&at),
                _ => Err(at.error(format!("{name} is not callable"))),
            }
        })
    }

    fn transaction(
        &mut self,
        work: impl FnOnce(&mut Transaction) -> Result<Value>,
    ) -> Result<Value> {
        let mut tx = Transaction {
            initial: self.slots.len(),
            image: self,
            undo: HashMap::new(),
            ns: "user".into(),
            fuel: 10_000_000,
            expansions: 1024,
        };
        let result = work(&mut tx);
        if result.is_err() {
            tx.rollback();
        }
        result
    }
}

struct Transaction<'a> {
    image: &'a mut Image,
    initial: usize,
    undo: HashMap<usize, Slot>,
    ns: String,
    fuel: usize,
    expansions: usize,
}

impl Transaction<'_> {
    fn edit(&mut self, i: usize) -> &mut Slot {
        let slot = &mut self.image.slots[i];
        if i < self.initial {
            self.undo.entry(i).or_insert_with(|| slot.clone());
        }
        slot
    }
    fn rollback(self) {
        for (i, slot) in self.undo {
            self.image.slots[i] = slot;
        }
        for name in self.image.names.drain(self.initial..) {
            self.image.indices.remove(name.as_ref());
        }
        self.image.slots.truncate(self.initial);
    }
    fn qualify(&self, name: &str) -> String {
        if name != "/" && name.contains('/') {
            return name.to_owned();
        }
        let core = format!("core/{name}");
        if self.image.indices.get(&core).is_some_and(|&i| {
            let slot = &self.image.slots[i];
            slot.value.is_some() || slot.transformer.is_some()
        }) {
            core
        } else {
            format!("{}/{name}", self.ns)
        }
    }
    fn global(&mut self, name: &str) -> Global {
        let index = self.image.intern(&self.qualify(name));
        Global {
            index,
            name: self.image.names[index].clone(),
        }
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
