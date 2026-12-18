//! Persistence and wire-format adapter for the shared store program.
use super::Result;
pub use super::catalog::{catalog, decorate};
pub use super::payments::Quote;
use super::{Json, checkout, payments, renderer::Renderer};
pub use lisp_rs::merchant::{Program, STARTER, slug_ok};
use rusqlite::OptionalExtension;

// The same owner serializes every request and publication. Evicting a
// program only costs a recompile. The database holds the authoritative copy.
#[derive(Default)]
pub struct Cache(std::collections::HashMap<i64, Option<Design>>);
impl Cache {
    pub fn invalidate(&mut self, id: i64) {
        self.0.remove(&id);
    }
    pub fn get(&mut self, db: &rusqlite::Connection, id: i64) -> Result<Option<&mut Design>> {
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

pub struct Design {
    pub source: String,
    pub program: Program,
}

fn current(db: &rusqlite::Connection, id: i64) -> Result<Option<Design>> {
    let source: Option<String> = db
        .prepare_cached("SELECT source FROM designs WHERE store=? ORDER BY version DESC LIMIT 1")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    source.map(|source| Ok(Design { program: Program::compile(&source)?, source })).transpose()
}

// Verify all cents, including each discounted unit, before stock reservation.
// The worker never receives cart tokens, credentials or payment identifiers.
pub fn price(
    worker: Option<&mut Renderer>,
    mut design: Option<&mut Design>,
    store: &Json,
    lines: &mut [payments::Line],
) -> Result<Quote> {
    let original = worker.as_ref().map(|_| lines.iter().map(|l| (l.price, l.quantity)).collect::<Vec<_>>());
    let quote = payments::price(design.as_mut().map(|d| &mut d.program), store, lines)?;
    if let (Some(worker), Some(original)) = (worker, original) {
        let expected = serde_json::json!([
            quote.subtotal,
            quote.savings,
            quote.shipping,
            lines.iter().map(|l| l.price).collect::<Vec<_>>()
        ]);
        let request = serde_json::to_string(&("merchant/quote", (design.map(|d| &d.source), store, original)))?;
        worker.verify(&request, &expected)?;
    }
    Ok(quote)
}

pub fn plan(
    worker: Option<&mut Renderer>,
    mut design: Option<&mut Design>,
    store: &Json,
    lines: &mut [payments::Line],
    total: Option<i64>,
) -> Result<checkout::Plan> {
    let original =
        worker.as_ref().map(|_| lines.iter().map(|l| (l.variant, l.price, l.quantity, l.stock)).collect::<Vec<_>>());
    let plan = checkout::plan(design.as_mut().map(|d| &mut d.program), store, lines, total)?;
    if let (Some(worker), Some(original)) = (worker, original) {
        let request =
            serde_json::to_string(&("merchant/checkout", (design.map(|d| &d.source), store, original, total)))?;
        worker.verify_checkout(&request, &plan.report(lines))?;
    }
    Ok(plan)
}

// Optimistic concurrency for the browser. A stock change alone does not
// invalidate an offer when the requested quantity remains available.
pub fn review(store: i64, lines: &[payments::Line], quote: &Quote) -> Result<String> {
    use sha2::{Digest, Sha256};
    let items = lines.iter().map(|l| (l.variant, &l.title, &l.handle, &l.art, l.quantity, l.price)).collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&(store, items, quote.subtotal, quote.shipping, quote.savings))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}
