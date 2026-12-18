//! Borrow the underlying database result without serializing or copying it.
pub(super) use super::assets::url as asset_url;
pub use lisp_rs::escape_html;
pub use serde_json::Value as Json;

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
