"""Cross-host acceptance tests for native Bazaar. Only uses disposable mock data."""
import argparse
from hashlib import sha256
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import http.client
import json
from pathlib import Path
import re
import select
import socket
import sqlite3
import subprocess
import tempfile
from urllib.parse import urlencode

from fastcgi_client import exchange

assets = Path("examples/bazaar").resolve(strict=True)
shop = "/s/fieldwork"
cart = shop + "/cart"
add = cart + "/add"
checkout = shop + "/checkout"
customer = dict(email="buyer@example.test", name="Buyer", line1="1 Main", city="Portland",
                postal="97205", country="US", card="4242 4242 4242 4242")


def seed(file):
    with closing(sqlite3.connect(file)) as db, db:
        db.execute("PRAGMA foreign_keys=ON")
        db.executescript("""
            INSERT INTO merchants VALUES(1,'merchant@example.test','-',0),(2,'second@example.test','-',0);
            INSERT INTO stores(merchant,slug,name,theme,accent,shipping) VALUES
                (1,'fieldwork','Fieldwork','market','ink',400),(2,'other','Another','market','ink',0);
            INSERT INTO products VALUES
                (1,1,'speckled-mug','Speckled Mug','Café & <Clay>','wave','active',0),
                (2,1,'glass','Glass','Crystal','wave','active',1),
                (3,1,'hidden','Hidden','Secret','wave','draft',2),
                (4,2,'foreign','Foreign','Other','wave','active',0);
            INSERT INTO variants VALUES
                (1,1,0,'',1500,5),(2,2,0,'Amber',1500,NULL),(3,3,0,'',100,1),(4,4,0,'',1500,2);
        """)
        db.execute("INSERT INTO designs VALUES(1,1,'Fieldwork','','market','ink',?,0)",
                   ((assets / "summer.lisp").read_text(),))


@contextmanager
def running(args, ready):
    with subprocess.Popen(args, stdout=subprocess.PIPE) as proc:
        try:
            assert select.select([proc.stdout], [], [], 15)[0] and proc.stdout.readline().strip().decode() == ready
            yield proc
        finally:
            proc.kill()
            proc.wait(timeout=8)


def review(page):
    return dict(total=re.search(rb'name=total value=(\d+)', page)[1].decode(),
                review=re.search(rb'name=review value="([0-9a-f]{64})"', page)[1].decode())


def equal(path, expected, got):
    if expected != got:
        i = next((i for i, (a, b) in enumerate(zip(expected, got)) if a != b), min(len(expected), len(got)))
        raise AssertionError((path, i, expected[max(0, i-45):i+95], got[max(0, i-45):i+95]))


def test(root, binary, host, endurance=0):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    (root / "bazaar.json").write_text(json.dumps(dict(public_url=url, payments="mock")))
    file = root / "bazaar.sqlite3"
    args = [binary, "bazaar", assets, root, url]
    cookie = ""

    def rust(start="-"):
        return running([host, "bazaar", start, root, str(port)], url)

    def native():
        return running(args, "ready")

    def fetch(path, form=None, visitor=None):
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=8)) as conn:
            conn.request("POST" if form else "GET", path, body=urlencode(form) if form else None, headers={
                "Origin": url, "Cookie": cookie if visitor is None else visitor, "Content-Type": "application/x-www-form-urlencoded"})
            res = conn.getresponse()
            assert res.status == (303 if form else 200), (path, res.status, res.read()[:150])
            return res.read(), res.getheader("Set-Cookie", "").split(";")[0], res.getheader("Location", "").removeprefix(url)

    def request(path, form=None, status=None, visitor=None):
        body = form if isinstance(form, bytes) else urlencode(form).encode() if form is not None else b""
        fields = [("REQUEST_METHOD", "GET" if form is None else "POST"), ("REQUEST_URI", path),
                  ("HTTP_ORIGIN", url), ("HTTP_COOKIE", cookie if visitor is None else visitor),
                  ("CONTENT_TYPE", "application/x-www-form-urlencoded"), ("CONTENT_LENGTH", str(len(body)))]
        head, data = exchange(root, "classic.sock", fields, body)
        actual = int(head["Status"].split()[0])
        expected = status or (200 if form is None else 303)
        assert actual in ((expected,) if isinstance(expected, int) else expected), (path, actual, data[:100])
        assert int(head["Content-Length"]) == len(data)
        return data, head.get("Location"), head

    def sql(statement):
        with closing(sqlite3.connect(file)) as db, db:
            row = db.execute(statement).fetchone()
            return row[0] if row else None

    with rust(assets / "theme.lisp"):
        pass
    # A native-created store can go straight to the deployed host. Compare
    # the full schema, including checks, indexes and migration defaults.
    def schema(path):
        with closing(sqlite3.connect(path)) as db:
            return [(name, " ".join(sql.split())) for name, sql in db.execute(
                "SELECT name,sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")]

    copy = root / "fresh"
    init = [binary, "init-bazaar", assets, copy, url]
    subprocess.run(init, check=True)
    assert subprocess.run(init, capture_output=True).returncode
    for name in ("bazaar.json","mock-stripe.key","mock-webhook.secret","bazaar.sqlite3","bazaar.initialized"):
        assert (copy / name).stat().st_mode & 0o777 == 0o600
    assert schema(copy / "bazaar.sqlite3") == schema(file)
    with running([binary, "bazaar", assets, copy, url], "ready"):
        _, html = exchange(copy, "classic.sock", [("REQUEST_METHOD","GET"),("REQUEST_URI","/signup")], b"")
        assert b"name=password" in html
    with running([host, "bazaar", "-", copy, str(port)], url):
        assert b"name=password" in fetch("/signup")[0]
    print("Native initialization, permissions, schema parity, existing-directory refusal and Rust reopen passed")
    seed(file)
    paths = [shop, shop + "?q=Mug", shop + "/p/speckled-mug", shop + "/p/glass", cart,
             shop + "/theme.css", "/assets/fieldwork.webp", "/assets/wares.webp", "/assets/admin.css"]
    with rust():
        cookie = fetch(add, dict(variant=1, quantity=2))[1]
        assert cookie.startswith("bz_cart=")
        expected = {path: fetch(path)[0] for path in paths}
        assert b"Summer sale" in expected[shop]
        confirmation = review(expected[cart])
        assert confirmation["total"] == "2550"
    with native():
        for path in paths:
            equal(path, expected[path], request(path)[0])
        print("Rust and native pages, promotions, stylesheet, images and cart review match")
        request(shop + "/p/hidden", status=404)
        request(shop + "/p/foreign", status=404)
        request(add, dict(variant=4), 404)
        request(add, dict(variant=3), 404)
        saved = request(shop + "/save/speckled-mug", dict(save=1))[2]["Set-Cookie"].split(";")[0]
        assert saved == "bz_saved=1"
        page = request(shop + "?view=saved", visitor=cookie + "; " + saved)[0]
        assert b"Speckled Mug" in page and b"/p/glass" not in page
        request(checkout, b"&&&", 415)
        request(checkout + "?review=x", confirmation, 422)
        request(checkout, dict(total=1), 409)
        request(cart, dict(remove=1))
        request(add, dict(variant=2, quantity=2))
        request(checkout, confirmation, 409)
        request(cart, dict(remove=2))
        request(add, dict(variant=1, quantity=6))
        request(checkout, review(request(cart)[0]), 409)
        request(cart, dict(q1=2))
        assert review(request(cart)[0]) == confirmation

    def stock():
        return sql("SELECT stock FROM variants WHERE id=1")

    def race(path, form, conflict):
        with ThreadPoolExecutor(max_workers=4) as pool:
            replies = list(pool.map(lambda _: request(path, form, (303, conflict)), range(12)))
        [location] = [dest for _, dest, _ in replies if dest]
        if conflict == 409:
            assert all(location.encode() in body for body, dest, _ in replies if not dest)
        return location

    def fault(trigger, path, form):
        sql("CREATE TRIGGER fail BEFORE " + trigger + " BEGIN SELECT RAISE(ABORT,'fault'); END")
        with native():
            request(path, form, 503)
        sql("DROP TRIGGER fail")

    fault("INSERT ON mock_sessions", checkout, confirmation)
    assert stock() == 5 and sql("SELECT count(*) FROM orders") == 0
    assert sql("SELECT next_order FROM stores WHERE id=1") == 1001
    with native():
        pay = race(checkout, confirmation, 409)
        assert pay.startswith("/mock-stripe/pay/cs_test_mock_")
        hosted = request(pay)[0]
    assert stock() == 3 and sql("SELECT count(*) FROM orders") == 1
    with rust():
        equal(pay, hosted, fetch(pay)[0])
    fault("UPDATE OF status ON orders", pay, customer)
    assert sql("SELECT intent IS NULL AND json_extract(body,'$.status')='open' FROM mock_sessions") == 1
    with native():
        assert b"declined" in request(pay, dict(customer, card="4000000000000002"), 422)[0]
        request(cart, dict(q1=1))
        request(add, dict(variant=1))
        order = race(pay, customer, 410)
        receipt = request(order)[0]
        assert b"Speckled Mug" in receipt and b"Portland" in receipt
        request(order.replace(shop, "/s/other"), status=404)
        remaining = request(cart)[0]
        assert review(remaining)["total"] == "1900"
    assert stock() == 3 and sql("SELECT status FROM orders") == "paid"
    assert sql("SELECT count(*) FROM cart_deductions") == 0
    assert "4242 4242" not in sql("SELECT body FROM mock_sessions")
    with rust():
        equal(order, receipt, fetch(order)[0])
        equal(cart, remaining, fetch(cart)[0])
        pay = fetch(checkout, review(remaining))[2]
        hosted = fetch(pay)[0]
    print("Stale reviews, lost redirects, rollback, 12-way reservation and payment retries passed")
    def refused():
        result = subprocess.run(args, capture_output=True, timeout=10)
        assert result.returncode and not result.stdout, result

    assert stock() == 2
    sql("UPDATE mock_sessions SET body=json_set(body,'$.amount_total',42) WHERE intent IS NOT NULL")
    refused()
    sql("UPDATE mock_sessions SET body=json_set(body,'$.amount_total',2550) WHERE intent IS NOT NULL")
    sql("UPDATE mock_sessions SET body=json_set(body,'$.expires_at',0) WHERE intent IS NULL")
    refused()
    sql("UPDATE mock_sessions SET body=json_set(body,'$.expires_at',(SELECT expires FROM orders WHERE status='pending')) WHERE intent IS NULL")
    for column, bad, good in [("variant", 4, 1), ("reserved", 2, 1), ("variant", 99, 1)]:
        update = f"UPDATE order_items SET {column}={{}} WHERE order_id=(SELECT id FROM orders WHERE status='pending')"
        sql(update.format(bad))
        refused()
        sql(update.format(good))
    assert stock() == 2 and sql("SELECT stock FROM variants WHERE id=4") == 2
    (root / "bazaar.json").write_text(json.dumps(dict(public_url=url + "/", payments="mock")))
    cancel = shop + "/cancelled/" + sql("SELECT token FROM orders WHERE status='pending'")
    with native():
        equal(pay, hosted, request(pay)[0])
        assert b"Cancel checkout?" in request(cancel)[0]
        request(cancel, {}, 400)
        request(pay)
        for _ in range(2):
            assert request(cancel, dict(confirm=1))[1] == cart + "?m=cancelled"
        request(pay, customer, 410)
    assert stock() == 3
    with native():
        pay = request(checkout, review(remaining))[1]
    assert stock() == 2
    sql("UPDATE orders SET expires=unixepoch()-1 WHERE status='pending'")
    sql("""UPDATE mock_sessions SET body=json_set(body,'$.expires_at',(SELECT expires FROM orders WHERE status='pending'))
           WHERE id=(SELECT session FROM orders WHERE status='pending')""")
    with native():
        request(pay, status=410)
        request(pay, customer, 410)
    assert stock() == 3 and sql("SELECT count(*) FROM orders WHERE status='expired'") == 2
    with native():
        visitor = request(add, dict(variant=2), visitor="")[2]["Set-Cookie"].split(";")[0]
        assert visitor.startswith("bz_cart=") and visitor != cookie
        form = review(request(cart, visitor=visitor)[0])
        pay = request(checkout, form, visitor=visitor)[1]
    with rust():
        order = fetch(pay, customer)[2]
        receipt = fetch(order)[0]
    with native():
        equal(order, receipt, request(order)[0])
        request(pay, customer, 410)
    assert stock() == 3 and sql("SELECT stock IS NULL FROM variants WHERE id=2")
    assert sql("PRAGMA integrity_check") == "ok" and sql("PRAGMA foreign_key_check") is None
    if endurance:
        # Exercise the timer independently of HTTP reads and startup recovery.
        with native():
            request(checkout, review(remaining))
        assert stock() == 2
        sql("UPDATE orders SET expires=unixepoch()+3 WHERE status='pending'")
        sql("""UPDATE mock_sessions SET body=json_set(body,'$.expires_at',(SELECT expires FROM orders WHERE status='pending'))
               WHERE id=(SELECT session FROM orders WHERE status='pending')""")
        with native() as proc:
            assert stock() == 2
            deadline = time.monotonic() + 12
            while stock() != 3:
                assert time.monotonic() < deadline, "background expiration did not release inventory"
                time.sleep(.2)
            assert not sql("SELECT count(*) FROM orders WHERE status='pending'")
            fingerprint = sha256(binary.read_bytes()).hexdigest()
            start = time.monotonic()
            rounds = orders = 0

            def report(event):
                assert proc.poll() is None
                assert sql("PRAGMA quick_check") == "ok" and sql("PRAGMA foreign_key_check") is None
                assert sql("SELECT count(*) FROM orders WHERE status='paid'") == 2 + orders
                assert sql("SELECT count(*) FROM mock_sessions WHERE intent IS NOT NULL") == 2 + orders
                assert stock() == 3
                status = Path(f"/proc/{proc.pid}/status")
                rss = re.search(r"VmRSS:\s+(\d+)", status.read_text()) if status.exists() else None
                print(json.dumps(dict(event=event, sha256=fingerprint, elapsed=round(time.monotonic()-start, 2),
                                      rounds=rounds, paid=orders, rss_kib=int(rss[1]) if rss else None)), flush=True)

            report("start")
            while time.monotonic() - start < endurance:
                if rounds % 300 == 0:
                    request(add, dict(variant=2, quantity=2), visitor=visitor)
                    form = review(request(cart, visitor=visitor)[0])
                    assert form["total"] == "2550"
                    pay = request(checkout, form, visitor=visitor)[1]
                    order = request(pay, customer, visitor=visitor)[1]
                    request(pay, customer, 410, visitor)
                    orders += 1
                assert b"Payment received" in request(order, visitor=visitor)[0]
                assert b"Summer sale" in request(shop)[0]
                assert b"Shopping Cart" in request("/classic")[0]
                assert review(request(cart)[0]) == review(remaining)
                rounds += 1
                if rounds == 1 or rounds % 300 == 0:
                    report("checkpoint")
                time.sleep(1)
            report("pass")
        with rust():
            assert b"Payment received" in fetch(order)[0]

    from admin_test import exercise
    exercise(native, rust, request, fetch, sql, equal, customer, review)
    cfg = root / "bazaar.json"
    cfg.write_text(json.dumps(dict(public_url=url, payments="stripe")))
    refused()
    cfg.write_text(json.dumps(dict(public_url=url, payments="mock")))
    (root / "mock-stripe.key").write_text("sk_test_mock_" + "0" * 64)
    refused()
    print("Rust sessions, cancellation, expiry, reverse payment handoff and inconsistent history rejection passed")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("host", type=Path)
    parser.add_argument("--endurance", type=int, default=0, help="extra seconds with one running native image")
    options = parser.parse_args()
    if options.endurance < 0:
        parser.error("duration must be nonnegative")
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        test(Path(tmp), options.binary.resolve(strict=True), options.host.resolve(strict=True), options.endurance)
