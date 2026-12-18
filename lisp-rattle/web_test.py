"""Private FastCGI protocol tests against the real packaged merchant editor."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import hashlib
import json
from pathlib import Path
import resource
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile

binary = str(Path(sys.argv[1]).resolve())
pack = [sys.executable, "examples/editor/pack.py"]
source = subprocess.check_output(pack, text=True)
feature = subprocess.check_output(pack + ["--feature"], text=True)


@contextmanager
def service(root, seed="-", limit=None):
    def small_files():
        signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
        resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
    with subprocess.Popen([binary, "web", seed, root], stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True,
                          preexec_fn=small_files if limit else None) as process:
        try:
            assert select.select([process.stdout], [], [], 12)[0], "web startup timeout"
            assert process.stdout.readline() == "ready\n", process.stderr.read()
            for name in ("owner.sock", "web.sock", "write.token"):
                assert (root / name).stat().st_mode & 0o777 == 0o600
            yield process.pid
        finally:
            process.kill()
            process.wait(timeout=10)


def control(root, command, success=True):
    data = command if isinstance(command, str) else json.dumps(command)
    result = subprocess.run([binary, "send", root / "owner.sock"], text=True,
                            input=data, capture_output=True, timeout=12)
    if success:
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)
    assert result.returncode == 1 and result.stderr


def record(kind, payload=b""):
    padding = -len(payload) % 8
    return struct.pack(">BBHHBB", 1, kind, 27, len(payload), padding, 0) + payload + bytes(padding)


def stream(kind, data, width):
    return b"".join(record(kind, data[i:i+width]) for i in range(0, len(data), width)) + record(kind)


def fieldsize(text):
    return bytes([len(text)]) if len(text) < 128 else struct.pack(">I", 0x80000000 + len(text))


def encode(fields, body):
    # Exercise both length encodings, split parameter fields, payloads and padding.
    fields += [("HTTP_USER_AGENT", "x" * 182)]
    pairs = [(name.encode(), value.encode()) for name, value in fields]
    params = b"".join(fieldsize(k) + fieldsize(v) + k + v for k, v in pairs)
    return record(1, struct.pack(">HB5x", 1, 0)) + stream(4, params, 23) + stream(5, body, 16384)


def connect(root):
    peer = socket.socket(socket.AF_UNIX)
    peer.settimeout(10)
    peer.connect(str(root / "web.sock"))
    return peer


def request(root, method="GET", path="/", body=b"", key=None, mime="application/json", status=200,
            extra=()):
    fields = [("REQUEST_METHOD", method), ("REQUEST_URI", path), ("CONTENT_TYPE", mime),
              ("CONTENT_LENGTH", str(len(body))), *extra]
    if key:
        fields.append(("HTTP_AUTHORIZATION", "Bearer " + key))
    with connect(root) as peer:
        peer.sendall(encode(fields, body))
        parts = []
        with peer.makefile("rb") as file:
            while True:
                version, kind, ident, n, pad, _ = struct.unpack(">BBHHBB", file.read(8))
                assert version == 1 and ident == 27
                data = file.read(n)
                assert len(data) == n and len(file.read(pad)) == pad
                if kind == 3:
                    assert data == bytes(8) and parts[-1] == b""
                    break
                assert kind == 6
                parts.append(data)
    head, body = b"".join(parts).split(b"\r\n\r\n", 1)
    headers = dict(row.split(": ", 1) for row in head.decode().split("\r\n"))
    codes = status if isinstance(status, tuple) else (status,)
    assert int(headers["Status"].split(" ", 1)[0]) in codes, headers["Status"]
    assert headers["Content-Length"] == str(len(body)) and headers["Cache-Control"] == "no-store"
    assert headers["X-Content-Type-Options"] == "nosniff"
    if status == 401:
        assert headers["WWW-Authenticate"] == "Bearer"
    if status == 405:
        assert headers["Allow"] == "GET, POST, PUT, DELETE"
    if path == "/edit" and method == "GET":
        assert "script-src 'self'" in headers["Content-Security-Policy"]
    return body.decode()


def edit(item, expected=None):
    return json.dumps(dict(expected=expected, next=item), ensure_ascii=False).encode()


def exercise(tmp):
    root = tmp / "image"
    root.mkdir(mode=0o700)
    seed = tmp / "shop.lisp"
    seed.write_text(source)
    product = dict(sku="m", title="茶 & Mint", cents=305)
    probe = ["control", "LISP/1 PROBE"]
    with service(root, seed):
        keyfile = root / "write.token"
        key = keyfile.read_text()
        assert len(key) == 64 and len(bytes.fromhex(key)) == 32
        assert control(root, probe) == ["ready", 1]
        assert "Store editor" in request(root, path="/edit")
        assert "Bearer" in request(root, path="/editor.js")
        request(root, "POST", "/edit", edit(product), status=401)
        request(root, "POST", "/edit", edit(product), "wrong", status=401)
        request(root, "POST", "/edit", edit(product), key, "text/plain", 415)
        request(root, "POST", "/edit", b"bad", key, status=400)
        request(root, "POST", "/edit", edit(product), key, extra=[("CONTENT_LENGTH", "0")], status=400)
        request(root, "GET", "/", b"unexpected", status=400)
        request(root, "PATCH", "/products", status=405)
        request(root, "GET", "/" + "x" * 4096, status=414)
        request(root, "POST", "/owner.sock", json.dumps(probe).encode(), key, status=404)
        assert request(root, path="/products") == "{}"
        with connect(root) as slow:
            slow.sendall(b"\x01")
            assert control(root, "LISP/1 PROBE") == ["ready", 1]
            assert json.loads(request(root, path="/health"))["ok"]
            assert json.loads(request(root, "POST", "/edit", edit(product), key)) == product
            assert slow.recv(1) == b""
        # Occupy every responder with an incomplete record. Owner commands
        # must still complete before those connections hit their deadlines.
        with ExitStack() as clients:
            peers = [clients.enter_context(connect(root)) for _ in range(4)]
            for peer in peers:
                peer.sendall(b"\x01")
            assert control(root, probe) == ["ready", 1]
            assert not select.select(peers, [], [], 0)[0]
            assert json.loads(request(root, path="/products")) == {"m": product}
            assert all(peer.recv(1) == b"" for peer in peers)
        request(root, "POST", "/edit", edit(product), key, status=409)
        assert "茶 &amp; Mint" in request(root)
        assert control(root, ["control", "LISP/1 PUBLISH 1\n" + feature]) == ["reloaded", 2]
        control(root, ["control", "LISP/1 PUBLISH 1\n" + source], False)
        assert "<mark>$3.05</mark>" in request(root)
        # Force the staged data write to fail after evaluation.
        stage = root / ".rattle-stage"
        stage.mkdir()
        request(root, "POST", "/edit", edit(None, product), key, status=500)
        stage.rmdir()
        assert json.loads(request(root, path="/products")) == {"m": product}
        keyfile.write_text("0" * 64)
        for cmd in (probe, "LISP/1 PROBE"):
            control(root, cmd, False)
        request(root, "POST", "/edit", edit(None, product), key, status=503)
        keyfile.write_text(key)
        assert control(root, probe) == ["ready", 2]
        metrics = subprocess.check_output([binary, "metrics", root / "owner.sock"], text=True, timeout=12)
        for metric in ("releases_total 1", "release_failures_total 1", "probe_failures_total 2",
                       "http_unauthorized_total 2", "http_transport_errors_total 5",
                       "db_errors_total 2", "release_version 2"):
            assert "lisp_" + metric + "\n" in metrics, metric
        snap = control(root, ["control", "LISP/1 SNAPSHOT ready"])
        blob = (root / snap[1]).read_bytes()
        assert key.encode() not in blob and hashlib.sha256(blob).hexdigest() == snap[2]
        head = root / "state"
        head.rename(root / "moved")
        for cmd in (probe, "LISP/1 PROBE"):
            control(root, cmd, False)
        metrics = subprocess.check_output([binary, "metrics", root / "owner.sock"], text=True, timeout=12)
        assert "lisp_probe_failures_total 4\n" in metrics
        (root / "moved").rename(head)
    # A five-byte test write would pass here. A same-size commit must fail.
    with service(root, limit=32):
        control(root, probe, False)
        request(root, "POST", "/edit", edit(None, product), key, status=500)
        assert json.loads(request(root, path="/products")) == {"m": product}
    with service(root):
        assert control(root, probe) == ["ready", 2]
        old = root / "old.sock"
        (root / "web.sock").rename(old)
        with socket.socket(socket.AF_UNIX) as other:
            other.bind(str(root / "web.sock"))
            (root / "web.sock").chmod(0o600)
            control(root, probe, False)
            control(root, "LISP/1 PROBE", False)
    with service(root):
        assert control(root, probe) == ["ready", 2]
        assert "<mark>$3.05</mark>" in request(root)
        assert control(root, ["control", "LISP/1 ROLLBACK 2 1"]) == ["reloaded", 3]
        assert "<mark>" not in request(root)
        assert json.loads(request(root, path="/products")) == {"m": product}
        # All clients saw the same original item. Exactly one edit may commit.
        def race(i):
            new = dict(product, cents=400 + i)
            return request(root, "POST", "/edit", edit(new, product), key, status=(200,409))
        with ThreadPoolExecutor(max_workers=8) as pool:
            answers = list(pool.map(race, range(16)))
        assert answers.count("catalog changed") == 15
        winner = json.loads(next(answer for answer in answers if answer != "catalog changed"))
        assert json.loads(request(root, path="/products")) == {"m": winner}
        # Multi-record body and response through the same native transport.
        big = source + '\n(defn request (method path body) (list 200 "text" "' + "x" * 70000 + '"))'
        big += '\n(defn check () true)'
        assert control(root, ["control", "LISP/1 PUBLISH 3\n" + big]) == ["reloaded", 4]
        assert request(root, "POST", "/large", b'"' + b'z' * 75000 + b'"', key) == "x" * 70000
        assert control(root, ["control", "LISP/1 ROLLBACK 4 3"]) == ["reloaded", 5]
    restored = tmp / "copy"
    restored.mkdir(mode=0o700)
    subprocess.run([binary, "restore", root / snap[1], snap[2], restored], timeout=15, check=True)
    with service(restored):
        assert (restored / "write.token").read_text() != key
        request(restored, "POST", "/edit", edit(None, product), key, status=401)
        assert json.loads(request(restored, path="/products")) == {"m": product}


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        exercise(Path(tmp))
    print("FastCGI editor, simultaneous edits, admission, transport, reload, restart and restore passed")
