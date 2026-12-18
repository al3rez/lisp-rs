//! Self-contained April 2000 exhibit. No merchant, Stripe or identity APIs.
use super::{
    Core, Ctx, Image, PageKey, Req, Resp, Result, Value, db, random_token, sha256,
    shopping::{Catalog, EMPTY},
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};
use tokio::sync::{mpsc, oneshot};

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

// Check the entire proposed write against the shared pure transition.
// A valid revision alone cannot distinguish two visitors or two actions.
pub(super) fn decode(
    reply: &Value,
    change: bool,
    parts: &[&str],
    fields: &[(String, String)],
    state: &Value,
) -> Result<Outcome> {
    let [code, body, rest @ ..] = reply.as_list().ok_or("expected classic response")? else {
        return Err("short classic response".into());
    };
    let text = body.as_str().ok_or("expected classic text")?;
    match (change, code.as_int(), rest) {
        (false, Some(200), []) if text.len() <= 2 * 1024 * 1024 => Ok(Outcome::Page(text.into())),
        (_, Some(status @ (400 | 404 | 409 | 500)), []) => Ok(Outcome::Problem(problem((status as u16, text)))),
        (true, Some(303), [next]) => {
            let expected = CATALOG.with(|catalog| catalog.change(parts, fields, state));
            fail_if!(
                !matches!(expected, Ok((dest, value)) if dest == text && &value == next),
                "invalid classic update"
            );
            Ok(Outcome::Update(text.into(), next.clone()))
        }
        _ => Err("unexpected classic response".into()),
    }
}

// Only pure, uncached reads enter this queue. Drain what is already waiting
// without delaying a lone shopper. The owner still checks the database,
// resolves session expiry and selects a single release for each group.
pub(super) type SearchInput = (usize, String, String, Option<String>);

pub(super) struct Search {
    token: Option<String>,
    query: String,
    dept: String,
    reply: oneshot::Sender<Resp>,
}

pub(super) fn start(ctx: Weak<Ctx>) -> mpsc::Sender<Search> {
    let (sender, mut pending) = mpsc::channel::<Search>(128);
    tokio::spawn(async move {
        loop {
            let mut jobs = Vec::with_capacity(8);
            if pending.recv_many(&mut jobs, 8).await == 0 {
                break;
            }
            let Some(ctx) = ctx.upgrade() else { break };
            ctx.owner.run(move |core| searches(core, jobs)).await;
        }
    });
    sender
}

fn searches(core: &mut Core, jobs: Vec<Search>) {
    let now = db::now();
    let mut payloads = Vec::new();
    let mut replies = Vec::new();
    for job in jobs {
        if job.reply.is_closed() {
            continue;
        }
        match read_session(&core.db, job.token.as_deref(), now) {
            Ok(state) => {
                payloads.push((replies.len(), job.query, job.dept, state));
                replies.push(job.reply);
            }
            Err(e) => {
                let _ = job.reply.send(Resp::failed("classic", &e));
            }
        }
    }
    if payloads.is_empty() {
        return;
    }
    let Some(worker) = core.release.renderer.as_mut() else { return };
    match worker.searches(&payloads) {
        Ok(pages) => {
            for (tx, response) in replies.into_iter().zip(pages) {
                let _ = tx.send(response);
            }
        }
        Err(e) => {
            let error = Resp::failed("classic search", &e);
            for tx in replies {
                let _ = tx.send(error.clone());
            }
        }
    }
}

pub(super) fn search_response(code: u16, text: String) -> Result<Resp> {
    match code {
        200 if text.len() <= 2 * 1024 * 1024 => Ok(Resp::html(200, text)),
        400 | 404 | 409 | 500 => Ok(problem((code, &text))),
        _ => Err("unexpected search response".into()),
    }
}

pub(super) async fn route(req: Req, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&req, COOKIE);
    if let Some(queue) = ctx.searches.get()
        && req.method != "POST"
        && !req.query("q").is_empty()
        && req.query("q").trim().len() <= 256
        && req.query("dept").len() <= 40
        && req.parts(1) == ["search"]
    {
        let (reply, rx) = oneshot::channel();
        let job = Search { token, query: req.query("q").trim().into(), dept: req.query("dept").into(), reply };
        if queue.try_send(job).is_err() {
            return Resp::busy();
        }
        return rx.await.unwrap_or_else(|_| Resp::busy());
    }
    let context = Arc::clone(ctx);
    ctx.with("classic", move |core| serve(core, &context, &req, token)).await
}

fn read_session(db: &Connection, token: Option<&str>, now: i64) -> Result<Option<String>> {
    let Some(key) = token else { return Ok(None) };
    Ok(db
        .prepare_cached("SELECT data FROM classic_sessions WHERE token=?1 AND expires>?2")?
        .query_row(params![sha256(key), now], |row| row.get(0))
        .optional()?)
}

// All reads and writes run on the same owner as the live Lisp image. A
// revision is consumed by every mutation, including confirming a checkout.
fn serve(core: &mut Core, ctx: &Ctx, req: &Req, token: Option<String>) -> Result<Resp> {
    let parts = req.parts(1);
    let now = db::now();
    let stored = read_session(&core.db, token.as_deref(), now)?;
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
    let decode = |reply: &Value, change, state: &Value| decode(reply, change, &["enter"], &[], state);
    let (_, other) = CATALOG.with(|c| c.change(&["leave"], &[], &guest)).unwrap();
    assert!(decode(&update("/classic/account", &other), true, &guest).is_err());
    assert!(decode(&update("/classic/cart", &guest), true, &guest).is_err());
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
