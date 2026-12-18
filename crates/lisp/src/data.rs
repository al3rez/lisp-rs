use crate::{Kind, Native, Value, builtins::args, value::MAX_WEIGHT};
use serde_core::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value as Json;
use std::collections::BTreeMap;

type Output = Result<Value, String>;
const JSON_DEPTH: usize = 48;

impl Value {
    /// JSON numbers must be exact signed integers. Use minor units for money.
    pub fn from_json(text: &str) -> Output {
        if text.len() > MAX_WEIGHT {
            return Err("JSON input too large".into());
        }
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
        JsonInput {
            depth: JSON_DEPTH,
            budget: &mut budget,
        }
        .deserialize(input)
        .map_err(|e| e.to_string())
    }

    pub fn to_json(&self) -> Result<String, String> {
        if self.weight > MAX_WEIGHT {
            return Err("JSON value too large".into());
        }
        let text = encode(self, JSON_DEPTH)?.to_string();
        if text.len() > MAX_WEIGHT {
            return Err("JSON output too large".into());
        }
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
        *self.budget = self
            .budget
            .checked_sub(amount)
            .ok_or_else(|| E::custom("JSON value too large"))?;
        Ok(())
    }
    fn child(&mut self) -> JsonInput<'_> {
        JsonInput {
            depth: self.depth - 1,
            budget: self.budget,
        }
    }
}

impl<'de> DeserializeSeed<'de> for JsonInput<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(mut self, deserializer: D) -> Result<Value, D::Error> {
        if self.depth == 0 {
            return Err(D::Error::custom("JSON nesting limit exceeded"));
        }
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
            if values.contains_key(&key) {
                return Err(A::Error::custom("duplicate object key"));
            }
            values.insert(key, map.next_value_seed(self.child())?);
        }
        Ok(Value::object(values))
    }
}

fn encode(value: &Value, depth: usize) -> Result<Json, String> {
    let next = depth.checked_sub(1).ok_or("JSON nesting limit exceeded")?;
    Ok(match &value.kind {
        Kind::Nil => Json::Null,
        Kind::Bool(b) => Json::Bool(*b),
        Kind::Int(n) => Json::from(*n),
        Kind::Str(s) => Json::from(s.as_ref()),
        Kind::List(xs) => Json::Array(
            xs.iter()
                .map(|x| encode(x, next))
                .collect::<Result<_, _>>()?,
        ),
        Kind::Object(map) => Json::Object(
            map.iter()
                .map(|(k, v)| Ok((k.clone(), encode(v, next)?)))
                .collect::<Result<_, String>>()?,
        ),
        _ => return Err("cannot encode a function or symbol as JSON".into()),
    })
}

fn text(value: &Value) -> Result<&str, String> {
    value.as_str().ok_or_else(|| "expected string".into())
}
fn object(value: &Value) -> Result<&BTreeMap<String, Value>, String> {
    value.as_object().ok_or_else(|| "expected object".into())
}
fn make_object(xs: &[Value]) -> Output {
    if !xs.len().is_multiple_of(2) {
        return Err("expected key/value pairs".into());
    }
    let mut map = BTreeMap::new();
    for pair in xs.chunks_exact(2) {
        if map
            .insert(text(&pair[0])?.into(), pair[1].clone())
            .is_some()
        {
            return Err("duplicate object key".into());
        }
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
        if out.len() > limit {
            return Err("HTML output too large".into());
        }
    }
    Ok(())
}

// Deliberately no attributes, raw HTML, URLs or scriptable elements.
fn render_node(out: &mut String, node: &Value, depth: usize) -> Result<(), String> {
    if depth > 48 {
        return Err("HTML nesting limit exceeded".into());
    }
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
                "fragment", "section", "div", "span", "p", "h1", "h2", "h3", "strong", "em",
                "small", "ul", "li", "mark",
            ];
            if !TAGS.contains(&tag) {
                return Err(format!("unsupported HTML tag {tag}"));
            }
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
    if out.len() > MAX_WEIGHT {
        return Err("HTML output too large".into());
    }
    Ok(())
}

pub const BUILTINS: &[(&str, Native)] = &[
    ("core/object", make_object),
    ("map/get", |xs| {
        let [map, key] = args(xs)?;
        Ok(object(map)?
            .get(text(key)?)
            .cloned()
            .unwrap_or_else(Value::nil))
    }),
    ("map/assoc", |xs| {
        let [map, key, v] = args(xs)?;
        let mut out = object(map)?.clone();
        out.insert(text(key)?.into(), v.clone());
        Ok(Value::object(out))
    }),
    ("map/dissoc", |xs| {
        let [map, key] = args(xs)?;
        let mut out = object(map)?.clone();
        out.remove(text(key)?);
        Ok(Value::object(out))
    }),
    ("map/keys", |xs| {
        let [map] = args(xs)?;
        Ok(Value::list(
            object(map)?.keys().map(|k| Value::string(k)).collect(),
        ))
    }),
    ("core/string?", |xs| {
        Ok(Value::boolean(args::<1>(xs)?[0].as_str().is_some()))
    }),
    ("core/integer?", |xs| {
        Ok(Value::boolean(args::<1>(xs)?[0].as_int().is_some()))
    }),
    ("core/object?", |xs| {
        Ok(Value::boolean(args::<1>(xs)?[0].as_object().is_some()))
    }),
    ("core/list?", |xs| {
        Ok(Value::boolean(args::<1>(xs)?[0].as_list().is_some()))
    }),
    ("json/parse", |xs| {
        Value::from_json(text(&args::<1>(xs)?[0])?)
    }),
    ("json/encode", |xs| {
        Ok(Value::string(&args::<1>(xs)?[0].to_json()?))
    }),
    ("html/escape", |xs| {
        let [arg] = args(xs)?;
        let input = text(arg)?;
        if !input.contains(['&', '<', '>', '"', '\'']) {
            return Ok(Value::new(arg.kind.clone()));
        }
        let mut out = String::with_capacity(input.len());
        escape_into(&mut out, input, MAX_WEIGHT)?;
        Ok(Value::string(&out))
    }),
    ("html/render", |xs| {
        let mut out = String::new();
        render_node(&mut out, &args::<1>(xs)?[0], 0)?;
        Ok(Value::string(&out))
    }),
];
