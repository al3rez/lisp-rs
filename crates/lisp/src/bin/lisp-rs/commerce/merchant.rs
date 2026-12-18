//! A closed, typed subset of Lisp for untrusted store programs. Validate
//! both branches before compilation. There are no dynamic calls, loops,
//! user-defined macros, mutation, raw markup, imports or host capabilities.
use super::{Image, Json, Result, Value, db, slug_ok};
use rusqlite::OptionalExtension;
use std::collections::HashSet;

pub const STARTER: &str = include_str!("starter.lisp");
const LIBRARY: &str = include_str!("merchant.lisp");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Type {
    Text,
    Number,
    Bool,
    Markup,
}
use Type::*;

type Env = &'static [(&'static str, Type)];
const PRODUCT: Env = &[("title", Text), ("price", Number), ("available", Bool)];
const STORE: Env = &[("headline", Text)];
const CART: Env = &[("subtotal", Number), ("quantity", Number)];

fn invalid<T>(v: &Value, why: &str) -> Result<T> {
    let at = v.span().map(|s| s.to_string()).unwrap_or_default();
    Err(format!("{at} {why}").into())
}

fn require(v: &Value, env: Env, kind: Type, depth: usize) -> Result<()> {
    let found = expression(v, env, depth)?;
    if found == kind || (kind == Markup && matches!(found, Text | Number)) {
        return Ok(());
    }
    invalid(
        v,
        match kind {
            Text => "expected text",
            Number => "expected integer cents or quantity",
            Bool => "expected a condition",
            Markup => "expected text or an element",
        },
    )
}

fn expression(v: &Value, env: Env, depth: usize) -> Result<Type> {
    if depth > 12 {
        return invalid(v, "expression nesting exceeds 12");
    }
    if v.as_str().is_some() {
        return Ok(Text);
    }
    if v.as_int().is_some() {
        return Ok(Number);
    }
    if v.as_bool().is_some() {
        return Ok(Bool);
    }
    if v.is_nil() {
        return Ok(Markup);
    }
    if let Some(name) = v.as_symbol() {
        return env
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| Ok(*t))
            .unwrap_or_else(|| invalid(v, "unknown field here"));
    }
    let Some((head, args)) = v.as_list().and_then(|xs| xs.split_first()) else {
        return invalid(v, "expected a field or expression");
    };
    let check = |arg: &Value, t| require(arg, env, t, depth + 1);
    match (head.as_symbol().unwrap_or(""), args) {
        ("element", [tag, children @ ..]) => {
            if !matches!(
                tag.as_symbol(),
                Some(
                    "p" | "span"
                        | "strong"
                        | "em"
                        | "small"
                        | "mark"
                        | "div"
                        | "h2"
                        | "h3"
                        | "ul"
                        | "li"
                )
            ) {
                return invalid(tag, "unsupported element");
            }
            for child in children {
                check(child, Markup)?;
            }
            Ok(Markup)
        }
        ("if", [test, yes, no]) => {
            check(test, Bool)?;
            let a = expression(yes, env, depth + 1)?;
            let b = expression(no, env, depth + 1)?;
            if a == b {
                Ok(a)
            } else if a != Bool && b != Bool {
                Ok(Markup)
            } else {
                invalid(v, "incompatible if branches")
            }
        }
        ("and" | "or", [a, b]) => {
            check(a, Bool)?;
            check(b, Bool)?;
            Ok(Bool)
        }
        ("not", [a]) => {
            check(a, Bool)?;
            Ok(Bool)
        }
        (">=" | "<=" | "<" | ">", [a, b]) => {
            check(a, Number)?;
            check(b, Number)?;
            Ok(Bool)
        }
        ("=", [a, b]) => {
            let kind = expression(a, env, depth + 1)?;
            if kind == Markup {
                return invalid(a, "compare text, numbers or booleans");
            }
            check(b, kind)?;
            Ok(Bool)
        }
        _ => invalid(head, "unsupported operation or argument count"),
    }
}

fn validate(form: &Value) -> Result<&'static str> {
    let xs = form.as_list().unwrap_or_default();
    let [op, name, tail @ ..] = xs else {
        return invalid(form, "expected a definition");
    };
    let name = name.as_symbol().unwrap_or("");
    let (slot, env, kind) = match (op.as_symbol().unwrap_or(""), name) {
        ("defcomponent", "banner") => ("banner", STORE, Markup),
        ("defcomponent", "caption") => ("caption", PRODUCT, Markup),
        ("defcollection", "featured") => ("featured", PRODUCT, Bool),
        ("defpromotion", label) if slug_ok(label, 32) => {
            let [rule] = tail else {
                return invalid(form, "expected one when rule");
            };
            let [when, test, actions @ ..] = rule.as_list().unwrap_or_default() else {
                return invalid(rule, "expected (when condition actions...)");
            };
            if when.as_symbol() != Some("when") || actions.is_empty() {
                return invalid(rule, "expected when and at least one action");
            }
            require(test, CART, Bool, 0)?;
            let mut seen = HashSet::new();
            for action in actions {
                let key = match action.as_list().unwrap_or_default() {
                    [f, p]
                        if f.as_symbol() == Some("discount")
                            && p.as_int().is_some_and(|n| (1..=99).contains(&n)) =>
                    {
                        "discount"
                    }
                    [f] if f.as_symbol() == Some("free-shipping") => "free-shipping",
                    _ => return invalid(action, "use (discount 1..99) or (free-shipping)"),
                };
                if !seen.insert(key) {
                    return invalid(action, "duplicate promotion action");
                }
            }
            return Ok("promotion");
        }
        _ => {
            return invalid(
                form,
                "define banner, caption, featured or a named promotion",
            );
        }
    };
    let [params, body] = tail else {
        return invalid(form, "expected arguments and one expression");
    };
    if !params.as_list().is_some_and(|args| {
        args.iter()
            .map(Value::as_symbol)
            .eq(env.iter().map(|(key, _)| Some(*key)))
    }) {
        return invalid(
            params,
            if slot == "banner" {
                "expected (headline)"
            } else {
                "expected (title price available)"
            },
        );
    }
    require(body, env, kind, 0)?;
    if kind == Markup && markup_bound(body) > 8192 {
        return invalid(
            body,
            "shorten this component to fit the rendered size limit",
        );
    }
    Ok(slot)
}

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
            std::collections::hash_map::Entry::Vacant(e) => e.insert(Program::current(db, id)?),
        };
        Ok(entry.as_mut())
    }
}

// Bound worst-case output even when a store adds new products or changes
// stock later. Both branches count. Text is at most six bytes per character
// after escaping. Accepted syntax never repeats a child at runtime.
fn markup_bound(v: &Value) -> usize {
    if let Some(xs) = v.as_list() {
        24 + xs.iter().map(markup_bound).sum::<usize>()
    } else if let Some(text) = v.as_str() {
        text.len() * 6
    } else {
        match v.as_symbol() {
            Some("title") => 480,
            Some("headline") => 720,
            _ => 20,
        }
    }
}

pub struct Program(Image);

impl Program {
    pub fn compile(source: &str) -> Result<Self> {
        if source.len() > 4096 {
            return Err("Store code exceeds 4096 bytes".into());
        }
        let mut seen = HashSet::new();
        for form in lisp_rs::read("store.lisp", source).map_err(|e| e.to_string())? {
            if !seen.insert(validate(&form)?) {
                return invalid(&form, "duplicate definition");
            }
        }
        let mut image = Image::new();
        image
            .eval_strict("merchant.lisp", LIBRARY)
            .map_err(|e| e.to_string())?;
        image
            .eval_strict("store.lisp", source)
            .map_err(|e| e.to_string())?;
        Ok(Self(image))
    }

    fn current(db: &rusqlite::Connection, id: i64) -> Result<Option<Self>> {
        let source: Option<String> = db
            .query_row(
                "SELECT source FROM designs WHERE store=? ORDER BY version DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        source.as_deref().map(Self::compile).transpose()
    }

    fn component(&mut self, name: &str, args: &[Value]) -> Result<Json> {
        if !self.0.accepts(name, args.len()) {
            return Ok(Json::Null);
        }
        let nodes = self
            .0
            .call_restricted(name, args, &[])
            .map_err(|e| e.to_string())?;
        let html = self
            .0
            .call_restricted("html/render", &[nodes], &[])
            .map_err(|e| e.to_string())?;
        let text = html.as_str().ok_or("expected rendered component")?;
        Ok(text.into())
    }

    pub fn banner(&mut self, store: &Json) -> Result<Json> {
        let headline = Value::string(store["headline"].as_str().unwrap_or(""));
        self.component("user/banner", &[headline])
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
                && live.0.accepts("user/featured", 3)
                && live
                    .0
                    .call_restricted("user/featured", &args(&p), &[])
                    .map_err(|e| e.to_string())?
                    .as_bool()
                    == Some(true)
            {
                picks.push(p);
            } else {
                rest.push(p);
            }
        }
        let start = (page - 1) * PAGE;
        let featured = picks.len().saturating_sub(start).min(PAGE);
        let mut visible: Vec<_> = picks
            .into_iter()
            .chain(rest)
            .skip(start)
            .take(PAGE)
            .collect();
        if let Some(live) = program {
            data["banner_html"] = live.banner(store)?;
            for p in &mut visible {
                p["caption_html"] = live.component("user/caption", &args(p))?;
            }
        }
        data["products"] = visible.split_off(featured).into();
        data["featured"] = visible.into();
        Ok(())
    }

    pub fn offer(&mut self, subtotal: i64, quantity: i64) -> Result<Offer> {
        let mut offer = Offer::default();
        if self.0.accepts("user/promotion", 2) {
            let effects = self
                .0
                .call_restricted(
                    "user/promotion",
                    &[Value::int(subtotal), Value::int(quantity)],
                    &[],
                )
                .map_err(|e| e.to_string())?;
            for effect in effects.as_list().ok_or("invalid promotion")? {
                match (effect.as_int(), effect.as_bool()) {
                    (Some(p @ 1..=99), _) => offer.percent = p,
                    (_, Some(true)) => offer.free_shipping = true,
                    _ => return Err("invalid promotion action".into()),
                }
            }
        }
        Ok(offer)
    }
}

#[derive(Default)]
pub struct Offer {
    pub percent: i64,
    pub free_shipping: bool,
}

pub struct Quote {
    pub subtotal: i64,
    pub savings: i64,
    pub shipping: i64,
}

pub fn price(program: Option<&mut Program>, store: &Json, lines: &mut [db::Line]) -> Result<Quote> {
    let gross = lines.iter().map(|l| l.price * l.quantity).sum();
    let quantity = lines.iter().map(|l| l.quantity).sum();
    let offer = match program {
        Some(live) => live.offer(gross, quantity)?,
        None => Offer::default(),
    };
    let shipping = if offer.free_shipping {
        0
    } else {
        db::shipping_for(store, gross)
    };
    // Discount whole cents per unit so checkout and the receipt agree exactly.
    for line in &mut *lines {
        line.price -= line.price * offer.percent / 100;
    }
    let subtotal = lines.iter().map(|l| l.price * l.quantity).sum();
    Ok(Quote {
        subtotal,
        savings: gross - subtotal,
        shipping,
    })
}
