//! Self-contained April 2000 exhibit. No merchant, Stripe or identity APIs.
use super::{
    Core, Ctx, Image, PageKey, Req, Resp, Result, Value, db, random_token, sha256,
    shopping::{Catalog, EMPTY},
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const COOKIE: &str = "bz_classic";
const LIFETIME: i64 = 90 * 86400;
macro_rules! asset {
    ($name:literal) => {
        concat!("../../../../../../examples/bazaar/classic/", $name)
    };
}
pub(super) const SOURCE: &str = include_str!(asset!("store.lisp"));
pub(super) const ITEMS: &str = include_str!(asset!("catalog.json"));
thread_local! {
    static GUEST: Value = Value::from_json(EMPTY).expect("empty visitor session");
    static CATALOG: Catalog = Catalog::load(ITEMS).expect("bundled classic catalog");
}

pub(super) fn install(image: &mut Image) -> Result<()> {
    CATALOG.with(|catalog| catalog.bind_assets(image));
    for (key, html) in [
        ("classic/bookhead", include_str!(asset!("product.html"))),
        ("classic/header", include_str!(asset!("header.html"))),
        ("classic/browse", include_str!(asset!("browse.html"))),
        ("classic/feature", include_str!(asset!("feature.html"))),
        ("classic/news", include_str!(asset!("news.html"))),
    ] {
        image.bind(key, Value::string(html));
    }
    image.eval_strict("classic.lisp", SOURCE).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS classic_sessions(
        token TEXT PRIMARY KEY, data TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS classic_expiry ON classic_sessions(expires);",
    )?;
    Ok(())
}

// The catalog and its photos ship in the same binary. Only exact file names
// in this directory resolve, without any access to the runtime filesystem.
pub(super) static PHOTOS: include_dir::Dir =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/../../examples/bazaar/classic/photos");

fn problem((code, message): (u16, &str)) -> Resp {
    if code == 404 { Resp::not_found() } else { Resp::text(code, message) }
}

pub(super) enum Outcome {
    Page(String),
    Update(String, Value),
    Problem(Resp),
}

fn revision(state: &Value) -> Result<i64> {
    Ok(state
        .as_object()
        .and_then(|s| s.get("rev"))
        .and_then(Value::as_int)
        .filter(|n| *n >= 0)
        .ok_or("missing visitor revision")?)
}

// A worker cannot choose an external redirect, replace a session with an
// error frame, or rewind a visitor's revision. Empty checkout is a no-op.
pub(super) fn decode(reply: &Value, change: bool, state: &Value) -> Result<Outcome> {
    let [code, body, rest @ ..] = reply.as_list().ok_or("expected classic response")? else {
        return Err("short classic response".into());
    };
    let text = body.as_str().ok_or("expected classic text")?;
    match (change, code.as_int(), rest) {
        (false, Some(200), []) if text.len() <= 2 * 1024 * 1024 => Ok(Outcome::Page(text.into())),
        (_, Some(status @ (400 | 404 | 409 | 500)), []) => Ok(Outcome::Problem(problem((status as u16, text)))),
        (true, Some(303), [next]) => {
            let local = text == "/classic"
                || text
                    .strip_prefix("/classic/")
                    .is_some_and(|path| path.split('/').all(|part| super::slug_ok(part, 60)));
            fail_if!(!local, "invalid classic redirect");
            let data = next.as_object().ok_or("missing classic session")?;
            let valid = ["cart", "bids", "ratings", "wish"]
                .iter()
                .all(|key| data.get(*key).and_then(Value::as_object).is_some())
                && data.get("signed").and_then(Value::as_bool).is_some()
                && data.get("orders").and_then(Value::as_list).is_some_and(|orders| orders.len() <= 10);
            let unchanged = text == "/classic/cart" && next == state;
            fail_if!(
                !valid || (!unchanged && revision(state)?.checked_add(1) != Some(revision(next)?)),
                "invalid classic update"
            );
            Ok(Outcome::Update(text.into(), next.clone()))
        }
        _ => Err("unexpected classic response".into()),
    }
}

pub(super) async fn route(req: Req, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&req, COOKIE);
    let context = Arc::clone(ctx);
    ctx.with("classic", move |core| serve(core, &context, &req, token)).await
}

// All reads and writes run on the same owner as the live Lisp image. A
// revision is consumed by every mutation, including confirming a checkout.
fn serve(core: &mut Core, ctx: &Ctx, req: &Req, token: Option<String>) -> Result<Resp> {
    let parts = req.parts(1);
    let now = db::now();
    let stored: Option<String> = match &token {
        Some(key) => core
            .db
            .prepare_cached("SELECT data FROM classic_sessions WHERE token=?1 AND expires>?2")?
            .query_row(params![sha256(key), now], |row| row.get(0))
            .optional()?,
        None => None,
    };
    let session = || match stored.as_deref() {
        Some(data) => Value::from_json(data),
        None => Ok(GUEST.with(Clone::clone)),
    };
    if req.method != "POST" {
        // Check expiry first. Equal revisions can have different bids and wishlists.
        let dept = req.query("dept");
        let key = match &parts[..] {
            [] | ["item", _] | ["search"] | ["cart"] if req.query("q").is_empty() && dept.len() <= 40 => {
                Some(PageKey::Classic(
                    req.uri.path().into(),
                    dept.to_owned(),
                    stored.as_ref().map(|s| Sha256::digest(s).into()),
                ))
            }
            _ => None,
        };
        return core.catalog_page(key, |c| {
            let state = session()?;
            if let Some(worker) = c.release.renderer.as_mut() {
                return match worker.classic(false, &parts, &req.query, &state)? {
                    Outcome::Page(html) => Ok(Resp::html(200, html)),
                    Outcome::Problem(resp) => Ok(resp),
                    _ => Err("unexpected classic update".into()),
                };
            }
            match CATALOG.with(|catalog| catalog.view(&parts, &req.query, &state)) {
                Ok(args) => Ok(Resp::html(200, c.release.program.render("classic/render", &args)?)),
                Err(error) => Ok(problem(error)),
            }
        });
    }
    let state = session()?;
    let (dest, next) = if let Some(worker) = core.release.renderer.as_mut() {
        match worker.classic(true, &parts, &req.form, &state)? {
            Outcome::Update(dest, next) => (dest, next),
            Outcome::Problem(resp) => return Ok(resp),
            _ => return Err("unexpected classic page".into()),
        }
    } else {
        match CATALOG.with(|catalog| catalog.change(&parts, &req.form, &state)) {
            Ok(update) => update,
            Err(error) => return Ok(problem(error)),
        }
    };
    let key = match token {
        Some(key) if stored.is_some() => key,
        _ => random_token()?,
    };
    let tx = core.db.transaction()?;
    tx.execute("DELETE FROM classic_sessions WHERE expires<=?1", [now])?;
    tx.execute(
        "INSERT OR REPLACE INTO classic_sessions(token,data,expires) VALUES(?1,?2,?3)",
        params![sha256(&key), next.to_json()?, now + LIFETIME],
    )?;
    tx.commit()?;
    Ok(Resp::redirect(dest).cookie(ctx.set_cookie(COOKIE, &key, LIFETIME)))
}

#[test]
fn catalog_has_one_embedded_jpeg_per_item() {
    let mut photos = std::collections::HashSet::new();
    for item in serde_json::from_str::<Vec<serde_json::Value>>(ITEMS).unwrap() {
        let id = item["id"].as_str().unwrap();
        let file = format!("{id}.jpg");
        assert!(photos.insert(file.clone()), "duplicate product {id}");
        let bytes = PHOTOS.get_file(&file).unwrap_or_else(|| panic!("missing {file}")).contents();
        assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]), "invalid JPEG {file}");
    }
    assert_eq!(photos.len(), PHOTOS.files().count());
}

#[test]
fn reject_malformed_updates_before_persistence() {
    let guest = Value::from_json(EMPTY).unwrap();
    let (_, next) = CATALOG.with(|c| c.change(&["enter"], &[], &guest)).unwrap();
    let update = |target: &str, state: &Value| Value::list(vec![Value::int(303), Value::string(target), state.clone()]);
    let valid = update("/classic/account", &next);
    assert!(matches!(decode(&valid, true, &guest), Ok(Outcome::Update(..))));
    assert!(decode(&valid, false, &guest).is_err());
    assert!(decode(&valid, true, &next).is_err());
    for target in ["//host", "/classic/../admin", "/classic/cart\r\n", "/classic//account"] {
        assert!(decode(&update(target, &next), true, &guest).is_err());
    }
    for text in [r#"["error"]"#, r#"[200,"html"]"#, r#"[303,"/classic",{"rev":1}]"#, r#"[409,"conflict",{}]"#] {
        assert!(decode(&Value::from_json(text).unwrap(), true, &guest).is_err());
    }
}
