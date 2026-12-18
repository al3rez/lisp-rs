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
            if buf[..n].contains(&b'\n') {
                fail_if!(buf[n - 1] != b'\n', "unexpected bytes after renderer response");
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
    rendered: u64,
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
            rendered: 0,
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

    fn call(&mut self, payload: &str) -> Result<String> {
        // Worker calls compute pure results. Only the host commits changes
        // once, after a valid response, even when the connection is retried.
        if let Some(worker) = self.worker.as_mut() {
            if let Ok(response) = worker.exchange(payload) {
                return Ok(response);
            }
            self.worker = None;
        }
        fail_if!(checksum(&self.path)? != self.digest, "renderer executable changed during a release");
        self.start()?;
        self.restarts = self.restarts.saturating_add(1);
        let mut worker = self.worker.take().ok_or("renderer did not start")?;
        let response = worker.exchange(payload)?;
        self.worker = Some(worker);
        Ok(response)
    }

    pub fn probe(&mut self) -> Result<()> {
        fail_if!(self.call(r#"["probe",[]]"#)?.trim() != r#""ready""#, "renderer not ready");
        Ok(())
    }

    pub fn render(&mut self, name: &str, args: &[Value]) -> Result<String> {
        let request = Value::list(vec![Value::string(name), Value::list(args.to_vec())]).to_json()?;
        let html: String = serde_json::from_str(&self.call(&request)?)?;
        fail_if!(html.len() > 2 * 1024 * 1024, "rendered page too large");
        self.rendered = self.rendered.saturating_add(1);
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
        let reply = Value::from_json(&self.call(&request)?)?;
        let result = classic::decode(&reply, change, state)?;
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

    pub fn status(&self) -> Json {
        json!({"mode":"process","pid":self.worker.as_ref().map(|w| w.child.id()),
               "classic_views":self.classic_views,"classic_changes":self.classic_changes,
               "renders":self.rendered,"restarts":self.restarts,"sha256":self.digest})
    }
}
