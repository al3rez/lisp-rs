#!/usr/bin/env python3
"""Exercise an offline upgrade on private SQLite copies of a mock Bazaar.

No requests go to the source instance. Both copies use loopback, and the
original mock processor remains separate for the rollback rehearsal.
"""
import argparse
from contextlib import closing, contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def reader(file):
    return closing(sqlite3.connect(file.resolve().as_uri() + "?mode=ro", uri=True, timeout=3))


def copy_store(source, work):
    settings = json.loads((source / "bazaar.json").read_text())
    require(settings.get("payments") == "mock", "only mock stores can be rehearsed")
    require(not (source / "stripe.key").exists(), "refusing a store with live provider credentials")
    work.mkdir(mode=0o700)
    for name in ["bazaar.json", "mock-stripe.key", "mock-webhook.secret"]:
        path = source / name
        require(path.is_file() and not path.is_symlink(), f"invalid {name}")
        shutil.copyfile(path, work / name)
    for name in ["bazaar.sqlite3", "mock-stripe.sqlite3"]:
        if name.startswith("mock") and not (source / name).exists():
            continue
        require(not (source / name).is_symlink(), "symlinked database")
        with reader(source / name) as db, closing(sqlite3.connect(work / name)) as backup:
            db.backup(backup)
            check_db(backup)


def check_db(db):
    require(db.execute("pragma integrity_check").fetchall() == [("ok",)], "SQLite integrity check failed")
    require(not db.execute("pragma foreign_key_check").fetchall(), "broken database references")


def digest(db, table, columns):
    h = hashlib.sha256()
    for row in db.execute(f'SELECT {columns} FROM "{table}" ORDER BY {columns}'):
        h.update(repr(row).encode())
        h.update(b"\n")
    return h.digest()


def compare(before, after):
    with reader(before / "bazaar.sqlite3") as old, reader(after / "bazaar.sqlite3") as new:
        check_db(new)
        require(new.execute("pragma user_version").fetchone() == (3,), "expected schema 3")
        for (table,) in old.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"):
            require(table.replace("_", "").isalnum(), "unexpected table name")
            columns = ",".join('"' + col[1].replace('"', '""') + '"' for col in old.execute(f'pragma table_info("{table}")'))
            require(digest(old, table, columns) == digest(new, table, columns), f"{table} changed")
        if old.execute("pragma user_version").fetchone()[0] < 3:
            with reader(before / "mock-stripe.sqlite3") as ledger:
                for name, columns in [("sessions", "id,idem,intent,body"), ("refunds", "id,idem,intent")]:
                    require(digest(ledger, name, columns) == digest(new, "mock_" + name, columns),
                            f"payment {name} changed")


def control(binary, work, action, *args):
    return json.loads(subprocess.check_output([binary, action, work, *args], timeout=20))


def seed_visitor(work):
    token = secrets.token_hex(32)
    state = dict(rev=1, signed=False, cart={"hearts": 1}, wish={}, orders=[], ratings={}, bids={})
    with closing(sqlite3.connect(work / "bazaar.sqlite3")) as db, db:
        if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='classic_sessions'").fetchone():
            return None
        db.execute("INSERT INTO classic_sessions(token,data,expires) VALUES(?,?,?)",
                   (hashlib.sha256(token.encode()).hexdigest(), json.dumps(state), int(time.time()) + 3600))
    settings = json.loads((work / "bazaar.json").read_text())
    prefix = "__Host-" if settings["public_url"].startswith("https://") else ""
    return f"{prefix}bz_classic={token}"


def pages(port, visitor):
    cases = [("/healthz", "ok"), ("/classic", "April 7, 2000"),
                         ("/classic/search?dept=Electronics", "dept=Electronics' aria-current='page'"),
                         ("/", "<html")]
    if visitor:
        cases.append(("/classic/cart", "Hearts in Atlantis"))
    for path, marker in cases:
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=6)) as conn:
            conn.request("GET", path, headers={"Cookie": visitor} if visitor else {})
            response = conn.getresponse()
            body = response.read().decode()
            require(response.status == 200 and marker in body, f"invalid {path}")


@contextmanager
def running(binary, work, renderer, visitor):
    env = dict(os.environ)
    env.pop("LISP_RATTLE_RENDERER", None)
    if renderer:
        env["LISP_RATTLE_RENDERER"] = str(renderer.resolve(strict=True))
        checksum = hashlib.sha256(renderer.read_bytes()).hexdigest()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    proc = subprocess.Popen([binary, "bazaar", "-", work, str(port)], stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, env=env)
    try:
        deadline = time.monotonic() + 12
        while proc.poll() is None and time.monotonic() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.3):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError(f"candidate did not start, exit {proc.poll()}")
        require(control(binary, work, "probe")["ready"], "store is not ready")
        pages(port, visitor)
        status = control(binary, work, "status")
        worker = status.get("renderer", {})
        if renderer:
            require(worker.get("mode") == "process" and worker.get("sha256") == checksum
                    and worker.get("renders", 0) > 0, "wrong or unused renderer")
        else:
            require(worker.get("mode", "embedded") == "embedded", "unexpected renderer")
        yield status, port
    finally:
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=10)


def checkout_theme(work, binary, renderer, visitor, theme):
    # This copy is disposable. Add one guest cart without submitting an order.
    with closing(sqlite3.connect(work / "bazaar.sqlite3")) as db, db:
        product = db.execute("""SELECT s.id,s.slug,v.id FROM stores s
            JOIN products p ON p.store=s.id JOIN variants v ON v.product=p.id
            WHERE s.published=1 AND p.status='active' ORDER BY v.id LIMIT 1""").fetchone()
        require(product, "checkout rehearsal requires a published product")
        store, slug, variant = product
        token = secrets.token_hex(32)
        cart = f"{token}:{store}"
        db.execute("INSERT INTO carts VALUES(?,?,?)", (cart, store, int(time.time())))
        db.execute("INSERT INTO cart_items VALUES(?,?,1)", (cart, variant))
        prior = db.execute("SELECT source FROM releases JOIN live USING(version)").fetchone()[0]
    secure = json.loads((work / "bazaar.json").read_text())["public_url"].startswith("https://")
    cookie = ("__Host-" if secure else "") + "bz_cart=" + token

    def check(port):
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=6)) as conn:
            conn.request("GET", f"/s/{slug}/cart", headers={"Cookie": cookie})
            response = conn.getresponse()
            body = response.read()
            require(response.status == 200 and re.search(rb'name=review value="[0-9a-f]{64}"', body),
                    "missing basket review in the published checkout")

    with running(binary, work, renderer, visitor) as (before, port):
        version = before["version"]
        require(control(binary, work, "publish", str(version), theme) == version + 1, "publish failed")
        check(port)
    with running(binary, work, renderer, visitor) as (after, port):
        require(after["version"] == version + 1, "published checkout lost after restart")
        check(port)
        require(control(binary, work, "rollback", str(version + 1), str(version)) == version + 2, "rollback failed")
        require(control(binary, work, "probe") == dict(ready=True, version=version + 2), "rollback probe failed")
    with reader(work / "bazaar.sqlite3") as db:
        require(db.execute("SELECT source FROM releases JOIN live USING(version)").fetchone() == (prior,),
                "rollback did not restore the prior theme")
        require(db.execute("SELECT variant,quantity FROM cart_items WHERE cart=?", (cart,)).fetchall() == [(variant, 1)],
                "checkout rehearsal changed the basket")
    print("Checkout theme publish, reviewed basket, restart and rollback passed")


def rehearse(source, binary, previous, renderer, previous_renderer, theme=None):
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="bz-check-", dir="/tmp") as tmp:
        baseline = Path(tmp) / "before"
        candidate = Path(tmp) / "next"
        copy_store(source, baseline)
        visitor = seed_visitor(baseline)
        copy_store(baseline, candidate)
        with running(binary, candidate, renderer, visitor) as (status, _):
            require(status.get("engine_source") == "lisp-rattle", "unexpected engine")
            receipt = control(binary, candidate, "snapshot", "migration")
            snapshot = candidate / "snapshot-migration.sqlite3"
            require(hashlib.sha256(snapshot.read_bytes()).hexdigest() == receipt["sha256"], "snapshot hash mismatch")
        compare(baseline, candidate)
        with running(binary, candidate, renderer, visitor) as (reopened, _):
            for observed in (status, reopened):
                for field in ("pid", "renders", "restarts", "classic_views", "classic_changes", "merchant_views", "merchant_checks", "search_batches", "search_requests", "cart_checks", "checkout_checks", "start_checks", "payment_checks"):
                    observed.get("renderer", {}).pop(field, None)
            require(status == reopened, "candidate status changed after restart")
        compare(baseline, candidate)
        if theme:
            checkout_theme(candidate, binary, renderer, visitor, theme)
        if previous:
            with running(previous, baseline, previous_renderer, visitor) as (prior, _):
                for key in ["stores", "products", "version", "paid_orders", "pending_orders"]:
                    require(status[key] == prior[key], f"rollback mismatch for {key}")
            print("Previous host reopened the pre-upgrade copy")
        print("Migration, imported ledger, snapshot and restart passed",
              {k: status[k] for k in ("version", "stores", "products", "paid_orders", "pending_orders", "build")})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/lisp-rs"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--renderer", type=Path, default=os.getenv("LISP_RATTLE_RENDERER"))
    parser.add_argument("--previous-renderer", type=Path)
    parser.add_argument("--checkout-theme", type=Path, help="publish and roll back a checkout theme on the copy")
    args = parser.parse_args()
    if args.previous_renderer and not args.previous:
        parser.error("--previous-renderer requires --previous")
    rehearse(args.source.resolve(), args.binary.resolve(), args.previous, args.renderer, args.previous_renderer, args.checkout_theme)
