//! Bazaar: a multi-merchant store builder on a live Lisp image.
//!
//! One owner thread holds SQLite and the compiled storefront release. HTTP
//! tasks parse and validate input, hand owned closures to the owner, and make
//! Stripe calls themselves so a slow network never blocks other stores.
//! Payment state only changes from data read back from Stripe or from a
//! webhook whose signature verifies.
mod accounts;
mod admin;
mod catalog;
mod classic;
mod db;
mod design;
mod merchant;
mod mockpay;
mod pages;
mod storefront;
mod stripe;

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use lisp_rs::{Image, Value};
use pages::Nav;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    convert::Infallible,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    sync::{Semaphore, oneshot},
};

use db::Result;

const MAX_FORM: usize = 64 * 1024;
const MAX_WEBHOOK: usize = 256 * 1024;
const MAX_PAGE: usize = 2 * 1024 * 1024;
const ADMIN_CSS: &str = include_str!("admin.css");

// ------------------------------------------------------------------ helpers

pub fn field<'a>(form: &'a [(String, String)], key: &str) -> &'a str {
    form.iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

pub fn fields<'a>(form: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    form.iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex_encode(&bytes))
}

fn sha256(text: &str) -> String {
    hex_encode(&Sha256::digest(text.as_bytes()))
}

fn same(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn slug_ok(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// Trimmed text with no control characters other than newlines.
fn clean(text: &str, max: usize, multiline: bool) -> Option<String> {
    let t = text.trim();
    if t.chars().count() > max
        || t.chars()
            .any(|c| c.is_control() && !(multiline && (c == '\n' || c == '\r' || c == '\t')))
    {
        return None;
    }
    Some(t.replace("\r\n", "\n"))
}

fn private_dir(path: &Path) -> io::Result<()> {
    super::app::private_dir(path)
}

// ------------------------------------------------------------------ release

struct Release {
    image: Image,
    version: i64,
    themes: Vec<String>,
    accents: Vec<String>,
    arts: Vec<String>,
}

fn names(image: &Image, global: &str) -> Result<Vec<String>> {
    let list = image
        .lookup(global)
        .and_then(|v| v.as_list())
        .ok_or_else(|| format!("release must define {global} as a list"))?;
    let out: Vec<String> = list
        .iter()
        .map(|v| v.as_str().filter(|s| slug_ok(s, 24)).map(String::from))
        .collect::<Option<_>>()
        .ok_or_else(|| format!("{global} must hold short lowercase names"))?;
    if out.is_empty() || out.len() > 24 {
        return Err(format!("{global} must list 1 to 24 names").into());
    }
    Ok(out)
}

fn build(source: &str, version: i64) -> Result<Release> {
    let mut image = Image::new();
    classic::install(&mut image)?;
    image
        .eval_strict(&format!("<release:{version}>"), source)
        .map_err(|e| e.to_string())?;
    if !image.accepts("user/render", 3)
        || !image.accepts("user/stylesheet", 0)
        || !image.accepts("user/check", 0)
    {
        return Err(
            "expected (defn render (view store data) ...), (defn stylesheet () ...) \
                    and (defn check () ...)"
                .into(),
        );
    }
    let ok = image
        .call_restricted("user/check", &[], &[])
        .map_err(|e| e.to_string())?;
    if ok != Value::boolean(true) {
        return Err("release check did not return true".into());
    }
    Ok(Release {
        themes: names(&image, "user/themes")?,
        accents: names(&image, "user/accents")?,
        arts: names(&image, "user/arts")?,
        image,
        version,
    })
}

// ------------------------------------------------------------------ core

pub struct Core {
    db: Connection,
    dir: PathBuf,
    release: Release,
    programs: merchant::Cache,
    source: String,
    failures: HashMap<String, (u32, i64)>,
}

fn to_value(json: &Json) -> Result<Value> {
    Ok(Value::from_json(&json.to_string())?)
}

impl Core {
    fn open(seed: &str, dir: &Path) -> Result<Self> {
        let file = dir.join("bazaar.sqlite3");
        if !file.try_exists()? {
            if seed == "-" {
                return Err("missing database, restore the instance from a verified backup".into());
            }
            let source = super::read_source(seed)?;
            build(&source, 1)?;
            let mut db = Connection::open(&file)?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            db::create(&mut db, &source)?;
        }
        let mut db = Connection::open_with_flags(
            &file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(500))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        db::upgrade(&mut db)?;
        db::check(&db)?;
        classic::init(&db)?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err("SQLite WAL unavailable".into());
        }
        db.execute_batch("PRAGMA synchronous=FULL;")?;
        let (version, source) = db::live_release(&db)?;
        let release = build(&source, version)?;
        Ok(Self {
            db,
            dir: dir.into(),
            release,
            source,
            programs: merchant::Cache::default(),
            failures: HashMap::new(),
        })
    }

    fn render(
        &mut self,
        view: &str,
        store: &Json,
        mut data: Json,
        cart: Option<&str>,
    ) -> Result<String> {
        let mut store = store.clone();
        let count: i64 = match cart {
            Some(c) => db::cart_lines(
                &self.db,
                &cart_key(c, store["id"].as_i64().unwrap_or(0)),
                store["id"].as_i64().unwrap_or(0),
            )?
            .iter()
            .map(|l| l.quantity)
            .sum(),
            None => 0,
        };
        store["cart_count"] = count.into();
        store["release"] = self.release.version.into();
        if matches!(view, "home" | "product" | "cart")
            && self
                .release
                .image
                .lookup("user/design-api")
                .and_then(Value::as_int)
                == Some(1)
        {
            let program = self
                .programs
                .get(&self.db, store["id"].as_i64().ok_or("missing store")?)?;
            if view == "home" {
                merchant::Program::catalog(program, &store, &mut data)?;
                store["query"] = data["query"].clone();
                store["saved"] = data["saved"].clone();
            } else if let Some(live) = program {
                data["banner_html"] = live.banner(&store)?;
            }
            store["banner_html"] = data["banner_html"].clone();
        }
        self.render_page(view, &store, &data)
    }

    fn render_page(&mut self, view: &str, store: &Json, data: &Json) -> Result<String> {
        let html = self
            .release
            .image
            .call_restricted(
                "user/render",
                &[Value::string(view), to_value(store)?, to_value(data)?],
                &[],
            )
            .map_err(|e| e.to_string())?;
        let html = html.as_str().ok_or("render must return a string")?;
        if html.len() > MAX_PAGE {
            return Err("rendered page too large".into());
        }
        Ok(html.to_owned())
    }

    fn stylesheet(&mut self) -> Result<String> {
        let css = self
            .release
            .image
            .call_restricted("user/stylesheet", &[], &[])
            .map_err(|e| e.to_string())?;
        Ok(css
            .as_str()
            .ok_or("stylesheet must return a string")?
            .to_owned())
    }

    fn admin(&self, token: &Option<String>) -> Result<Option<(db::Session, Json)>> {
        let Some(token) = token else {
            return Ok(None);
        };
        let Some(session) = db::session(&self.db, &sha256(token))? else {
            return Ok(None);
        };
        let store = db::store_by_id(&self.db, session.store)?;
        Ok(Some((session, store)))
    }

    fn publish(&mut self, expected: i64, source: &str) -> Result<String> {
        if expected != self.release.version {
            return Err(
                format!("stale release, current version is {}", self.release.version).into(),
            );
        }
        let candidate = build(source, expected + 1)?;
        if candidate
            .image
            .lookup("user/design-api")
            .and_then(Value::as_int)
            != Some(1)
            && self
                .db
                .prepare("SELECT 1 FROM designs LIMIT 1")?
                .exists([])?
        {
            return Err("release must support active store designs".into());
        }
        // Never strand a store on a theme, colour or artwork the release drops.
        for (column, table, list) in [
            ("theme", "stores", &candidate.themes),
            ("accent", "stores", &candidate.accents),
            ("art", "products", &candidate.arts),
        ] {
            let mut q = self
                .db
                .prepare(&format!("SELECT DISTINCT {column} FROM {table}"))?;
            let used: Vec<String> = q
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if let Some(missing) = used.iter().find(|u| !list.contains(u)) {
                return Err(
                    format!("release removes {column} \"{missing}\", which is in use").into(),
                );
            }
        }
        let version = db::publish(&mut self.db, expected, source)?;
        self.release = candidate;
        self.source = source.to_owned();
        eprintln!("event=publish version={version}");
        Ok(version.to_string())
    }

    fn control(&mut self, batch: &str) -> Result<String> {
        let (command, source) = batch.split_once('\n').unwrap_or((batch, ""));
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        match words.as_slice() {
            ["LISP/1", "PROBE"] => {
                let volume = rustix::fs::statvfs(&self.dir).map_err(io::Error::from)?;
                if volume.f_bavail == 0 {
                    return Err("database volume is full".into());
                }
                db::check(&self.db)?;
                // Prove a writer lock is obtainable, not just that reads work.
                self.db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
                Ok(json!({"ready": true, "version": self.release.version}).to_string())
            }
            ["LISP/1", "STATUS"] => {
                let count =
                    |sql: &str| -> Result<i64> { Ok(self.db.query_row(sql, [], |r| r.get(0))?) };
                Ok(json!({
                    "version": self.release.version,
                    "stores": count("SELECT COUNT(*) FROM stores")?,
                    "products": count("SELECT COUNT(*) FROM products")?,
                    "paid_orders": count("SELECT COUNT(*) FROM orders WHERE status='paid'")?,
                    "pending_orders": count("SELECT COUNT(*) FROM orders WHERE status='pending'")?,
                })
                .to_string())
            }
            ["LISP/1", "PUBLISH", expected] => self.publish(expected.parse()?, source),
            ["LISP/1", "ROLLBACK", expected, target] => {
                let code: String = self.db.query_row(
                    "SELECT source FROM releases WHERE version=?",
                    [target.parse::<i64>()?],
                    |r| r.get(0),
                )?;
                self.publish(expected.parse()?, &code)
            }
            ["LISP/1", "SNAPSHOT", name] => self.snapshot(name),
            _ => Err("expected LISP/1 STATUS, PROBE, PUBLISH, ROLLBACK or SNAPSHOT".into()),
        }
    }

    /// Consistent online copy, verified before it is installed next to the database.
    fn snapshot(&self, name: &str) -> Result<String> {
        if name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid snapshot name".into());
        }
        let output = self.dir.join(format!("snapshot-{name}.sqlite3"));
        if output.try_exists()? {
            return Err("snapshot already exists".into());
        }
        let staging = tempfile::Builder::new()
            .prefix(".snapshot-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.dir)?;
        let file = staging.path().join("copy.sqlite3");
        self.db.execute(
            "VACUUM INTO ?",
            [file.to_str().ok_or("non UTF-8 directory")?],
        )?;
        {
            let copy = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db::check(&copy)?;
            let (version, source) = db::live_release(&copy)?;
            build(&source, version)?;
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        File::open(&file)?.sync_all()?;
        fs::hard_link(&file, &output)?;
        File::open(&self.dir)?.sync_all()?;
        let digest = Sha256::digest(fs::read(&output)?);
        Ok(json!({"path": output, "sha256": hex_encode(&digest)}).to_string())
    }

    fn throttled(&mut self, email: &str) -> bool {
        let now = db::now();
        self.failures.retain(|_, (_, at)| now - *at < 900);
        self.failures.get(email).is_some_and(|(n, _)| *n >= 8)
    }

    fn failed(&mut self, email: &str) {
        let entry = self.failures.entry(email.into()).or_insert((0, db::now()));
        entry.0 += 1;
        if self.failures.len() > 10_000 {
            self.failures.clear();
        }
    }
}

fn cart_key(cookie: &str, store: i64) -> String {
    format!("{cookie}:{store}")
}

// ------------------------------------------------------------------ owner

type Task = Box<dyn FnOnce(&mut Core) + Send>;

#[derive(Clone)]
struct Owner(mpsc::SyncSender<Task>);

impl Owner {
    fn start(seed: String, dir: PathBuf) -> Result<Self> {
        let (sender, tasks) = mpsc::sync_channel::<Task>(256);
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name("bazaar-owner".into())
            .stack_size(16 << 20)
            .spawn(move || {
                let mut core = match Core::open(&seed, &dir) {
                    Ok(core) => {
                        let _ = ready.send(Ok(()));
                        core
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e.to_string()));
                        return;
                    }
                };
                while let Ok(task) = tasks.recv() {
                    // A panic aborts only that request. SQLite rolls back any
                    // open transaction when its guard drops during unwinding.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&mut core)))
                        .is_err()
                    {
                        eprintln!("event=owner_panic");
                    }
                }
            })?;
        started.recv()??;
        Ok(Self(sender))
    }

    async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Core) -> R + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        self.0
            .try_send(Box::new(move |core| {
                let _ = tx.send(f(core));
            }))
            .ok()?;
        rx.await.ok()
    }
}

// ------------------------------------------------------------------ http

struct Config {
    public: String,
    secure: bool,
    /// Seconds between reconciliation passes, and the minimum age of a
    /// pending order before it is checked against Stripe.
    reconcile_every: u64,
    pending_grace: i64,
}

struct Ctx {
    owner: Owner,
    stripe: Option<stripe::Stripe>,
    mock: Option<Arc<mockpay::Mock>>,
    config: Config,
    hashing: Semaphore,
}

struct Req {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    form: Vec<(String, String)>,
    body: Bytes,
    cookies: HashMap<String, String>,
    origin: Option<String>,
    signature: Option<String>,
    authorization: Option<String>,
    idempotency: Option<String>,
}

impl Req {
    fn query(&self, key: &str) -> &str {
        field(&self.query, key)
    }
}

pub struct Resp {
    status: u16,
    mime: &'static str,
    body: Bytes,
    location: Option<String>,
    cookies: Vec<String>,
    cache: bool,
}

impl Resp {
    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            mime: "text/html; charset=utf-8",
            body: body.into(),
            location: None,
            cookies: vec![],
            cache: false,
        }
    }
    fn text(status: u16, body: &str) -> Self {
        Self {
            mime: "text/plain; charset=utf-8",
            ..Self::html(status, body.into())
        }
    }
    fn json(status: u16, value: Json) -> Self {
        Self {
            mime: "application/json",
            ..Self::html(status, value.to_string())
        }
    }
    fn webp(bytes: &'static [u8]) -> Self {
        Self {
            mime: "image/webp",
            body: Bytes::from_static(bytes),
            cache: true,
            ..Self::html(200, String::new())
        }
    }
    fn css(body: String) -> Self {
        Self {
            mime: "text/css; charset=utf-8",
            cache: true,
            ..Self::html(200, body)
        }
    }
    fn redirect(location: impl Into<String>) -> Self {
        Self {
            location: Some(location.into()),
            ..Self::text(303, "")
        }
    }
    fn cookie(mut self, cookie: String) -> Self {
        self.cookies.push(cookie);
        self
    }
    fn not_found() -> Self {
        Self::html(404, pages::not_found())
    }
    fn failed(context: &str, error: &dyn std::fmt::Display) -> Self {
        // Do not log request bodies or customer data, only the failing step.
        eprintln!("event=request_failed step={context} error={error}");
        Self::html(500, pages::problem("Please try again in a moment."))
    }
    fn busy() -> Self {
        Self::html(
            503,
            pages::problem("We're busy right now. Please try again."),
        )
    }

    fn into_response(self) -> Response<Full<Bytes>> {
        let mut builder = Response::builder()
            .status(self.status)
            .header("content-type", self.mime)
            .header("x-content-type-options", "nosniff")
            .header("referrer-policy", "same-origin")
            .header(
                "content-security-policy",
                "default-src 'none'; style-src 'self'; img-src 'self' data:; \
                 form-action 'self' https://checkout.stripe.com; frame-ancestors 'none'; base-uri 'none'",
            )
            .header(
                "cache-control",
                if self.cache { "public, max-age=300" } else { "no-store" },
            );
        if let Some(location) = &self.location {
            builder = builder.header("location", location);
        }
        for c in &self.cookies {
            builder = builder.header("set-cookie", c);
        }
        builder
            .body(Full::new(self.body))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"error"))))
    }
}

impl Ctx {
    fn cookie_name(&self, name: &str) -> String {
        if self.config.secure {
            format!("__Host-{name}")
        } else {
            name.into()
        }
    }
    fn set_cookie(&self, name: &str, value: &str, max_age: i64) -> String {
        format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
            self.cookie_name(name),
            if self.config.secure { "; Secure" } else { "" }
        )
    }
    fn get_cookie(&self, r: &Req, name: &str) -> Option<String> {
        r.cookies
            .get(&self.cookie_name(name))
            .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .cloned()
    }
    fn payments(&self) -> &'static str {
        match (&self.mock, &self.stripe) {
            (Some(_), _) => "Mock payments, no real money moves",
            (None, Some(_)) => "Stripe test mode",
            (None, None) => "Not configured, so checkout is off",
        }
    }
    fn origin(&self) -> &str {
        let p = &self.config.public;
        let after = p.find("://").map_or(0, |i| i + 3);
        p[after..].find('/').map_or(p.as_str(), |i| &p[..after + i])
    }

    /// Run on the owner and map storage errors to a 500 page.
    async fn with(
        &self,
        step: &'static str,
        f: impl FnOnce(&mut Core) -> Result<Resp> + Send + 'static,
    ) -> Resp {
        match self.owner.run(f).await {
            Some(Ok(resp)) => resp,
            Some(Err(e)) => Resp::failed(step, &e),
            None => Resp::busy(),
        }
    }
}

async fn read(req: Request<Incoming>) -> std::result::Result<Req, Resp> {
    let method = req.method().as_str().to_owned();
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
        return Err(Resp::text(405, "method not allowed"));
    }
    let path = req.uri().path().to_owned();
    if path.len() > 512 || !path.starts_with('/') {
        return Err(Resp::text(400, "invalid path"));
    }
    let query = req
        .uri()
        .query()
        .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    };
    let mut cookies = HashMap::new();
    for value in req.headers().get_all("cookie") {
        for pair in value.to_str().unwrap_or("").split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                cookies.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    let origin = header("origin");
    let signature = header("stripe-signature");
    let authorization = header("authorization");
    let idempotency = header("idempotency-key");
    let form_type =
        header("content-type").is_some_and(|t| t.starts_with("application/x-www-form-urlencoded"));
    let limit = if path == "/webhooks/stripe" {
        MAX_WEBHOOK
    } else {
        MAX_FORM
    };
    let body = Limited::new(req.into_body(), limit)
        .collect()
        .await
        .map_err(|_| Resp::text(413, "request too large"))?
        .to_bytes();
    let form = if method == "POST" && form_type {
        form_urlencoded::parse(&body).into_owned().collect()
    } else {
        vec![]
    };
    Ok(Req {
        method,
        path,
        query,
        form,
        body,
        cookies,
        origin,
        signature,
        authorization,
        idempotency,
    })
}

async fn handle(req: Request<Incoming>, ctx: Arc<Ctx>) -> Response<Full<Bytes>> {
    let resp = match read(req).await {
        Ok(r) => route(r, &ctx).await,
        Err(resp) => resp,
    };
    resp.into_response()
}

async fn route(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let post = r.method == "POST";
    // The mock Stripe API is authenticated by its secret key, like Stripe's.
    if let (Some(mock), Some(rest)) = (&ctx.mock, r.path.strip_prefix("/mock-stripe/")) {
        let rest: Vec<String> = rest.split('/').map(String::from).collect();
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        if rest.first() == Some(&"v1") {
            return mock.api(&r, &rest);
        }
    }
    if post && r.path != "/webhooks/stripe" && r.origin.as_deref() != Some(ctx.origin()) {
        return Resp::text(403, "cross-origin form submission rejected");
    }
    let owned: Vec<String> = r
        .path
        .trim_matches('/')
        .split('/')
        .map(String::from)
        .collect();
    let parts: Vec<&str> = owned.iter().map(String::as_str).collect();
    match (post, parts.as_slice()) {
        (false, [""]) => {
            ctx.with("landing", |c| {
                Ok(Resp::html(200, pages::landing(&db::store_slugs(&c.db)?)))
            })
            .await
        }
        (_, ["classic", ..]) => classic::route(r, ctx).await,
        (false, ["healthz"]) => Resp::text(200, "ok"),
        (false, ["favicon.ico"]) => Resp::text(204, ""),
        (false, ["assets", "fieldwork.webp"]) => Resp::webp(include_bytes!(
            "../../../../../../examples/bazaar/assets/fieldwork.webp"
        )),
        (false, ["assets", "wares.webp"]) => Resp::webp(include_bytes!(
            "../../../../../../examples/bazaar/assets/wares.webp"
        )),
        (false, ["assets", "admin.css"]) => Resp::css(ADMIN_CSS.into()),
        (false, ["signup"]) => Resp::html(200, pages::signup(None, &[])),
        (true, ["signup"]) => accounts::signup(r, ctx).await,
        (false, ["login"]) => Resp::html(200, pages::login(None, "")),
        (true, ["login"]) => accounts::login(r, ctx).await,
        (true, ["logout"]) => accounts::logout(r, ctx).await,
        (true, ["webhooks", "stripe"]) => storefront::webhook(r, ctx).await,
        (_, ["mock-stripe", "pay", id]) => match &ctx.mock {
            Some(mock) => mock.page(&r, id),
            None => Resp::not_found(),
        },
        (_, ["admin", rest @ ..]) => {
            let rest = rest.iter().map(|s| s.to_string()).collect();
            admin::admin(r, rest, ctx).await
        }
        (_, ["s", slug, rest @ ..]) => {
            let (slug, rest) = (
                slug.to_string(),
                rest.iter().map(|s| s.to_string()).collect(),
            );
            storefront::storefront(r, slug, rest, ctx).await
        }
        _ => Resp::not_found(),
    }
}

// ------------------------------------------------------------------ serve

fn read_secret(dir: &Path, name: &str, prefix: &str) -> Result<Option<String>> {
    let path = dir.join(name);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    use std::os::unix::fs::MetadataExt;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() > 512 {
        return Err(format!("{name} must be a private regular file (chmod 600)").into());
    }
    let value = fs::read_to_string(path)?.trim().to_owned();
    if !value.starts_with(prefix) || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!("{name} does not look like a {prefix}… value").into());
    }
    Ok(Some(value))
}

pub fn serve(
    seed: &str,
    dir: &Path,
    port: u16,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    if !dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    private_dir(dir)?;
    let dir = fs::canonicalize(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join("owner.lock"))?;
    lock.try_lock()
        .map_err(|_| "instance directory already locked")?;
    let settings: Json =
        serde_json::from_str(&fs::read_to_string(dir.join("bazaar.json")).map_err(
            |_| "missing bazaar.json, for example {\"public_url\": \"http://127.0.0.1:8080\"}",
        )?)?;
    let public = settings["public_url"]
        .as_str()
        .map(|s| s.trim_end_matches('/').to_owned())
        .filter(|s| {
            (s.starts_with("https://")
                || s.starts_with("http://127.0.0.1")
                || s.starts_with("http://localhost"))
                && s.bytes().all(|b| b.is_ascii_graphic())
                && !s.contains('@')
        })
        .ok_or("public_url must be https://…, or http://127.0.0.1 for local testing")?;
    let key = read_secret(&dir, "stripe.key", "").map_err(|e| e.to_string())?;
    let webhook =
        read_secret(&dir, "stripe-webhook.secret", "whsec_").map_err(|e| e.to_string())?;
    let api = settings["stripe_api"]
        .as_str()
        .unwrap_or("https://api.stripe.com");
    if !(api == "https://api.stripe.com" || api.starts_with("http://127.0.0.1:")) {
        return Err("stripe_api may only point at Stripe or a local test double".into());
    }
    let mock = if settings["payments"] == "mock" {
        Some(mockpay::Mock::open(&dir, port, &public).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let stripe = match &mock {
        Some(m) => Some(stripe::Stripe::new(
            &mockpay::Mock::api_base(port),
            m.key(),
            Some(m.webhook_secret()),
        )),
        None => key.map(|k| stripe::Stripe::new(api, k, webhook)),
    }
    .transpose()
    .map_err(|e| e.to_string())?;
    let owner = Owner::start(seed.into(), dir.clone()).map_err(|e| e.to_string())?;
    let ctx = Arc::new(Ctx {
        owner,
        stripe,
        mock,
        config: Config {
            secure: public.starts_with("https://"),
            public,
            reconcile_every: settings["reconcile_seconds"]
                .as_u64()
                .unwrap_or(30)
                .clamp(1, 3600),
            pending_grace: settings["pending_grace_seconds"]
                .as_i64()
                .unwrap_or(120)
                .clamp(0, 86400),
        },
        hashing: Semaphore::new(2),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    runtime.block_on(listen(ctx, &dir, port))?;
    drop(lock);
    Ok(())
}

async fn listen(ctx: Arc<Ctx>, dir: &Path, port: u16) -> io::Result<()> {
    let web = TcpListener::bind(("127.0.0.1", port)).await?;
    let socket = dir.join("control.sock");
    let _ = fs::remove_file(&socket);
    let control = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    println!("http://{}", web.local_addr()?);
    eprintln!(
        "event=start payments={:?} webhooks={}",
        ctx.payments(),
        ctx.stripe.as_ref().is_some_and(|s| s.has_webhook())
    );
    tokio::spawn(storefront::reconcile(ctx.clone()));
    let connections = Arc::new(Semaphore::new(256));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = stop.recv() => break,
            accepted = web.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let service = service_fn(move |req| {
                        let ctx = ctx.clone();
                        async move { Ok::<_, Infallible>(handle(req, ctx).await) }
                    });
                    let connection = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(10))
                        .max_buf_size(32 * 1024)
                        .serve_connection(TokioIo::new(stream), service);
                    let _ = tokio::time::timeout(Duration::from_secs(120), connection).await;
                });
            }
            accepted = control.accept() => {
                let Ok((mut stream, _)) = accepted else { continue };
                if !stream.peer_cred().is_ok_and(|c| c.uid() == rustix::process::geteuid().as_raw()) {
                    continue;
                }
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let mut batch = String::new();
                    {
                        let mut limited = (&mut stream).take(1 << 20);
                        let read = limited.read_to_string(&mut batch);
                        if !matches!(tokio::time::timeout(Duration::from_secs(8), read).await, Ok(Ok(_))) {
                            return;
                        }
                    }
                    let reply = match ctx.owner.run(move |c| c.control(&batch).map_err(|e| e.to_string())).await {
                        Some(Ok(v)) => format!("ok {v}\n"),
                        Some(Err(e)) => format!("error {e}\n"),
                        None => "error busy\n".into(),
                    };
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        }
    }
    let _ = fs::remove_file(&socket);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_and_text_are_normalised() {
        assert_eq!(slugify("  Linen Tote — Large! "), "linen-tote-large");
        assert!(
            slug_ok("a-b1", 10) && !slug_ok("-a", 10) && !slug_ok("A", 10) && !slug_ok("a/b", 10)
        );
        assert_eq!(
            clean(" hi\r\nthere ", 20, true).as_deref(),
            Some("hi\nthere")
        );
        assert_eq!(clean("bad\u{7}", 20, true), None);
        assert_eq!(clean("two\nlines", 20, false), None);
    }
}
