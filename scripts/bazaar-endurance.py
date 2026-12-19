#!/usr/bin/env python3
"""Run a disposable Bazaar with pinned binaries and synthetic orders."""
import argparse
from contextlib import closing
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import sqlite3
import subprocess as sp
import tempfile
import time
import urllib.parse

ROOT = Path(__file__).resolve().parents[1]


def exercise(work, args):
    host = Path(shutil.copy2(args.host, work / "host"))
    theme = shutil.copy2(ROOT / "examples/amazon/theme.lisp", work / "theme.lisp")
    env = dict(os.environ)
    env.pop("LISP_RATTLE_RENDERER", None)
    if args.renderer:
        env["LISP_RATTLE_RENDERER"] = str(shutil.copy2(args.renderer, work / "worker"))
    db = work / "shop"
    db.mkdir(mode=0o700)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    (db / "bazaar.json").write_text(json.dumps({"payments": "mock", "public_url": origin}))
    requests = orders = restarts = worker_kills = peak = 0
    version = 1
    app = None

    def control(cmd, *parts):
        return json.loads(sp.check_output([host, cmd, db, *parts], timeout=12))

    def launch(seed):
        nonlocal app
        app = sp.Popen([host, "bazaar", seed, db, str(port)], env=env,
                       stdin=sp.DEVNULL, stdout=sp.PIPE, text=True)
        assert select.select([app.stdout], [], [], 15)[0] and app.stdout.readline().strip() == origin
        assert control("probe") == {"ready": True, "version": version}

    def request(path, cookie="", post=None, code=None):
        nonlocal requests
        headers = {"Origin": origin, "Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie}
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as c:
            c.request("GET" if post is None else "POST", path, post, headers)
            reply = c.getresponse()
            data = reply.read()
            assert reply.status == (code or (200 if post is None else 303)), (reply.status, requests)
            requests += 1
            return data, reply.getheader("Set-Cookie", "").split(";")[0], reply.getheader("Location", "")

    def buy():
        nonlocal orders
        _, buyer, _ = request("/s/kiln/cart/add", post="variant=1&quantity=1")
        request("/s/kiln/cart", buyer, "q1=2")
        request("/s/kiln/cart", buyer, "q1=1")
        cart_page = request("/s/kiln/cart", buyer)[0]
        review = re.search(rb'name=review value="([a-f0-9]{64})"', cart_page)[1].decode()
        pay = request("/s/kiln/checkout", buyer, "total=1200&review=" + review)[2]
        assert pay.startswith(origin + "/mock-stripe/pay/")
        request("/s/kiln/checkout", buyer, "", 409)
        address = urllib.parse.urlencode(dict(email="test@example.org", name="Buyer", line1="1 Main St",
                                             city="Town", postal="12345", country="US", card="4242424242424242"))
        receipt = request(pay[len(origin):], buyer, address)[2]
        assert receipt.startswith(origin + "/s/kiln/order/")
        assert b"Payment received" in request(receipt[len(origin):], buyer)[0]
        request(pay[len(origin):], buyer, address, 410)
        orders += 1

    def verify(event):
        nonlocal peak
        assert request("/classic/cart", visitor)[0] == cart
        assert b"/classic/camera.jpg" in request("/classic/search?q=camera&dept=Electronics", visitor)[0]
        status = control("status")
        assert status["version"] == version and status["paid_orders"] == orders
        assert status["pending_orders"] == 0 and status["unresolved"]["count"] == 0
        assert control("probe") == {"ready": True, "version": version}
        pids = [app.pid]
        renderer = status["renderer"]
        if args.renderer:
            assert renderer["mode"] == "process" and renderer["renders"] > 0
            assert renderer["classic_views"] > 0 and renderer["search_requests"] > 0
            if event == "checkpoint":
                assert renderer["classic_changes"] == 2 and renderer["payment_checks"] >= 1
                assert renderer["cart_checks"] == 4 and renderer["checkout_checks"] == renderer["start_checks"] == 1
                assert renderer["merchant_views"] > 0 and renderer["merchant_checks"] > 0
            pids.append(renderer["pid"])
        else:
            assert renderer["mode"] == "embedded"
        rss = sum(int(sp.check_output(["ps", "-p", str(pid), "-o", "rss="])) for pid in pids)
        peak = max(peak, rss)
        assert peak < 512 * 1024
        print(json.dumps(dict(event=event, elapsed_s=round(time.monotonic() - start, 2),
                              build=status["build"], renderer=renderer.get("sha256", "embedded"),
                              requests=requests, orders=orders, version=version, restarts=restarts,
                              worker_kills=worker_kills, rss_kib=rss, peak_sample_kib=peak)), flush=True)

    try:
        launch(theme)
        with closing(sqlite3.connect(db / "bazaar.sqlite3")) as conn, conn:
            conn.executescript("""
                INSERT INTO merchants VALUES(1,'shop@example.org','-',0);
                INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'kiln','Kiln','market','ink');
                INSERT INTO products VALUES(1,1,'cup','Cup','Handmade','wave','active',0);
                INSERT INTO variants VALUES(1,1,0,'',1200,NULL);
            """)
            conn.execute("INSERT INTO designs(store, version, name, headline, theme, accent, source, created) "
                         "VALUES(1,1,'Kiln','','market','ink',?,0)",
                         ((ROOT / "examples/amazon/summer.lisp").read_text(),))
        _, visitor, _ = request("/classic/add", post="id=hearts")
        cart = request("/classic/cart", visitor)[0]
        assert visitor and b"Hearts in Atlantis" in cart
        start = time.monotonic()
        tick = 0
        while time.monotonic() - start < args.seconds:
            before = time.monotonic()
            if tick and tick % args.restart_every == 0:
                app.kill()
                app.wait(timeout=12)
                launch("-")
                restarts += 1
            if tick % args.publish_every == 0:
                if args.renderer:
                    worker = control("status")["renderer"]["pid"]
                    assert worker > 1
                    os.kill(worker, signal.SIGKILL)
                    assert b"Hearts in Atlantis" in request("/classic/checkout", visitor)[0]
                    assert request("/classic/cart", visitor)[0] == cart
                    assert control("status")["renderer"]["restarts"] == 1
                    worker_kills += 1
                assert control("publish", str(version), theme) == version + 1
                version += 1
                _, other, _ = request("/classic/add", post="id=hearts")
                assert other and other != visitor
                assert request("/classic/place", other, "revision=1")[2] == "/classic/order/1002"
                request("/classic/place", other, "revision=1", 409)
                assert b"Hearts in Atlantis" in request("/classic/order/1002", other)[0]
                assert b"Summer sale" in request("/s/kiln")[0]
                buy()
                verify("checkpoint")
            assert b"Cup" in request("/s/kiln/p/cup")[0]
            assert request("/classic/cart", visitor)[0] == cart
            tick += 1
            time.sleep(max(0, min(args.interval - (time.monotonic() - before), args.seconds - (time.monotonic() - start))))
        app.kill()
        app.wait(timeout=12)
        launch("-")
        restarts += 1
        snapshot = control("snapshot", "final")
        backup = db / "snapshot-final.sqlite3"
        assert hashlib.sha256(backup.read_bytes()).hexdigest() == snapshot["sha256"]
        with closing(sqlite3.connect(backup)) as conn:
            for table in ("orders", "mock_sessions"):
                assert conn.execute(f"SELECT count(*) FROM {table}").fetchone() == (orders,)
            assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        verify("pass")
    finally:
        if app is not None:
            app.terminate()
            app.wait(timeout=12)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=ROOT / "target/release/lisp-rs")
    parser.add_argument("--renderer", type=Path)
    parser.add_argument("--seconds", type=int, default=48 * 3600)
    parser.add_argument("--interval", type=float, default=2)
    parser.add_argument("--publish-every", type=int, default=300, help="iterations per new release and order")
    parser.add_argument("--restart-every", type=int, default=1800, help="iterations per forced host restart")
    args = parser.parse_args()
    if not __debug__ or min(args.seconds, args.interval, args.publish_every, args.restart_every) <= 0:
        parser.error("requires Python assertions and positive parameters")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="bz-life-", dir="/tmp") as tmp:
        exercise(Path(tmp), args)
