#!/usr/bin/env python3
"""Rehearse the final cutover from a read-only snapshot of a live paired store.

The source writer stays running. A private copy is exported and retired with
the production reservation path, restored into a networkless Docker volume,
and checked against the copy and live TLS responses before cleanup.
"""
import argparse
from contextlib import closing, contextmanager
from hashlib import sha256
import http.client
import importlib.util
import json
import os
from pathlib import Path
import secrets
import select
import shutil
import socket
import sqlite3
import subprocess as sp
import sys
import tempfile
import time
from urllib.parse import urlencode, urlsplit

ROOT = Path(__file__).resolve().parents[1]
COMPOSE = ROOT / "ops/native-bazaar/compose.yaml"
sys.path.insert(0, str(ROOT / "ops/native-bazaar"))
from export import CONFIG, KEYS, directory, private  # noqa: E402

CUSTOMER = dict(email="buyer@example.test", name="Buyer", line1="1 Main", city="Portland",
                postal="97205", country="US", card="4242 4242 4242 4242")
DOCKER = ["docker"]


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def digest(data):
    return sha256(data).hexdigest()


def run(*args, env=None, timeout=300, check=True, input=None):
    r = sp.run(args, env=env, capture_output=True, text=True, timeout=timeout, input=input)
    if check and r.returncode:
        raise RuntimeError(f"exit {r.returncode}: {args[:6]}\nSTDOUT:{r.stdout[-2000:]}\nSTDERR:{r.stderr[-3000:]}")
    return r


def listen_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def review(page):
    import re
    total = re.search(rb"name=total value=(\d+)", page)
    token = re.search(rb'name=review value="([0-9a-f]{64})"', page)
    require(total and token, "missing checkout review")
    return dict(total=total[1].decode(), review=token[1].decode())


def db_digest(path):
    with closing(reader(path)) as c:
        c.execute("PRAGMA query_only=ON")
        names = [n for n, in c.execute(
            "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        out = {}
        for name in names:
            require(name.replace("_", "").isalnum(), "unexpected table name")
            rows = c.execute(f'SELECT * FROM "{name}"').fetchall()
            h = sha256()
            for row in sorted(rows, key=repr):
                h.update(repr(row).encode())
            out[name] = [len(rows), h.hexdigest()[:16]]
        return out


def reader(path):
    return sqlite3.connect(Path(path).as_uri() + "?mode=ro", uri=True)


def call(port, origin, host, path, cookie="", form=None, status=None):
    headers = {"Origin": origin, "Host": host, "Cookie": cookie,
               "Content-Type": "application/x-www-form-urlencoded"}
    body = urlencode(form) if form is not None else None
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as conn:
        conn.request("POST" if form is not None else "GET", path, body, headers)
        res = conn.getresponse()
        data = res.read()
        expected = status if status is not None else (303 if form is not None else 200)
        allowed = expected if isinstance(expected, (tuple, list)) else (expected,)
        require(res.status in allowed, f"unexpected status {res.status} at {path}: {data[:160]!r}")
        value = res.getheader("Set-Cookie", "")
        return data, (res.getheader("Location") or "").removeprefix(origin), value.split(";")[0]


def snapshot(source, origin, work):
    directory(source)
    require(not os.path.lexists(source / "stripe.key"), "refusing a non-mock store")
    private(source / "bazaar.initialized")
    config = private(source / CONFIG, (0o600, 0o640, 0o644))
    settings = json.loads(config.read_bytes())
    origins = {origin}
    if urlsplit(origin).port is None:
        origins.add(origin + ":443")
    require(settings.get("payments") == "mock"
            and settings.get("public_url", "").removesuffix("/") in origins,
            "mock store origin or payment mode mismatch")
    db = private(source / "bazaar.sqlite3")
    for suffix in ("-wal", "-shm", "-journal"):
        if os.path.lexists(str(db) + suffix):
            private(Path(str(db) + suffix))
    paired = work / "paired"
    paired.mkdir(mode=0o700)
    for name in (CONFIG, *KEYS):
        (paired / name).write_bytes(private(source / name).read_bytes())
        (paired / name).chmod(0o600)
    with closing(reader(source / "bazaar.sqlite3")) as live:
        live.execute("PRAGMA query_only=ON")
        with closing(sqlite3.connect(paired / "bazaar.sqlite3")) as copy:
            live.backup(copy)
            require(copy.execute("PRAGMA journal_mode=DELETE").fetchone() == ("delete",), "cannot seal copy")
            require(copy.execute("PRAGMA user_version").fetchone() == (3,), "expected schema 3")
            require(copy.execute("PRAGMA integrity_check(1)").fetchone() == ("ok",), "invalid snapshot")
            require(not copy.execute("PRAGMA foreign_key_check").fetchone(), "broken snapshot references")
    (paired / "bazaar.initialized").write_bytes(b"")
    (paired / "owner.lock").write_bytes(b"")
    for path in paired.iterdir():
        path.chmod(0o600)
    return paired


@contextmanager
def paired_host(binary, renderer, root, port):
    env = dict(os.environ)
    env.pop("LISP_RATTLE_RENDERER", None)
    if renderer:
        env["LISP_RATTLE_RENDERER"] = str(renderer)
    proc = sp.Popen([str(binary), "bazaar", "-", str(root), str(port)], env=env,
                    stdout=sp.PIPE, stderr=sp.PIPE, text=True)
    try:
        require(select.select([proc.stdout], [], [], 20)[0], "paired host did not start")
        line = proc.stdout.readline().strip()
        require(line.startswith(f"http://127.0.0.1:{port}"), f"paired host failed: {line}")
        yield
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=8)


def live_responses(origin, products, paid, assets):
    spec = importlib.util.spec_from_file_location("compare_native_store",
                                                  str(ROOT / "scripts/compare-native-store.py"))
    compare = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(compare)
    result = compare.responses(origin, products, assets)
    for token, slug in paid:
        path = f"/s/{slug}/order/{token}"
        result[path] = digest(sp.check_output([
            "curl", "-q", "--fail", "--silent", "--show-error", "--noproxy", "*",
            "--max-time", "12", origin + path]))
    for path in ("/healthz", "/login", "/signup", "/classic/checkout"):
        result[path] = digest(sp.check_output([
            "curl", "-q", "--fail", "--silent", "--show-error", "--noproxy", "*",
            "--max-time", "12", origin + path]))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("source", type=Path)
    parser.add_argument("origin")
    parser.add_argument("host", type=Path, help="installed paired host executable")
    parser.add_argument("--renderer", type=Path, default=os.getenv("LISP_RATTLE_RENDERER"))
    args = parser.parse_args()
    require(os.getuid() and os.getgid(), "expected an unprivileged account")
    binary = args.binary.resolve(strict=True)
    host = args.host.resolve(strict=True)
    source = args.source.absolute()
    require(digest(binary.read_bytes()) == args.sha256, "native binary digest mismatch")
    url = urlsplit(args.origin)
    require(url.scheme == "https" and url.hostname and url.path in ("", "/"),
            "expected an HTTPS origin without a path")
    origin, host_header = args.origin.rstrip("/"), url.netloc
    renderer = args.renderer.resolve(strict=True) if args.renderer else None
    ep = sp.check_output(["docker", "context", "inspect", "--format",
                          "{{.Endpoints.docker.Host}}"], text=True).strip()
    require(ep.startswith("unix:///") and Path(ep[7:]).is_socket(), "local Docker Unix socket required")
    os.umask(0o077)
    work = Path(tempfile.mkdtemp(dir="/tmp", prefix="cutover-rehearsal-"))
    work.chmod(0o700)
    name = "cutover-drill-" + secrets.token_hex(6)
    port = listen_port()
    env = dict(os.environ, STORE_USER=f"{os.getuid()}:{os.getgid()}", STORE_ORIGIN=origin,
               STORE_HOST=url.hostname, STORE_PORT=str(port), STORE_VOLUME=name,
               STORE_BINARY=str(binary), STORE_DIGEST=args.sha256, COMPOSE_PROJECT_NAME=name)
    paired = None
    success = False

    def compose(*cmd, timeout=120, check=True, input=None):
        return run(*DOCKER, "compose", "--env-file", "/dev/null", "-p", name, "-f", str(COMPOSE),
                   *cmd, env=env, timeout=timeout, check=check, input=input)

    def job(*cmd, mounts=(), timeout=120, check=True):
        flags = [x for mount in mounts for x in ("-v", mount)]
        return compose("run", "--rm", "-T", "--no-deps", *flags, "owner", *cmd,
                       timeout=timeout, check=check)

    try:
        paired = snapshot(source, origin, work)
        live_products = []
        live_paid = []
        with closing(sqlite3.connect(str(paired / "bazaar.sqlite3"))) as db:
            require(not db.execute("SELECT 1 FROM orders WHERE status='pending' LIMIT 1").fetchone(),
                    "wait for pending mock payments to settle before the cutover rehearsal")
            version, = db.execute("SELECT version FROM live WHERE id=1").fetchone()
            merchant, = db.execute("SELECT id FROM merchants ORDER BY id LIMIT 1").fetchone()
            variant, slug = db.execute("""SELECT v.id,s.slug FROM stores s
                JOIN products p ON p.store=s.id JOIN variants v ON v.product=p.id
                WHERE s.published=1 AND p.status='active' AND (v.stock IS NULL OR v.stock>0)
                ORDER BY CASE WHEN v.stock IS NULL THEN 1 ELSE 0 END,v.id LIMIT 1""").fetchone()
            stores = [row[0] for row in db.execute("SELECT slug FROM stores WHERE published=1 ORDER BY id")]
            products = [f"/s/{s}/p/{h}" for s, h in db.execute("""SELECT s.slug,p.handle FROM stores s
                JOIN products p ON p.store=s.id WHERE s.published=1 AND p.status='active'
                ORDER BY s.id,p.id LIMIT 201""")]
            live_products = [f"/s/{s}/p/{h}" for s, h in db.execute("""SELECT s.slug,p.handle FROM stores s
                JOIN products p ON p.store=s.id WHERE s.published=1 AND p.status='active'
                ORDER BY s.id,p.id LIMIT 201""")]
            live_paid = [tuple(row) for row in db.execute("""SELECT o.token,s.slug FROM orders o
                JOIN stores s ON s.id=o.store WHERE o.status='paid' ORDER BY o.id""")]
            # Add an authenticated merchant session to the disposable copy only.
            token = secrets.token_hex(32)
            session = f"__Host-bz_session={token}"
            db.execute("INSERT INTO sessions(token,merchant,csrf,expires) VALUES(?,?,?,?)",
                       (digest(token.encode()), merchant, secrets.token_hex(32), int(time.time()) + 3600))
            db.commit()

        # The paired host creates one late paid order and serves authenticated pages.
        with paired_host(host, renderer, paired, port):
            _, _, cart_cookie = call(port, origin, host_header, f"/s/{slug}/cart/add",
                                     form={"variant": variant, "quantity": 1}, status=303)
            require(cart_cookie.startswith("__Host-bz_cart="), "missing cart cookie")
            cart = call(port, origin, host_header, f"/s/{slug}/cart", cookie=cart_cookie)[0]
            _, pay, _ = call(port, origin, host_header, f"/s/{slug}/checkout", cookie=cart_cookie,
                             form=review(cart), status=303)
            require(pay.startswith("/mock-stripe/pay/"), f"unexpected checkout redirect {pay}")
            _, receipt, _ = call(port, origin, host_header, pay, cookie=cart_cookie,
                                 form=CUSTOMER, status=303)
            require(receipt.startswith(f"/s/{slug}/order/"), f"unexpected receipt redirect {receipt}")
            page = call(port, origin, host_header, receipt, cookie=cart_cookie)[0]
            require(b"Payment received" in page, "late mock payment did not complete")
            admin_paths = ["/admin", "/admin/products", "/admin/orders", "/admin/settings",
                           "/admin/design", "/admin/design.css"]
            admin_expected = {path: call(port, origin, host_header, path, cookie=session)[0]
                              for path in admin_paths}
            public_paths = ["/classic", "/", "/signup", "/login", receipt]
            for store in stores:
                public_paths.extend([f"/s/{store}", f"/s/{store}/theme.css"])
            public_paths.extend(products)
            public_paths.extend(f"/s/{store}/order/{token}" for token, store in live_paid)
            public_expected = {path: call(port, origin, host_header, path)[0]
                               for path in sorted(set(public_paths))}
        expected_db = db_digest(paired / "bazaar.sqlite3")
        live_hashes = live_responses(origin, live_products, live_paid, ROOT / "examples/bazaar")

        # Initialize a fresh native volume and run the documented cutover commands.
        run(*DOCKER, "volume", "create", "--label", "drill=" + name, name)
        compose("run", "--rm", "-T", "--no-deps", "--user", "0:0", "--cap-add", "CHOWN",
                "owner", "volume")
        archive, keys = work / "final", work / "keys"
        exported = run(sys.executable, "-B", str(ROOT / "ops/native-bazaar/export.py"),
                       str(paired), str(archive), str(keys), "--retire-for", origin,
                       env=env, timeout=360).stdout
        info = json.loads(exported)
        require(info.get("retired") is True and info.get("origin") == origin
                and info.get("version") == version, "unexpected retirement receipt")
        require(not (paired / CONFIG).exists()
                and (paired / "owner.lock").stat().st_mode & 0o777 == 0o400,
                "paired writer was not fenced")
        job("restore", info["sha256"], mounts=[f"{keys}:/credentials:ro", f"{archive}:/input:ro"],
            timeout=300)
        compose("up", "-d", "--wait", "--wait-timeout", "60", timeout=120)
        require(call(port, origin, host_header, "/healthz")[0] == b"ok", "native health check failed")
        status = json.loads(compose("exec", "-T", "owner", "/native", "status",
                                    "/state/private/shop").stdout)
        require(status["version"] == version and status["pending_orders"] == 0
                and status["unresolved"]["count"] == 0, f"unexpected native status {status}")
        for path, expected in public_expected.items():
            require(call(port, origin, host_header, path)[0] == expected,
                    f"public response differs after restore: {path}")
        for path, expected in admin_expected.items():
            require(call(port, origin, host_header, path, cookie=session)[0] == expected,
                    f"authenticated response or session differs after restore: {path}")
        for path, expected in live_hashes.items():
            require(digest(call(port, origin, host_header, path)[0]) == expected,
                    f"native response differs from live TLS: {path}")
        code = """import sqlite3,hashlib,json
db=sqlite3.connect('file:/state/private/shop/bazaar.sqlite3?mode=ro',uri=True)
out={}
for name, in db.execute("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"):
    h=hashlib.sha256()
    for row in sorted(db.execute(f'SELECT * FROM "{name}"').fetchall(),key=repr):
        h.update(repr(row).encode())
    out[name]=[db.execute(f'SELECT count(*) FROM "{name}"').fetchone()[0],h.hexdigest()[:16]]
print(json.dumps(out))
"""
        observed = json.loads(compose("exec", "-T", "owner", "python3", "-B", "-",
                                      input=code).stdout)
        require(observed == expected_db, "restored tables differ from the paired copy")
        success = True
        print(f"Release {version} matched {len(expected_db)} source tables, "
              f"{len(public_expected)} paired pages, {len(admin_expected)} authenticated pages "
              f"and {len(live_hashes)} live responses.")
        print("CUTOVER REHEARSAL PASSED")
    finally:
        try:
            compose("down", "--timeout", "12", timeout=60, check=False)
        except Exception:
            pass
        label = run(*DOCKER, "volume", "inspect", "--format", "{{.Labels.drill}}", name, check=False)
        if label.returncode == 0 and label.stdout.strip() == name:
            run(*DOCKER, "volume", "rm", name, check=False)
        if success:
            shutil.rmtree(work)
        else:
            print("Preserved private rehearsal directory", work)


if __name__ == "__main__":
    main()
