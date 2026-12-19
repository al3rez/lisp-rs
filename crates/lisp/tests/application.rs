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
const SEED: &str = "../../tests/fixtures/shop.lisp";
const SHOP: &str = include_str!("../../../tests/fixtures/shop.lisp");
const FEATURE: &str = include_str!("../../../tests/fixtures/shop-feature.lisp");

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
fn live_eval_mutates_the_running_image_and_publish_clears_it() {
    let dir = Directory::new("live-eval");
    let app = Running::start(&dir, SEED);
    assert_eq!(
        app.control("LISP/1 EVAL\n(defn label (x) (str \"live:\" x))"),
        "ok #<fn user/label>\n"
    );
    assert_eq!(app.control("LISP/1 EVAL\n(label 7)"), "ok \"live:7\"\n");
    assert!(
        app.control("LISP/1 EVAL\n(defn page () \"<h1>live</h1>\")")
            .starts_with("ok ")
    );
    assert_eq!(app.get("/"), "<h1>live</h1>");
    let status = app.status();
    assert_eq!(status["version"], 1);
    assert_eq!(status["live_edits"], true);
    assert!(app.control(
        "LISP/1 EVAL\n(set! state (map/assoc state \"a\" (object \"sku\" \"a\" \"title\" \"A\" \"cents\" 100)))"
    ).starts_with("ok "));
    assert!(app.control("LISP/1 PROBE").starts_with("ok "));
    assert!(
        app.control("LISP/1 EVAL\n(map/get state \"a\")")
            .starts_with("ok ")
    );
    let before = app.control("LISP/1 EVAL\n(label 9)");
    assert!(
        app.control("LISP/1 EVAL\n(defn label (x) x) (error \"stop\")")
            .starts_with("error ")
    );
    assert_eq!(app.control("LISP/1 EVAL\n(label 9)"), before);
    assert!(
        app.control("LISP/1 EVAL\n(defn check () false)")
            .starts_with("error ")
    );
    assert_eq!(app.control("LISP/1 EVAL\n(label 9)"), before);
    assert_eq!(app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}")), "ok 2\n");
    let status = app.status();
    assert_eq!(status["version"], 2);
    assert_eq!(status["live_edits"], false);
    assert!(app.get("/").contains("Store"));
    assert!(!app.get("/").contains("live"));
    assert!(app.get("/products").contains("\"a\""));
    assert!(app.control("LISP/1 EVAL\n(label 9)").starts_with("error "));
}

#[test]
fn live_eval_survives_writes_and_refuses_rebuild_when_unpublished() {
    let dir = Directory::new("live-write");
    let app = Running::start(&dir, SEED);
    assert!(
        app.control("LISP/1 EVAL\n(defn page () \"<h1>live</h1>\")")
            .starts_with("ok ")
    );
    assert_eq!(app.get("/"), "<h1>live</h1>");
    app.put("kept");
    assert_eq!(app.get("/"), "<h1>live</h1>");
    assert!(app.get("/products").contains("\"kept\""));
    assert_eq!(app.status()["live_edits"], true);

    let load = Directory::new("live-rebuild");
    let app = Running::start(&load, SEED);
    let program = r#"LISP/1 PUBLISH 1
        (defonce state (object))
        (defn read-state () state)
        (defmacro at-load () (list 'quote (read-state)))
        (def snapshot (at-load))
        (defn check () (= snapshot state))
        (defn request (m p v)
          (if (= m "GET") (list 200 "json" snapshot)
            (do (set! state v) (list 200 "json" state))))"#;
    assert_eq!(app.control(program), "ok 2\n");
    assert!(
        app.control("LISP/1 EVAL\n(defn helper () 7)")
            .starts_with("ok ")
    );
    app.request("PUT", "/", "9", true, 500);
    assert_eq!(app.get("/"), "{}");
    assert!(app.control("LISP/1 EVAL\n(helper)").starts_with("ok 7"));
}

#[test]
fn cli_eval_and_repl_attach_to_the_running_image() {
    let dir = Directory::new("live-cli");
    let _app = Running::start(&dir, SEED);
    let run = |args: &[&str], input: &str| {
        let mut child = Command::new(BIN)
            .args(args)
            .arg(&dir.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run(&["eval"], "(defn doubled (x) (* x 2))\n(doubled 21)\n");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "42\n");
    let out = run(&["repl"], "(defn plus (x)\n  (+ x 1))\n(plus 41)\n");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "#<fn user/plus>\n42\n"
    );
    let bad = run(&["repl"], "(/ 1 0)\n(plus 1)\n");
    assert!(!bad.status.success());
    assert_eq!(String::from_utf8(bad.stdout).unwrap(), "2\n");
    assert!(
        String::from_utf8(bad.stderr)
            .unwrap()
            .contains("division by zero")
    );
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
    let packed = std::env::var("LISP_SOAK_BUNDLE").ok();
    let seed = packed.as_deref().unwrap_or(SEED);
    let base = fs::read_to_string(seed).unwrap();
    let next = format!("{base}\n{FEATURE}");
    let editor = packed.is_some();
    let app = Running::start(&dir, seed);
    let preload = std::env::var("LISP_SOAK_PRELOAD")
        .map(|v| v.parse::<usize>().unwrap())
        .unwrap_or(0);
    assert!(preload <= 96);
    for i in 0..preload {
        app.put(&format!("fixed-{i}"));
    }
    let gate = std::sync::Barrier::new(5);
    let start = Instant::now();
    let mut reads = vec![];
    let mut writes = vec![];
    let mut publishes = vec![];
    thread::scope(|s| {
        let clients: Vec<_> = (0..4)
            .map(|n| {
                let app = &app;
                let gate = &gate;
                s.spawn(move || {
                    let mut expected = Value::Null;
                    gate.wait();
                    let mut reads = vec![];
                    let mut writes = vec![];
                    for i in 0..rounds {
                        let t = Instant::now();
                        if i % 10 == 0 {
                            let p = json!({"sku":n.to_string(),"cents":i,"title":"Reload test"});
                            let body = if editor {
                                let edit = json!({"expected":expected,"next":p});
                                app.request("POST", "/edit", &edit.to_string(), true, 200)
                            } else {
                                app.request("PUT", "/products", &p.to_string(), true, 200)
                            };
                            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), p);
                            expected = p;
                            writes.push(t.elapsed());
                        } else if editor && i % 10 == 1 {
                            assert!(app.get("/edit").contains("Store editor"));
                            reads.push(t.elapsed());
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
        gate.wait();
        for i in 1..=rounds / 5 {
            let code = if i % 2 == 0 { &base } else { &next };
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
    report(if editor { "POST /edit" } else { "PUT" }, writes);
    report("publish", publishes);
    let status = app.status();
    assert_eq!(status["errors"], 0);
    assert_eq!(status["requests"], rounds * 4 + preload);
    assert!(app.control("LISP/1 PROBE").starts_with("ok "));
    assert_eq!(status["version"], rounds / 5 + 1);
    assert_eq!(status["oldest"], (rounds / 5 + 1).saturating_sub(31).max(1));
    drop(app);
    let restarted = Running::start(&dir, "-");
    if editor {
        assert!(restarted.get("/edit").contains("Store editor"));
    }
    let state: Value = serde_json::from_str(&restarted.get("/products")).unwrap();
    assert_eq!(state.as_object().unwrap().len(), preload + 4);
    for n in 0..4 {
        assert_eq!(state[n.to_string()]["cents"], (rounds - 1) / 10 * 10);
    }
}

#[test]
fn malformed_edit_cannot_delete_or_insert_a_product() {
    let dir = Directory::new("edit-keys");
    let app = Running::start(&dir, SEED);
    let editor = include_str!("../../../tests/fixtures/editor/editor.lisp");
    let assets = r#"(def editor-html "") (def editor-js "") (def editor-css "")"#;
    assert_eq!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}\n{assets}\n{editor}")),
        "ok 2\n"
    );
    app.put("one");
    let original = app.get("/products");
    let before = &serde_json::from_str::<Value>(&original).unwrap()["one"];
    for bad in [
        json!({"expected":before,"typo":null}),
        json!({"typo":null,"next":{"sku":"two","title":"Milk","cents":203}}),
    ] {
        app.request("POST", "/edit", &bad.to_string(), true, 422);
    }
    app.request(
        "POST",
        "/edit",
        &format!(r#"{{"expected":{before},"next":{before},"next":null}}"#),
        true,
        400,
    );
    assert_eq!(app.get("/products"), original);
    app.request(
        "POST",
        "/edit",
        &json!({"expected":before,"next":null}).to_string(),
        true,
        200,
    );
    assert_eq!(app.get("/products"), "{}");
}

#[test]
fn missing_or_bad_seed_does_not_leave_a_database_or_credentials() {
    let dir = Directory::new("seed");
    let missing = dir.0.join("absent");
    let result = Command::new(BIN)
        .args(["app", "-"])
        .arg(&missing)
        .output()
        .unwrap();
    assert!(!result.status.success() && !missing.exists());
    let bad = dir.0.join("bad.lisp");
    fs::write(&bad, "(defn request (x) x)").unwrap();
    let result = Command::new(BIN)
        .arg("app")
        .arg(bad)
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(!result.status.success());
    for file in ["image.sqlite3", "write.token", "control.sock"] {
        assert!(!dir.0.join(file).exists());
    }
    let app = Running::start(&dir, SEED);
    app.put("a");
    drop(app);
    fs::rename(dir.0.join("image.sqlite3"), dir.0.join("moved.sqlite3")).unwrap();
    let result = Command::new(BIN)
        .args(["app", SEED])
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!dir.0.join("image.sqlite3").exists());
}

#[test]
fn independent_online_backup_can_be_pinned_and_restored_without_overwrites() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Directory::new("online");
    let destination = Directory::new("archives");
    let app = Running::start(&dir, SEED);
    app.put("first");
    assert_eq!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}")),
        "ok 2\n"
    );
    let backup = destination.0.join("shop.db");
    let create = || {
        Command::new(BIN)
            .arg("backup")
            .arg(&dir.0)
            .arg(&backup)
            .output()
            .unwrap()
    };
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            for n in 0..20 {
                app.put(&format!("sku-{n}"));
            }
        });
        create()
    });
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    let sha = receipt["sha256"].as_str().unwrap();
    assert_eq!(receipt["version"], 2);
    assert_eq!(
        backup.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!create().status.success());
    let verify = || {
        Command::new(BIN)
            .arg("verify-backup")
            .arg(&backup)
            .arg(sha)
            .output()
            .unwrap()
    };
    assert!(verify().status.success());
    let restore = |path: &std::path::Path| {
        Command::new(BIN)
            .arg("restore")
            .arg(&backup)
            .arg(sha)
            .arg(path)
            .output()
            .unwrap()
    };
    assert!(!restore(&dir.0).status.success());
    assert_eq!(app.get("/").matches("<mark>").count(), 21);
    let new_dir = Directory(destination.0.join("copy"));
    assert!(restore(&new_dir.0).status.success());
    assert!(!new_dir.0.join("write.token").exists());
    let copy = Running::start(&new_dir, "-");
    assert_ne!(app.token, copy.token);
    assert!(copy.get("/").contains("<mark>$3.05</mark>"));
    let products: Value = serde_json::from_str(&copy.get("/products")).unwrap();
    assert!(products.get("first").is_some());
    for n in 0..products.as_object().unwrap().len() - 1 {
        assert!(products.get(format!("sku-{n}")).is_some());
    }
    // Even a byte change in an otherwise readable page invalidates the digest.
    let mut bytes = fs::read(&backup).unwrap();
    bytes[500] ^= 1;
    fs::write(&backup, bytes).unwrap();
    let failure = verify();
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("checksum mismatch"));
    let bad = destination.0.join("invalid");
    assert!(!restore(&bad).status.success());
    assert!(!bad.exists());
    let unavailable = destination.0.join("missing/backup.db");
    let failure = Command::new(BIN)
        .arg("backup")
        .arg(&dir.0)
        .arg(&unavailable)
        .output()
        .unwrap();
    assert!(!failure.status.success() && !unavailable.exists());
    assert_eq!(app.get("/").matches("<mark>").count(), 21);
}

#[test]
fn valid_checksum_cannot_mask_an_invalid_release_or_broken_foreign_key() {
    use sha2::{Digest, Sha256};
    let dir = Directory::new("semantic");
    let app = Running::start(&dir, SEED);
    assert!(app.control("LISP/1 SNAPSHOT offline").starts_with("ok "));
    let copy = dir.0.join("snapshot-offline.sqlite3");
    for sql in [
        "UPDATE releases SET source='(defn check () false)'",
        "PRAGMA foreign_keys=OFF; DELETE FROM releases;",
    ] {
        rusqlite::Connection::open(&copy)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let hash = Sha256::digest(fs::read(&copy).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let result = Command::new(BIN)
            .arg("verify-backup")
            .arg(&copy)
            .arg(hash)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("checksum mismatch"));
    }
}

#[test]
fn private_metrics_cover_rejections_releases_and_lock_contention() {
    let dir = Directory::new("metrics");
    let app = Running::start(&dir, SEED);
    assert!(app.control("LISP/1 PROBE").starts_with("ok "));
    app.request("PUT", "/products", "{}", false, 401);
    app.request("GET", "/metrics", "", false, 404);
    app.put("private-sku");
    assert!(app.control("LISP/1 PUBLISH 1\n(").starts_with("error "));
    assert_eq!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}{FEATURE}")),
        "ok 2\n"
    );
    let db = rusqlite::Connection::open(dir.0.join("image.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    // GET traffic can still flow when the process can't obtain the writer lock.
    assert!(app.get("/products").contains("private-sku"));
    assert!(app.control("LISP/1 PROBE").starts_with("error "));
    db.execute_batch("ROLLBACK").unwrap();
    assert!(app.control("LISP/1 PROBE").contains("\"ready\":true"));
    let metrics = Command::new(BIN)
        .arg("metrics")
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(metrics.status.success());
    let text = String::from_utf8(metrics.stdout).unwrap();
    for expected in [
        "lisp_release_version 2",
        "lisp_releases_total 1",
        "lisp_release_failures_total 1",
        "lisp_probe_failures_total 1",
        "lisp_db_errors_total 1",
        "lisp_http_responses_total{class=\"2xx\"} 2",
        "lisp_http_responses_total{class=\"4xx\"} 2",
        "lisp_http_unauthorized_total 1",
        "lisp_http_request_seconds_count 4",
        "lisp_http_request_seconds_bucket{le=\"+Inf\"} 4",
        "lisp_publication_seconds_count 2",
    ] {
        assert!(
            text.lines().any(|x| x == expected),
            "missing {expected} in {text}"
        );
    }
    assert!(!text.contains("private-sku") && !text.contains(&app.token));
}

#[test]
fn detached_database_stops_writes_and_fails_readiness() {
    let dir = Directory::new("detached");
    let app = Running::start(&dir, SEED);
    let db = dir.0.join("image.sqlite3");
    let offline = dir.0.join("offline.sqlite3");
    fs::rename(&db, &offline).unwrap();
    assert!(app.control("LISP/1 PROBE").starts_with("error "));
    assert!(
        app.control(&format!("LISP/1 PUBLISH 1\n{SHOP}"))
            .starts_with("error ")
    );
    app.request(
        "PUT",
        "/products",
        r#"{"sku":"a","title":"Apple","cents":99}"#,
        true,
        500,
    );
    assert_eq!(app.get("/products"), "{}");
    fs::rename(&offline, &db).unwrap();
    assert!(app.control("LISP/1 PROBE").starts_with("ok "));
}

#[test]
fn monitor_can_scrape_during_blocked_probe() {
    let dir = Directory::new("blocked-probe");
    let app = Running::start(&dir, SEED);
    let db = rusqlite::Connection::open(dir.0.join("image.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| app.control("LISP/1 PROBE"));
        assert!(
            app.control("LISP/1 METRICS")
                .contains("lisp_http_request_seconds_count")
        );
        assert!(waiting.join().unwrap().starts_with("error "));
    });
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn state_dependent_releases_rebuild_across_writes_and_restarts() {
    let dir = Directory::new("load-dependencies");
    let app = Running::start(&dir, SEED);
    let program = r#"LISP/1 PUBLISH 1
        (defonce state (object))
        (defn read-state () state)
        (defmacro at-load () (list 'quote (read-state)))
        (def snapshot (at-load))
        (defn check () (= snapshot state))
        (defn request (m p v)
          (if (= m "GET") (list 200 "json" snapshot)
            (do (set! state v) (list 200 "json" state))))"#;
    assert_eq!(app.control(program), "ok 2\n");
    for v in ["1", "2"] {
        assert_eq!(app.request("PUT", "/", v, true, 200), v);
        assert_eq!(app.get("/"), v);
    }
    drop(app);
    let app = Running::start(&dir, "-");
    assert_eq!(app.get("/"), "2");
    // A constant initializer that happens to match today's value must still
    // prevent a write that would be overwritten at the next boot.
    assert_eq!(
        app.control(
            "LISP/1 PUBLISH 2\n(def state 2) (defn check () true)
        (defn request (m p v) (if (= m \"GET\") (list 200 \"json\" state)
            (do (set! state v) (list 200 \"json\" state))))"
        ),
        "ok 3\n"
    );
    app.request("PUT", "/", "3", true, 500);
    assert_eq!(app.get("/"), "2");
}
