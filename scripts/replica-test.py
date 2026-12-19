#!/usr/bin/env python3
"""Exercise three real Raft members, three app processes and a TLS load balancer.
All sockets bind to loopback. No shared infrastructure or installed credentials.
"""

import concurrent.futures
import contextlib
import http.client
import json
import os
import secrets
import signal
import socket
import ssl
import subprocess as sp
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("LISP_BIN", ROOT / "target/release/lisp-rs")).resolve()
HOST = "127.0.0.1"


def wait(check, seconds=20):
    end = time.monotonic() + seconds
    while True:
        try:
            if check():
                return
        except (OSError, http.client.HTTPException):
            pass
        if time.monotonic() > end:
            raise RuntimeError(f"timeout waiting for {check}")
        time.sleep(0.1)


def ports(n):
    with contextlib.ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(n)]
        for s in sockets:
            s.bind((HOST, 0))
        return [s.getsockname()[1] for s in sockets]


def certificates():
    def openssl(*args):
        sp.run(["openssl", *args], check=True, stderr=sp.PIPE)

    openssl(
        "req",
        "-new",
        "-x509",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-days",
        "2",
        "-subj",
        "/CN=fixture",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
        "-addext",
        "subjectKeyIdentifier=hash",
    )
    for name, usage in [("client", "clientAuth"), ("server", "serverAuth,clientAuth")]:
        Path("ext").write_text(
            f"subjectAltName=IP:{HOST}\nextendedKeyUsage={usage}\nauthorityKeyIdentifier=keyid:always\n"
        )
        openssl(
            "req",
            "-new",
            "-nodes",
            "-newkey",
            "rsa:2048",
            "-subj",
            f"/CN={name}",
            "-keyout",
            name + ".key",
            "-out",
            "csr",
        )
        openssl(
            "x509",
            "-req",
            "-in",
            "csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "2",
            "-extfile",
            "ext",
            "-out",
            name + ".crt",
        )


def run(children):
    def start(name, args, **env):
        with open(name + ".log", "ab") as log:
            p = sp.Popen(args, stdin=sp.DEVNULL, stdout=log, stderr=log, env={**os.environ, **env})
        children.append(p)
        return p

    def stop(p):
        p.kill()
        p.wait(timeout=10)

    certificates()
    tls = ssl.create_default_context(cafile="ca.pem")
    admin = ssl.create_default_context(cafile="ca.pem")
    admin.load_cert_chain("client.crt", "client.key")
    *allocated, front = ports(10)
    peers, clients, workers = allocated[:3], allocated[3:6], allocated[6:]
    token = secrets.token_hex(32)

    def call(port, path="/products", method="GET", data=None, auth=token, ctx=None):
        c = (
            http.client.HTTPSConnection(HOST, port, context=ctx, timeout=6)
            if ctx
            else http.client.HTTPConnection(HOST, port, timeout=6)
        )
        try:
            headers = {"Content-Type": "application/json"}
            if method != "GET":
                headers["Authorization"] = "Bearer " + auth
            c.request(method, path, json.dumps(data) if data is not None else None, headers)
            r = c.getresponse()
            return r.status, r.read().decode()
        finally:
            c.close()

    def proxy(*args, **kw):
        return call(front, *args, **kw, ctx=tls)

    def url(port):
        return f"https://{HOST}:{port}"

    def member(i):
        peer, client = url(peers[i]), url(clients[i])
        return start(
            f"member{i}",
            [
                "etcd",
                "--name",
                f"m{i}",
                "--data-dir",
                f"data{i}",
                "--listen-client-urls",
                client,
                "--advertise-client-urls",
                client,
                "--listen-peer-urls",
                peer,
                "--initial-advertise-peer-urls",
                peer,
                "--initial-cluster",
                ",".join(f"m{j}={url(p)}" for j, p in enumerate(peers)),
                "--initial-cluster-state",
                "new",
                "--enable-grpc-gateway=true",
                "--auto-compaction-retention",
                "1h",
                "--log-level",
                "warn",
                "--cert-file",
                "server.crt",
                "--key-file",
                "server.key",
                "--trusted-ca-file",
                "ca.pem",
                "--peer-cert-file",
                "server.crt",
                "--peer-key-file",
                "server.key",
                "--peer-trusted-ca-file",
                "ca.pem",
                "--client-cert-auth",
                "--peer-client-cert-auth",
            ],
        )

    def healthy(i):
        return call(clients[i], "/health", ctx=admin)[0] == 200

    members = [member(i) for i in range(3)]
    wait(lambda: all(healthy(i) for i in range(3)))
    try:
        call(clients[0], "/v3/kv/range", "POST", {"key": "YQ=="}, ctx=tls)
    except (ssl.SSLError, ConnectionError, http.client.RemoteDisconnected):
        pass
    else:
        raise AssertionError("etcd accepted TLS without a client certificate")
    seed = ROOT / "tests/fixtures/shop.lisp"
    release = Path("next.lisp")
    release.write_text(seed.read_text() + (ROOT / "tests/fixtures/shop-feature.lisp").read_text())
    for i in range(3):
        d = Path(str(i))
        d.mkdir(mode=0o700)
        (d / "write.token").write_text(token)
        (d / "etcd.url").write_text(url(clients[i]))
        (d / "ca.pem").write_bytes(Path("ca.pem").read_bytes())
        (d / "client.pem").write_bytes(Path("client.crt").read_bytes() + Path("client.key").read_bytes())

    def worker(i, init="-"):
        p = start(f"worker{i}", [BIN, "replica", init, str(i), str(workers[i])])
        wait(lambda: p.poll() is not None or call(workers[i], "/_ready")[0] == 200)
        assert p.poll() is None, f"worker {i} exited"
        return p

    def control(i, cmd, *args, ok=True):
        r = sp.run([BIN, cmd, str(i), *args], timeout=10, text=True, capture_output=True, check=False)
        assert (r.returncode == 0) == ok, (cmd, r.stdout, r.stderr)
        return r.stdout.strip()

    # An untrusted CA must fail before any bootstrap write.
    ca = Path("0/ca.pem")
    ca.write_bytes(Path("client.crt").read_bytes())
    try:
        denied = sp.run([BIN, "replica", seed, "0", "0"], capture_output=True, timeout=10, check=False)
        assert denied.returncode
    finally:
        ca.write_bytes(Path("ca.pem").read_bytes())
    apps = [worker(0, seed)]
    # Concurrent bootstrap must never overwrite a running cluster.
    result = sp.run([BIN, "replica", seed, "1", "0"], capture_output=True, text=True, timeout=10, check=False)
    assert result.returncode and "already initialized" in result.stderr
    apps.extend([worker(1), worker(2)])
    start(
        "proxy",
        ["caddy", "run", "--config", ROOT / "ops/replica.Caddyfile", "--adapter", "caddyfile"],
        STORE_HOST=HOST,
        STORE_PORT=str(front),
        STORE_CERT="server.crt",
        STORE_KEY="server.key",
        LISP_WORKERS=" ".join(f"{HOST}:{w}" for w in workers),
        HOME=str(Path.cwd()),
        XDG_DATA_HOME=str(Path.cwd()),
        XDG_CONFIG_HOME=str(Path.cwd()),
    )
    wait(lambda: proxy() == (200, "{}"))

    def item(n):
        return {"sku": str(n), "title": f"Product {n}", "cents": 100 + n}

    assert proxy("/products", "PUT", item(0), auth="bad")[0] == 401
    assert proxy("/products", "PUT", item(0))[0] == 200
    assert all(json.loads(call(p)[1]) == {"0": item(0)} for p in workers)
    assert control(1, "publish", "1", release) == "2"
    assert all("<mark>" in call(p, "/")[1] for p in workers)
    control(2, "publish", "1", seed, ok=False)
    invalid = Path("broken.lisp")
    invalid.write_text("(defn request (m p b) (undefined-fn))")
    control(0, "publish", "2", invalid, ok=False)
    invalid.write_text(seed.read_text() + "\n;" + ("x" * 524288))
    assert (
        "512 KiB"
        in sp.run(
            [BIN, "publish", "0", "2", invalid], timeout=10, check=False, text=True, capture_output=True
        ).stderr
    )
    assert control(0, "rollback", "2", "1") == "3"
    assert all("<mark>" not in call(p, "/")[1] for p in workers)
    print("PASS authenticated writes, publication, stale release and rollback", flush=True)

    def edit(n):
        for _ in range(30):
            status, body = call(workers[n % 3], "/products", "PUT", item(n))
            if status == 200:
                assert json.loads(body) == item(n)
                return
            assert status == 409, status
            time.sleep(0.005)
        raise RuntimeError("write starved")

    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        list(pool.map(edit, range(1, 31)))
    expected = {str(n): item(n) for n in range(31)}
    assert all(json.loads(call(p)[1]) == expected for p in workers)
    apps[0].send_signal(signal.SIGSTOP)
    try:
        edit(31)
        expected["31"] = item(31)
        assert json.loads(call(workers[2])[1]) == expected
    finally:
        apps[0].send_signal(signal.SIGCONT)
    stop(apps[0])
    wait(lambda: proxy()[0] == 200)
    assert all(json.loads(proxy()[1]) == expected for _ in range(6))
    apps[0] = worker(0)
    print("PASS concurrent commits, paused worker, worker loss and rejoin", flush=True)

    def status(i):
        code, body = call(clients[i], "/v3/maintenance/status", "POST", {}, ctx=admin)
        assert code == 200, code
        return json.loads(body)

    leader = next(i for i in range(3) if (s := status(i))["leader"] == s["header"]["member_id"])
    a, b = [i for i in range(3) if i != leader]
    stop(members[leader])
    wait(lambda: healthy(a) and healthy(b))
    wait(lambda: proxy()[0] == 200)
    edit(33 + a)
    expected[str(33 + a)] = item(33 + a)
    assert json.loads(call(workers[b])[1]) == expected
    assert call(workers[leader])[0] == 503
    # Wait for active health checks to evict the disconnected worker.
    wait(lambda: all(proxy()[0] == 200 for _ in range(6)))
    assert proxy("/products", "PUT", item(40))[0] == 200
    expected["40"] = item(40)
    print("PASS leader loss, election and continued writes", flush=True)
    stop(members[a])
    assert call(workers[b])[0] == 503
    assert call(workers[b], "/products", "PUT", item(50))[0] == 503
    assert proxy("/products", "PUT", item(51))[0] in (502, 503, 504)
    members[a] = member(a)
    members[leader] = member(leader)
    wait(lambda: all(healthy(i) for i in range(3)))
    wait(lambda: proxy()[0] == 200)
    for i, p in enumerate(workers):
        assert json.loads(call(p)[1]) == expected
        assert json.loads(control(i, "probe"))["version"] == 3
    print("PASS no stale reads or accepted writes without quorum, full recovery", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("requires enabled assertions")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="lisp-ha-") as root:
        os.chdir(root)
        children = []
        try:
            run(children)
        except BaseException:
            for log in sorted(Path(".").glob("*.log")):
                print(log, log.read_text()[-650:])
            raise
        finally:
            for child in children:
                if child.poll() is None:
                    child.kill()
                child.wait()
            os.chdir(ROOT)
