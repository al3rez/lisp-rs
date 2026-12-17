//! All listeners stay local. I/O workers hand bounded, owned messages to a
//! single image owner. No Lisp object, connection or transaction crosses tasks.
use super::app::{self, App};
use super::metrics::Metrics;
use super::tailnet::Tailnet;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use lisp_rs::{Image, Interrupt, Value};
use std::{
    convert::Infallible,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixStream,
    },
    path::Path,
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};

const MAX_CONTROL: u64 = 1024 * 1024 + 128;
const MAX_BODY: usize = 128 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(8);
type HttpResponse = Response<Full<Bytes>>;
pub enum Access {
    Demo,
    Key(String),
    Tailnet(Tailnet),
}
pub enum Mode {
    Demo(Image),
    App(Box<App>),
}
pub struct Http {
    pub method: String,
    pub path: String,
    pub body: String,
}
pub struct Reply {
    pub status: u16,
    editor: bool,
    mime: &'static str,
    body: String,
}

impl Reply {
    pub fn text(status: u16, body: &str) -> Self {
        Self {
            status,
            editor: false,
            mime: "text/plain; charset=utf-8",
            body: body.into(),
        }
    }
    pub fn decode(value: Value) -> Result<Self, String> {
        let Some([status, kind, body]) = value.as_list() else {
            return Err("expected (status type body)".into());
        };
        let status = status
            .as_int()
            .filter(|s| matches!(*s, 200 | 201 | 400 | 403 | 404 | 409 | 422 | 500 | 503))
            .ok_or("invalid response status")? as u16;
        let (mime, body) = match kind.as_str() {
            Some("json") => ("application/json", body.to_json()?),
            Some("css") => (
                "text/css; charset=utf-8",
                body.as_str().ok_or("expected CSS")?.into(),
            ),
            Some("javascript") => (
                "text/javascript; charset=utf-8",
                body.as_str().ok_or("expected JavaScript")?.into(),
            ),
            Some("html" | "editor") => (
                "text/html; charset=utf-8",
                body.as_str().ok_or("expected HTML string")?.into(),
            ),
            Some("text") => (
                "text/plain; charset=utf-8",
                body.as_str().ok_or("expected text string")?.into(),
            ),
            _ => return Err("invalid response type".into()),
        };
        if body.len() > 1024 * 1024 {
            return Err("response too large".into());
        }
        Ok(Self {
            status,
            mime,
            body,
            editor: kind.as_str() == Some("editor"),
        })
    }
    fn response(self) -> HttpResponse {
        let policy = if self.editor {
            "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        } else {
            "default-src 'none'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        };
        Response::builder()
            .status(self.status)
            .header("content-type", self.mime)
            .header("cache-control", "no-store")
            .header("x-content-type-options", "nosniff")
            .header("content-security-policy", policy)
            .header("referrer-policy", "no-referrer")
            .body(Full::new(Bytes::from(self.body)))
            .unwrap()
    }
}

enum Job {
    Control(String, oneshot::Sender<Result<String, String>>),
    Request(Http, oneshot::Sender<Reply>),
}
#[derive(Clone)]
struct Queue {
    sender: mpsc::Sender<Job>,
    metrics: Arc<Metrics>,
}

impl Queue {
    fn push(&self, job: Job) -> bool {
        if self.sender.try_send(job).is_err() {
            self.metrics.queue_full.inc();
            return false;
        }
        true
    }
}

impl Mode {
    fn dispatch(&mut self, job: Job, metrics: &Metrics) {
        match job {
            Job::Control(source, tx) if !tx.is_closed() => {
                let result = match self {
                    Self::Demo(image) => image
                        .eval("<socket>", &source)
                        .map(|x| x.to_string())
                        .map_err(|e| e.to_string()),
                    Self::App(app) => app.control(&source, metrics).map_err(|e| e.to_string()),
                };
                let _ = tx.send(result);
            }
            Job::Request(request, tx) if !tx.is_closed() => {
                let reply = match self {
                    Self::Demo(image) => {
                        match image.call("user/handle", &[Value::string(&request.path)]) {
                            Ok(v) => Reply::text(
                                200,
                                &v.as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| v.to_string()),
                            ),
                            Err(e) => {
                                eprintln!("{e}");
                                Reply::text(500, "handler failed")
                            }
                        }
                    }
                    Self::App(app) => app.handle(request, metrics),
                };
                let _ = tx.send(reply);
            }
            _ => {}
        }
    }
}

pub fn serve(mode: Mode, path: &Path, port: u16, access: Access) -> io::Result<()> {
    app::private_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    // App owns the exclusive directory lock. Recover a stale socket after SIGKILL.
    if matches!(mode, Mode::App(_))
        && let Ok(meta) = path.symlink_metadata()
        && meta.file_type().is_socket()
    {
        fs::remove_file(path)?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(listen(mode, path, port, Arc::new(access)))
}

struct SocketGuard<'a>(&'a Path);
impl Drop for SocketGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

async fn listen(mut mode: Mode, path: &Path, port: u16, access: Arc<Access>) -> io::Result<()> {
    let web = TcpListener::bind(("127.0.0.1", port)).await?;
    let control = UnixListener::bind(path)?;
    let _guard = SocketGuard(path);
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let interrupt = match &mode {
        Mode::Demo(image) => image.interrupt(),
        Mode::App(app) => app.interrupt(),
    };
    let metrics = Arc::new(Metrics::new(match &mode {
        Mode::App(app) => app.version as u64,
        Mode::Demo(_) => 0,
    }));
    let (sender, mut jobs) = mpsc::channel(32);
    let queue = Queue {
        sender,
        metrics: metrics.clone(),
    };
    let term = signal(SignalKind::terminate())?;
    let stop = signal(SignalKind::interrupt())?;
    println!("http://{}", web.local_addr()?);
    io::stdout().flush()?;
    let network = tokio::spawn(accept(web, control, queue, access, interrupt, [term, stop]));
    while let Some(job) = jobs.recv().await {
        mode.dispatch(job, &metrics);
    }
    network.await.map_err(io::Error::other)?
}

async fn accept(
    web: TcpListener,
    control: UnixListener,
    queue: Queue,
    access: Arc<Access>,
    interrupt: Interrupt,
    [mut term, mut stop]: [tokio::signal::unix::Signal; 2],
) -> io::Result<()> {
    let mut tasks = JoinSet::new();
    let connections = Arc::new(Semaphore::new(64));
    let editors = Arc::new(Semaphore::new(4));
    let mut retry_web = tokio::time::Instant::now();
    let mut retry_control = retry_web;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = stop.recv() => break,
            Some(result) = tasks.join_next() => if let Err(e) = result {
                eprintln!("connection task: {e}");
            },
            connection = async {
                if retry_web > tokio::time::Instant::now() { tokio::time::sleep_until(retry_web).await; }
                web.accept().await
            } => {
                let Ok((stream, _)) = connection else {
                    queue.metrics.accept_errors.inc();
                    retry_web = tokio::time::Instant::now() + Duration::from_millis(100);
                    continue;
                };
                let Ok(permit) = connections.clone().try_acquire_owned() else {
                    queue.metrics.saturated.inc();
                    continue;
                };
                let queue = queue.clone();
                let access = access.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let metrics = queue.metrics.clone();
                    match timeout(IO_TIMEOUT, connection_http(stream,queue,access)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) if !e.is_timeout() => metrics.transport_errors.inc(),
                        _ => metrics.timeouts.inc(),
                    }
                });
            },
            connection = async {
                if retry_control > tokio::time::Instant::now() { tokio::time::sleep_until(retry_control).await; }
                control.accept().await
            } => {
                let Ok((stream, _)) = connection else {
                    queue.metrics.accept_errors.inc();
                    retry_control = tokio::time::Instant::now() + Duration::from_millis(100);
                    continue;
                };
                let Ok(permit) = editors.clone().try_acquire_owned() else {
                    queue.metrics.saturated.inc();
                    continue;
                };
                if !stream.peer_cred().is_ok_and(|cred| cred.uid() == rustix::process::geteuid().as_raw()) {
                    continue;
                }
                let queue = queue.clone();
                let interrupt = interrupt.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let _ = timeout(IO_TIMEOUT, control_batch(stream,queue,interrupt)).await;
                });
            }
        }
    }
    drop(web);
    drop(control);
    drop(queue);
    let _ = timeout(IO_TIMEOUT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

async fn connection_http(
    stream: tokio::net::TcpStream,
    queue: Queue,
    access: Arc<Access>,
) -> Result<(), hyper::Error> {
    let service = service_fn(move |req| {
        let queue = queue.clone();
        let access = access.clone();
        async move {
            let start = std::time::Instant::now();
            let reply = handle(req, &queue, access).await;
            queue.metrics.response(reply.status, start.elapsed());
            Ok::<_, Infallible>(reply.response())
        }
    });
    http1::Builder::new()
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(3))
        .max_buf_size(16384)
        .serve_connection(TokioIo::new(stream), service)
        .await
}

async fn handle(req: Request<Incoming>, queue: &Queue, access: Arc<Access>) -> Reply {
    let method = req.method().to_string();
    let write = method != "GET";
    if let Access::Tailnet(policy) = &*access
        && !policy.authorize(req.headers(), &method, req.uri().path())
    {
        return Reply::text(403, "This store requires its owner's Tailscale account.");
    }
    if write {
        if matches!(&*access, Access::Demo) {
            return Reply::text(405, "GET only");
        }
        if !matches!(method.as_str(), "POST" | "PUT" | "DELETE") {
            return Reply::text(405, "method not allowed");
        }
        if let Access::Key(key) = &*access {
            let token = req
                .headers()
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                .unwrap_or("");
            if !bool::from(token.as_bytes().ct_eq(key.as_bytes())) {
                return Reply::text(401, "unauthorized");
            }
        }
        if !req
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        {
            return Reply::text(415, "expected application/json");
        }
    }
    if req.uri().scheme().is_some() || !req.uri().path().starts_with('/') {
        return Reply::text(400, "invalid path");
    }
    let path = req.uri().to_string();
    if path.len() > 4096 {
        return Reply::text(414, "path too long");
    }
    let Ok(data) = Limited::new(req.into_body(), MAX_BODY).collect().await else {
        return Reply::text(413, "invalid or excessive body");
    };
    let bytes = data.to_bytes();
    if !write && !bytes.is_empty() {
        return Reply::text(400, "unexpected body");
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Reply::text(400, "expected UTF-8");
    };
    if let Access::Tailnet(policy) = &*access {
        if !write && path == "/_image" {
            return Tailnet::version(
                queue
                    .metrics
                    .version
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
        }
        if write && path.starts_with("/_image/") {
            let Some(command) = policy.publication(&path, text) else {
                return Reply::text(400, "expected a release number");
            };
            let (tx, rx) = oneshot::channel();
            if !queue.push(Job::Control(command, tx)) {
                return Reply::text(503, "busy");
            }
            return match rx.await {
                Ok(Ok(version)) => Reply::text(200, &version),
                Ok(Err(e)) if e.starts_with("stale release") => Reply::text(409, "stale release"),
                _ => Reply::text(503, "could not publish template"),
            };
        }
    }
    let (tx, rx) = oneshot::channel();
    let request = Http {
        method,
        path,
        body: text.to_owned(),
    };
    if !queue.push(Job::Request(request, tx)) {
        return Reply::text(503, "busy");
    }
    rx.await
        .unwrap_or_else(|_| Reply::text(503, "shutting down"))
}

async fn control_batch(
    mut stream: tokio::net::UnixStream,
    queue: Queue,
    interrupt: Interrupt,
) -> io::Result<()> {
    let mut source = String::new();
    (&mut stream)
        .take(MAX_CONTROL + 1)
        .read_to_string(&mut source)
        .await?;
    let (tx, rx) = oneshot::channel();
    let reply = if source.len() as u64 > MAX_CONTROL {
        "error batch too large".into()
    } else if source.trim() == "LISP/1 CANCEL" {
        // Bypass the queue so even a busy interpreter can be interrupted.
        queue.metrics.interrupts.inc();
        interrupt.cancel();
        "ok interrupt requested".into()
    } else if source.trim() == "LISP/1 METRICS" {
        let depth = queue.sender.max_capacity() - queue.sender.capacity();
        format!("ok {}", queue.metrics.render(depth).trim_end())
    } else if !queue.push(Job::Control(source, tx)) {
        "error busy".into()
    } else {
        match rx.await {
            Ok(Ok(v)) => format!("ok {v}"),
            Ok(Err(e)) => format!("error {e}"),
            Err(_) => "error shutting down".into(),
        }
    };
    stream.write_all(reply.as_bytes()).await?;
    stream.write_all(b"\n").await?;
    stream.shutdown().await
}

pub fn send(path: &Path, source: &str) -> io::Result<()> {
    if source.len() as u64 > MAX_CONTROL {
        return Err(io::Error::other("batch too large"));
    }
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(source.as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    if let Some(value) = reply.strip_prefix("ok ") {
        print!("{value}");
        Ok(())
    } else {
        Err(io::Error::other(
            if reply.is_empty() {
                "no reply, check status before retrying"
            } else {
                reply.trim_end()
            }
            .to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overload_does_not_queue_mutations_beyond_capacity() {
        let (sender, mut jobs) = mpsc::channel(1);
        let queue = Queue {
            sender,
            metrics: Arc::new(Metrics::new(3)),
        };
        let (a, _) = oneshot::channel();
        let (b, _) = oneshot::channel();
        assert!(queue.push(Job::Control("first".into(), a)));
        assert!(!queue.push(Job::Control("second".into(), b)));
        assert!(matches!(jobs.try_recv(),Ok(Job::Control(command,_)) if command=="first"));
        assert!(jobs.try_recv().is_err());
        assert!(
            queue
                .metrics
                .render(0)
                .contains("lisp_queue_overflows_total 1\n")
        );
    }
}
