//! All listeners stay local. I/O workers hand bounded, owned messages to a
//! single image owner. No Lisp object, connection or transaction crosses tasks.
use super::app::{self, App};
use super::commerce;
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
#[derive(Clone)]
pub enum Service {
    Lisp(Arc<Owner<Mode>>, Arc<Access>, Interrupt),
    Bazaar(Arc<commerce::Ctx>),
}

pub enum Mode {
    Demo(Box<Image>),
    App(Box<App>),
    Replica(Box<super::replica::Replica>),
}
pub struct Http {
    pub method: String,
    pub path: String,
    pub body: String,
}
#[derive(Default, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: Bytes,
    pub cookies: Vec<String>,
    pub location: Option<String>,
    pub cache: Option<&'static str>,
    pub gzip: bool,
    pub mime: &'static str,
    pub editor: bool,
}

impl Reply {
    pub fn new(status: u16, mime: &'static str, body: impl Into<Bytes>) -> Self {
        Self { status, mime, body: body.into(), ..Self::default() }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self::new(status, "text/plain; charset=utf-8", Bytes::copy_from_slice(body.as_bytes()))
    }
    pub fn decode(value: Value) -> Result<Self, String> {
        let Some([status, kind, body]) = value.as_list() else {
            return Err("expected (status type body)".into());
        };
        let status = status
            .as_int()
            .filter(|s| matches!(*s, 200 | 201 | 400 | 403 | 404 | 409 | 422 | 500 | 503))
            .ok_or("invalid response status")? as u16;
        let text = |error| body.as_str().map(String::from).ok_or(error);
        let (mime, body) = match kind.as_str() {
            Some("json") => ("application/json", body.to_json()?),
            Some("css") => ("text/css; charset=utf-8", text("expected CSS")?),
            Some("javascript") => ("text/javascript; charset=utf-8", text("expected JavaScript")?),
            Some("html" | "editor") => ("text/html; charset=utf-8", text("expected HTML string")?),
            Some("text") => ("text/plain; charset=utf-8", text("expected text string")?),
            _ => return Err("invalid response type".into()),
        };
        fail_if!(body.len() > 1024 * 1024, "response too large");
        Ok(Self { editor: kind.as_str() == Some("editor"), ..Self::new(status, mime, body) })
    }

    fn response(self, bazaar: bool) -> HttpResponse {
        let policy = if bazaar {
            "default-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self' https://checkout.stripe.com; frame-ancestors 'none'; base-uri 'none'"
        } else if self.editor {
            "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        } else {
            "default-src 'none'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        };
        let mut headers = Response::builder()
            .status(self.status)
            .header("content-type", self.mime)
            .header("cache-control", self.cache.unwrap_or("no-store"))
            .header("x-content-type-options", "nosniff")
            .header("content-security-policy", policy)
            .header("referrer-policy", if bazaar { "same-origin" } else { "no-referrer" });
        if bazaar && self.mime.starts_with("text/css") {
            headers = headers.header("vary", "Accept-Encoding");
        }
        if self.gzip {
            headers = headers.header("content-encoding", "gzip");
        }
        if let Some(location) = self.location {
            headers = headers.header("location", location);
        }
        for cookie in self.cookies {
            headers = headers.header("set-cookie", cookie);
        }
        headers.body(Full::new(self.body)).unwrap_or_else(|_| {
            let mut response = Response::new(Full::new(Bytes::from_static(b"error")));
            *response.status_mut() = hyper::StatusCode::INTERNAL_SERVER_ERROR;
            response
        })
    }
}

pub fn header<'a>(headers: &'a hyper::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

pub async fn collect(body: Incoming, limit: usize) -> Option<Bytes> {
    Some(Limited::new(body, limit).collect().await.ok()?.to_bytes())
}

type Task<T> = Box<dyn FnOnce(&mut T) + Send>;

pub struct Owner<T> {
    sender: mpsc::Sender<Task<T>>,
    metrics: Arc<Metrics>,
}

impl<T> Owner<T> {
    fn push(&self, task: Task<T>) -> Result<(), &'static str> {
        self.sender.try_send(task).map_err(|_| {
            self.metrics.queue_full.inc();
            "busy"
        })
    }

    // A disconnected client can abandon a queued edit. Payment callbacks
    // must run to completion even if the caller has gone away.
    pub async fn submit<R: Send + 'static>(
        &self,
        cancellable: bool,
        f: impl FnOnce(&mut T) -> R + Send + 'static,
    ) -> Result<R, &'static str> {
        let (tx, rx) = oneshot::channel();
        self.push(Box::new(move |state| {
            if !cancellable || !tx.is_closed() {
                let _ = tx.send(f(state));
            }
        }))?;
        rx.await.map_err(|_| "shutting down")
    }
}

impl Owner<Mode> {
    async fn control(&self, source: String) -> Result<String, String> {
        let metrics = self.metrics.clone();
        self.submit(true, move |mode| match mode {
            Mode::Demo(image) => image.eval("<socket>", &source).map(|x| x.to_string()).map_err(|e| e.to_string()),
            Mode::Replica(worker) => worker.control(&source, &metrics).map_err(|e| e.to_string()),
            Mode::App(app) => app.control(&source, &metrics).map_err(|e| e.to_string()),
        })
        .await?
    }
}

impl Mode {
    pub fn serve(self, access: Access, path: &Path, port: u16) -> io::Result<()> {
        let (interrupt, version) = match &self {
            Mode::Demo(image) => (image.interrupt(), 0),
            Mode::Replica(worker) => (worker.interrupt(), worker.version() as u64),
            Mode::App(app) => (app.interrupt(), app.version as u64),
        };
        serve(self, path, port, version, 32, |queue| Service::Lisp(Arc::new(queue), Arc::new(access), interrupt))
    }
}

pub fn serve<T: 'static>(
    mut state: T,
    path: &Path,
    port: u16,
    version: u64,
    capacity: usize,
    setup: impl FnOnce(Owner<T>) -> Service,
) -> io::Result<()> {
    let metrics = Arc::new(Metrics::new(version));
    let (sender, mut jobs) = mpsc::channel(capacity);
    let service = setup(Owner { sender, metrics: metrics.clone() });
    let bazaar = matches!(service, Service::Bazaar(_));
    app::private_dir(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    // App owns the exclusive directory lock. Recover a stale socket after SIGKILL.
    if !matches!(&service, Service::Lisp(_, access, _) if matches!(**access, Access::Demo))
        && let Ok(meta) = path.symlink_metadata()
        && meta.file_type().is_socket()
    {
        fs::remove_file(path)?;
    }
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(if bazaar { 4 } else { 2 }).enable_all().build()?;
    runtime.block_on(async {
        let web = TcpListener::bind(("127.0.0.1", port)).await?;
        let control = UnixListener::bind(path)?;
        let _guard = SocketGuard(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let signals = [signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?];
        println!("http://{}", web.local_addr()?);
        io::stdout().flush()?;
        if let Service::Bazaar(ctx) = &service {
            ctx.start();
        }
        let mut network = tokio::spawn(accept(web, control, service, metrics, signals));
        loop {
            tokio::select! {
                biased;
                done = &mut network => return done.map_err(io::Error::other)?,
                Some(task) = jobs.recv() => {
                    if !bazaar {
                        task(&mut state);
                    } else if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&mut state))).is_err() {
                        eprintln!("event=owner_panic");
                    }
                }
            }
        }
    })
}

struct SocketGuard<'a>(&'a Path);
impl Drop for SocketGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

async fn accept(
    web: TcpListener,
    control: UnixListener,
    service: Service,
    metrics: Arc<Metrics>,
    [mut term, mut stop]: [tokio::signal::unix::Signal; 2],
) -> io::Result<()> {
    let mut tasks = JoinSet::new();
    let bazaar = matches!(service, Service::Bazaar(_));
    let connections = Arc::new(Semaphore::new(if bazaar { 256 } else { 64 }));
    let lifetime = if bazaar { Duration::from_secs(120) } else { IO_TIMEOUT };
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
                    metrics.accept_errors.inc();
                    retry_web = tokio::time::Instant::now() + Duration::from_millis(100);
                    continue;
                };
                let Ok(permit) = connections.clone().try_acquire_owned() else {
                    metrics.saturated.inc();
                    continue;
                };
                let service = service.clone();
                let metrics = metrics.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    match timeout(lifetime, connection_http(stream,service)).await {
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
                    metrics.accept_errors.inc();
                    retry_control = tokio::time::Instant::now() + Duration::from_millis(100);
                    continue;
                };
                let Ok(permit) = editors.clone().try_acquire_owned() else {
                    metrics.saturated.inc();
                    continue;
                };
                if !stream.peer_cred().is_ok_and(|cred| cred.uid() == rustix::process::geteuid().as_raw()) {
                    continue;
                }
                let service = service.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let _ = timeout(IO_TIMEOUT, control_batch(stream,service)).await;
                });
            }
        }
    }
    drop(web);
    drop(control);
    drop(service);
    if bazaar {
        return Ok(());
    }
    let _ = timeout(IO_TIMEOUT, async { while tasks.join_next().await.is_some() {} }).await;
    Ok(())
}

async fn connection_http(stream: tokio::net::TcpStream, service: Service) -> Result<(), hyper::Error> {
    let bazaar = matches!(service, Service::Bazaar(_));
    let service = service_fn(move |req| {
        let service = service.clone();
        async move {
            let response = match service {
                Service::Bazaar(ctx) => commerce::handle(req, ctx).await,
                Service::Lisp(queue, access, _) => {
                    let start = std::time::Instant::now();
                    let reply = handle(req, &queue, access).await;
                    queue.metrics.response(reply.status, start.elapsed());
                    reply
                }
            };
            Ok::<_, Infallible>(response.response(bazaar))
        }
    });
    http1::Builder::new()
        .keep_alive(bazaar)
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(if bazaar { 10 } else { 3 }))
        .max_buf_size(if bazaar { 32768 } else { 16384 })
        .serve_connection(TokioIo::new(stream), service)
        .await
}

async fn handle(req: Request<Incoming>, queue: &Owner<Mode>, access: Arc<Access>) -> Reply {
    let method = req.method().to_string();
    let write = method != "GET";
    if let Access::Tailnet(policy) = &*access
        && !policy.authorize(req.headers(), &method, req.uri().path())
    {
        return Reply::text(403, "This store requires its owner's Tailscale account.");
    }
    if write {
        reject_if!(matches!(&*access, Access::Demo), 405, "GET only");
        reject_if!(!matches!(method.as_str(), "POST" | "PUT" | "DELETE"), 405, "method not allowed");
        if let Access::Key(key) = &*access {
            let token = header(req.headers(), "authorization").and_then(|s| s.strip_prefix("Bearer ")).unwrap_or("");
            reject_if!(!bool::from(token.as_bytes().ct_eq(key.as_bytes())), 401, "unauthorized");
        }
        if !header(req.headers(), "content-type")
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        {
            return Reply::text(415, "expected application/json");
        }
    }
    reject_if!(req.uri().scheme().is_some() || !req.uri().path().starts_with('/'), 400, "invalid path");
    let path = req.uri().to_string();
    reject_if!(path.len() > 4096, 414, "path too long");
    let Some(bytes) = collect(req.into_body(), MAX_BODY).await else {
        return Reply::text(413, "invalid or excessive body");
    };
    reject_if!(!write && !bytes.is_empty(), 400, "unexpected body");
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Reply::text(400, "expected UTF-8");
    };
    if let Access::Tailnet(policy) = &*access {
        if !write && path == "/_image" {
            return Tailnet::version(queue.metrics.version.load(std::sync::atomic::Ordering::Relaxed));
        }
        if write && path.starts_with("/_image/") {
            let Some(command) = policy.publication(&path, text) else {
                return Reply::text(400, "expected a release number");
            };
            return match queue.control(command).await {
                Ok(version) => Reply::text(200, &version),
                Err(e) if e.starts_with("stale release") => Reply::text(409, "stale release"),
                Err(e) if e == "busy" => Reply::text(503, "busy"),
                _ => Reply::text(503, "could not publish template"),
            };
        }
    }
    let request = Http { method, path, body: text.to_owned() };
    let metrics = queue.metrics.clone();
    queue
        .submit(true, move |mode| match mode {
            Mode::Demo(image) => match image.call("user/handle", &[Value::string(&request.path)]) {
                Ok(v) => Reply::text(200, &v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())),
                Err(e) => {
                    eprintln!("{e}");
                    Reply::text(500, "handler failed")
                }
            },
            Mode::Replica(worker) => worker.handle(request, &metrics),
            Mode::App(app) => app.handle(request, &metrics),
        })
        .await
        .unwrap_or_else(|e| Reply::text(503, e))
}

async fn control_batch(mut stream: tokio::net::UnixStream, service: Service) -> io::Result<()> {
    let mut source = String::new();
    (&mut stream).take(MAX_CONTROL + 1).read_to_string(&mut source).await?;
    let reply = match service {
        _ if source.len() as u64 > MAX_CONTROL => Err("batch too large".into()),
        Service::Bazaar(ctx) => ctx.control(source).await,
        Service::Lisp(queue, _, interrupt) => match source.trim() {
            "LISP/1 CANCEL" => {
                queue.metrics.interrupts.inc();
                interrupt.cancel();
                Ok("interrupt requested".into())
            }
            "LISP/1 METRICS" => {
                let depth = queue.sender.max_capacity() - queue.sender.capacity();
                Ok(queue.metrics.render(depth).trim_end().to_owned())
            }
            _ => queue.control(source).await,
        },
    };
    let message = match reply {
        Ok(v) => format!("ok {v}\n"),
        Err(e) => format!("error {e}\n"),
    };
    stream.write_all(message.as_bytes()).await?;
    stream.shutdown().await
}

pub fn send(path: &Path, source: &str) -> io::Result<()> {
    fail_if!(source.len() as u64 > MAX_CONTROL, io::Error::other("batch too large"));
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
            if reply.is_empty() { "no reply, check status before retrying" } else { reply.trim_end() }.to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disconnect_cancels_edits_but_keeps_payment_work() {
        let (sender, mut jobs) = mpsc::channel(1);
        let owner = Owner { sender, metrics: Arc::new(Metrics::new(0)) };
        let mut count = 0;
        for cancellable in [true, false] {
            tokio::select! {
                biased;
                _ = owner.submit(cancellable, |n| *n += 1) => panic!("owner has not started yet"),
                _ = std::future::ready(()) => {}
            }
            jobs.try_recv().unwrap()(&mut count);
            assert_eq!(count, i32::from(!cancellable));
        }
    }

    #[test]
    fn overload_does_not_queue_mutations_beyond_capacity() {
        let (sender, mut jobs) = mpsc::channel(1);
        let queue = Owner { sender, metrics: Arc::new(Metrics::new(3)) };
        queue.push(Box::new(|n| *n = 1)).unwrap();
        assert_eq!(queue.push(Box::new(|n| *n = 2)), Err("busy"));
        let mut state = 0;
        jobs.try_recv().unwrap()(&mut state);
        assert_eq!(state, 1);
        assert!(jobs.try_recv().is_err());
        assert!(queue.metrics.render(0).contains("lisp_queue_overflows_total 1\n"));
    }
}
