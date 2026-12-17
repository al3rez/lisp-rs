//! Local development only. Each listener owns its blocking I/O. Only strings
//! cross threads, and the image serializes one request or reload at a time.
use lisp_rs::{Image, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    sync::mpsc::{self, SyncSender},
    thread,
    time::Duration,
};

type Reply = Result<String, String>;
enum Request {
    Eval(String),
    Get(String),
}
type Queue = SyncSender<(Request, SyncSender<Reply>)>;
const TIMEOUT: Option<Duration> = Some(Duration::from_secs(3));
const MAX_BATCH: u64 = 1024 * 1024;

pub fn serve(mut image: Image, path: &str) -> io::Result<()> {
    let web = TcpListener::bind(("127.0.0.1", 0))?;
    let control = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    println!("http://{}", web.local_addr()?);
    io::stdout().flush()?;

    let (queue, requests) = mpsc::sync_channel(2);
    let http = queue.clone();
    thread::spawn(move || {
        for stream in web.incoming() {
            if let Err(e) = stream.and_then(|s| handle_web(s, &http)) {
                eprintln!("HTTP: {e}");
            }
        }
    });
    thread::spawn(move || {
        for stream in control.incoming() {
            if let Err(e) = stream.and_then(|s| handle_batch(s, &queue)) {
                eprintln!("socket: {e}");
            }
        }
    });
    for (request, tx) in requests {
        let reply = match request {
            Request::Eval(source) => image.eval("<socket>", &source).map(|x| x.to_string()),
            Request::Get(path) => image.call("user/handle", &[Value::string(&path)]).map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            }),
        };
        let _ = tx.send(reply.map_err(|e| e.to_string()));
    }
    Ok(())
}

fn dispatch(queue: &Queue, request: Request) -> Reply {
    let (tx, rx) = mpsc::sync_channel(1);
    queue.send((request, tx)).map_err(|_| "image stopped")?;
    rx.recv().map_err(|_| "image stopped")?
}

// One UTF-8 batch per connection. EOF on the write half commits the request.
fn handle_batch(mut stream: UnixStream, queue: &Queue) -> io::Result<()> {
    stream.set_read_timeout(TIMEOUT)?;
    stream.set_write_timeout(TIMEOUT)?;
    let mut source = String::new();
    (&stream).take(MAX_BATCH + 1).read_to_string(&mut source)?;
    if source.len() as u64 > MAX_BATCH {
        return writeln!(stream, "error batch too large");
    }
    match dispatch(queue, Request::Eval(source)) {
        Ok(value) => writeln!(stream, "ok {value}"),
        Err(e) => writeln!(stream, "error {e}"),
    }
}

pub fn send(path: &str) -> io::Result<()> {
    let mut source = String::new();
    io::stdin()
        .take(MAX_BATCH + 1)
        .read_to_string(&mut source)?;
    if source.len() as u64 > MAX_BATCH {
        return Err(io::Error::other("batch too large"));
    }
    let mut stream = UnixStream::connect(path)?;
    stream.write_all(source.as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    if let Some(value) = reply.strip_prefix("ok ") {
        print!("{value}");
        Ok(())
    } else {
        Err(io::Error::other(reply.trim_end().to_owned()))
    }
}

// Deliberately small HTTP subset for the demo. Never interpolate request data
// into Lisp source. Close each connection after a single bodyless GET.
fn handle_web(mut stream: TcpStream, queue: &Queue) -> io::Result<()> {
    stream.set_read_timeout(TIMEOUT)?;
    stream.set_write_timeout(TIMEOUT)?;
    let mut input = BufReader::new((&stream).take(8192));
    let mut line = String::new();
    input.read_line(&mut line)?;
    let mut header = String::new();
    loop {
        header.clear();
        if input.read_line(&mut header)? == 0 {
            return respond(&mut stream, "400 Bad Request", "incomplete headers");
        }
        if header == "\r\n" {
            break;
        }
    }
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    let ["GET", path, "HTTP/1.1" | "HTTP/1.0"] = parts.as_slice() else {
        return respond(&mut stream, "400 Bad Request", "expected GET");
    };
    match dispatch(queue, Request::Get((*path).to_owned())) {
        Ok(body) => respond(&mut stream, "200 OK", &body),
        Err(e) => {
            eprintln!("{e}");
            respond(&mut stream, "500 Internal Server Error", "handler failed")
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
