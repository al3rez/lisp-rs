use crate::{Kind, Native, Value, builtins::args, value::MAX_WEIGHT};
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
        let data = serde_json::from_str(text).map_err(|e| e.to_string())?;
        decode(data, JSON_DEPTH)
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

fn decode(data: Json, depth: usize) -> Output {
    let next = depth.checked_sub(1).ok_or("JSON nesting limit exceeded")?;
    let value = match data {
        Json::Null => Value::nil(),
        Json::Bool(b) => Value::boolean(b),
        Json::Number(n) => Value::int(n.as_i64().ok_or("expected signed 64-bit integer")?),
        Json::String(s) => Value::string(&s),
        Json::Array(xs) => Value::list(
            xs.into_iter()
                .map(|x| decode(x, next))
                .collect::<Result<_, _>>()?,
        ),
        Json::Object(map) => Value::object(
            map.into_iter()
                .map(|(k, v)| Ok((k, decode(v, next)?)))
                .collect::<Result<_, String>>()?,
        ),
    };
    if value.weight > MAX_WEIGHT {
        return Err("JSON value too large".into());
    }
    Ok(value)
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

fn escape(xs: &[Value]) -> Output {
    let [v] = args(xs)?;
    let mut out = String::new();
    for c in text(v)?.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
        if out.len() > MAX_WEIGHT {
            return Err("HTML output too large".into());
        }
    }
    Ok(Value::string(&out))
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
    ("html/escape", escape),
];
