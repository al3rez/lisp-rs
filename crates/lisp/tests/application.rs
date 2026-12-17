#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

const BIN: &str = env!("CARGO_BIN_EXE_lisp-rs");
const SEED: &str = "../../examples/shop.lisp";
const SHOP: &str = include_str!("../../../examples/shop.lisp");
const FEATURE: &str = include_str!("../../../examples/shop-feature.lisp");

struct Directory(PathBuf);
impl Directory {
    fn new(label: &str) -> Self {
        let path = PathBuf::from(format!("/tmp/lisp-app-{}-{label}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Running {
    child: Child,
    addr: String,
    token: String,
    dir: PathBuf,
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Running {
    fn start(dir: &Directory, seed: &str) -> Self {
        let mut child = Command::new(BIN)
            .args(["app", seed])
            .arg(&dir.0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line
            .trim()
            .strip_prefix("http://")
            .expect("startup URL")
            .to_owned();
        let token = fs::read_to_string(dir.0.join("write.token")).unwrap();
        Self {
            child,
            addr,
            token,
            dir: dir.0.clone(),
        }
    }
    fn control(&self, cmd: &str) -> String {
        let mut socket = UnixStream::connect(self.dir.join("control.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(12)))
            .unwrap();
        socket.write_all(cmd.as_bytes()).unwrap();
        socket.shutdown(Shutdown::Write).unwrap();
        let mut out = String::new();
        socket.read_to_string(&mut out).unwrap();
        out
    }
    fn status(&self) -> Value {
        let reply = self.control("LISP/1 STATUS");
        serde_json::from_str(reply.strip_prefix("ok ").unwrap()).unwrap()
    }
    fn request(&self, method: &str, path: &str, body: &str, auth: bool, expected: u16) -> String {
        let mut stream = TcpStream::connect(&self.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let token = if auth { &self.token } else { "invalid" };
        write!(stream,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{headers} {body}"
        );
        assert!(headers.contains("nosniff"));
        body.to_owned()
    }
    fn get(&self, path: &str) -> String {
        self.request("GET", path, "", false, 200)
    }
    fn put(&self, sku: &str) {
        let p = json!({"sku":sku,"cents":305,"title":"Mint <leaf> & tea"});
        let result = self.request("PUT", "/products", &p.to_string(), true, 200);
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), p);
    }
}

#[test]
fn publication_rollback_crash_restart_and_snapshot_restore() {
    let dir = Directory::new("recovery");
    let app = Running::start(&dir, SEED);
    app.put("one");
    let page = app.get("/");
    assert!(page.contains("Mint &lt;leaf&gt; &amp; tea") && page.contains("$3.05"));
    assert_eq!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}")),
        "ok 2\n"
    );
    assert!(app.get("/").contains("<mark>$3.05</mark>"));
    for invalid in [
        "(defn typo () (missing))",
        "(defn check () false)",
        "(def state nil)",
        "(defn request (x) x)",
        "(defn check () (set! state 6) true)",
        "(",
    ] {
        let reply = app.control(&format!("LISP/1 PUBLISH 2\n{SHOP}\n{invalid}"));
        assert!(reply.starts_with("error "), "{reply}");
    }
    assert!(app.control("LISP/1 ROLLBACK 1 1").contains("stale"));
    assert_eq!(app.status()["version"], 2);
    assert!(app.control("LISP/1 SNAPSHOT before").starts_with("ok "));
    assert!(app.control("LISP/1 SNAPSHOT before").starts_with("error "));
    drop(app); // SIGKILL leaves the WAL and the control socket behind.
    let app = Running::start(&dir, "-");
    assert!(app.get("/").contains("<mark>$3.05</mark>"));
    app.put("two");
    assert_eq!(app.control("LISP/1 ROLLBACK 2 1"), "ok 3\n");
    assert!(!app.get("/").contains("<mark>"));
    assert_eq!(app.get("/").matches("$3.05").count(), 2);
    drop(app);
    let restored = Directory::new("restored");
    fs::copy(
        dir.0.join("snapshot-before.sqlite3"),
        restored.0.join("image.sqlite3"),
    )
    .unwrap();
    let copy = Running::start(&restored, "-");
    assert_eq!(copy.status()["version"], 2);
    assert_eq!(copy.get("/").matches("<mark>$3.05</mark>").count(), 1);
}

#[test]
fn rejects_unauthorized_invalid_and_conflicting_operations() {
    let dir = Directory::new("permissions");
    let app = Running::start(&dir, SEED);
    let locked = Command::new(BIN)
        .args(["app", "-"])
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(!locked.status.success() && String::from_utf8_lossy(&locked.stderr).contains("locked"));
    assert!(app.control("(set! state 42)").starts_with("error "));
    app.request("PUT", "/products", "{}", false, 401);
    app.request("PUT", "/products", "{", true, 400);
    app.request("PUT", "/products", "{}", true, 422);
    app.request("GET", "/missing", "", false, 404);
    assert_eq!(app.get("/products"), "{}");
    // An incomplete peer cannot hold up other clients.
    let mut slow = TcpStream::connect(&app.addr).unwrap();
    slow.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    app.put("sku");
    app.request("DELETE", "/products", r#"{"sku":"sku"}"#, true, 200);
    assert_eq!(app.get("/products"), "{}");
}

#[test]
fn failed_write_and_failed_publish_leave_the_last_commit_live() {
    let dir = Directory::new("fail");
    let app = Running::start(&dir, SEED);
    app.put("before");
    let db = rusqlite::Connection::open(dir.0.join("image.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE UPDATE ON live BEGIN SELECT RAISE(ABORT,'test fault'); END;",
    )
    .unwrap();
    let response = app.request(
        "PUT",
        "/products",
        r#"{"sku":"two","title":"Tea","cents":8}"#,
        true,
        500,
    );
    assert_eq!(response, "handler failed");
    assert!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}"))
            .starts_with("error ")
    );
    assert!(!app.get("/products").contains("two"));
    assert_eq!(app.status()["version"], 1);
    db.execute_batch("DROP TRIGGER fail;").unwrap();
    app.put("after");
    assert_eq!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}")),
        "ok 2\n"
    );
}

#[test]
fn invalid_handler_results_and_read_side_writes_are_discarded() {
    let dir = Directory::new("response");
    let app = Running::start(&dir, SEED);
    for (expected, code) in [
        (500, "nil"),
        (409, "(list 409 \"text\" \"rejected\")"),
        (500, "(error \"secret\")"),
    ] {
        let version = app.status()["version"].as_i64().unwrap();
        let batch = format!(
            "LISP/1 PUBLISH {version}\n(defonce state (object)) (defn check () true)
          (defn request (method path body)
            (if (= path \"/read\") (list 200 \"json\" state)
                (do (set! state 99) {code})))"
        );
        assert!(app.control(&batch).starts_with("ok "));
        app.request("GET", "/bad", "", false, 500);
        app.request("PUT", "/bad", "{}", true, expected);
        assert_eq!(app.get("/read"), "{}");
    }
}

#[test]
fn concurrent_catalog_edits_and_competing_releases() {
    let dir = Directory::new("writers");
    let app = Running::start(&dir, SEED);
    thread::scope(|scope| {
        for worker in 0..4 {
            let app = &app;
            scope.spawn(move || {
                for i in 0..25 {
                    app.put(&format!("{worker}-{i}"));
                }
            });
        }
        let a = scope.spawn(|| app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}")));
        let b = scope.spawn(|| app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}")));
        let replies = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(replies.iter().filter(|s| s.starts_with("ok ")).count(), 1);
        assert_eq!(replies.iter().filter(|s| s.contains("stale")).count(), 1);
    });
    assert_eq!(app.get("/").matches("$3.05").count(), 100);
    drop(app);
    let restarted = Running::start(&dir, "-");
    assert_eq!(restarted.get("/").matches("$3.05").count(), 100);
}

#[test]
fn success_cannot_commit_state_that_breaks_restart() {
    let dir = Directory::new("bad-state");
    let app = Running::start(&dir, SEED);
    let release = r#"LISP/1 PUBLISH 1
        (defonce state (object))
        (defn check () (object? state))
        (defn request (method path body)
          (if (= method "GET") (list 200 "json" state)
            (do (set! state nil) (list 200 "text" "ok"))))"#;
    assert_eq!(app.control(release), "ok 2\n");
    app.request("PUT", "/", "{}", true, 500);
    assert_eq!(app.get("/"), "{}");
    drop(app);
    let restarted = Running::start(&dir, "-");
    assert_eq!(restarted.get("/"), "{}");
}

#[test]
#[ignore = "sustained release load, run via scripts/verify.sh"]
fn catalog_soak() {
    use std::time::Instant;
    fn report(label: &str, mut times: Vec<Duration>) {
        times.sort_unstable();
        println!(
            "{label} n={} p50={:?} p99={:?} max={:?}",
            times.len(),
            times[times.len() / 2],
            times[(times.len() * 99).div_ceil(100) - 1],
            times.last().unwrap()
        );
    }
    let rounds = std::env::var("LISP_SOAK_ROUNDS")
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(1000);
    assert!(rounds >= 10);
    let dir = Directory::new("soak");
    let app = Running::start(&dir, SEED);
    let start = Instant::now();
    let mut reads = vec![];
    let mut writes = vec![];
    let mut publishes = vec![];
    thread::scope(|s| {
        let clients: Vec<_> = (0..4)
            .map(|n| {
                let app = &app;
                s.spawn(move || {
                    let mut reads = vec![];
                    let mut writes = vec![];
                    for i in 0..rounds {
                        let t = Instant::now();
                        if i % 10 == 0 {
                            let p = json!({"sku":n.to_string(),"cents":i,"title":"Reload test"});
                            let body = app.request("PUT", "/products", &p.to_string(), true, 200);
                            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), p);
                            writes.push(t.elapsed());
                        } else {
                            let html = app.get("/");
                            assert!(html.contains("Reload test"));
                            reads.push(t.elapsed());
                        }
                    }
                    (reads, writes)
                })
            })
            .collect();
        for i in 1..=rounds / 5 {
            let code = if i % 2 == 0 {
                SHOP.to_string()
            } else {
                format!("{SHOP}{FEATURE}")
            };
            let t = Instant::now();
            let result = app.control(&format!("LISP/1 PUBLISH {i}\n{code}"));
            assert_eq!(result, format!("ok {}\n", i + 1));
            publishes.push(t.elapsed());
        }
        for client in clients {
            let (r, w) = client.join().unwrap();
            reads.extend(r);
            writes.extend(w);
        }
    });
    println!(
        "{} HTTP requests in {:?}, {:.0} req/s",
        rounds * 4,
        start.elapsed(),
        (rounds * 4) as f64 / start.elapsed().as_secs_f64()
    );
    report("GET", reads);
    report("PUT", writes);
    report("publish", publishes);
    let status = app.status();
    assert_eq!(status["errors"], 0);
    assert_eq!(status["version"], rounds / 5 + 1);
    assert_eq!(status["oldest"], (rounds / 5 + 1).saturating_sub(31).max(1));
    drop(app);
    let restarted = Running::start(&dir, "-");
    let state: Value = serde_json::from_str(&restarted.get("/products")).unwrap();
    for n in 0..4 {
        assert_eq!(state[n.to_string()]["cents"], (rounds - 1) / 10 * 10);
    }
}
