#![cfg(unix)]
//! End-to-end store builder test against a local Stripe double. Exercises the
//! merchant and shopper flows through real HTTP, the control socket and a
//! restart. No network access or real Stripe account is used.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::{fs::DirBuilderExt, fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_lisp-rs");
const THEME: &str = "../../examples/amazon/theme.lisp";
const WEBHOOK: &str = "whsec_test_secret";

// ------------------------------------------------------------ Stripe double

#[derive(Default)]
struct Fake {
    sessions: HashMap<String, Value>,
    idempotent: HashMap<String, String>,
    refunds: Vec<String>,
    refund_rows: Option<Value>,
    delay_create: bool,
    next: u32,
    port: u16,
}

type Shared = Arc<Mutex<Fake>>;

type Raw = (String, String, HashMap<String, String>, Vec<u8>);

fn http_request(stream: &mut TcpStream) -> Option<Raw> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some((method, path, headers, body))
}

fn stripe_double() -> Shared {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let state: Shared = Arc::default();
    state.lock().unwrap().port = listener.local_addr().unwrap().port();
    let shared = state.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let shared = shared.clone();
            thread::spawn(move || {
                let Some((method, path, headers, body)) = http_request(&mut stream) else {
                    return;
                };
                assert_eq!(
                    headers.get("authorization").map(String::as_str),
                    Some("Bearer sk_test_double")
                );
                let form: Vec<(String, String)> =
                    form_urlencoded::parse(&body).into_owned().collect();
                let (status, reply) = stripe_route(&shared, &method, &path, &headers, &form);
                if path == "/v1/checkout/sessions" && shared.lock().unwrap().delay_create {
                    thread::sleep(Duration::from_millis(1400));
                }
                let text = reply.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
            });
        }
    });
    state
}

fn stripe_route(
    shared: &Shared,
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    form: &[(String, String)],
) -> (u16, Value) {
    let mut s = shared.lock().unwrap();
    let get = |k: &str| form.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    if let Some(query) = path.strip_prefix("/v1/refunds?") {
        assert_eq!(method, "GET");
        let intent = form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == "payment_intent")
            .unwrap()
            .1
            .into_owned();
        let rows=s.refund_rows.clone().unwrap_or_else(||{
            if s.refunds.contains(&intent) {
                let session=s.sessions.values().find(|v|v["payment_intent"]==intent).unwrap();
                json!([{"id":"re_1","currency":"usd","status":"succeeded","payment_intent":intent,"amount":session["amount_total"]}])
            }else{json!([])}
        });
        return (200, json!({"has_more":false,"data":rows}));
    }
    match (method, path.split('/').collect::<Vec<_>>().as_slice()) {
        ("POST", ["", "v1", "checkout", "sessions"]) => {
            let key = headers
                .get("idempotency-key")
                .cloned()
                .expect("idempotency key");
            if let Some(id) = s.idempotent.get(&key) {
                return (200, s.sessions[id].clone());
            }
            let mut total = get("shipping_options[0][shipping_rate_data][fixed_amount][amount]")
                .unwrap()
                .parse::<i64>()
                .unwrap();
            let mut i = 0;
            while let Some(q) = get(&format!("line_items[{i}][quantity]")) {
                let unit: i64 = get(&format!("line_items[{i}][price_data][unit_amount]"))
                    .unwrap()
                    .parse()
                    .unwrap();
                total += unit * q.parse::<i64>().unwrap();
                i += 1;
            }
            s.next += 1;
            let id = format!("cs_test_{}", s.next);
            let session = json!({
                "id": id, "status": "open", "payment_status": "unpaid",
                "amount_total": total, "currency": "usd",
                "url": format!("https://checkout.stripe.com/c/pay/{id}"),
                "success_url": get("success_url"), "cancel_url": get("cancel_url"),
            });
            s.idempotent.insert(key, id.clone());
            s.sessions.insert(id, session.clone());
            (200, session)
        }
        ("GET", ["", "v1", "checkout", "sessions", id]) => match s.sessions.get(*id) {
            Some(v) => (200, v.clone()),
            None => (404, json!({"error": {"message": "No such session"}})),
        },
        ("POST", ["", "v1", "checkout", "sessions", id, "expire"]) => match s.sessions.get_mut(*id)
        {
            Some(v) if v["status"] == "open" => {
                v["status"] = "expired".into();
                (200, v.clone())
            }
            _ => (
                400,
                json!({"error": {"message": "Only open sessions can be expired"}}),
            ),
        },
        ("POST", ["", "v1", "refunds"]) => {
            let intent = get("payment_intent").unwrap();
            s.refunds.push(intent.clone());
            (
                200,
                json!({"id": "re_1", "status": "succeeded", "payment_intent": intent}),
            )
        }
        _ => (404, json!({"error": {"message": "unknown route"}})),
    }
}

fn pay(fake: &Shared, session: &str, amount: Option<i64>) {
    let mut s = fake.lock().unwrap();
    let v = s.sessions.get_mut(session).expect("session");
    v["status"] = "complete".into();
    v["payment_status"] = "paid".into();
    v["payment_intent"] = format!("pi_test_{}", &session[8..]).into();
    v["customer_details"] = json!({"email": "buyer@example.com"});
    v["collected_information"] = json!({"shipping_details": {"name": "Ada Buyer",
        "address": {"line1": "1 Main St", "city": "Springfield", "postal_code": "12345", "country": "US"}}});
    if let Some(a) = amount {
        v["amount_total"] = a.into();
    }
}

// ------------------------------------------------------------ app process

struct Instance {
    child: Child,
    base: String,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    // The URL must be fixed before launch and reused across restarts. Avoid
    // competing with ephemeral client ports or other cases in this process.
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..128 {
        let offset = (std::process::id() * 32 + NEXT.fetch_add(1, Ordering::Relaxed)) % 12000;
        let port = 20000 + offset as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no available local test port")
}

fn start(dir: &Path, theme: &str, port: u16) -> Instance {
    let mut log = tempfile::tempfile().unwrap();
    let mut child = Command::new(BIN)
        .args(["bazaar", theme])
        .arg(dir)
        .arg(port.to_string())
        .stdout(Stdio::piped())
        .stderr(log.try_clone().unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    if line.trim() != format!("http://127.0.0.1:{port}") {
        let _ = child.kill();
        let status = child.wait().unwrap();
        log.rewind().unwrap();
        let error = std::io::read_to_string(log).unwrap();
        panic!("startup on {port} returned {line:?} ({status}) {error}");
    }
    Instance {
        child,
        base: line.trim().into(),
    }
}

fn setup(label: &str, fake: &Shared) -> (PathBuf, u16) {
    let dir = PathBuf::from(format!("/tmp/bazaar-{}-{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let port = free_port();
    let stripe = fake.lock().unwrap().port;
    fs::write(
        dir.join("bazaar.json"),
        json!({"public_url": format!("http://127.0.0.1:{port}"),
               "stripe_api": format!("http://127.0.0.1:{stripe}"),
               "reconcile_seconds": 1, "pending_grace_seconds": 0})
        .to_string(),
    )
    .unwrap();
    for (name, value) in [
        ("stripe.key", "sk_test_double"),
        ("stripe-webhook.secret", WEBHOOK),
    ] {
        fs::write(dir.join(name), value).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    (dir, port)
}

// ------------------------------------------------------------ browser-ish client

#[derive(Debug)]
struct Page {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Page {
    fn location(&self) -> &str {
        self.header("location").unwrap_or("")
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn csrf(&self) -> String {
        let at = self.body.find("name=csrf value=").expect("csrf field") + 16;
        self.body[at..at + 64].to_owned()
    }
}

#[derive(Clone)]
struct Browser {
    base: String,
    cookies: HashMap<String, String>,
}

impl Browser {
    fn new(base: &str) -> Self {
        Self {
            base: base.into(),
            cookies: HashMap::new(),
        }
    }
    fn send(&mut self, method: &str, path: &str, body: &str, origin: Option<&str>) -> Page {
        let addr = self.base.trim_start_matches("http://").to_owned();
        let mut stream = TcpStream::connect(&addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let cookie = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut req = format!("{method} {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n");
        if !cookie.is_empty() {
            req += &format!("cookie: {cookie}\r\n");
        }
        if let Some(o) = origin {
            req += &format!("origin: {o}\r\n");
        }
        if method == "POST" {
            req += &format!(
                "content-type: application/x-www-form-urlencoded\r\ncontent-length: {}\r\n",
                body.len()
            );
        }
        req += "\r\n";
        req += body;
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
            .collect();
        for (k, v) in &headers {
            if k == "set-cookie" {
                let pair = v.split(';').next().unwrap();
                let (name, value) = pair.split_once('=').unwrap();
                if value.is_empty() {
                    self.cookies.remove(name);
                } else {
                    self.cookies.insert(name.into(), value.into());
                }
            }
        }
        Page {
            status,
            headers,
            body: body.into(),
        }
    }
    fn get(&mut self, path: &str) -> Page {
        self.send("GET", path, "", None)
    }
    fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Page {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let origin = self.base.clone();
        self.send("POST", path, &body, Some(&origin))
    }
}

fn control(dir: &Path, cmd: &str) -> String {
    let mut socket = UnixStream::connect(dir.join("control.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    socket.write_all(cmd.as_bytes()).unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let mut out = String::new();
    socket.read_to_string(&mut out).unwrap();
    out
}

fn signed_webhook(base: &str, event: &Value, secret: &str) -> Page {
    use hmac::{Hmac, KeyInit, Mac};
    let body = event.to_string();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{t}.{body}").as_bytes());
    let sig: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let addr = base.trim_start_matches("http://");
    let mut stream = TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "POST /webhooks/stripe HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\nstripe-signature: t={t},v1={sig}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    Page {
        status,
        headers: vec![],
        body: raw,
    }
}

fn wait_for(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "condition not reached");
        thread::sleep(Duration::from_millis(100));
    }
}

fn session_of(page: &Page) -> String {
    let url = page.location();
    assert!(url.starts_with("https://checkout.stripe.com/"), "{url}");
    url.rsplit('/').next().unwrap().to_owned()
}

fn order_url(fake: &Shared, session: &str) -> String {
    let s = fake.lock().unwrap();
    let url = s.sessions[session]["success_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = url.split_once("127.0.0.1:").unwrap().1;
    path[path.find('/').unwrap()..].replace("{CHECKOUT_SESSION_ID}", session)
}

// ------------------------------------------------------------ the test

#[test]
fn merchant_builds_a_store_and_customers_buy_from_it() {
    let fake = stripe_double();
    let (dir, port) = setup("main", &fake);
    let app = start(&dir, THEME, port);
    let base = app.base.clone();

    // Sign-up, validation and origin checks.
    let mut merchant = Browser::new(&base);
    assert_eq!(merchant.get("/admin").location(), "/login");
    let signup = [
        ("name", "Kiln & Co"),
        ("slug", "kiln"),
        ("email", "Owner@Example.com"),
        ("password", "correct horse battery"),
    ];
    let mut forged = merchant.clone();
    assert_eq!(
        forged
            .send("POST", "/signup", "name=x", Some("https://evil.example"))
            .status,
        403
    );
    assert_eq!(forged.send("POST", "/signup", "name=x", None).status, 403);
    let short = merchant.post(
        "/signup",
        &[
            ("name", "A"),
            ("slug", "abc"),
            ("email", "a@b.co"),
            ("password", "short"),
        ],
    );
    assert_eq!(short.status, 422);
    assert!(short.body.contains("at least 10 characters"));
    let created = merchant.post("/signup", &signup);
    assert_eq!((created.status, created.location()), (303, "/admin"));
    let mut rival = Browser::new(&base);
    let taken = rival.post(
        "/signup",
        &[
            ("name", "Other"),
            ("slug", "kiln"),
            ("email", "other@example.com"),
            ("password", "another long password"),
        ],
    );
    assert_eq!(taken.status, 409);
    assert!(taken.body.contains("address is taken"));

    // CSRF: a valid session without the form token cannot change anything.
    let home = merchant.get("/admin");
    assert_eq!(home.status, 200);
    let csrf = home.csrf();
    assert_eq!(
        merchant.post("/admin/settings", &[("csrf", "0")]).status,
        403
    );

    // Products: validation, variants with stock, escaping.
    let bad = merchant.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Mug"),
            ("art", "wave"),
            ("status", "active"),
            ("vid", ""),
            ("vname", ""),
            ("vprice", "free"),
            ("vstock", ""),
        ],
    );
    assert_eq!(bad.status, 422);
    assert!(bad.body.contains("Enter a price"));
    let mug = merchant.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Speckled <Mug>"),
            ("description", "Stoneware.\nDishwasher safe."),
            ("art", "wave"),
            ("status", "active"),
            ("vid", ""),
            ("vname", "Small"),
            ("vprice", "18"),
            ("vstock", "2"),
            ("vid", ""),
            ("vname", "Large"),
            ("vprice", "24.50"),
            ("vstock", ""),
        ],
    );
    assert_eq!(
        (mug.status, mug.location()),
        (303, "/admin/products?m=created")
    );
    let draft = merchant.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Secret glaze"),
            ("art", "sun"),
            ("status", "draft"),
            ("vid", ""),
            ("vname", ""),
            ("vprice", "5"),
            ("vstock", ""),
        ],
    );
    assert_eq!(draft.status, 303);
    let list = merchant.get("/admin/products");
    assert!(list.body.contains("Speckled &lt;Mug&gt;") && list.body.contains("2 in stock"));

    // Shopper sees active products only, with escaped merchant text.
    let mut shopper = Browser::new(&base);
    let store = shopper.get("/s/kiln");
    assert_eq!(store.status, 200);
    assert!(store.body.contains("Kiln &amp; Co"));
    assert!(store.body.contains("Speckled &lt;Mug&gt;") && !store.body.contains("<Mug>"));
    assert!(!store.body.contains("Secret glaze"));
    assert_eq!(shopper.get("/s/kiln/p/secret-glaze").status, 404);
    assert_eq!(shopper.get("/s/nope").status, 404);
    fn theme_url(page: &Page) -> &str {
        page.body
            .split('\'')
            .find(|s| s.starts_with("/s/kiln/theme.css?v="))
            .unwrap()
    }
    assert_eq!(store.header("cache-control"), Some("no-store"));
    let css = shopper.get("/s/kiln/theme.css");
    let versioned = shopper.get(theme_url(&store));
    assert_eq!(versioned.body, css.body);
    assert_eq!(versioned.header("vary"), Some("Accept-Encoding"));
    assert_eq!(
        versioned.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert!(css.header("content-type").unwrap().starts_with("text/css"));
    let product = shopper.get("/s/kiln/p/speckled-mug");
    assert!(product.body.contains("From $18.00"));
    let variant = |page: &Page, name: &str| -> String {
        let at = page.body.find(&format!(">{name} — ")).unwrap();
        let start = page.body[..at].rfind("value=").unwrap() + 6;
        page.body[start..at]
            .trim_end_matches(" disabled")
            .to_owned()
    };
    let (small, large) = (variant(&product, "Small"), variant(&product, "Large"));

    // Stock is enforced at checkout and reserved while a checkout is open.
    shopper.post(
        "/s/kiln/cart/add",
        &[("variant", &small), ("quantity", "3")],
    );
    let added = shopper.post(
        "/s/kiln/cart/add",
        &[("variant", &large), ("quantity", "1")],
    );
    assert_eq!(added.location(), "/s/kiln/cart?m=added");
    let cart = shopper.get("/s/kiln/cart");
    assert!(cart.body.contains("$78.50") && cart.body.contains("Cart <span class=badge>4</span>"));
    let short_stock = shopper.post("/s/kiln/checkout", &[]);
    assert_eq!(short_stock.status, 409);
    assert!(
        short_stock
            .body
            .contains("Only 2 of Speckled &lt;Mug&gt; — Small left")
    );
    shopper.post(
        "/s/kiln/cart",
        &[
            (&format!("q{small}"), "2"),
            (&format!("q{large}"), "1"),
            ("action", "update"),
        ],
    );
    let cart = shopper.get("/s/kiln/cart");
    // $36 + $24.50 = $60.50, over the default $50 free shipping threshold.
    assert!(cart.body.contains("$60.50") && cart.body.contains("Free"));
    let go = shopper.post("/s/kiln/checkout", &[]);
    assert_eq!(go.status, 303);
    let paid_session = session_of(&go);
    assert_eq!(
        fake.lock().unwrap().sessions[&paid_session]["amount_total"],
        6050
    );
    let sold_out = Browser::new(&base).get("/s/kiln/p/speckled-mug");
    assert!(sold_out.body.contains("Small — $18.00 (sold out)"));
    let mut late = Browser::new(&base);
    late.post(
        "/s/kiln/cart/add",
        &[("variant", &small), ("quantity", "1")],
    );
    assert!(
        late.post("/s/kiln/checkout", &[])
            .body
            .contains("Only 0 of")
    );

    // Payment confirmed by reading the session back from Stripe.
    let order_path = order_url(&fake, &paid_session);
    let pending = shopper.get(&order_path);
    assert!(pending.body.contains("Confirming your payment"));
    pay(&fake, &paid_session, None);
    let paid = shopper.get(&order_path);
    assert!(paid.body.contains("Payment received"), "{}", paid.body);
    assert!(paid.body.contains("Ada Buyer, 1 Main St"));
    assert!(
        shopper
            .get("/s/kiln/cart")
            .body
            .contains("Your cart is empty")
    );
    assert_eq!(
        Browser::new(&base)
            .get(&order_path.replace("/s/kiln/", "/s/other/"))
            .status,
        404
    );

    // Cancelled checkout returns stock and keeps the cart.
    let mut browser = Browser::new(&base);
    browser.post(
        "/s/kiln/cart/add",
        &[("variant", &large), ("quantity", "2")],
    );
    // Hold the create response across a full reconciliation pass at zero grace.
    fake.lock().unwrap().delay_create = true;
    let mut second_tab = browser.clone();
    let barrier = std::sync::Barrier::new(2);
    let (first, second) = thread::scope(|scope| {
        let other = scope.spawn(|| {
            barrier.wait();
            second_tab.post("/s/kiln/checkout", &[])
        });
        barrier.wait();
        (browser.post("/s/kiln/checkout", &[]), other.join().unwrap())
    });
    let (checkout_page, conflict) = if first.status == 303 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(conflict.status, 409);
    assert!(conflict.body.contains("Checkout in progress"));
    let cancel_session = session_of(&checkout_page);
    fake.lock().unwrap().delay_create = false;
    let cancel_url = fake.lock().unwrap().sessions[&cancel_session]["cancel_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = &cancel_url[cancel_url.find("/s/").unwrap()..];
    assert!(browser.get(path).body.contains("Cancel checkout?"));
    assert_eq!(browser.send("HEAD", path, "", None).status, 200);
    assert_eq!(
        browser
            .post(&path.replace("/kiln/", "/other/"), &[("confirm", "1")])
            .status,
        404
    );
    assert_eq!(browser.post(path, &[]).status, 400);
    assert_eq!(browser.send("POST", path, "confirm=1", None).status, 403);
    assert_eq!(
        fake.lock().unwrap().sessions[&cancel_session]["status"],
        "open"
    );
    assert_eq!(
        browser.post(path, &[("confirm", "1")]).location(),
        "/s/kiln/cart?m=cancelled"
    );
    assert_eq!(
        fake.lock().unwrap().sessions[&cancel_session]["status"],
        "expired"
    );
    let kept = browser.get("/s/kiln/cart?m=cancelled");
    assert!(kept.body.contains("Checkout cancelled") && kept.body.contains("$49.00"));

    // A payment whose redirect never arrives is found by the reconciler.
    let mut quiet = Browser::new(&base);
    quiet.post(
        "/s/kiln/cart/add",
        &[("variant", &large), ("quantity", "1")],
    );
    let quiet_session = session_of(&quiet.post("/s/kiln/checkout", &[]));
    pay(&fake, &quiet_session, None);
    wait_for(|| {
        merchant
            .get("/admin/orders")
            .body
            .matches("Paid · to ship")
            .count()
            == 2
    });

    // A session whose captured total disagrees is never marked paid.
    let mut odd = Browser::new(&base);
    odd.post(
        "/s/kiln/cart/add",
        &[("variant", &large), ("quantity", "1")],
    );
    let odd_session = session_of(&odd.post("/s/kiln/checkout", &[]));
    pay(&fake, &odd_session, Some(1));
    thread::sleep(Duration::from_millis(1500));
    assert!(
        odd.get(&order_url(&fake, &odd_session))
            .body
            .contains("Confirming your payment")
    );

    // Webhooks: signature required, events applied once.
    let mut hook = Browser::new(&base);
    hook.post(
        "/s/kiln/cart/add",
        &[("variant", &large), ("quantity", "1")],
    );
    let hook_session = session_of(&hook.post("/s/kiln/checkout", &[]));
    pay(&fake, &hook_session, None);
    let session = fake.lock().unwrap().sessions[&hook_session].clone();
    let event =
        json!({"id": "evt_1", "type": "checkout.session.completed", "data": {"object": session}});
    assert_eq!(signed_webhook(&base, &event, "whsec_wrong").status, 400);
    assert_eq!(signed_webhook(&base, &event, WEBHOOK).status, 200);
    assert_eq!(signed_webhook(&base, &event, WEBHOOK).status, 200);
    assert!(
        hook.get(&order_url(&fake, &hook_session))
            .body
            .contains("Payment received")
    );

    // Fulfil and refund from the admin.
    let orders = merchant.get("/admin/orders");
    let first = {
        let at = orders.body.find("href=/admin/orders/").unwrap() + 19;
        orders.body[at..].split('>').next().unwrap().to_owned()
    };
    let detail = merchant.get(&format!("/admin/orders/{first}"));
    assert!(detail.body.contains("buyer@example.com"));
    let shipped = merchant.post(
        &format!("/admin/orders/{first}/fulfil"),
        &[("csrf", &csrf), ("tracking", "1Z999")],
    );
    assert_eq!(
        shipped.location(),
        format!("/admin/orders/{first}?m=shipped")
    );
    let repeated = merchant.post(
        &format!("/admin/orders/{first}/fulfil"),
        &[("csrf", &csrf), ("tracking", "WRONG")],
    );
    assert_eq!(repeated.status, 409);
    assert!(
        merchant
            .get(&format!("/admin/orders/{first}"))
            .body
            .contains("1Z999")
    );
    let unconfirmed = merchant.post(&format!("/admin/orders/{first}/refund"), &[("csrf", &csrf)]);
    assert!(unconfirmed.location().ends_with("m=refund-confirm"));
    assert!(fake.lock().unwrap().refunds.is_empty());
    let refunded = merchant.post(
        &format!("/admin/orders/{first}/refund"),
        &[("csrf", &csrf), ("confirm", "1")],
    );
    assert_eq!(
        refunded.location(),
        format!("/admin/orders/{first}?m=refunded")
    );
    assert_eq!(fake.lock().unwrap().refunds.len(), 1);
    let dashboard = merchant.get("/admin");
    assert!(dashboard.body.contains("Stripe test mode"));

    // Settings change the theme; another merchant cannot see this store's data.
    let current = revision(&merchant.get("/admin/settings"));
    let saved = merchant.post(
        "/admin/settings",
        &[
            ("csrf", &csrf),
            ("revision", &current),
            ("name", "Kiln & Co"),
            ("headline", "Fired this week"),
            ("theme", "atelier"),
            ("accent", "clay"),
            ("shipping", "6"),
            ("free_over", "0"),
            ("published", "1"),
        ],
    );
    assert_eq!(saved.location(), "/admin/settings?m=saved");
    let restyled = shopper.get("/s/kiln");
    assert!(
        restyled.body.contains("theme-atelier accent-clay")
            && restyled.body.contains("Fired this week")
    );
    let mut other = Browser::new(&base);
    other.post(
        "/signup",
        &[
            ("name", "Loom"),
            ("slug", "loom"),
            ("email", "loom@example.com"),
            ("password", "weaving all day long"),
        ],
    );
    assert_eq!(other.get(&format!("/admin/orders/{first}")).status, 404);
    assert!(!other.get("/admin/products").body.contains("Speckled"));

    // Login throttling and logout.
    let mut guesser = Browser::new(&base);
    for _ in 0..8 {
        assert_eq!(
            guesser
                .post(
                    "/login",
                    &[
                        ("email", "owner@example.com"),
                        ("password", "wrong password!")
                    ]
                )
                .status,
            401
        );
    }
    assert_eq!(
        guesser
            .post(
                "/login",
                &[
                    ("email", "owner@example.com"),
                    ("password", "correct horse battery")
                ]
            )
            .status,
        429
    );
    let mut again = Browser::new(&base);
    assert_eq!(
        again
            .post(
                "/login",
                &[
                    ("email", "loom@example.com"),
                    ("password", "weaving all day long")
                ]
            )
            .location(),
        "/admin"
    );
    let csrf2 = again.get("/admin").csrf();
    again.post("/logout", &[("csrf", &csrf2)]);
    assert_eq!(again.get("/admin").location(), "/login");

    // Live release: a new theme goes live without a restart; bad releases are rejected.
    let source = fs::read_to_string(THEME).unwrap();
    let status: Value =
        serde_json::from_str(control(&dir, "LISP/1 STATUS").strip_prefix("ok ").unwrap()).unwrap();
    assert_eq!(status["version"], 1);
    assert_eq!(status["engine_source"], "lisp-rattle");
    assert_eq!(status["compiler"], "rustc");
    let night = source
        .replace(
            "(defn stylesheet () (str base-css market-css atelier-css))",
            r#"(defn stylesheet () (str base-css market-css atelier-css "/*night*/"))"#,
        )
        .replace(
            "(def themes '(\"market\" \"atelier\"))",
            "(def themes '(\"market\" \"atelier\" \"night\"))",
        )
        .replace(
            "(= view \"home\") (home store data)",
            "(= view \"home\") (str (home store data) \"<!-- night -->\")",
        );
    assert!(control(&dir, &format!("LISP/1 PUBLISH 1\n{night}")).starts_with("ok 2"));
    let updated = shopper.get("/s/kiln");
    assert!(updated.body.ends_with("<!-- night -->"));
    assert_ne!(theme_url(&updated), theme_url(&store));
    assert!(shopper.get(theme_url(&updated)).body.ends_with("/*night*/"));
    let retained = shopper.get(theme_url(&store));
    assert_eq!(retained.body, css.body);
    assert_eq!(
        retained.header("cache-control"),
        versioned.header("cache-control")
    );
    assert_eq!(
        shopper
            .get("/s/kiln/theme.css?v=00000000000000000000000000000000")
            .header("cache-control"),
        Some("no-store")
    );
    assert!(
        merchant
            .get("/admin/settings")
            .body
            .contains("value=\"night\"")
    );
    assert!(
        control(
            &dir,
            "LISP/1 PUBLISH 2\n(defn render (v s d) (undefined-fn))"
        )
        .starts_with("error")
    );
    let drops = source.replace("\"market\" \"atelier\"", "\"market\"");
    assert!(control(&dir, &format!("LISP/1 PUBLISH 2\n{drops}")).contains("in use"));
    assert!(control(&dir, "LISP/1 PUBLISH 1\n(def x 1)").contains("stale"));
    assert!(shopper.get("/s/kiln").body.ends_with("<!-- night -->"));
    assert!(control(&dir, "LISP/1 ROLLBACK 2 1").starts_with("ok 3"));
    assert!(!shopper.get("/s/kiln").body.contains("night"));
    assert_eq!(theme_url(&shopper.get("/s/kiln")), theme_url(&store));
    assert!(control(&dir, "LISP/1 PROBE").starts_with("ok {\"ready\":true"));
    let snapshot = control(&dir, "LISP/1 SNAPSHOT test");
    assert!(snapshot.contains("sha256"), "{snapshot}");

    // Everything survives a hard restart.
    drop(app);
    let app = start(&dir, "-", port);
    assert!(merchant.get("/admin/orders").body.contains("Refunded"));
    assert!(merchant.get("/admin").body.contains("release r3"));
    // The newest order (the webhook one) was the one refunded.
    assert!(
        hook.get(&order_url(&fake, &hook_session))
            .body
            .contains("This order was refunded")
    );
    assert!(shopper.get(&order_path).body.contains("Payment received"));

    // The provider's current amounts win over delayed or duplicate webhook bodies.
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    let session = fake.lock().unwrap().sessions[&quiet_session].clone();
    let total = session["amount_total"].as_i64().unwrap();
    let intent = &session["payment_intent"];
    for (i, (status, amount, state, credited)) in [
        ("pending", total, "pending", 0),
        ("failed", total, "failed", 0),
        ("succeeded", 100, "partial", 100),
        ("succeeded", total, "refunded", total),
        ("succeeded", total, "refunded", total),
    ]
    .into_iter()
    .enumerate()
    {
        fake.lock().unwrap().refund_rows = Some(
            json!([{"id":"re_test","currency":"usd","status":status,"payment_intent":intent,"amount":amount}]),
        );
        let kind = if i == 4 {
            "refund.failed"
        } else {
            "charge.refunded"
        };
        let event = json!({"id":format!("evt_refund_{i}"),"type":kind,"data":{"object":{"payment_intent":intent,"amount_refunded":total}}});
        for _ in 0..2 {
            assert_eq!(signed_webhook(&base, &event, WEBHOOK).status, 200);
        }
        let saved: (String, i64, String) = db
            .query_row(
                "SELECT refund_state,refunded_amount,status FROM orders WHERE session=?",
                [&quiet_session],
                |r| r.try_into(),
            )
            .unwrap();
        assert_eq!(
            saved,
            (
                state.into(),
                credited,
                if credited == total {
                    "refunded"
                } else {
                    "paid"
                }
                .into()
            )
        );
    }
    drop(db);
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recovery_reconciles_a_second_store_past_fifty_unfinished_orders() {
    let fake = stripe_double();
    let (dir, port) = setup("backlog", &fake);
    drop(start(&dir, THEME, port));
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    db.execute_batch("
        INSERT INTO merchants VALUES(1,'a','x',0),(2,'b','y',0);
        INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'a','a','market','clay'),(2,'b','b','market','clay');
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<53)
        INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires,session)
        SELECT CASE WHEN n<=50 THEN 1 ELSE 2 END,n,n,'pending',100,0,100,0,
          CASE WHEN n=53 THEN 0 ELSE unixepoch()+1800 END,
          CASE WHEN n<=51 THEN 'cs_test_' || n END FROM ids;
    ").unwrap();
    // The first session is unreachable. The next 49 remain open.
    for n in 2..=51 {
        let id = format!("cs_test_{n}");
        let session = json!({"id":id,"status":"open","amount_total":100,"currency":"usd"});
        fake.lock().unwrap().sessions.insert(id, session);
    }
    pay(&fake, "cs_test_51", None);
    let app = start(&dir, "-", port);
    let status = |id: i64| {
        db.query_row("SELECT status FROM orders WHERE id=?", [id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    wait_for(|| status(51) == "paid" && status(53) == "expired");
    assert_eq!(status(1), "pending");
    assert_eq!(status(52), "pending");
    let report: Value =
        serde_json::from_str(control(&dir, "LISP/1 STATUS").strip_prefix("ok ").unwrap()).unwrap();
    assert_eq!(report["unresolved"]["count"], 1);
    assert_eq!(report["unresolved"]["orders"][0]["order"], 1);
    drop(app);
    drop(db);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn checkout_is_off_without_a_key_and_bad_secrets_are_refused() {
    let fake = stripe_double();
    let (dir, port) = setup("nokey", &fake);
    fs::remove_file(dir.join("stripe.key")).unwrap();
    fs::remove_file(dir.join("stripe-webhook.secret")).unwrap();
    let app = start(&dir, THEME, port);
    let mut m = Browser::new(&app.base);
    m.post(
        "/signup",
        &[
            ("name", "Plain"),
            ("slug", "plain"),
            ("email", "p@example.com"),
            ("password", "plain password 1"),
        ],
    );
    let csrf = m.get("/admin").csrf();
    assert!(m.get("/admin").body.contains("Not configured"));
    m.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Card"),
            ("art", "grid"),
            ("status", "active"),
            ("vid", ""),
            ("vname", ""),
            ("vprice", "3"),
            ("vstock", ""),
        ],
    );
    let page = m.get("/s/plain/p/card");
    let at = page.body.find("name=variant value=").unwrap() + 19;
    let variant: String = page.body[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    m.post(
        "/s/plain/cart/add",
        &[("variant", &variant), ("quantity", "1")],
    );
    let refused = m.post("/s/plain/checkout", &[]);
    assert_eq!(refused.status, 409);
    assert!(refused.body.contains("Checkout isn&#39;t available"));
    assert_eq!(
        Browser::new(&app.base)
            .send("POST", "/webhooks/stripe", "{}", None)
            .status,
        404
    );
    drop(app);

    // A live-mode key is refused at startup.
    fs::write(dir.join("stripe.key"), "sk_live_nope").unwrap();
    fs::set_permissions(dir.join("stripe.key"), fs::Permissions::from_mode(0o600)).unwrap();
    let out = Command::new(BIN)
        .args(["bazaar", "-"])
        .arg(&dir)
        .arg(port.to_string())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("test-mode"));
    // So is a key file other users can read.
    fs::write(dir.join("stripe.key"), "sk_test_double").unwrap();
    fs::set_permissions(dir.join("stripe.key"), fs::Permissions::from_mode(0o644)).unwrap();
    let out = Command::new(BIN)
        .args(["bazaar", "-"])
        .arg(&dir)
        .arg(port.to_string())
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("chmod 600"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mock_payments_run_the_whole_flow_without_stripe() {
    let fake = stripe_double();
    let (dir, port) = setup("mock", &fake);
    for f in ["stripe.key", "stripe-webhook.secret"] {
        fs::remove_file(dir.join(f)).unwrap();
    }
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("bazaar.json")).unwrap()).unwrap();
    let mut settings = settings;
    settings["payments"] = "mock".into();
    settings
        .as_object_mut()
        .unwrap()
        .remove("pending_grace_seconds");
    settings.as_object_mut().unwrap().remove("stripe_api");
    fs::write(dir.join("bazaar.json"), settings.to_string()).unwrap();
    let app = start(&dir, THEME, port);
    let base = app.base.clone();

    let mut m = Browser::new(&base);
    m.post(
        "/signup",
        &[
            ("name", "Mock Shop"),
            ("slug", "mock"),
            ("email", "mock@example.com"),
            ("password", "mock password 123"),
        ],
    );
    assert!(m.get("/admin").body.contains("Mock payments"));
    let csrf = m.get("/admin").csrf();
    m.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Print"),
            ("art", "bloom"),
            ("status", "active"),
            ("vid", ""),
            ("vname", ""),
            ("vprice", "40"),
            ("vstock", "4"),
        ],
    );
    let mut shopper = Browser::new(&base);
    let page = shopper.get("/s/mock/p/print");
    let at = page.body.find("name=variant value=").unwrap() + 19;
    let variant: String = page.body[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    shopper.post(
        "/s/mock/cart/add",
        &[("variant", &variant), ("quantity", "1")],
    );
    let go = shopper.post("/s/mock/checkout", &[]);
    let pay = go.location().to_owned();
    assert!(
        pay.starts_with(&format!("{base}/mock-stripe/pay/cs_test_mock_")),
        "{pay}"
    );
    let pay_path = &pay[base.len()..];

    // A cached cart must follow the customer and the database revision.
    assert!(shopper.get("/s/mock/cart").body.contains("$40.00"));
    assert!(
        !Browser::new(&base)
            .get("/s/mock/cart")
            .body
            .contains("$40.00")
    );
    // A double-click must not reserve stock or start payment twice.
    let duplicate = shopper.post("/s/mock/checkout", &[]);
    assert_eq!(duplicate.status, 409);
    assert!(duplicate.body.contains("/s/mock/cancelled/"));
    // A later addition in a second tab is not in this payment.
    shopper.post(
        "/s/mock/cart/add",
        &[("variant", &variant), ("quantity", "2")],
    );

    assert!(shopper.get("/s/mock/cart").body.contains("$120.00"));
    // Hosted test checkout: clear labelling, validation, decline, success.
    let form = shopper.get(pay_path);
    assert!(
        form.body.contains("Test checkout.") && form.body.contains("Pay $45.00"),
        "{}",
        form.body
    );
    let address = [
        ("email", "ada@example.com"),
        ("name", "Ada"),
        ("line1", "1 Main St"),
        ("city", "Springfield"),
        ("postal", "12345"),
        ("country", "US"),
    ];
    let mut declined = address.to_vec();
    declined.push(("card", "4000 0000 0000 0002"));
    let page = shopper.post(pay_path, &declined);
    assert_eq!(page.status, 422);
    assert!(page.body.contains("declined"));
    let mut wrong = address.to_vec();
    wrong.push(("card", "5555 5555 5555 4444"));
    assert!(
        shopper
            .post(pay_path, &wrong)
            .body
            .contains("4242 4242 4242 4242")
    );
    let mut good = address.to_vec();
    good.push(("card", "4242 4242 4242 4242"));
    let done = shopper.post(pay_path, &good);
    assert_eq!(done.status, 303);
    let order_path = done.location()[base.len()..].to_owned();
    assert!(order_path.starts_with("/s/mock/order/"));
    assert!(shopper.get(&order_path).body.contains("Payment received"));
    assert_eq!(shopper.post(pay_path, &good).status, 410);

    let cart = shopper.get("/s/mock/cart");
    assert!(cart.body.contains("$80.00"), "new items lost on payment");
    // The signed webhook also arrives and is recorded once.
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    wait_for(|| {
        db.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap()
            >= 1
    });

    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM mock_sessions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT stock FROM variants", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    // Refund through the mock API; a second refund attempt is refused upstream.
    let orders = m.get("/admin/orders");
    let at = orders.body.find("href=/admin/orders/").unwrap() + 19;
    let id: String = orders.body[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    assert!(
        m.get(&format!("/admin/orders/{id}"))
            .body
            .contains("ada@example.com")
    );
    let refunded = m.post(
        &format!("/admin/orders/{id}/refund"),
        &[("csrf", &csrf), ("confirm", "1")],
    );
    assert!(refunded.location().ends_with("m=refunded"));
    wait_for(|| {
        db.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap()
            >= 2
    });
    assert!(m.get("/admin/orders").body.contains("Refunded"));

    // The mock API needs its key, like Stripe's.
    let mut anon = Browser::new(&base);
    assert_eq!(
        anon.send(
            "POST",
            "/mock-stripe/v1/refunds",
            "payment_intent=pi_x",
            None
        )
        .status,
        401
    );
    assert_eq!(
        anon.get(&format!(
            "/mock-stripe/v1/checkout/sessions/{}",
            &pay_path[17..]
        ))
        .status,
        401
    );
    let checkout = || {
        let mut buyer = Browser::new(&base);
        buyer.post(
            "/s/mock/cart/add",
            &[("variant", &variant), ("quantity", "1")],
        );
        let url = buyer.post("/s/mock/checkout", &[]).location().to_owned();
        (buyer, url[base.len()..].to_owned())
    };
    let (mut second, second_path) = checkout();
    let paid = second.post(&second_path, &good).location()[base.len()..].to_owned();
    assert!(second.get(&paid).body.contains("Payment received"));
    let (mut third, pending) = checkout();
    let snapshot = control(&dir, "LISP/1 SNAPSHOT paid");
    let data: Value = serde_json::from_str(snapshot.strip_prefix("ok ").unwrap()).unwrap();
    let backup = Path::new(data["path"].as_str().unwrap());
    use sha2::Digest;
    assert_eq!(
        hex::encode(sha2::Sha256::digest(fs::read(backup).unwrap())),
        data["sha256"]
    );
    drop(db);
    drop(app);

    let restored = tempfile::tempdir_in("/tmp").unwrap();
    let root = restored.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(backup, root.join("bazaar.sqlite3")).unwrap();
    for file in ["bazaar.json", "mock-stripe.key", "mock-webhook.secret"] {
        fs::copy(dir.join(file), root.join(file)).unwrap();
    }
    let app = start(root, "-", port);
    assert!(control(root, "LISP/1 PROBE").contains("ready"));
    assert!(
        shopper
            .get(&order_path)
            .body
            .contains("This order was refunded")
    );
    assert!(second.get(&paid).body.contains("Payment received"));
    assert_eq!(second.post(&second_path, &good).status, 410);
    let db = rusqlite::Connection::open(root.join("bazaar.sqlite3")).unwrap();
    let id: i64 = db
        .query_row("SELECT id FROM orders WHERE status='paid'", [], |r| {
            r.get(0)
        })
        .unwrap();
    m.post(
        &format!("/admin/orders/{id}/refund"),
        &[("csrf", &csrf), ("confirm", "1")],
    );
    wait_for(|| second.get(&paid).body.contains("This order was refunded"));
    let receipt = third.post(&pending, &good).location()[base.len()..].to_owned();
    assert!(third.get(&receipt).body.contains("Payment received"));
    let counts: (i64, i64, i64) = db
        .query_row(
            "SELECT stock, (SELECT COUNT(*) FROM mock_sessions),
            (SELECT COUNT(*) FROM mock_refunds) FROM variants",
            [],
            |r| r.try_into(),
        )
        .unwrap();
    assert_eq!(counts, (1, 3, 2));
    db.execute("DELETE FROM mock_refunds", []).unwrap();
    assert!(control(root, "LISP/1 PROBE").starts_with("err"));
    assert!(control(root, "LISP/1 SNAPSHOT incomplete").starts_with("err"));
    drop(db);
    fs::rename(root.join("bazaar.sqlite3"), root.join("old.sqlite3")).unwrap();
    fs::copy(backup, root.join("bazaar.sqlite3")).unwrap();
    assert!(control(root, "LISP/1 PROBE").starts_with("err"));
    assert_eq!(third.get(&pending).status, 500);
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn checkout_rechecks_the_reviewed_items_when_the_total_is_unchanged() {
    let (dir, port) = setup("review", &stripe_double());
    for key in ["stripe.key", "stripe-webhook.secret"] {
        fs::remove_file(dir.join(key)).unwrap();
    }
    fs::write(
        dir.join("bazaar.json"),
        json!({"public_url":format!("http://127.0.0.1:{port}"),"payments":"mock"}).to_string(),
    )
    .unwrap();
    let app = start(&dir, THEME, port);
    let mut merchant = Browser::new(&app.base);
    let mut buyer = Browser::new(&app.base);
    merchant.post(
        "/signup",
        &[
            ("name", "Display"),
            ("slug", "display"),
            ("email", "display@example.org"),
            ("password", "example password 1234"),
        ],
    );
    let csrf = merchant.get("/admin").csrf();
    for title in ["Print", "Frame"] {
        assert_eq!(
            merchant
                .post(
                    "/admin/products/new",
                    &[
                        ("csrf", &csrf),
                        ("title", title),
                        ("art", "grid"),
                        ("status", "active"),
                        ("vid", ""),
                        ("vname", ""),
                        ("vprice", "40"),
                        ("vstock", "1"),
                    ]
                )
                .status,
            303
        );
    }
    let form = |cart: &Page| {
        let (_, tail) = cart
            .body
            .split_once("name=review value=\"")
            .expect("checkout review");
        tail.split_once('"').unwrap().0.to_owned()
    };
    let checkout = "/s/display/checkout";
    let cart = "/s/display/cart";
    let add = "/s/display/cart/add";
    assert_eq!(buyer.post(add, &[("variant", "1")]).status, 303);
    let original = form(&buyer.get(cart));
    assert_eq!(original.len(), 64);
    for invalid in [
        vec![("total", "")],
        vec![("total", "4e3")],
        vec![("total", "-1")],
        vec![("total", "9223372036854775808")],
        vec![("total", "4500"), ("total", "4500")],
        vec![("total", "4500"), ("review", "short")],
        vec![("review", &original)],
        vec![
            ("total", "4500"),
            ("review", &original),
            ("review", &original),
        ],
    ] {
        assert_eq!(buyer.post(checkout, &invalid).status, 422);
    }
    let mut second = buyer.clone();
    assert_eq!(second.post(cart, &[("remove", "1")]).status, 303);
    assert_eq!(second.post(add, &[("variant", "2")]).status, 303);
    let stale = buyer.post(checkout, &[("total", "4500"), ("review", &original)]);
    assert_eq!(stale.status, 409);
    assert!(stale.body.contains("Your cart changed.") && stale.body.contains("Frame"));
    let updated = form(&stale);
    assert_ne!(original, updated);
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM orders"), 0);
    assert_eq!(count("SELECT SUM(stock) FROM variants"), 2);
    assert_eq!(count("SELECT next_order FROM stores"), 1001);
    let product = "/admin/products/2";
    let old = revision(&merchant.get(product));
    let save = |client: &mut Browser, revision: &str, stock: &str| {
        client.post(
            product,
            &[
                ("csrf", &csrf),
                ("revision", revision),
                ("title", "New frame"),
                ("handle", "frame"),
                ("art", "grid"),
                ("status", "active"),
                ("vid", "2"),
                ("vname", ""),
                ("vprice", "40"),
                ("vstock", stock),
            ],
        )
    };
    let go = buyer.post(checkout, &[("total", "4500"), ("review", &updated)]);
    assert_eq!(go.status, 303);
    assert!(
        buyer
            .get(go.location().strip_prefix(&app.base).unwrap())
            .body
            .contains("Frame")
    );
    assert_eq!(count("SELECT variant FROM order_items"), 2);
    assert_eq!(count("SELECT stock FROM variants WHERE id=1"), 1);
    let stock = || count("SELECT stock FROM variants WHERE id=2");
    assert_eq!(stock(), 0);
    // Saving an old form must not put a reserved unit back on sale.
    let conflict = save(&mut merchant, &old, "1");
    assert_eq!(conflict.status, 409);
    assert!(conflict.body.contains("Product or stock changed"));
    let during = revision(&conflict);
    assert_ne!(old, during);
    assert_eq!(stock(), 0);
    let token: String = db
        .query_row("SELECT token FROM orders", [], |r| r.get(0))
        .unwrap();
    let cancel = format!("/s/display/cancelled/{token}");
    assert_eq!(buyer.post(&cancel, &[("confirm", "1")]).status, 303);
    assert_eq!(stock(), 1);
    // The form generated during the hold must not undo the restored unit.
    assert_eq!(save(&mut merchant, &during, "0").status, 409);
    assert_eq!(stock(), 1);
    let retry = buyer.post(checkout, &[("total", "4500"), ("review", &updated)]);
    let paid = buyer.post(
        retry.location().strip_prefix(&app.base).unwrap(),
        &[
            ("email", "buyer@example.org"),
            ("name", "Buyer"),
            ("line1", "1 Main St"),
            ("city", "Springfield"),
            ("postal", "12345"),
            ("country", "US"),
            ("card", "4242 4242 4242 4242"),
        ],
    );
    assert!(
        buyer
            .get(paid.location().strip_prefix(&app.base).unwrap())
            .body
            .contains("Payment received")
    );
    assert_eq!(save(&mut merchant, &old, "1").status, 409);
    assert_eq!(save(&mut merchant, "", "1").status, 409);
    assert_eq!(stock(), 0);
    let fresh = revision(&merchant.get(product));
    let invalid = save(&mut merchant, &fresh, "-1");
    assert_eq!(invalid.status, 422);
    assert_eq!(revision(&invalid), fresh);
    assert_eq!(save(&mut merchant, &fresh, "0").status, 303);
    assert_eq!(save(&mut merchant, &fresh, "1").status, 409);
    assert_eq!(stock(), 0);
    drop(db);
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

fn revision(page: &Page) -> String {
    let (_, tail) = page
        .body
        .split_once("name=revision value=\"")
        .expect("design version");
    tail[..64].to_owned()
}

#[test]
fn store_designs_preview_publish_price_and_restore_in_isolation() {
    let (dir, port) = setup("design", &stripe_double());
    for key in ["stripe.key", "stripe-webhook.secret"] {
        fs::remove_file(dir.join(key)).unwrap();
    }
    fs::write(
        dir.join("bazaar.json"),
        json!({"public_url":format!("http://127.0.0.1:{port}"),"payments":"mock"}).to_string(),
    )
    .unwrap();
    let app = start(&dir, THEME, port);
    let mut m = Browser::new(&app.base);
    let mut other = Browser::new(&app.base);
    let mut shopper = Browser::new(&app.base);
    assert_eq!(shopper.get("/admin/design").location(), "/login");
    for (merchant, slug) in [(&mut m, "linen"), (&mut other, "silk")] {
        merchant.post(
            "/signup",
            &[
                ("slug", slug),
                ("name", slug),
                ("email", &format!("{slug}@example.org")),
                ("password", "example password 1234"),
            ],
        );
    }
    let csrf = m.get("/admin").csrf();
    let created = m.post(
        "/admin/products/new",
        &[
            ("csrf", &csrf),
            ("title", "Scarf <L>"),
            ("art", "grid"),
            ("status", "active"),
            ("vid", ""),
            ("vname", ""),
            ("vprice", "19.99"),
            ("vstock", "2"),
        ],
    );
    assert_eq!(created.status, 303);
    let page = shopper.get("/s/linen/p/scarf-l");
    let variant: String = page
        .body
        .split_once("name=variant value=")
        .unwrap()
        .1
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    shopper.post(
        "/s/linen/cart/add",
        &[("variant", &variant), ("quantity", "2")],
    );
    assert!(shopper.get("/s/linen/cart").body.contains("$44.98"));
    let settings_revision = revision(&m.get("/admin/settings"));
    let edit = m.get("/admin/design");
    assert_eq!(edit.status, 200, "{}", edit.body);
    let rev = revision(&edit);
    let code = r#"
      (defcomponent banner (headline)
        (element p (element strong "Summer <sale>") headline))
      (defcomponent caption (title price available)
        (if available (element mark title) nil))
      (defcollection featured (title price available) (and available (<= price 2000)))
      (defpromotion summer-sale (when (and (>= subtotal 3998) (>= quantity 2)) (discount 15) (free-shipping)))"#;
    let post = |m: &mut Browser, rev: &str, action: &str, code: &str| {
        m.post(
            "/admin/design",
            &[
                ("csrf", &csrf),
                ("revision", rev),
                ("name", "New Linen"),
                ("headline", "Linen & light"),
                ("theme", "atelier"),
                ("accent", "moss"),
                ("action", action),
                ("source", code),
                ("sample", "39.98"),
                ("units", "2"),
            ],
        )
    };
    assert_eq!(
        other
            .post("/admin/design", &[("csrf", &csrf), ("revision", &rev)])
            .status,
        403
    );
    for bad in [
        "(defcomponent banner (headline) (element script headline))",
        "(defcomponent banner (headline) (if true headline (set! x 1)))",
        "(defcomponent banner (headline) (fs/read \"files\"))",
        "(defcomponent banner (headline) (banner headline))",
        "(defpromotion sale (when true (discount 100)))",
        "(defcollection featured (title price available) (>= title 1))",
        "(defmacro banner () true)",
        "(ns core)",
        "(defcomponent banner (headline) \"ok\") (defcomponent banner (headline) nil)",
        "(defcomponent banner (headline) (if true \"ok\"",
    ] {
        let rejected = post(&mut m, &rev, "publish", bad);
        assert_eq!(rejected.status, 422, "{bad}");
        assert_eq!(revision(&rejected), rev);
    }
    let preview = post(&mut m, &rev, "preview", code);
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert!(
        preview.body.contains("15% off · $0.00 shipping"),
        "{}",
        preview.body
    );
    assert!(
        preview
            .body
            .contains("<strong>Summer &lt;sale&gt;</strong>")
    );
    assert!(!shopper.get("/s/linen").body.contains("Summer"));
    assert_eq!(post(&mut m, &rev, "publish", code).status, 303);
    assert_eq!(post(&mut m, &rev, "publish", "").status, 409);
    let stale = m.post(
        "/admin/settings",
        &[
            ("csrf", &csrf),
            ("revision", &settings_revision),
            ("name", "Outdated"),
            ("headline", "Stale"),
            ("theme", "market"),
            ("accent", "ink"),
            ("free_over", "0"),
            ("shipping", "0"),
        ],
    );
    assert_eq!(stale.status, 409);
    assert_eq!(other.get("/admin/design?restore=1").status, 404);
    assert!(!shopper.get("/s/silk").body.contains("Summer"));
    let live = shopper.get("/s/linen").body;
    for expected in [
        "New Linen",
        "theme-atelier accent-moss",
        "<strong>Summer &lt;sale&gt;</strong>Linen &amp; light",
        "<mark>Scarf &lt;L&gt;</mark>",
        "<h2>Featured</h2>",
    ] {
        assert!(live.contains(expected), "{live}");
    }
    assert!(!live.contains("csrf"));
    assert_eq!(
        shopper
            .post("/s/linen/checkout", &[("total", "4498")])
            .status,
        409
    );
    let cart = shopper.get("/s/linen/cart").body;
    assert!(
        cart.contains("Promotion saved $5.98") && cart.contains("$34.00"),
        "{cart}"
    );
    let go = shopper.post("/s/linen/checkout", &[("total", "3400")]);
    let pay = go.location().strip_prefix(&app.base).unwrap();
    assert!(shopper.get(pay).body.contains("Pay $34.00"));
    drop(app);
    let app = start(&dir, "-", port);
    assert!(shopper.get("/s/linen").body.contains("Summer"));
    let original = m.get("/admin/design?restore=0");
    assert!(original.body.contains("value=\"linen\""));
    let restored = m.post(
        "/admin/design",
        &[
            ("csrf", &csrf),
            ("revision", &revision(&original)),
            ("name", "linen"),
            ("headline", "Small-batch goods, made with care."),
            ("theme", "market"),
            ("accent", "ink"),
            ("source", lisp_rs::merchant::STARTER),
            ("action", "publish"),
        ],
    );
    assert_eq!(restored.status, 303);
    assert!(!shopper.get("/s/linen").body.contains("Summer"));
    assert!(m.get("/admin/design").body.contains("Design · v2"));
    // Changing the rule can't reprice the already reserved checkout.
    let done = shopper.post(
        pay,
        &[
            ("email", "buyer@example.org"),
            ("name", "Buyer"),
            ("line1", "1 Main St"),
            ("city", "Springfield"),
            ("postal", "12345"),
            ("country", "US"),
            ("card", "4242 4242 4242 4242"),
        ],
    );
    let receipt = shopper.get(done.location().strip_prefix(&app.base).unwrap());
    assert!(
        receipt.body.contains("Payment received")
            && receipt.body.contains("$34.00")
            && receipt.body.contains("Promotion saved $5.98"),
        "{}",
        receipt.body
    );
    assert!(
        m.get("/admin/orders/1")
            .body
            .contains("Promotion saved $5.98")
    );
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn full_catalog_features_before_pagination_and_keeps_products_reachable() {
    let (dir, port) = setup("catalog-pages", &stripe_double());
    let app = start(&dir, THEME, port);
    let mut merchant = Browser::new(&app.base);
    merchant.post(
        "/signup",
        &[
            ("name", "Full"),
            ("slug", "full"),
            ("email", "catalog@example.com"),
            ("password", "example password 123"),
        ],
    );
    let csrf = merchant.get("/admin").csrf();
    let edit = merchant.get("/admin/design");
    let design=merchant.post("/admin/design",&[("csrf",&csrf),("revision",&revision(&edit)),
        ("name","Full"),("headline","All items"),("theme","atelier"),("accent","ink"),
        ("source","(defcollection featured (title price available) (< price 2)) (defcomponent caption (title price available) (element p title))"),
        ("action","publish")]);
    assert_eq!(design.status, 303);
    drop(app);
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    // Stress the character escaping and the per-product variant limit.
    db.execute_batch("BEGIN").unwrap();
    for i in 1..=200 {
        db.execute(
            "INSERT INTO products(id,store,handle,title,description,art,status,created)
          VALUES(?,1,?,?,?,'grid','active',?)",
            rusqlite::params![i, format!("item-{i}"), "&".repeat(80), "<".repeat(1000), i],
        )
        .unwrap();
        for position in 0..12 {
            db.execute(
                "INSERT INTO variants(product,position,name,price) VALUES(?,?,?,?)",
                rusqlite::params![i, position, format!("option {position}"), i],
            )
            .unwrap();
        }
    }
    db.execute_batch("COMMIT").unwrap();
    drop(db);
    let app = start(&dir, "-", port);
    let mut shopper = Browser::new(&app.base);
    let mut catalog = String::new();
    for n in 1..=13 {
        let page = shopper.get(&format!("/s/full?page={n}"));
        assert_eq!(page.status, 200, "page {n}");
        if n == 1 {
            assert!(page.body.contains("<h2>Featured</h2>"));
            assert!(page.body.contains("/p/item-1\""));
        }
        assert_eq!(page.body.contains("Next →"), n < 13);
        assert_eq!(page.body.contains("← Previous"), n > 1);
        catalog += &page.body;
    }
    for i in 1..=200 {
        assert_eq!(catalog.matches(&format!("/p/item-{i}\"")).count(), 1);
    }
    assert_eq!(merchant.get("/admin/design").status, 200);
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_discovery_limits_visibility_and_remembers_saved_pieces() {
    let (dir, port) = setup("discover", &stripe_double());
    let app = start(&dir, THEME, port);
    let mut owner = Browser::new(&app.base);
    let mut shopper = Browser::new(&app.base);
    let mut other = Browser::new(&app.base);
    owner.post(
        "/signup",
        &[
            ("name", "Fieldwork"),
            ("slug", "fieldwork"),
            ("email", "potter@example.org"),
            ("password", "local test account 123"),
        ],
    );
    let csrf = owner.get("/admin").csrf();
    for (title, price, stock, state) in [
        ("Speckled Mug", "18", "2", "active"),
        ("Bud Vase", "32", "0", "active"),
        ("Serving Bowl", "64", "2", "active"),
        ("Test Draft", "2", "2", "draft"),
    ] {
        let response = owner.post(
            "/admin/products/new",
            &[
                ("csrf", &csrf),
                ("title", title),
                ("art", "sun"),
                ("description", "Fired in small batches"),
                ("status", state),
                ("vid", ""),
                ("vname", ""),
                ("vprice", price),
                ("vstock", stock),
            ],
        );
        assert_eq!(response.status, 303);
    }
    let get = |s: &mut Browser, q: &str| s.get(&format!("/s/fieldwork?{q}")).body;
    let home = get(&mut shopper, "");
    assert!(home.contains("3 items") && home.contains("/assets/fieldwork.webp"));
    assert_eq!(get(&mut other, ""), home);
    let item = "/s/fieldwork/p/speckled-mug";
    assert!(other.get(item).body.contains("$18"));
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    db.execute("UPDATE variants SET price=1900,stock=0 WHERE product=1", [])
        .unwrap();
    assert!(other.get(item).body.contains("$19"));
    assert_ne!(get(&mut other, ""), home);
    db.execute("UPDATE variants SET price=1800,stock=2 WHERE product=1", [])
        .unwrap();
    assert_eq!(get(&mut other, ""), home);
    drop(db);
    let all = get(&mut shopper, "q=FIRED&sort=low");
    assert!(all.find("/p/speckled-mug").unwrap() < all.find("/p/bud-vase").unwrap());
    assert!(all.find("/p/bud-vase").unwrap() < all.find("/p/serving-bowl").unwrap());
    assert!(!all.contains("/p/test-draft"));
    let ware = get(&mut shopper, "category=tableware&sort=high");
    assert!(ware.find("/p/speckled-mug").unwrap() > ware.find("/p/serving-bowl").unwrap());
    assert!(!ware.contains("/p/bud-vase"));
    assert!(!get(&mut shopper, "category=available").contains("/p/bud-vase"));
    let invalid = get(&mut shopper, "q=%22%3E%3Cscript%3E");
    assert!(
        invalid.contains("No matches")
            && invalid.contains("&lt;script&gt;")
            && !invalid.contains("<script>")
    );
    let save = "/s/fieldwork/save/speckled-mug?q=mug&sort=low";
    assert_eq!(
        shopper
            .send("POST", save, "save=1", Some("https://elsewhere.invalid"))
            .status,
        403
    );
    assert_eq!(
        shopper
            .post("/s/fieldwork/save/test-draft", &[("save", "1")])
            .status,
        404
    );
    let stored = shopper.post(save, &[("save", "1")]);
    assert_eq!(
        stored.location(),
        "/s/fieldwork?q=mug&sort=low&page=1#collection"
    );
    assert!(stored.header("set-cookie").unwrap().contains("HttpOnly"));
    assert_ne!(get(&mut shopper, ""), home);
    assert_eq!(get(&mut other, ""), home);
    assert!(get(&mut shopper, "view=saved").contains("/p/speckled-mug"));
    assert!(!get(&mut other, "view=saved").contains("/p/speckled-mug"));
    assert_eq!(
        shopper
            .post(save, &[("save", "0"), ("return", "product")])
            .location(),
        "/s/fieldwork/p/speckled-mug"
    );
    assert!(!get(&mut shopper, "view=saved").contains("/p/speckled-mug"));
    assert_eq!(
        shopper
            .post("/s/fieldwork/cart/add", &[("variant", "1")])
            .status,
        303
    );
    assert!(get(&mut shopper, "").contains("class=badge>1"));
    assert_eq!(get(&mut other, ""), home);
    assert_eq!(
        shopper.post("/s/fieldwork/cart", &[("q1", "2")]).status,
        303
    );
    assert!(get(&mut shopper, "").contains("class=badge>2"));
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn classic_shopping_survives_a_live_release_and_restart() {
    let fake = stripe_double();
    let (dir, port) = setup("classic", &fake);
    let app = start(&dir, THEME, port);
    let mut shopper = Browser::new(&app.base);
    let mut guest = Browser::new(&app.base);
    let home = shopper.get("/classic");
    assert_eq!(home.status, 200);
    assert!(home.body.contains("Friday, April 7, 2000"));
    assert!(home.body.contains("Always Two There Are"));
    assert!(shopper.cookies.is_empty());
    let results = shopper.get("/classic/search");
    assert_eq!(results.body.matches("loading=eager").count(), 5);
    assert_eq!(results.body.matches("loading=lazy").count(), 29);
    let mut bidder = Browser::new(&app.base);
    assert_eq!(bidder.post("/classic/bid", &[("id", "poster")]).status, 303);
    assert!(bidder.get("/classic/item/poster").body.contains("$13.50"));
    for path in [
        "/classic/search?dept=Electronics&q=camera",
        "/classic/item/camera",
        "/classic/item/camera?dept=Music",
    ] {
        let page = shopper.get(path);
        assert_eq!(page.body.matches("aria-current=").count(), 1);
        assert!(page.body.contains("dept=Electronics' aria-current='page'"));
        assert!(page.body.contains("/classic/camera.jpg"));
    }
    assert_eq!(shopper.get("/classic/missing.jpg").status, 404);
    let toys = shopper.get("/classic/search?dept=Toys");
    assert!(toys.body.contains("/classic/item/force?dept=Toys"));
    assert!(
        shopper
            .get("/classic/item/force?dept=Toys")
            .body
            .contains("dept=Toys' aria-current='page'")
    );
    let results = shopper.get("/classic/search?dept=Books&q=Star+Wars");
    assert!(results.body.contains("/classic/item/novel"));
    assert!(!results.body.contains("/classic/item/force"));
    let escaped = shopper.get("/classic/search?q=%27%3E%3Cscript%3E");
    assert!(!escaped.body.contains("<script>"));
    assert!(escaped.body.contains("&lt;script&gt;"));
    assert_eq!(shopper.get("/classic/item/missing").status, 404);
    assert_eq!(
        shopper
            .send("POST", "/classic/add", "id=hearts", None)
            .status,
        403
    );
    assert_eq!(
        shopper.post("/classic/add", &[("id", "poster")]).status,
        404
    );
    assert_eq!(
        shopper
            .post("/classic/add", &[("id", "hearts"), ("price", "1")])
            .location(),
        "/classic/cart"
    );
    assert_eq!(
        shopper
            .post("/classic/quantity", &[("id", "hearts"), ("quantity", "-2")])
            .status,
        400
    );
    assert!(
        shopper
            .get("/classic/cart")
            .body
            .contains("Hearts in Atlantis")
    );
    assert!(
        !bidder
            .get("/classic/cart")
            .body
            .contains("Hearts in Atlantis")
    );
    // Equal revision, different state. A cache keyed only by revision leaks the bid.
    assert!(shopper.get("/classic/item/poster").body.contains("$12.50"));
    assert!(bidder.get("/classic/item/poster").body.contains("$13.50"));
    let db = rusqlite::Connection::open(dir.join("bazaar.sqlite3")).unwrap();
    assert_eq!(db.execute("UPDATE classic_sessions SET expires=0 WHERE json_extract(data, '$.bids.poster') IS NOT NULL", []).unwrap(), 1);
    drop(db);
    assert!(bidder.get("/classic/item/poster").body.contains("$12.50"));
    assert!(shopper.get("/classic/checkout").body.contains("$14.00"));
    assert!(guest.get("/classic/cart").body.contains("is empty"));

    let theme = fs::read_to_string(THEME).unwrap();
    let release = format!(
        r#"LISP/1 PUBLISH 1
        {theme}
        (ns classic)
        (defn home (data) "New shop window")
        (defn tab (active key label) (str "Live tab " label))"#
    );
    assert!(control(&dir, &release).starts_with("ok 2"));
    let home = guest.get("/classic").body;
    assert!(home.contains("New shop window"));
    assert!(home.contains("Live tab Electronics"));
    assert!(
        guest
            .get("/classic/search?q=camera")
            .body
            .contains("Live tab Electronics")
    );
    assert!(shopper.get("/classic").body.contains("New shop window"));
    assert!(
        shopper
            .get("/classic/cart")
            .body
            .contains("Hearts in Atlantis")
    );
    assert!(control(&dir, "LISP/1 ROLLBACK 2 1").starts_with("ok 3"));
    assert!(
        shopper
            .get("/classic")
            .body
            .contains("Always Two There Are")
    );
    assert!(!guest.get("/classic").body.contains("Live tab Electronics"));
    assert!(
        !guest
            .get("/classic/search?q=camera")
            .body
            .contains("Live tab Electronics")
    );
    shopper.post("/classic/quantity", &[("id", "hearts"), ("quantity", "2")]);
    assert_eq!(
        shopper.post("/classic/place", &[("revision", "1")]).status,
        409
    );
    assert!(shopper.get("/classic/checkout").body.contains("$28.00"));
    let receipt = shopper.post("/classic/place", &[("revision", "2")]);
    assert_eq!(receipt.location(), "/classic/order/1003");
    assert_eq!(
        shopper.post("/classic/place", &[("revision", "2")]).status,
        409
    );
    assert_eq!(guest.get(receipt.location()).status, 404);
    assert!(shopper.get("/classic/cart").body.contains("is empty"));
    shopper.post("/classic/save", &[("id", "pika")]);
    shopper.post("/classic/bid", &[("id", "poster")]);
    shopper.post("/classic/rate", &[("id", "hearts"), ("stars", "4")]);
    drop(app);
    let app = start(&dir, "-", port);
    assert!(
        shopper
            .get("/classic/account")
            .body
            .contains(receipt.location())
    );
    assert!(shopper.get(receipt.location()).body.contains("$28.00"));
    assert!(shopper.get("/classic/wish").body.contains("Pikachu"));
    assert!(shopper.get("/classic/item/poster").body.contains("$13.50"));
    assert!(
        shopper
            .get("/classic/community")
            .body
            .contains("Your rating: 4/5")
    );
    assert!(guest.get("/classic/item/poster").body.contains("$12.50"));
    let status: Value =
        serde_json::from_str(control(&dir, "LISP/1 STATUS").strip_prefix("ok ").unwrap()).unwrap();
    assert_eq!(status["paid_orders"], 0);
    drop(app);
    fs::remove_dir_all(dir).unwrap();
}
