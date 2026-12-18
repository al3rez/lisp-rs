//! Cargo adapter for the shared Rattle engine and the existing native host.
#[macro_use]
#[path = "../../../lisp-rattle/src/guard.rt"]
mod guard;
#[path = "../../../lisp-rattle/src/app.rt"]
pub mod app;
#[path = "../../../lisp-rattle/src/builtins.rt"]
mod builtins;
#[path = "../../../lisp-rattle/src/bytecode.rt"]
mod bytecode;
#[path = "../../../lisp-rattle/src/compiler.rt"]
mod compiler;
#[path = "../../../lisp-rattle/src/data.rt"]
mod data;
#[path = "../../../lisp-rattle/src/image.rt"]
mod image;
#[path = "../../../lisp-rattle/src/json.rt"]
mod json;
#[path = "../../../lisp-rattle/src/merchant.rt"]
pub mod merchant;
#[path = "../../../lisp-rattle/src/pool.rt"]
mod pool;
#[path = "../../../lisp-rattle/src/reader.rt"]
mod reader;
#[path = "../../../lisp-rattle/src/release.rt"]
pub mod release;
#[path = "../../../lisp-rattle/src/source.rt"]
mod source;
#[path = "../../../lisp-rattle/src/theme.rt"]
pub mod theme;
#[path = "../../../lisp-rattle/src/value.rt"]
mod value;
#[path = "../../../lisp-rattle/src/vm.rt"]
mod vm;

pub use data::escape_html;
use image::{Global, Transaction};
pub use image::{Image, Interrupt};
pub use pool::ImagePool;
pub use reader::read;
pub use source::{Error, Span};
use value::Kind;
pub use value::{Native, Value};

// Only the Cargo host passes serde values. The engine consumes JSON text
// directly and does not depend on a serde runtime or a procedural macro.
impl Value {
    pub fn from_json_value(input: &serde_json::Value) -> Result<Self, String> {
        fn convert(input: &serde_json::Value, depth: usize, remaining: &mut usize) -> Result<Value, String> {
            use serde_json::Value as Json;
            let next = depth.checked_sub(1).ok_or("JSON nesting limit exceeded")?;
            json::charge(remaining, size_of::<Value>())?;
            Ok(match input {
                Json::Null => Value::nil(),
                Json::Bool(b) => Value::boolean(*b),
                Json::Number(n) => Value::int(n.as_i64().ok_or("expected signed integer")?),
                Json::String(s) => {
                    json::charge(remaining, s.len())?;
                    Value::string(s)
                }
                Json::Array(xs) => {
                    let mut items = Vec::new();
                    for x in xs {
                        items.push(convert(x, next, remaining)?);
                    }
                    Value::list(items)
                }
                Json::Object(map) => {
                    let mut out = std::collections::BTreeMap::new();
                    for (key, x) in map {
                        json::charge(remaining, key.len())?;
                        out.insert(key.clone(), convert(x, next, remaining)?);
                    }
                    Value::object(out)
                }
            })
        }
        let mut remaining = value::MAX_WEIGHT;
        convert(input, json::DEPTH, &mut remaining)
    }
}

// The Rattle target supplies a contracted implementation in budget.rt.
mod budget {
    pub fn debit(remaining: usize, cost: usize) -> Option<usize> {
        remaining.checked_sub(cost)
    }
}
