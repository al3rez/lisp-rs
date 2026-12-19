//! Bazaar: a multi-merchant store builder on a live Lisp image.
//!
//! One owner thread holds SQLite and the compiled storefront release. HTTP
//! tasks parse and validate input, hand owned closures to the owner, and make
//! Stripe calls themselves so a slow network never blocks other stores.
//! Payment state only changes from data read back from Stripe or from a
//! webhook whose signature verifies.
// Keep the queue failure and storage error policy identical for every
// HTTP action, including actions that need to continue on a network worker.
macro_rules! on_owner {
    ($ctx:expr, $step:expr, $action:expr) => {
        match $ctx.owner.run($action).await {
            Some(Ok(value)) => value,
            Some(Err(e)) => return Resp::failed($step, &e),
            None => return Resp::busy(),
        }
    };
}

mod accounts;
mod admin;
mod assets;
#[path = "../../../../../../lisp-rattle/src/cart.rt"]
mod cart;
#[path = "../../../../../../lisp-rattle/src/catalog.rt"]
mod catalog;
#[path = "../../../../../../lisp-rattle/src/checkout.rt"]
mod checkout;
mod classic;
mod db;
mod design;
mod files;
#[path = "../../../../../../lisp-rattle/src/forms.rt"]
mod forms;
mod merchant;
mod mockpay;
mod page_data;
#[path = "../../../../../../lisp-rattle/src/pages.rt"]
mod pages;
#[path = "../../../../../../lisp-rattle/src/payments.rt"]
mod payments;
mod renderer;
#[path = "../../../../../../lisp-rattle/cli/src/schema.rt"]
mod schema;
#[path = "../../../../../../lisp-rattle/src/classic.rt"]
mod shopping;
mod storefront;
mod stripe;

use super::server::{Owner, Reply as Resp, Service, collect, header, serve as run_host};
use hyper::{
    HeaderMap, Method, Request, Uri,
    body::{Bytes, Incoming},
};
use lisp_rs::{Image, Value, merchant::slug_ok, theme};
use pages::Nav;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use db::Result;

const MAX_FORM: usize = 64 * 1024;
const MAX_WEBHOOK: usize = 256 * 1024;

// ------------------------------------------------------------------ helpers

use forms::clean;
#[cfg(test)]
use forms::slugify;
pub use pages::field;

use super::{random_token, storage};

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn same(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

// ------------------------------------------------------------------ release

#[derive(Hash, PartialEq, Eq)]
enum PageKey {
    Classic(String, String, Option<[u8; 32]>),
    Store([u8; 32]),
}

struct Release {
    theme: assets::Asset,
    design_css: assets::Asset,
    program: theme::Theme,
    renderer: Option<renderer::Renderer>,
    pages: HashMap<PageKey, Resp>,
    version: i64,
}

fn build(source: &str, version: i64) -> Result<Release> {
    let mut image = Image::new();
    assets::install(&mut image);
    classic::install(&mut image)?;
    let external = std::env::var_os("LISP_RATTLE_RENDERER").map(|path| (path, image.clone()));
    let draft = theme::Draft::compile(image, source, version)?;
    let theme = assets::Asset::css("theme.css", draft.css.clone());
    let design_css = assets::Asset::css(
        "/admin/design.css",
        format!("{}\n{}", draft.css, include_str!("../../../../../../examples/amazon/assets/design.css")),
    );
    let stylesheet = external.as_ref().map(|_| draft.css.clone());
    let program = draft.finish(&theme.url, &design_css.url)?;
    let renderer = if let Some((path, bindings)) = external {
        let expected = json!([
            version,
            stylesheet,
            program.design,
            program.themes,
            program.accents,
            program.arts,
            "classic/2",
            "merchant/1",
            "search/1",
            "payments/2",
            "cart/2",
            "checkout/1"
        ]);
        Some(renderer::Renderer::configure(
            path.into(),
            &bindings,
            source,
            version,
            &theme.url,
            &design_css.url,
            expected,
        )?)
    } else {
        None
    };
    Ok(Release { theme, design_css, program, renderer, pages: Default::default(), version })
}

// ------------------------------------------------------------------ core

pub struct Core {
    file: files::Database,
    db: Connection,
    dir: PathBuf,
    release: Release,
    programs: merchant::Cache,
    attempts: accounts::Attempts,
}

fn to_value(json: &Json) -> Result<Value> {
    Ok(Value::from_json_value(json)?)
}

impl Core {
    fn open(seed: &str, dir: &Path) -> Result<Self> {
        let (file, mut db) = files::open(dir, seed)?;
        db::upgrade(&mut db)?;
        db::check(&db)?;
        classic::init(&db)?;
        storage::enable_wal(&db)?;
        let (version, source) = db::live_release(&db)?;
        let release = build(&source, version)?;
        Ok(Self {
            file,
            db,
            dir: dir.into(),
            release,
            programs: merchant::Cache::default(),
            attempts: accounts::Attempts::default(),
        })
    }

    // Cache only deterministic catalog HTML, at most 8 MiB per release.
    // A release swap drops every entry. Never replay cookies or redirects.
    fn catalog_page(&mut self, key: Option<PageKey>, render: impl FnOnce(&mut Self) -> Result<Resp>) -> Result<Resp> {
        let Some(key) = key else { return render(self) };
        if let Some(hit) = self.release.pages.get(&key) {
            return Ok(hit.clone());
        }
        let result = render(self)?;
        if result.status == 200 && result.cookies.is_empty() && result.body.len() <= 65536 {
            let pages = &mut self.release.pages;
            if pages.len() == 128 {
                pages.clear();
            }
            pages.insert(key, result.clone());
        }
        Ok(result)
    }

    fn render(&mut self, status: u16, view: &str, store: &Json, mut data: Json, cart: Option<&str>) -> Result<Resp> {
        let mut store = store.clone();
        let id = store["id"].as_i64().ok_or("missing store")?;
        let count = match cart {
            Some(c) => db::cart_count(&self.db, &cart_key(c, id), id)?,
            None => 0,
        };
        store["cart_count"] = count.into();
        store["release"] = self.release.version.into();
        if self.release.program.design && matches!(view, "home" | "product" | "cart") {
            let design = self.programs.get(&self.db, id)?;
            if let Some(worker) = self.release.renderer.as_mut() {
                let payload =
                    serde_json::to_string(&("merchant/render", (design.map(|d| &d.source), &store, view, data)))?;
                return Ok(Resp::html(status, worker.render(&payload, true)?));
            }
            merchant::decorate(view, design.map(|d| &mut d.program), &mut store, &mut data)?;
        }
        Ok(Resp::html(status, self.render_page(view, &store, &data)?))
    }

    fn render_page(&mut self, view: &str, store: &Json, data: &Json) -> Result<String> {
        if let Some(renderer) = self.release.renderer.as_mut() {
            let payload = serde_json::to_string(&("user/render", (view, store, data)))?;
            return renderer.render(&payload, false);
        }
        Ok(self.release.program.render("user/render", &[Value::string(view), to_value(store)?, to_value(data)?])?)
    }

    fn admin(&self, token: &Option<String>) -> Result<Option<(db::Session, Json)>> {
        let Some(token) = token else {
            return Ok(None);
        };
        let Some(session) = db::session(&self.db, &sha256(token), db::now())? else {
            return Ok(None);
        };
        let store = db::store_by_id(&self.db, session.store)?;
        Ok(Some((session, store)))
    }

    fn publish(&mut self, expected: i64, source: &str) -> Result<String> {
        let version = storage::next_version(self.release.version, expected)?;
        let candidate = build(source, version)?;
        if !candidate.program.design && self.db.prepare("SELECT 1 FROM designs LIMIT 1")?.exists([])? {
            return Err("release must support active store designs".into());
        }
        // Never strand a store on a theme, colour or artwork the release drops.
        for (column, table, list) in [
            ("theme", "stores", &candidate.program.themes),
            ("accent", "stores", &candidate.program.accents),
            ("art", "products", &candidate.program.arts),
        ] {
            let mut q = self.db.prepare(&format!("SELECT DISTINCT {column} FROM {table}"))?;
            let used: Vec<String> = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            if let Some(missing) = used.iter().find(|u| !list.contains(u)) {
                return Err(format!("release removes {column} \"{missing}\", which is in use").into());
            }
        }
        storage::publish(&mut self.db, expected, version, source, Some(db::now()), |tx| {
            tx.execute(theme::CREATE_STYLES, [])?;
            for css in [&self.release.theme, &self.release.design_css] {
                css.archive(tx, expected)?;
            }
            Ok(())
        })?;
        self.release = candidate;
        eprintln!("event=publish version={version}");
        Ok(version.to_string())
    }

    fn control(&mut self, batch: &str) -> Result<String> {
        use storage::Command::*;
        match storage::command(batch)? {
            Probe => {
                if let Some(renderer) = self.release.renderer.as_mut() {
                    renderer.probe()?;
                }
                storage::check_volume(&self.dir)?;
                db::check(&self.db)?;
                mockpay::validate(&self.db)?;
                // Prove a writer lock is obtainable, not just that reads work.
                self.db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
                Ok(json!({"ready": true, "version": self.release.version}).to_string())
            }
            Status => {
                let count = |sql: &str| -> Result<i64> { Ok(self.db.query_row(sql, [], |r| r.get(0))?) };
                Ok(json!({
                    "version": self.release.version,
                    "engine_source": "lisp-rattle",
                    "renderer": self.release.renderer.as_ref().map_or_else(||json!({"mode":"embedded"}),renderer::Renderer::status),
                    "compiler": "rustc",
                    "build": option_env!("LISP_BUILD_REVISION"),
                    "stores": count("SELECT COUNT(*) FROM stores")?,
                    "products": count("SELECT COUNT(*) FROM products")?,
                    "paid_orders": count("SELECT COUNT(*) FROM orders WHERE status='paid'")?,
                    "unresolved":db::unresolved(&self.db)?,
                    "pending_orders": count("SELECT COUNT(*) FROM orders WHERE status='pending'")?,
                })
                .to_string())
            }
            Publish(expected, code) => self.publish(expected, code),
            Rollback(expected, target) => self.publish(expected, &storage::historical_source(&self.db, target)?),
            Snapshot(name) => self.snapshot(name),
            Eval(_) => Err("EVAL is not available on Bazaar".into()),
        }
    }

    /// Consistent online copy, verified before it is installed next to the database.
    fn snapshot(&self, name: &str) -> Result<String> {
        let output = storage::snapshot_path(&self.dir, name)?;
        let (_, digest) = storage::snapshot(&self.db, &output, |file| {
            let copy = storage::existing(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db::check(&copy).map_err(storage::local)?;
            mockpay::validate(&copy).map_err(storage::local)?;
            let (version, source) = db::live_release(&copy).map_err(storage::local)?;
            build(&source, version).map_err(storage::local)?;
            Ok(version)
        })
        .map_err(|e| e.to_string())?;
        Ok(json!({"path": output, "sha256": digest}).to_string())
    }
}

fn cart_key(cookie: &str, store: i64) -> String {
    format!("{cookie}:{store}")
}

// ------------------------------------------------------------------ owner

impl Owner<Core> {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Core) -> R + Send + 'static) -> Option<R> {
        self.submit(false, move |c| {
            if c.file.check().is_err() {
                eprintln!("event=storage_identity_changed");
                return None;
            }
            Some(f(c))
        })
        .await
        .ok()
        .flatten()
    }
}

struct Config {
    public: String,
    secure: bool,
    /// Seconds between reconciliation passes, and the minimum age of a
    /// pending order before it is checked against Stripe.
    reconcile_every: u64,
    pending_grace: i64,
}

pub(super) struct Ctx {
    owner: Owner<Core>,
    searches: std::sync::OnceLock<tokio::sync::mpsc::Sender<classic::Search>>,
    stripe: Option<stripe::Stripe>,
    mock: Option<Arc<mockpay::Mock>>,
    config: Config,
    auth: accounts::Admission,
    hashing: Arc<Semaphore>,
    // Bound lock memory independently of the number of payment intents.
    refunds: [tokio::sync::Mutex<()>; 64],
}

struct Req {
    method: Method,
    uri: Uri,
    query: Vec<(String, String)>,
    form: Vec<(String, String)>,
    body: Bytes,
    headers: HeaderMap,
}

impl Req {
    fn header(&self, key: &str) -> Option<&str> {
        header(&self.headers, key)
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.headers
            .get_all("cookie")
            .iter()
            .flat_map(|value| value.to_str().unwrap_or("").split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .filter_map(|(key, value)| (key == name).then_some(value))
            .next_back()
    }
    fn parts(&self, skip: usize) -> Vec<&str> {
        self.uri.path().trim_matches('/').split('/').skip(skip).collect()
    }

    fn query(&self, key: &str) -> &str {
        field(&self.query, key)
    }
}

impl Resp {
    fn html(status: u16, body: String) -> Self {
        Self::new(status, "text/html; charset=utf-8", body)
    }
    fn json(status: u16, value: Json) -> Self {
        Self::new(status, "application/json", value.to_string())
    }
    fn redirect(location: impl Into<String>) -> Self {
        Self { location: Some(location.into()), ..Self::text(303, "") }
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
        Self::html(503, pages::problem("We're busy right now. Please try again."))
    }
}

impl Ctx {
    fn cookie_name(&self, name: &str) -> String {
        if self.config.secure { format!("__Host-{name}") } else { name.into() }
    }
    fn set_cookie(&self, name: &str, value: &str, max_age: i64) -> String {
        format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
            self.cookie_name(name),
            if self.config.secure { "; Secure" } else { "" }
        )
    }
    fn get_cookie(&self, r: &Req, name: &str) -> Option<String> {
        r.cookie(&self.cookie_name(name))
            .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
    }
    fn payments(&self) -> &'static str {
        match (&self.mock, &self.stripe) {
            (Some(_), _) => "Mock payments, no real money moves",
            (None, Some(_)) => "Stripe test mode",
            (None, None) => "Not configured, so checkout is off",
        }
    }
    fn origin(&self) -> &str {
        &self.config.public
    }

    /// Run on the owner and map storage errors to a 500 page.
    async fn with(&self, step: &'static str, f: impl FnOnce(&mut Core) -> Result<Resp> + Send + 'static) -> Resp {
        on_owner!(self, step, f)
    }
}

pub(super) async fn handle(req: Request<Incoming>, ctx: Arc<Ctx>) -> Resp {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    reject_if!(!matches!(method.as_str(), "GET" | "HEAD" | "POST"), 405, "method not allowed");
    let path = parts.uri.path();
    reject_if!(path.len() > 512 || !path.starts_with('/'), 400, "invalid path");
    let headers = parts.headers;
    let limit = if path == "/webhooks/stripe" { MAX_WEBHOOK } else { MAX_FORM };
    let Some(body) = collect(body, limit).await else {
        return Resp::text(413, "request too large");
    };
    if method != "POST"
        && let Some(asset) = assets::FILES.get(path)
    {
        return asset.reply(&parts.uri, &headers);
    }
    let fields = |bytes: &[u8]| form_urlencoded::parse(bytes).into_owned().collect();
    let query = fields(parts.uri.query().unwrap_or_default().as_bytes());
    let form = if method == "POST"
        && headers.get_all("content-type").iter().count() == 1
        && header(&headers, "content-type").is_some_and(|t| {
            t.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/x-www-form-urlencoded")
        }) {
        fields(&body)
    } else {
        vec![]
    };
    route(Req { method, uri: parts.uri, query, form, body, headers }, &ctx).await
}

async fn route(r: Req, ctx: &Arc<Ctx>) -> Resp {
    let post = r.method == "POST";
    // The mock Stripe API is authenticated by its secret key, like Stripe's.
    if let (Some(mock), Some(rest)) = (&ctx.mock, r.uri.path().strip_prefix("/mock-stripe/")) {
        let rest: Vec<_> = rest.split('/').collect();
        if rest.first() == Some(&"v1") {
            return mock.api(&r, &rest, ctx).await;
        }
    }
    if post && r.uri.path() != "/webhooks/stripe" && r.header("origin") != Some(ctx.origin()) {
        return Resp::text(403, "cross-origin form submission rejected");
    }
    match (post, r.parts(0).as_slice()) {
        (false, [""]) => ctx.with("landing", |c| Ok(Resp::html(200, pages::landing(&db::store_slugs(&c.db)?)))).await,
        (_, ["classic", ..]) => classic::route(r, ctx).await,
        (false, ["healthz"]) => Resp::text(200, "ok"),
        (false, ["favicon.ico"]) => Resp::text(204, ""),
        (true, ["signup" | "login"]) if !ctx.auth.admit(std::time::Instant::now()) => {
            Resp::text(429, "Too many requests. Please try again in a minute.")
        }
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
        (_, ["admin", ..]) => admin::admin(r, ctx).await,
        (_, ["s", _, ..]) => storefront::storefront(r, ctx).await,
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

fn origin(raw: &str, provider: bool) -> crate::app::Result<String> {
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    let url = reqwest::Url::parse(raw)?;
    let value = url.origin().ascii_serialization();
    // Reject credentials, paths, opaque origins and alternate spellings that
    // parse to a different authority. Use only the canonical origin downstream.
    let canonical = raw == value
        || (url.scheme() == "https" && raw == format!("{value}:443"))
        || (url.scheme() == "http" && raw == format!("{value}:80"));
    let allowed = if provider {
        value == "https://api.stripe.com"
            || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port().is_some())
    } else {
        url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    };
    fail_if!(
        !canonical || !allowed || url.port() == Some(0),
        "expected an allowed origin without credentials, path, query or fragment"
    );
    Ok(value)
}

pub fn serve(seed: &str, dir: &Path, port: u16) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let (dir, lock) = super::app::lock_instance(dir)?;
    let settings: Json = serde_json::from_str(
        &fs::read_to_string(dir.join("bazaar.json"))
            .map_err(|_| "missing bazaar.json, for example {\"public_url\": \"http://127.0.0.1:8080\"}")?,
    )?;
    let public = origin(settings["public_url"].as_str().ok_or("missing public_url")?, false)?;
    let key = read_secret(&dir, "stripe.key", "").map_err(|e| e.to_string())?;
    let webhook = read_secret(&dir, "stripe-webhook.secret", "whsec_").map_err(|e| e.to_string())?;
    let api = origin(
        match settings.get("stripe_api") {
            Some(v) => v.as_str().ok_or("invalid stripe_api")?,
            None => "https://api.stripe.com",
        },
        true,
    )?;
    let core = Core::open(seed, &dir).map_err(|e| e.to_string())?;
    let mock = if settings["payments"] == "mock" {
        Some(mockpay::Mock::open(&dir, port, &public, core.file.clone()).map_err(|e| e.to_string())?)
    } else {
        None
    };
    if mock.is_none() {
        fail_if!(
            core.db.prepare("SELECT 1 FROM mock_config")?.exists([])?,
            "restore mock payment configuration to open this database"
        );
        mockpay::validate(&core.db).map_err(|e| e.to_string())?;
    }
    let stripe = match &mock {
        Some(m) => Some(stripe::Stripe::new(&mockpay::Mock::api_base(port), m.key(), Some(m.webhook_secret()))),
        None => key.map(|k| stripe::Stripe::new(&api, k, webhook)),
    }
    .transpose()
    .map_err(|e| e.to_string())?;
    run_host(core, &dir.join("control.sock"), port, 0, 256, |owner| {
        Service::Bazaar(Arc::new(Ctx {
            owner,
            searches: Default::default(),
            stripe,
            mock,
            config: Config {
                secure: public.starts_with("https://"),
                public,
                reconcile_every: settings["reconcile_seconds"].as_u64().unwrap_or(30).clamp(1, 3600),
                pending_grace: settings["pending_grace_seconds"].as_i64().unwrap_or(120).clamp(0, 86400),
            },
            auth: accounts::Admission::default(),
            hashing: Arc::new(Semaphore::new(2)),
            refunds: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
        }))
    })?;
    drop(lock);
    Ok(())
}

impl Ctx {
    pub(super) fn start(self: &Arc<Self>) {
        eprintln!(
            "event=start payments={:?} webhooks={}",
            self.payments(),
            self.stripe.as_ref().is_some_and(|s| s.has_webhook())
        );
        if std::env::var_os("LISP_RATTLE_RENDERER").is_some() {
            self.searches.get_or_init(|| classic::start(Arc::downgrade(self)));
        }
        tokio::spawn(storefront::reconcile(self.clone()));
    }

    pub(super) async fn control(&self, batch: String) -> std::result::Result<String, String> {
        self.owner
            .run(move |c| c.control(&batch).map_err(|e| e.to_string()))
            .await
            .unwrap_or_else(|| Err("busy".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_and_text_are_normalised() {
        assert_eq!(slugify("  Linen Tote — Large! "), "linen-tote-large");
        assert!(slug_ok("a-b1", 10) && !slug_ok("-a", 10) && !slug_ok("A", 10) && !slug_ok("a/b", 10));
        assert_eq!(clean(" hi\r\nthere ", 20, true).as_deref(), Some("hi\nthere"));
        assert_eq!(clean("bad\u{7}", 20, true), None);
        assert_eq!(clean("two\nlines", 20, false), None);
    }

    #[test]
    fn origins_require_exact_authorities() {
        for invalid in [
            "http://localhost.example",
            "http://127.0.0.10",
            "https://127.0.0.1:0",
            "https://x/?a",
            "https://x/path",
            "https://x#fragment",
            "http://127.0.0.1:66@example.test",
            "http://127.0.0.1:80/../",
            "http://127.0.0.1:42?x",
            "https://user@x",
            "https://x\\a",
        ] {
            assert!(origin(invalid, false).is_err(), "{invalid}");
            assert!(origin(invalid, true).is_err(), "{invalid}");
        }
        assert!(origin("https://api.stripe.com.invalid", true).is_err());
        assert_eq!(origin("https://api.stripe.com/", true).unwrap(), "https://api.stripe.com");
        assert_eq!(origin("https://example.org:443", false).unwrap(), "https://example.org");
        assert!(origin("http://127.0.0.1:9000", true).is_ok());
        assert!(origin("http://localhost:8080", false).is_ok());
    }
}
