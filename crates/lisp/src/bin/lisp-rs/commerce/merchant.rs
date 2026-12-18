//! Persistence and wire-format adapter for the shared store program.
use super::Result;
pub use super::catalog::{banner, catalog};
pub use super::payments::{Quote, price};
pub use lisp_rs::merchant::{Program, STARTER, slug_ok};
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
