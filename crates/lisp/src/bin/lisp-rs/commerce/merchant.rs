//! Persistence and wire-format adapter for the shared store program.
pub use super::payments::{Quote, price};
use super::{Json, Result, Value};
pub use lisp_rs::merchant::{Program, STARTER};
use rusqlite::OptionalExtension;

// The same owner serializes every request and publication. Evicting a
// program only costs a recompile. The database holds the authoritative copy.
#[derive(Default)]
pub struct Cache(std::collections::HashMap<i64, Option<Program>>);
impl Cache {
    pub fn invalidate(&mut self, id: i64) {
        self.0.remove(&id);
    }
    pub fn get(&mut self, db: &rusqlite::Connection, id: i64) -> Result<Option<&mut Program>> {
        if self.0.len() >= 64 && !self.0.contains_key(&id) {
            self.0.clear();
        }
        let entry = match self.0.entry(id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(current(db, id)?),
        };
        Ok(entry.as_mut())
    }
}

fn current(db: &rusqlite::Connection, id: i64) -> Result<Option<Program>> {
    let source: Option<String> = db
        .query_row("SELECT source FROM designs WHERE store=? ORDER BY version DESC LIMIT 1", [id], |r| r.get(0))
        .optional()?;
    Ok(source.as_deref().map(Program::compile).transpose()?)
}

pub fn banner(program: &mut Program, store: &Json) -> Result<Json> {
    Ok(program.banner(store["headline"].as_str().unwrap_or(""))?.into())
}
pub fn catalog(mut program: Option<&mut Program>, store: &Json, data: &mut Json) -> Result<()> {
    const PAGE: usize = 16;
    let Json::Array(products) = data["products"].take() else {
        return Err("expected product list".into());
    };
    data["count"] = products.len().into();
    let last = products.len().div_ceil(PAGE).max(1);
    let page = data["page"].as_u64().unwrap_or(1).clamp(1, last as u64) as usize;
    if page > 1 {
        data["previous"] = (page - 1).into();
    }
    if page < last {
        data["next"] = (page + 1).into();
    }
    let mut picks = Vec::new();
    let mut rest = Vec::new();
    let args = |p: &Json| {
        [
            Value::string(p["title"].as_str().unwrap_or("")),
            Value::int(p["price_from"].as_i64().unwrap_or(0)),
            Value::boolean(p["available"] == true),
        ]
    };
    // Classify the complete catalog before slicing so featured products
    // stay first, including when their position in the catalog changes.
    for p in products {
        if data["sorted"] != true
            && let Some(live) = program.as_deref_mut()
            && live.featured(&args(&p))?
        {
            picks.push(p);
        } else {
            rest.push(p);
        }
    }
    let start = (page - 1) * PAGE;
    let featured = picks.len().saturating_sub(start).min(PAGE);
    let mut visible: Vec<_> = picks.into_iter().chain(rest).skip(start).take(PAGE).collect();
    if let Some(live) = program {
        data["banner_html"] = banner(live, store)?;
        for p in &mut visible {
            p["caption_html"] = live.caption(&args(p))?.into();
        }
    }
    data["products"] = visible.split_off(featured).into();
    data["featured"] = visible.into();
    Ok(())
}
