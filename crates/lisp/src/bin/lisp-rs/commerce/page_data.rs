//! Borrow the underlying database result without serializing or copying it.
pub(super) use super::assets::url as asset_url;
pub use lisp_rs::escape_html;
pub use serde_json::Value as Json;

pub fn child<'a>(row: &'a Json, key: &str) -> Option<&'a Json> {
    row.get(key)
}

pub fn is_object(v: &Json) -> bool {
    v.is_object()
}

pub fn signed(n: i64) -> Json {
    n.into()
}

pub fn text<'a>(row: &'a Json, key: &str) -> Option<&'a str> {
    row[key].as_str()
}

pub fn number(row: &Json, key: &str) -> Option<i64> {
    row[key].as_i64()
}

pub fn array<'a>(row: &'a Json, key: &str) -> Option<&'a [Json]> {
    row[key].as_array().map(Vec::as_slice)
}

pub fn boolean(row: &Json, key: &str) -> Option<bool> {
    row[key].as_bool()
}

pub fn object<const N: usize>(fields: [(&str, Json); N]) -> Json {
    Json::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub fn put(row: &mut Json, key: &str, value: Json) {
    row[key] = value;
}

pub fn take_products(row: &mut Json) -> Option<Vec<Json>> {
    match row["products"].take() {
        Json::Array(items) => Some(items),
        _ => None,
    }
}

pub fn string(s: &str) -> Json {
    s.into()
}
pub fn integer(n: usize) -> Json {
    n.into()
}
pub fn flag(b: bool) -> Json {
    b.into()
}
pub fn list(items: Vec<Json>) -> Json {
    Json::Array(items)
}
pub fn optional(s: Option<String>) -> Json {
    s.into()
}
