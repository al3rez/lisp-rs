use crate::{Kind, Native, Value, builtins::natives, value::MAX_WEIGHT};
use serde_core::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_core::ser::{Error as _, Serialize, Serializer};
use serde_json::Value as Json;
use std::collections::BTreeMap;

type Output = Result<Value, String>;
const JSON_DEPTH: usize = 48;

impl Value {
    /// JSON numbers must be exact signed integers. Use minor units for money.
    pub fn from_json(text: &str) -> Output {
        fail_if!(text.len() > MAX_WEIGHT, "JSON input too large");
        let mut input = serde_json::Deserializer::from_str(text);
        let value = Self::decode(&mut input)?;
        input.end().map_err(|e| e.to_string())?;
        Ok(value)
    }

    /// Use the same bounded decoder for structured host data without a text round trip.
    pub fn from_json_value(value: &Json) -> Output {
        Self::decode(value)
    }

    fn decode<'de>(input: impl Deserializer<'de>) -> Output {
        let mut budget = MAX_WEIGHT;
        JsonInput { depth: JSON_DEPTH, budget: &mut budget }.deserialize(input).map_err(|e| e.to_string())
    }

    pub fn to_json(&self) -> Result<String, String> {
        fail_if!(self.weight > MAX_WEIGHT, "JSON value too large");
        let text = serde_json::to_string(&JsonOutput(self, JSON_DEPTH)).map_err(|e| e.to_string())?;
        fail_if!(text.len() > MAX_WEIGHT, "JSON output too large");
        Ok(text)
    }
}

// Decode directly into bounded Lisp data. Going through a JSON map first
// would silently merge repeated keys, including conflicting edit commands.
struct JsonInput<'a> {
    depth: usize,
    budget: &'a mut usize,
}

impl JsonInput<'_> {
    fn charge<E: Error>(&mut self, amount: usize) -> Result<(), E> {
        *self.budget = self.budget.checked_sub(amount).ok_or_else(|| E::custom("JSON value too large"))?;
        Ok(())
    }
    fn child(&mut self) -> JsonInput<'_> {
        JsonInput { depth: self.depth - 1, budget: self.budget }
    }
}

impl<'de> DeserializeSeed<'de> for JsonInput<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(mut self, deserializer: D) -> Result<Value, D::Error> {
        fail_if!(self.depth == 0, D::Error::custom("JSON nesting limit exceeded"));
        self.charge(size_of::<Value>())?;
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for JsonInput<'_> {
    type Value = Value;
    fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("a JSON value with signed 64-bit integer numbers")
    }
    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::nil())
    }
    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::boolean(value))
    }
    fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::int(value))
    }
    fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
        i64::try_from(value).map(Value::int).map_err(E::custom)
    }
    fn visit_str<E: Error>(mut self, text: &str) -> Result<Value, E> {
        self.charge(text.len())?;
        Ok(Value::string(text))
    }
    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(self.child())? {
            values.push(value);
        }
        Ok(Value::list(values))
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Value, A::Error> {
        let mut values = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            self.charge(key.len())?;
            let std::collections::btree_map::Entry::Vacant(entry) = values.entry(key) else {
                return Err(A::Error::custom("duplicate object key"));
            };
            entry.insert(map.next_value_seed(self.child())?);
        }
        Ok(Value::object(values))
    }
}

// Stream directly from immutable data, without cloning keys, strings or subtrees.
struct JsonOutput<'a>(&'a Value, usize);
impl Serialize for JsonOutput<'_> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let next = self.1.checked_sub(1).ok_or_else(|| S::Error::custom("JSON nesting limit exceeded"))?;
        match &self.0.kind {
            Kind::Nil => out.serialize_unit(),
            Kind::Bool(b) => out.serialize_bool(*b),
            Kind::Int(n) => out.serialize_i64(*n),
            Kind::Str(s) => out.serialize_str(s),
            Kind::List(xs) => out.collect_seq(xs.iter().map(|v| JsonOutput(v, next))),
            Kind::Object(map) => out.collect_map(map.iter().map(|(k, v)| (k, JsonOutput(v, next)))),
            _ => Err(S::Error::custom("cannot encode a function or symbol as JSON")),
        }
    }
}

fn text(value: &Value) -> Result<&str, String> {
    value.as_str().ok_or_else(|| "expected string".into())
}
fn object(value: &Value) -> Result<&BTreeMap<String, Value>, String> {
    value.as_object().ok_or_else(|| "expected object".into())
}
fn make_object(xs: &[Value]) -> Output {
    fail_if!(!xs.len().is_multiple_of(2), "expected key/value pairs");
    let mut map = BTreeMap::new();
    for pair in xs.chunks_exact(2) {
        fail_if!(map.insert(text(&pair[0])?.into(), pair[1].clone()).is_some(), "duplicate object key");
    }
    Ok(Value::object(map))
}

/// Escape HTML text or a quoted attribute supplied by a host application.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    escape_into(&mut out, input, usize::MAX).expect("unbounded host output");
    out
}

fn escape_into(out: &mut String, input: &str, limit: usize) -> Result<(), String> {
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
        fail_if!(out.len() > limit, "HTML output too large");
    }
    Ok(())
}

// Deliberately no attributes, raw HTML, URLs or scriptable elements.
fn render_node(out: &mut String, node: &Value, depth: usize) -> Result<(), String> {
    fail_if!(depth > 48, "HTML nesting limit exceeded");
    match &node.kind {
        Kind::Nil => (),
        Kind::Str(text) => escape_into(out, text, MAX_WEIGHT)?,
        Kind::Int(n) => out.push_str(&n.to_string()),
        Kind::List(nodes) => {
            let Some((tag, children)) = nodes.split_first() else {
                return Err("missing HTML tag".into());
            };
            let tag = tag.as_symbol().ok_or("expected a tag symbol")?;
            const TAGS: &[&str] = &[
                "fragment", "section", "div", "span", "p", "h1", "h2", "h3", "strong", "em", "small", "ul", "li",
                "mark",
            ];
            fail_if!(!TAGS.contains(&tag), format!("unsupported HTML tag {tag}"));
            if tag != "fragment" {
                out.push_str(&format!("<{tag}>"));
            }
            for child in children {
                render_node(out, child, depth + 1)?;
            }
            if tag != "fragment" {
                out.push_str(&format!("</{tag}>"));
            }
        }
        _ => return Err("expected text, number, nil or an HTML element".into()),
    }
    fail_if!(out.len() > MAX_WEIGHT, "HTML output too large");
    Ok(())
}

natives! {
    "core/object" xs => make_object(xs);
    "map/get" [map, key] => Ok(object(map)?.get(text(key)?).cloned().unwrap_or_else(Value::nil));
    "map/assoc" [map, key, v] => {
        let mut out = object(map)?.clone();
        out.insert(text(key)?.into(), v.clone());
        Ok(Value::object(out))
    };
    "map/dissoc" [map, key] => {
        let mut out = object(map)?.clone();
        out.remove(text(key)?);
        Ok(Value::object(out))
    };
    "map/keys" [map] => Ok(Value::list(object(map)?.keys().map(|k| Value::string(k)).collect()));
    "core/string?" [x] => Ok(Value::boolean(x.as_str().is_some()));
    "core/integer?" [x] => Ok(Value::boolean(x.as_int().is_some()));
    "core/object?" [x] => Ok(Value::boolean(x.as_object().is_some()));
    "core/list?" [x] => Ok(Value::boolean(x.as_list().is_some()));
    "json/parse" [x] => Value::from_json(text(x)?);
    "json/encode" [x] => Ok(Value::string(&x.to_json()?));
    "html/escape" [arg] => {
        let input = text(arg)?;
        if !input.contains(['&', '<', '>', '"', '\'']) {
            return Ok(Value::new(arg.kind.clone()));
        }
        let mut out = String::with_capacity(input.len());
        escape_into(&mut out, input, MAX_WEIGHT)?;
        Ok(Value::string(&out))
    };
    "html/render" [node] => {
        let mut out = String::new();
        render_node(&mut out, node, 0)?;
        Ok(Value::string(&out))
    };
}
