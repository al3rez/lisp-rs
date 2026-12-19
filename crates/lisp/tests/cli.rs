use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_lisp-rs");

fn pipe(args: &[&str], text: &str) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn multiline_repl_keeps_running_after_errors() {
    let output = pipe(&[], "(defn f (x)\n  (+ x 1))\n(f 10)\n(f)\n(f 41)\n");
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "#<fn user/f>\n11\n42\n"
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("expected 1 argument")
    );
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read},
        net::{Shutdown, TcpStream},
        os::unix::{fs::DirBuilderExt, net::UnixStream},
        process::Child,
        sync::Barrier,
        thread,
        time::Duration,
    };

    struct Demo {
        child: Child,
        socket: String,
        dir: String,
    }
    impl Drop for Demo {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_dir(&self.dir);
        }
    }

    fn get(addr: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "GET /shop HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
        reply.split_once("\r\n\r\n").unwrap().1.to_owned()
    }

    fn start(test: &str) -> (Demo, String) {
        let dir = format!("/tmp/lisp-rs-test-{}-{test}", std::process::id());
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let socket = format!("{dir}/control");
        let child = Command::new(BIN)
            .args(["serve", "../../tests/fixtures/counter.lisp", &socket])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut demo = Demo { child, socket, dir };
        let mut line = String::new();
        BufReader::new(demo.child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        (
            demo,
            line.trim().strip_prefix("http://").unwrap().to_owned(),
        )
    }

    #[test]
    fn a_running_http_server_hot_swaps_code_and_preserves_state() {
        let (mut demo, address) = start("reload");
        let addr = address.as_str();
        let send = |batch: &str| pipe(&["send", &demo.socket], batch);
        assert_eq!(get(addr), "v1 /shop #1");
        let reload = send(include_str!("../../../tests/fixtures/reload.lisp"));
        assert!(reload.status.success(), "{:?}", reload.stderr);
        assert_eq!(get(addr), "v2 /shop (visit 2)");
        let failed = send("(set! visits 999) (defn render (p n) 0) (/ 1 0)");
        assert!(!failed.status.success());
        assert!(
            String::from_utf8(failed.stderr)
                .unwrap()
                .contains("division by zero")
        );
        assert_eq!(get(addr), "v2 /shop (visit 3)");
        let metrics = send("LISP/1 METRICS");
        assert!(metrics.status.success());
        let report = String::from_utf8(metrics.stdout).unwrap();
        assert!(
            report.contains("lisp_http_request_seconds_count 3\n"),
            "{report}"
        );
        assert!(demo.child.try_wait().unwrap().is_none());
    }

    #[test]
    fn concurrent_clients_see_ordered_updates_and_contiguous_visits() {
        let (demo, addr) = start("load");
        let barrier = Barrier::new(5);
        let mut visits = thread::scope(|scope| {
            let clients: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        (0..100)
                            .map(|_| {
                                let body = get(&addr);
                                let (version, visit) = body
                                    .strip_prefix('v')
                                    .unwrap()
                                    .split_once(" /shop #")
                                    .unwrap();
                                (
                                    visit.parse::<usize>().unwrap(),
                                    version.parse::<usize>().unwrap(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            barrier.wait();
            for version in 2..=51 {
                let mut socket = UnixStream::connect(&demo.socket).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                write!(
                    socket,
                    r#"(defonce visits 0) (defn render (path n) (str "v{version} " path " #" n))"#
                )
                .unwrap();
                socket.shutdown(Shutdown::Write).unwrap();
                let mut reply = String::new();
                socket.read_to_string(&mut reply).unwrap();
                assert!(reply.starts_with("ok "), "{reply}");
            }
            clients
                .into_iter()
                .flat_map(|client| client.join().unwrap())
                .collect::<Vec<_>>()
        });
        // Request completion order is scheduler-dependent. The counter records
        // the order in which calls entered the image.
        visits.sort_unstable();
        assert_eq!(visits.len(), 400);
        for (i, &(visit, version)) in visits.iter().enumerate() {
            assert_eq!(visit, i + 1);
            assert!((1..=51).contains(&version));
        }
        assert!(visits.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        assert_eq!(get(&addr), "v51 /shop #401");
    }
}

#[test]
fn oversized_repl_input_is_rejected_before_parsing() {
    let mut source = String::from("(list\n");
    source.push_str(&" ".repeat(1048577 - source.len()));
    let output = pipe(&[], &source);
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("source exceeds 1 MiB")
    );
}

#[test]
fn invalid_memory_bound_fails_closed() {
    let output = Command::new(BIN)
        .env("LISP_MAX_AS_MIB", "0")
        .arg("--help")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("LISP_MAX_AS_MIB")
    );
}
