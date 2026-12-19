//! Optional local worker behind a private socket pair. The executable is
//! selected by the operator. A missing worker never switches compilers.
use super::storage::checksum;
use super::{Image, Json, Result, Value, classic, json};
use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const MAX: usize = 4 * 1024 * 1024;

// Keep one immutable binary across publications, snapshots and worker restarts.
static PIN: OnceLock<String> = OnceLock::new();

struct Worker {
    child: Child,
    io: UnixStream,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn exchange(&mut self, request: &str) -> Result<String> {
        fail_if!(request.len() >= MAX, "renderer request too large");
        let end = Instant::now() + Duration::from_secs(3);
        let remaining = || end.saturating_duration_since(Instant::now());
        for mut bytes in [request.as_bytes(), b"\n"] {
            while !bytes.is_empty() {
                self.io.set_write_timeout(Some(remaining()))?;
                let n = self.io.write(bytes)?;
                fail_if!(n == 0, "renderer closed");
                bytes = &bytes[n..];
            }
        }
        let mut response = Vec::new();
        let mut buf = [0; 16384];
        loop {
            self.io.set_read_timeout(Some(remaining()))?;
            let n = self.io.read(&mut buf)?;
            fail_if!(n == 0 || response.len() + n > MAX, "renderer closed or sent an oversized response");
            response.extend_from_slice(&buf[..n]);
            if let Some(end) = buf[..n].iter().position(|b| *b == b'\n') {
                fail_if!(end != n - 1, "unexpected bytes after renderer response");
                return Ok(String::from_utf8(response)?);
            }
        }
    }
}

pub(super) struct Renderer {
    path: PathBuf,
    release: String,
    expected: Json,
    worker: Option<Worker>,
    sequence: i64,
    rendered: u64,
    merchant_views: u64,
    merchant_checks: u64,
    cart_checks: u64,
    checkout_checks: u64,
    start_checks: u64,
    payment_checks: u64,
    search_batches: u64,
    search_requests: u64,
    classic_views: u64,
    classic_changes: u64,
    restarts: u64,
    digest: String,
}

impl Renderer {
    pub fn configure(
        path: PathBuf,
        image: &Image,
        source: &str,
        version: i64,
        css: &str,
        design: &str,
        expected: Json,
    ) -> Result<Self> {
        fail_if!(!path.is_absolute(), "LISP_RATTLE_RENDERER needs an absolute executable path");
        let mut bindings = std::collections::BTreeMap::new();
        for key in [
            "assets/hero",
            "assets/wares",
            "classic/photos",
            "classic/css-url",
            "classic/art-url",
            "classic/bookhead",
            "classic/header",
            "classic/browse",
            "classic/feature",
            "classic/news",
        ] {
            bindings.insert(key.to_owned(), image.lookup(key).ok_or("missing renderer asset")?.clone());
        }
        let release = Value::list(vec![
            Value::int(version),
            Value::string(source),
            Value::string(classic::SOURCE),
            Value::object(bindings),
            Value::string(css),
            Value::string(design),
            Value::string(classic::ITEMS),
        ])
        .to_json()?;
        fail_if!(!path.is_file(), "expected a regular renderer executable");
        let digest = checksum(&path)?;
        fail_if!(*PIN.get_or_init(|| digest.clone()) != digest, "renderer executable changed, restart the host");
        let mut renderer = Self {
            digest,
            path,
            release,
            expected,
            worker: None,
            sequence: 0,
            rendered: 0,
            merchant_views: 0,
            merchant_checks: 0,
            cart_checks: 0,
            checkout_checks: 0,
            start_checks: 0,
            payment_checks: 0,
            search_batches: 0,
            search_requests: 0,
            classic_views: 0,
            classic_changes: 0,
            restarts: 0,
        };
        renderer.start()?;
        Ok(renderer)
    }

    fn start(&mut self) -> Result<()> {
        let (local, peer) = UnixStream::pair()?;
        let child = Command::new(&self.path)
            .arg("renderer")
            .env_clear()
            .current_dir("/")
            .stdin(OwnedFd::from(peer.try_clone()?))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null())
            .spawn()?;
        let mut worker = Worker { child, io: local };
        let ready: Json = serde_json::from_str(&worker.exchange(&self.release)?)?;
        fail_if!(ready != self.expected, "renderer release mismatch");
        self.worker = Some(worker);
        Ok(())
    }

    fn call<T>(&mut self, payload: &str, decode: impl FnOnce(&str) -> Result<T>) -> Result<T> {
        self.sequence = self.sequence.checked_add(1).ok_or("renderer sequence exhausted")?;
        let prefix = format!("[{},", self.sequence);
        let request = format!("{prefix}{payload}]");
        fail_if!(request.len() >= MAX, "renderer request too large");
        // Retry a broken transport once with identical inputs. On a wrong
        // sequence or invalid result, discard the worker and fail this request.
        let mut worker = self.worker.take();
        let response = match worker.as_mut().map(|w| w.exchange(&request)) {
            Some(Ok(response)) => response,
            _ => {
                drop(worker);
                fail_if!(checksum(&self.path)? != self.digest, "renderer executable changed during a release");
                self.start()?;
                self.restarts = self.restarts.saturating_add(1);
                worker = self.worker.take();
                worker.as_mut().ok_or("renderer did not start")?.exchange(&request)?
            }
        };
        let body = response
            .trim_end()
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(']'))
            .ok_or("renderer response sequence mismatch")?;
        let result = decode(body)?;
        self.worker = worker;
        Ok(result)
    }

    pub fn probe(&mut self) -> Result<()> {
        self.call(r#"["probe",[]]"#, |body| {
            fail_if!(body != r#""ready""#, "renderer not ready");
            Ok(())
        })?;
        self.compare(r#"["cart/add",[[[3,98]],[[3,2]]]]"#, &json!([[3, 99]]))?;
        self.compare(r#"["cart/edit",[[[3,2],[4,1]],[[3,0],[4,5]]]]"#, &json!([[4, 5]]))?;
        self.compare(r#"["cart/retain",[[[3,4],[5,2]],[[3,0],[5,8]]]]"#, &json!([[5, 2]]))?;
        self.compare(r#"["cart/paid",[[[3,4],[5,2]],[[3,2],[5,2]]]]"#, &json!([[3, 2]]))?;
        self.compare(
            r#"["merchant/checkout",[null,{"id":0,"shipping":20},[[3,40,2,2],[4,1,1,null]],101]]"#,
            &json!([81, 0, 20, [40, 1], ["reserve", [[3, 2], [4, 0]]]]),
        )?;
        self.compare(
            r#"["merchant/checkout",[null,{"id":0},[[3,40,2,1]],80]]"#,
            &json!([80, 0, 0, [40], ["short", 3]]),
        )?;
        self.compare(
            r#"["payment/start",[101,{"status":"open","payment":"unpaid","amount":101,"usd":true,"intent":false}]]"#,
            &json!(["attach", 101]),
        )?;
        // Exercise both settlement entry points without recording synthetic decisions
        // as shopper activity or contacting a provider.
        self.compare(
            r#"["payment/session",[101,{"status":"complete","payment":"paid","amount":101,"usd":true,"intent":true}]]"#,
            &json!(["paid", 101]),
        )?;
        self.compare(
            r#"["payment/refunds",[101,{"rows":[{"status":"succeeded","amount":40},{"status":"pending","amount":61}]}]]"#,
            &json!(["pending",40]),
        )
    }

    fn compare(&mut self, request: &str, expected: &Json) -> Result<()> {
        self.call(request, |body| {
            fail_if!(serde_json::from_str::<Json>(body)? != *expected, "worker calculation mismatch");
            Ok(())
        })
    }

    pub fn verify_cart(
        &mut self,
        action: &str,
        before: &[super::cart::Row],
        items: &[super::cart::Row],
        expected: &[super::cart::Row],
    ) -> Result<()> {
        self.compare(&serde_json::to_string(&(action, (before, items)))?, &json!(expected))?;
        self.cart_checks = self.cart_checks.saturating_add(1);
        Ok(())
    }

    pub fn verify_checkout(&mut self, request: &str, expected: &Json) -> Result<()> {
        self.verify(request, expected)?;
        self.checkout_checks = self.checkout_checks.saturating_add(1);
        Ok(())
    }

    pub fn verify_start(&mut self, request: &str, expected: &Json) -> Result<()> {
        self.compare(request, expected)?;
        self.start_checks = self.start_checks.saturating_add(1);
        Ok(())
    }

    pub fn verify_payment(&mut self, request: &str, expected: &Json) -> Result<()> {
        self.compare(request, expected)?;
        self.payment_checks = self.payment_checks.saturating_add(1);
        Ok(())
    }

    pub fn verify(&mut self, request: &str, expected: &Json) -> Result<()> {
        self.compare(request, expected)?;
        self.merchant_checks = self.merchant_checks.saturating_add(1);
        Ok(())
    }

    pub fn render(&mut self, request: &str, merchant: bool) -> Result<String> {
        let html = self.call(request, |body| {
            let html: String = serde_json::from_str(body)?;
            fail_if!(html.len() > 2 * 1024 * 1024, "rendered page too large");
            Ok(html)
        })?;
        self.rendered = self.rendered.saturating_add(1);
        if merchant {
            self.merchant_views = self.merchant_views.saturating_add(1);
        }
        Ok(html)
    }

    pub fn classic(
        &mut self,
        change: bool,
        parts: &[&str],
        fields: &[(String, String)],
        state: &Value,
    ) -> Result<classic::Outcome> {
        let name = if change { "classic/change" } else { "classic/view" };
        let request = format!(
            r#"["{name}",[{},{},{}]]"#,
            serde_json::to_string(parts)?,
            serde_json::to_string(fields)?,
            state.to_json()?
        );
        let result =
            self.call(&request, |body| classic::decode(&Value::from_json(body)?, change, parts, fields, state))?;
        match &result {
            classic::Outcome::Page(_) => {
                self.rendered = self.rendered.saturating_add(1);
                self.classic_views = self.classic_views.saturating_add(1);
            }
            classic::Outcome::Update(..) => self.classic_changes = self.classic_changes.saturating_add(1),
            classic::Outcome::Problem(_) => {}
        }
        Ok(result)
    }

    pub fn searches(&mut self, inputs: &[classic::SearchInput]) -> Result<Vec<super::Resp>> {
        if let Some(pages) = self.search_group(inputs)? {
            return Ok(pages);
        }
        let (left, right) = inputs.split_at(inputs.len() / 2);
        let mut pages = self.searches(left)?;
        pages.extend(self.searches(right)?);
        Ok(pages)
    }

    fn search_group(&mut self, inputs: &[classic::SearchInput]) -> Result<Option<Vec<super::Resp>>> {
        let request = serde_json::to_string(&("classic/search", inputs))?;
        // Reserve room for the sequence envelope and decoder value budget.
        if request.len() > MAX - 8192 {
            if inputs.len() == 1 {
                return Ok(Some(vec![super::Resp::failed("classic search", &"oversized session")]));
            }
            return Ok(None);
        }
        let result = self.call(&request, |body| {
            // A large theme may exceed the frame limit across several pages.
            if body == "null" && inputs.len() > 1 {
                return Ok(None);
            }
            let rows: Vec<(usize, u16, String)> = serde_json::from_str(body).map_err(|_| "invalid search reply")?;
            fail_if!(rows.len() != inputs.len(), "missing search result");
            let mut pages = Vec::with_capacity(rows.len());
            for (input, (slot, code, text)) in inputs.iter().zip(rows) {
                fail_if!(input.0 != slot, "search result out of order");
                pages.push(classic::search_response(code, text)?);
            }
            Ok(Some(pages))
        })?;
        let Some(pages) = result else { return Ok(None) };
        self.search_batches = self.search_batches.saturating_add(1);
        self.search_requests = self.search_requests.saturating_add(inputs.len() as u64);
        let success = pages.iter().filter(|p| p.status == 200).count() as u64;
        self.classic_views = self.classic_views.saturating_add(success);
        self.rendered = self.rendered.saturating_add(success);
        Ok(Some(pages))
    }

    pub fn status(&self) -> Json {
        json!({"mode":"process","pid":self.worker.as_ref().map(|w| w.child.id()),
               "search_batches":self.search_batches,"search_requests":self.search_requests,
               "start_checks":self.start_checks,"checkout_checks":self.checkout_checks,"cart_checks":self.cart_checks,"payment_checks":self.payment_checks,"merchant_views":self.merchant_views,"merchant_checks":self.merchant_checks,
               "classic_views":self.classic_views,"classic_changes":self.classic_changes,
               "renders":self.rendered,"restarts":self.restarts,"sha256":self.digest})
    }
}
