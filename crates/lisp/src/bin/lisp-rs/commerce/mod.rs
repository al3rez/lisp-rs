//! Bazaar: a multi-merchant store builder on a live Lisp image.
//!
//! One owner thread holds SQLite and the compiled storefront release. HTTP
//! tasks parse and validate input, hand owned closures to the owner, and make
//! Stripe calls themselves so a slow network never blocks other stores.
//! Payment state only changes from data read back from Stripe or from a
//! webhook whose signature verifies.
mod db;
mod mockpay;
mod pages;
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
        let db = Connection::open_with_flags(
            &file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(500))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        db::check(&db)?;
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
            failures: HashMap::new(),
        })
    }

    fn render(
        &mut self,
        view: &str,
        store: &Json,
        data: Json,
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
        let html = self
            .release
            .image
            .call_restricted(
                "user/render",
                &[Value::string(view), to_value(&store)?, to_value(&data)?],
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
    body: String,
    location: Option<String>,
    cookies: Vec<String>,
    cache: bool,
}

impl Resp {
    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            mime: "text/html; charset=utf-8",
            body,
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
            .body(Full::new(Bytes::from(self.body)))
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
        (false, ["healthz"]) => Resp::text(200, "ok"),
        (false, ["favicon.ico"]) => Resp::text(204, ""),
        (false, ["assets", "admin.css"]) => Resp::css(ADMIN_CSS.into()),
        (false, ["signup"]) => Resp::html(200, pages::signup(None, &[])),
        (true, ["signup"]) => signup(r, ctx).await,
        (false, ["login"]) => Resp::html(200, pages::login(None, "")),
        (true, ["login"]) => login(r, ctx).await,
        (true, ["logout"]) => logout(r, ctx).await,
        (true, ["webhooks", "stripe"]) => webhook(r, ctx).await,
        (_, ["mock-stripe", "pay", id]) => match &ctx.mock {
            Some(mock) => mock.page(&r, id),
            None => Resp::not_found(),
        },
        (_, ["admin", rest @ ..]) => {
            let rest = rest.iter().map(|s| s.to_string()).collect();
            admin(r, rest, ctx).await
        }
        (_, ["s", slug, rest @ ..]) => {
            let (slug, rest) = (
                slug.to_string(),
                rest.iter().map(|s| s.to_string()).collect(),
            );
            storefront(r, slug, rest, ctx).await
        }
        _ => Resp::not_found(),
    }
}

// ------------------------------------------------------------------ accounts

fn hash_password(password: &str) -> Result<String> {
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let mut salt = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| e.to_string())?
        .to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::{Argon2, PasswordHash, PasswordVerifier};
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// A valid hash to compare against for unknown accounts, so response time
/// does not reveal which emails are registered.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$6S9Vb8Bq3JbQOhNeTQK1d8b6h1u6l5BUN9hEMOtw0YQ";

async fn hashed<T: Send + 'static>(ctx: &Ctx, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let _permit = ctx.hashing.acquire().await.ok()?;
    tokio::task::spawn_blocking(f).await.ok()
}

async fn start_session(ctx: &Arc<Ctx>, merchant: i64) -> Resp {
    let (Ok(token), Ok(csrf)) = (random_token(), random_token()) else {
        return Resp::busy();
    };
    let hashed = sha256(&token);
    let cookie = ctx.set_cookie("bz_session", &token, 14 * 86400);
    ctx.with("session", move |c| {
        db::start_session(&c.db, merchant, &hashed, &csrf)?;
        Ok(Resp::redirect("/admin").cookie(cookie))
    })
    .await
}

async fn signup(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let f = &r.form;
    let email = field(f, "email").trim().to_lowercase();
    let password = field(f, "password").to_owned();
    let slug = field(f, "slug").trim().to_lowercase();
    let name = clean(field(f, "name"), 60, false).unwrap_or_default();
    let error = if email.len() > 254
        || email.chars().any(char::is_whitespace)
        || !email
            .split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && b.contains('.'))
    {
        Some("Enter a valid email address.")
    } else if password.chars().count() < 10 || password.len() > 200 {
        Some("Use a password of at least 10 characters.")
    } else if name.is_empty() {
        Some("Give your store a name.")
    } else if !slug_ok(&slug, 30) || slug.len() < 3 {
        Some("Store addresses use 3 to 30 lowercase letters, numbers and dashes.")
    } else {
        None
    };
    if let Some(error) = error {
        return Resp::html(422, pages::signup(Some(error), f));
    }
    let Some(Ok(hash)) = hashed(ctx, move || hash_password(&password)).await else {
        return Resp::busy();
    };
    let form = r.form.clone();
    let outcome = ctx
        .owner
        .run(move |c| {
            let theme = c.release.themes[0].clone();
            db::sign_up(
                &mut c.db,
                &db::NewStore {
                    email: &email,
                    password: &hash,
                    name: &name,
                    slug: &slug,
                    theme: &theme,
                },
            )
        })
        .await;
    match outcome {
        Some(Ok(Ok(merchant))) => {
            eprintln!("event=signup merchant={merchant}");
            start_session(ctx, merchant).await
        }
        Some(Ok(Err(message))) => Resp::html(409, pages::signup(Some(&message), &form)),
        Some(Err(e)) => Resp::failed("signup", &e),
        None => Resp::busy(),
    }
}

async fn login(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let email = field(&r.form, "email").trim().to_lowercase();
    let password = field(&r.form, "password").to_owned();
    if email.len() > 254 || password.len() > 200 {
        return Resp::html(
            422,
            pages::login(Some("Email or password is incorrect."), ""),
        );
    }
    let key = email.clone();
    let Some(found) = ctx
        .owner
        .run(move |c| {
            if c.throttled(&key) {
                return Ok(Err(()));
            }
            db::password_hash(&c.db, &key).map(Ok)
        })
        .await
    else {
        return Resp::busy();
    };
    let found = match found {
        Ok(Ok(found)) => found,
        Ok(Err(())) => {
            return Resp::html(
                429,
                pages::login(Some("Too many attempts. Try again in 15 minutes."), &email),
            );
        }
        Err(e) => return Resp::failed("login", &e),
    };
    let (merchant, hash) = found.unwrap_or((0, DUMMY_HASH.into()));
    let Some(ok) = hashed(ctx, move || verify_password(&password, &hash)).await else {
        return Resp::busy();
    };
    if ok && merchant > 0 {
        return start_session(ctx, merchant).await;
    }
    let key = email.clone();
    ctx.owner.run(move |c| c.failed(&key)).await;
    Resp::html(
        401,
        pages::login(Some("Email or password is incorrect."), &email),
    )
}

async fn logout(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&r, "bz_session");
    let csrf = field(&r.form, "csrf").to_owned();
    let clear = ctx.set_cookie("bz_session", "", 0);
    ctx.with("logout", move |c| {
        if let Some((s, _)) = c.admin(&token)?
            && same(&csrf, &s.csrf)
            && let Some(t) = &token
        {
            c.db.execute("DELETE FROM sessions WHERE token=?", [sha256(t)])?;
        }
        Ok(Resp::redirect("/login").cookie(clear))
    })
    .await
}

// ------------------------------------------------------------------ admin

fn flash(code: &str) -> Option<&'static str> {
    Some(match code {
        "saved" => "Saved.",
        "created" => "Product added. It's live in your store.",
        "shipped" => "Marked as shipped.",
        "refunded" => "Refund issued. Stripe returns the money to the customer's card.",
        "refund-failed" => {
            "Stripe couldn't issue that refund. Check the Stripe dashboard and try again."
        }
        "refund-confirm" => "Tick the confirmation box to issue a refund.",
        "welcome" => "Your store is open. Add a product to start selling.",
        _ => return None,
    })
}

fn product_input(
    form: &[(String, String)],
    arts: &[String],
) -> std::result::Result<db::ProductInput, String> {
    let title = clean(field(form, "title"), 80, false)
        .filter(|t| !t.is_empty())
        .ok_or("Give the product a title of up to 80 characters.")?;
    let description = clean(field(form, "description"), 1000, true)
        .ok_or("Keep the description under 1,000 characters.")?;
    let handle = match field(form, "handle").trim() {
        "" => slugify(&title),
        h => h.to_lowercase(),
    };
    if !slug_ok(&handle, 60) {
        return Err("URL handles use lowercase letters, numbers and dashes.".into());
    }
    let art = field(form, "art");
    if !arts.iter().any(|a| a == art) {
        return Err("Choose an artwork.".into());
    }
    let status = field(form, "status");
    if !matches!(status, "active" | "draft" | "archived") {
        return Err("Choose a status.".into());
    }
    let (ids, names, prices, stocks) = (
        fields(form, "vid"),
        fields(form, "vname"),
        fields(form, "vprice"),
        fields(form, "vstock"),
    );
    if names.len() > db::MAX_VARIANTS || prices.len() != names.len() {
        return Err("Too many options.".into());
    }
    let mut variants = Vec::new();
    for i in 0..names.len() {
        let name = clean(names[i], 40, false).ok_or("Option names are up to 40 characters.")?;
        let price = prices[i].trim();
        let stock = stocks.get(i).copied().unwrap_or("").trim();
        if name.is_empty() && price.is_empty() {
            continue;
        }
        let cents = pages::parse_dollars(price)
            .filter(|c| (1..=db::MAX_PRICE).contains(c))
            .ok_or_else(|| {
                format!(
                    "Enter a price between $0.01 and $100,000 for “{}”.",
                    if name.is_empty() { "Default" } else { &name }
                )
            })?;
        let stock = if stock.is_empty() {
            None
        } else {
            Some(
                stock
                    .parse::<i64>()
                    .ok()
                    .filter(|s| (0..=1_000_000).contains(s))
                    .ok_or("Stock must be a whole number, or blank to sell without limit.")?,
            )
        };
        let id = ids.get(i).and_then(|v| v.parse::<i64>().ok());
        variants.push((id, name, cents, stock));
    }
    if variants.is_empty() {
        return Err("Add a price.".into());
    }
    if variants.len() > 1 {
        if variants.iter().any(|v| v.1.is_empty()) {
            return Err("Give each option a name, such as a size or colour.".into());
        }
        let mut seen: Vec<&str> = variants.iter().map(|v| v.1.as_str()).collect();
        seen.sort_unstable();
        seen.dedup();
        if seen.len() != variants.len() {
            return Err("Option names must be different.".into());
        }
    }
    Ok(db::ProductInput {
        title,
        handle,
        description,
        art: art.into(),
        status: status.into(),
        variants,
    })
}

async fn admin(r: Req, rest: Vec<String>, ctx: &Arc<Ctx>) -> Resp {
    let token = ctx.get_cookie(&r, "bz_session");
    let post = r.method == "POST";
    // Refunds call Stripe outside the owner, so handle them separately.
    if let (true, [orders, id, action]) = (post, rest.as_slice())
        && orders == "orders"
        && action == "refund"
    {
        let order = id.parse().unwrap_or(0);
        return refund(r, token, order, ctx).await;
    }
    let payments = ctx.payments();
    ctx.with("admin", move |c| {
        let Some((session, store)) = c.admin(&token)? else {
            return Ok(Resp::redirect("/login"));
        };
        if post && !same(field(&r.form, "csrf"), &session.csrf) {
            return Ok(Resp::text(403, "This form expired. Go back, refresh and try again."));
        }
        let nav = Nav {
            store: &store,
            csrf: &session.csrf,
            section: rest.first().map_or("home", |s| s.as_str()),
        };
        let id = store["id"].as_i64().unwrap_or(0);
        let m = flash(r.query("m"));
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        Ok(match (post, rest.as_slice()) {
            (false, [] | [""]) => {
                let summary = db::summary(&c.db, id)?;
                let orders = db::orders(&c.db, id, 8)?;
                Resp::html(
                    200,
                    pages::dashboard(
                        &nav,
                        m,
                        &pages::Home {
                            summary: &summary,
                            orders: &orders,
                            release: c.release.version,
                            payments,
                        },
                    ),
                )
            }
            (false, ["products"]) => {
                Resp::html(200, pages::product_list(&nav, m, &db::products(&c.db, id, false)?))
            }
            (false, ["products", "new"]) => Resp::html(
                200,
                pages::product_form(
                    &nav,
                    &pages::ProductForm {
                        id: None,
                        product: None,
                        form: None,
                        arts: &c.release.arts,
                        error: None,
                    },
                ),
            ),
            (false, ["products", pid]) => match db::product(&c.db, id, pid.parse().unwrap_or(0))? {
                Some(p) => Resp::html(
                    200,
                    pages::product_form(
                        &nav,
                        &pages::ProductForm {
                            id: p["id"].as_i64(),
                            product: Some(&p),
                            form: None,
                            arts: &c.release.arts,
                            error: m,
                        },
                    ),
                ),
                None => Resp::not_found(),
            },
            (true, ["products", target]) => {
                let existing = if *target == "new" {
                    None
                } else {
                    match target.parse::<i64>().ok().and_then(|p| db::product(&c.db, id, p).ok().flatten()) {
                        Some(p) => p["id"].as_i64(),
                        None => return Ok(Resp::not_found()),
                    }
                };
                let outcome = match product_input(&r.form, &c.release.arts) {
                    Ok(input) => db::save_product(&mut c.db, id, existing, &input)?,
                    Err(message) => Err(message),
                };
                match outcome {
                    Ok(pid) => Resp::redirect(if existing.is_some() {
                        format!("/admin/products/{pid}?m=saved")
                    } else {
                        "/admin/products?m=created".into()
                    }),
                    Err(error) => Resp::html(
                        422,
                        pages::product_form(
                            &nav,
                            &pages::ProductForm {
                                id: existing,
                                product: None,
                                form: Some(&r.form),
                                arts: &c.release.arts,
                                error: Some(&error),
                            },
                        ),
                    ),
                }
            }
            (false, ["orders"]) => Resp::html(200, pages::order_list(&nav, &db::orders(&c.db, id, 200)?)),
            (false, ["orders", oid]) => match db::order(&c.db, id, oid.parse().unwrap_or(0))? {
                Some(o) => Resp::html(200, pages::order_detail(&nav, m, &o)),
                None => Resp::not_found(),
            },
            (true, ["orders", oid, "fulfil"]) => {
                let oid: i64 = oid.parse().unwrap_or(0);
                let tracking = clean(field(&r.form, "tracking"), 60, false).unwrap_or_default();
                db::fulfil(&c.db, id, oid, &tracking)?;
                Resp::redirect(format!("/admin/orders/{oid}?m=shipped"))
            }
            (false, ["settings"]) => Resp::html(
                200,
                pages::settings(
                    &nav,
                    &pages::SettingsForm {
                        themes: &c.release.themes,
                        accents: &c.release.accents,
                        error: None,
                        flash: m,
                    },
                ),
            ),
            (true, ["settings"]) => {
                let f = &r.form;
                let shipping = pages::parse_dollars(field(f, "shipping")).filter(|v| *v <= 100_000);
                let free_over = pages::parse_dollars(field(f, "free_over")).filter(|v| *v <= 10_000_000);
                let settings = match (
                    clean(field(f, "name"), 60, false).filter(|n| !n.is_empty()),
                    clean(field(f, "headline"), 120, false),
                    shipping,
                    free_over,
                ) {
                    (Some(name), Some(headline), Some(shipping), Some(free_over))
                        if c.release.themes.iter().any(|t| t == field(f, "theme"))
                            && c.release.accents.iter().any(|a| a == field(f, "accent")) =>
                    {
                        Some(db::Settings {
                            name,
                            headline,
                            theme: field(f, "theme").into(),
                            accent: field(f, "accent").into(),
                            shipping,
                            free_over,
                            published: field(f, "published") == "1",
                        })
                    }
                    _ => None,
                };
                match settings {
                    Some(s) => {
                        db::save_settings(&c.db, id, &s)?;
                        Resp::redirect("/admin/settings?m=saved")
                    }
                    None => Resp::html(
                        422,
                        pages::settings(
                            &nav,
                            &pages::SettingsForm {
                                themes: &c.release.themes,
                                accents: &c.release.accents,
                                error: Some(
                                    "Check the fields: a name is required, shipping is up to $1,000 \
                                     and the free shipping threshold is up to $100,000.",
                                ),
                                flash: None,
                            },
                        ),
                    ),
                }
            }
            _ => Resp::not_found(),
        })
    })
    .await
}

async fn refund(r: Req, token: Option<String>, order: i64, ctx: &Arc<Ctx>) -> Resp {
    let csrf = field(&r.form, "csrf").to_owned();
    if field(&r.form, "confirm") != "1" {
        return Resp::redirect(format!("/admin/orders/{order}?m=refund-confirm"));
    }
    let found = ctx
        .owner
        .run(move |c| -> Result<Option<Json>> {
            let Some((session, store)) = c.admin(&token)? else {
                return Ok(None);
            };
            if !same(&csrf, &session.csrf) {
                return Ok(None);
            }
            db::order(&c.db, store["id"].as_i64().unwrap_or(0), order)
        })
        .await;
    let o = match found {
        Some(Ok(Some(o))) if o["status"] == "paid" => o,
        Some(Ok(_)) => return Resp::redirect(format!("/admin/orders/{order}")),
        Some(Err(e)) => return Resp::failed("refund", &e),
        None => return Resp::busy(),
    };
    let (Some(stripe), Some(intent)) = (&ctx.stripe, o["payment_intent"].as_str()) else {
        return Resp::redirect(format!("/admin/orders/{order}?m=refund-failed"));
    };
    let key = format!("bazaar-refund-{}", o["token"].as_str().unwrap_or(""));
    match stripe.refund(intent, &key).await {
        Ok(refund) if matches!(refund["status"].as_str(), Some("succeeded" | "pending")) => {
            ctx.with("refund", move |c| {
                db::mark_refunded(&c.db, order)?;
                eprintln!("event=refund order={order}");
                Ok(Resp::redirect(format!("/admin/orders/{order}?m=refunded")))
            })
            .await
        }
        Ok(_) | Err(_) => Resp::redirect(format!("/admin/orders/{order}?m=refund-failed")),
    }
}

// ------------------------------------------------------------------ storefront

fn notice(code: &str) -> Option<&'static str> {
    Some(match code {
        "added" => "Added to your cart.",
        "updated" => "Cart updated.",
        "cancelled" => "Checkout cancelled. Your cart is saved.",
        _ => return None,
    })
}

fn cart_view(c: &Core, store: &Json, cart: Option<&str>, message: Option<&str>) -> Result<Json> {
    let id = store["id"].as_i64().unwrap_or(0);
    let lines = match cart {
        Some(token) => db::cart_lines(&c.db, &cart_key(token, id), id)?,
        None => vec![],
    };
    let subtotal: i64 = lines.iter().map(|l| l.price * l.quantity).sum();
    let shipping = db::shipping_for(store, subtotal);
    Ok(json!({
        "lines": lines.iter().map(|l| json!({
            "variant": l.variant, "title": l.title, "price": l.price,
            "quantity": l.quantity, "line": l.price * l.quantity,
        })).collect::<Vec<_>>(),
        "subtotal": subtotal,
        "shipping": shipping,
        "total": subtotal + shipping,
        "notice": message,
    }))
}

async fn storefront(r: Req, slug: String, rest: Vec<String>, ctx: &Arc<Ctx>) -> Resp {
    let cookie = ctx.get_cookie(&r, "bz_cart");
    let post = r.method == "POST";
    let rest_ref: Vec<&str> = rest.iter().map(String::as_str).collect();
    match (post, rest_ref.as_slice()) {
        (true, ["checkout"]) => return checkout(slug, cookie, ctx).await,
        (false, ["order", token]) => return order_page(slug, token.to_string(), ctx).await,
        (false, ["cancelled", token]) => return cancelled(slug, token.to_string(), ctx).await,
        _ => {}
    }
    // Adding to a cart may need a new cart cookie.
    let (cookie, new_cookie) = match (&cookie, post) {
        (None, true) => match random_token() {
            Ok(t) => (
                Some(t.clone()),
                Some(ctx.set_cookie("bz_cart", &t, 30 * 86400)),
            ),
            Err(_) => return Resp::busy(),
        },
        _ => (cookie, None),
    };
    let resp = ctx
        .with("storefront", move |c| {
            let Some(store) = db::store_by_slug(&c.db, &slug)? else {
                return Ok(Resp::not_found());
            };
            let id = store["id"].as_i64().unwrap_or(0);
            let base = format!("/s/{slug}");
            let page = |c: &mut Core, status: u16, view: &str, data: Json| -> Result<Resp> {
                Ok(Resp::html(
                    status,
                    c.render(view, &store, data, cookie.as_deref())?,
                ))
            };
            if !store["published"].as_bool().unwrap_or(false) {
                return page(c, 200, "closed", json!({}));
            }
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            match (post, rest.as_slice()) {
                (false, [] | [""]) => {
                    let products = db::products(&c.db, id, true)?;
                    page(c, 200, "home", json!({ "products": products }))
                }
                (false, ["theme.css"]) => Ok(Resp::css(c.stylesheet()?)),
                (false, ["p", handle]) => match db::product_by_handle(&c.db, id, handle)? {
                    Some(p) => page(c, 200, "product", json!({ "product": p })),
                    None => page(c, 404, "missing", json!({})),
                },
                (false, ["cart"]) => {
                    let data = cart_view(c, &store, cookie.as_deref(), notice(r.query("m")))?;
                    page(c, 200, "cart", data)
                }
                (true, ["cart", "add"]) => {
                    let key = cart_key(cookie.as_deref().unwrap_or(""), id);
                    let variant = field(&r.form, "variant").parse().unwrap_or(0);
                    let quantity = field(&r.form, "quantity").parse().unwrap_or(1);
                    if db::add_to_cart(&c.db, &key, id, variant, quantity)? {
                        Ok(Resp::redirect(format!("{base}/cart?m=added")))
                    } else {
                        page(c, 404, "missing", json!({}))
                    }
                }
                (true, ["cart"]) => {
                    let key = cart_key(cookie.as_deref().unwrap_or(""), id);
                    if db::cart_store(&c.db, &key)? == Some(id) {
                        for (k, v) in &r.form {
                            if let Some(variant) = k.strip_prefix('q').and_then(|v| v.parse().ok())
                            {
                                let quantity = v.trim().parse().unwrap_or(0);
                                db::set_quantity(&c.db, &key, variant, quantity)?;
                            }
                        }
                        if let Ok(variant) = field(&r.form, "remove").parse() {
                            db::set_quantity(&c.db, &key, variant, 0)?;
                        }
                    }
                    Ok(Resp::redirect(format!("{base}/cart?m=updated")))
                }
                _ => page(c, 404, "missing", json!({})),
            }
        })
        .await;
    match new_cookie {
        Some(cookie) => resp.cookie(cookie),
        None => resp,
    }
}

async fn checkout(slug: String, cookie: Option<String>, ctx: &Arc<Ctx>) -> Resp {
    let Some(cookie) = cookie else {
        return Resp::redirect(format!("/s/{slug}/cart"));
    };
    let Ok(token) = random_token() else {
        return Resp::busy();
    };
    let payments = ctx.stripe.is_some();
    let (slug2, cookie2) = (slug.clone(), cookie.clone());
    // Step 1: reserve stock and record a pending order.
    let started = ctx
        .owner
        .run(
            move |c| -> Result<std::result::Result<(Json, db::Pending), Resp>> {
                let Some(store) = db::store_by_slug(&c.db, &slug2)? else {
                    return Ok(Err(Resp::not_found()));
                };
                let blocked = if !payments {
                    Some("Checkout isn't available for this store yet.")
                } else if !store["published"].as_bool().unwrap_or(false) {
                    Some("This store isn't open yet.")
                } else {
                    None
                };
                let key = cart_key(&cookie2, store["id"].as_i64().unwrap_or(0));
                let outcome = match blocked {
                    Some(message) => Err(message.to_string()),
                    None => db::begin_checkout(&mut c.db, &key, &store, &token)?,
                };
                match outcome {
                    Ok(pending) => Ok(Ok((store, pending))),
                    Err(message) => {
                        let data = cart_view(c, &store, Some(&cookie2), Some(&message))?;
                        Ok(Err(Resp::html(
                            409,
                            c.render("cart", &store, data, Some(&cookie2))?,
                        )))
                    }
                }
            },
        )
        .await;
    let (store, pending) = match started {
        Some(Ok(Ok(v))) => v,
        Some(Ok(Err(resp))) => return resp,
        Some(Err(e)) => return Resp::failed("checkout", &e),
        None => return Resp::busy(),
    };
    // Step 2: create the hosted checkout. Prices come from our records only.
    let stripe = ctx.stripe.as_ref().expect("checked above");
    let public = &ctx.config.public;
    let name = store["name"].as_str().unwrap_or("Store");
    let mut form: Vec<(String, String)> = vec![
        ("mode".into(), "payment".into()),
        (
            "success_url".into(),
            format!(
                "{public}/s/{slug}/order/{}?session_id={{CHECKOUT_SESSION_ID}}",
                pending.token
            ),
        ),
        (
            "cancel_url".into(),
            format!("{public}/s/{slug}/cancelled/{}", pending.token),
        ),
        ("client_reference_id".into(), pending.order.to_string()),
        ("metadata[order]".into(), pending.token.clone()),
        ("metadata[store]".into(), slug.clone()),
        ("expires_at".into(), (db::now() + 30 * 60 + 5).to_string()),
        (
            "payment_intent_data[description]".into(),
            format!("{name} order #{}", pending.number),
        ),
        (
            "shipping_options[0][shipping_rate_data][type]".into(),
            "fixed_amount".into(),
        ),
        (
            "shipping_options[0][shipping_rate_data][fixed_amount][amount]".into(),
            pending.shipping.to_string(),
        ),
        (
            "shipping_options[0][shipping_rate_data][fixed_amount][currency]".into(),
            "usd".into(),
        ),
        (
            "shipping_options[0][shipping_rate_data][display_name]".into(),
            if pending.shipping == 0 {
                "Free shipping"
            } else {
                "Standard shipping"
            }
            .into(),
        ),
    ];
    for country in ["US", "CA", "GB", "AU", "NZ", "IE", "DE", "FR", "NL", "SE"] {
        form.push((
            "shipping_address_collection[allowed_countries][]".into(),
            country.into(),
        ));
    }
    for (i, l) in pending.lines.iter().enumerate() {
        let p = format!("line_items[{i}]");
        form.push((format!("{p}[quantity]"), l.quantity.to_string()));
        form.push((format!("{p}[price_data][currency]"), "usd".into()));
        form.push((format!("{p}[price_data][unit_amount]"), l.price.to_string()));
        form.push((
            format!("{p}[price_data][product_data][name]"),
            l.title.clone(),
        ));
    }
    let created = stripe
        .create_session(&form, &format!("bazaar-checkout-{}", pending.token))
        .await;
    let order = pending.order;
    match created {
        Ok(session)
            if session["id"]
                .as_str()
                .is_some_and(|id| stripe::valid_id(id, "cs_"))
                && session["url"].as_str().is_some_and(|u| {
                    u.starts_with("https://checkout.stripe.com/")
                        || ctx
                            .mock
                            .as_ref()
                            .is_some_and(|m| u.starts_with(&m.pay_prefix()))
                }) =>
        {
            let id = session["id"].as_str().unwrap_or("").to_owned();
            let url = session["url"].as_str().unwrap_or("").to_owned();
            ctx.with("attach", move |c| {
                db::attach_session(&c.db, order, &id)?;
                eprintln!("event=checkout order={order}");
                Ok(Resp::redirect(url))
            })
            .await
        }
        other => {
            if let Err(e) = &other {
                eprintln!("event=checkout_failed order={order} error={e}");
            }
            // No session URL reached the customer, so the reservation can go back.
            ctx.with("checkout-release", move |c| {
                db::expire(&mut c.db, order)?;
                let data = cart_view(
                    c,
                    &store,
                    Some(&cookie),
                    Some("We couldn't start checkout. Please try again."),
                )?;
                Ok(Resp::html(
                    502,
                    c.render("cart", &store, data, Some(&cookie))?,
                ))
            })
            .await
        }
    }
}

/// Apply a Checkout Session read from Stripe (or from a verified webhook).
fn apply(c: &mut Core, session: &Json) -> Result<()> {
    let Some(id) = session["id"].as_str() else {
        return Ok(());
    };
    let order: Option<i64> = rusqlite::OptionalExtension::optional(c.db.query_row(
        "SELECT id FROM orders WHERE session=?",
        [id],
        |r| r.get(0),
    ))?;
    let Some(order) = order else {
        return Ok(());
    };
    match (
        session["status"].as_str(),
        session["payment_status"].as_str(),
    ) {
        (Some("complete"), Some("paid" | "no_payment_required")) => {
            let (email, ship_to) = stripe::customer(session);
            let paid = db::Paid {
                amount: session["amount_total"].as_i64().unwrap_or(-1),
                currency: session["currency"].as_str().unwrap_or(""),
                email: &email,
                ship_to: &ship_to,
                payment_intent: session["payment_intent"].as_str().unwrap_or(""),
            };
            match db::mark_paid(&c.db, id, &paid)? {
                Ok(true) => eprintln!("event=paid order={order}"),
                Ok(false) => {}
                Err(problem) => eprintln!("event=payment_mismatch {problem}"),
            }
        }
        (Some("expired"), _) => {
            if db::expire(&mut c.db, order)? {
                eprintln!("event=expired order={order}");
            }
        }
        _ => {}
    }
    Ok(())
}

/// Read the session from Stripe, optionally expiring it first if still open.
async fn sync(ctx: &Arc<Ctx>, session: String, expire_open: bool) -> Result<()> {
    let Some(stripe) = &ctx.stripe else {
        return Ok(());
    };
    let mut s = stripe.session(&session).await?;
    if expire_open && s["status"] == "open" {
        s = match stripe.expire(&session).await {
            Ok(s) => s,
            // It may have completed in between; read it again.
            Err(_) => stripe.session(&session).await?,
        };
    }
    ctx.owner
        .run(move |c| apply(c, &s))
        .await
        .ok_or("owner unavailable")??;
    Ok(())
}

async fn order_page(slug: String, token: String, ctx: &Arc<Ctx>) -> Resp {
    if !(token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Resp::not_found();
    }
    let t = token.clone();
    let session = ctx
        .owner
        .run(move |c| -> Result<Option<String>> {
            Ok(db::order_by_token(&c.db, &t)?
                .filter(|o| o["status"] == "pending")
                .and_then(|o| o["session"].as_str().map(String::from)))
        })
        .await;
    if let Some(Ok(Some(session))) = session
        && let Err(e) = sync(ctx, session, false).await
    {
        eprintln!("event=sync_failed error={e}");
    }
    ctx.with("order", move |c| {
        let Some(store) = db::store_by_slug(&c.db, &slug)? else {
            return Ok(Resp::not_found());
        };
        match db::order_by_token(&c.db, &token)? {
            Some(o) if o["store"] == store["id"] => {
                let html = c.render("order", &store, json!({ "order": o }), None)?;
                Ok(Resp::html(200, html))
            }
            _ => Ok(Resp::html(
                404,
                c.render("missing", &store, json!({}), None)?,
            )),
        }
    })
    .await
}

async fn cancelled(slug: String, token: String, ctx: &Arc<Ctx>) -> Resp {
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        let session = ctx
            .owner
            .run(move |c| -> Result<Option<String>> {
                Ok(db::order_by_token(&c.db, &token)?
                    .filter(|o| o["status"] == "pending")
                    .and_then(|o| o["session"].as_str().map(String::from)))
            })
            .await;
        if let Some(Ok(Some(session))) = session
            && let Err(e) = sync(ctx, session, true).await
        {
            eprintln!("event=sync_failed error={e}");
        }
    }
    Resp::redirect(format!("/s/{slug}/cart?m=cancelled"))
}

async fn webhook(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let Some(stripe) = ctx.stripe.as_ref().filter(|s| s.has_webhook()) else {
        return Resp::not_found();
    };
    if !stripe.verify(r.signature.as_deref().unwrap_or(""), &r.body, db::now()) {
        return Resp::text(400, "invalid signature");
    }
    let Ok(event) = serde_json::from_slice::<Json>(&r.body) else {
        return Resp::text(400, "invalid JSON");
    };
    let id = event["id"].as_str().unwrap_or("").to_owned();
    if !stripe::valid_id(&id, "evt_") {
        return Resp::text(400, "invalid event");
    }
    let done = ctx
        .owner
        .run(move |c| -> Result<()> {
            if c.db
                .prepare("SELECT 1 FROM events WHERE id=?")?
                .exists([&id])?
            {
                return Ok(());
            }
            let object = &event["data"]["object"];
            match event["type"].as_str().unwrap_or("") {
                "checkout.session.completed"
                | "checkout.session.async_payment_succeeded"
                | "checkout.session.expired" => apply(c, object)?,
                "charge.refunded" => {
                    if let Some(intent) = object["payment_intent"].as_str() {
                        db::mark_refunded_by_intent(&c.db, intent)?;
                    }
                }
                _ => {}
            }
            db::first_event(&c.db, &id)?;
            Ok(())
        })
        .await;
    match done {
        Some(Ok(())) => Resp::text(200, "ok"),
        Some(Err(e)) => Resp::failed("webhook", &e),
        None => Resp::busy(),
    }
}

/// Close abandoned checkouts and catch payments whose redirect never arrived.
async fn reconcile(ctx: Arc<Ctx>) {
    loop {
        tokio::time::sleep(Duration::from_secs(ctx.config.reconcile_every)).await;
        let grace = ctx.config.pending_grace;
        let Some(Ok(stale)) = ctx
            .owner
            .run(move |c| db::stale_pending(&c.db, grace))
            .await
        else {
            continue;
        };
        for (order, session, expires) in stale {
            match session {
                None => {
                    ctx.owner
                        .run(move |c| {
                            if db::expire(&mut c.db, order).unwrap_or(false) {
                                eprintln!("event=expired order={order} reason=no_session");
                            }
                        })
                        .await;
                }
                Some(session) => {
                    if let Err(e) = sync(&ctx, session, db::now() > expires).await {
                        eprintln!("event=reconcile_failed order={order} error={e}");
                    }
                }
            }
        }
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
    tokio::spawn(reconcile(ctx.clone()));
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
    fn timing_decoy_is_a_parseable_argon2_hash() {
        assert!(argon2::PasswordHash::new(DUMMY_HASH).is_ok());
        assert!(!verify_password("anything", DUMMY_HASH));
        let real = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &real));
        assert!(!verify_password("correct horsE", &real));
    }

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
