"""Test the real host/renderer protocol with an isolated store and no real payments."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
import hmac
import time
import sqlite3
import http.client
import json
import os
from pathlib import Path
import shutil
import signal
import re
import urllib.parse
import socket
import subprocess
import sys
import tempfile
import select

host, worker = [Path(p).resolve() for p in sys.argv[1:]]
theme = Path("examples/amazon/theme.lisp").resolve()


def control(*args):
    return json.loads(subprocess.check_output([host, args[0], directory, *args[1:]], timeout=12))


def request(path, cookie="", body=None, status=None, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        conn.request("POST" if body else "GET", path, body=body, headers={
            "Origin": origin, "Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie, **(headers or {}),
        })
        reply = conn.getresponse()
        assert reply.status == (status or (303 if body else 200)), reply.status
        return reply.read(), reply.getheader("Set-Cookie", "").split(";")[0]
    finally:
        conn.close()


with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    directory = Path(tmp)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    (directory / "bazaar.json").write_text(json.dumps({"public_url": origin, "payments": "mock"}))
    executable = directory / "renderer"
    shutil.copy2(worker, executable)
    app = subprocess.Popen([host, "bazaar", theme, directory, str(port)],
                           env=dict(os.environ, LISP_RATTLE_RENDERER=str(executable)),
                           stdout=subprocess.PIPE, text=True)
    try:
        assert select.select([app.stdout], [], [], 15)[0], "host startup timeout"
        assert app.stdout.readline().strip() == origin
        initial = control("status")["renderer"]
        assert initial["mode"] == "process" and initial["pid"] > 1
        assert initial["sha256"] == hashlib.sha256(worker.read_bytes()).hexdigest()
        _, cookie = request("/classic/add", body="id=hearts")
        assert cookie
        cart, _ = request("/classic/cart", cookie)
        assert b"Hearts in Atlantis" in cart
        first = control("status")["renderer"]
        assert first["classic_views"] == first["classic_changes"] == 1
        assert request("/classic/cart", cookie)[0] == cart
        assert control("status")["renderer"]["classic_views"] == 1
        checkout = request("/classic/checkout", cookie)[0]
        os.kill(initial["pid"], signal.SIGKILL)
        # Checkout always reaches the renderer, even with a warm cart cache.
        assert request("/classic/checkout", cookie)[0] == checkout
        assert request("/classic/cart", cookie)[0] == cart
        alive = control("status")["renderer"]
        assert alive["pid"] != initial["pid"] and alive["restarts"] == 1
        assert control("probe") == {"version": 1, "ready": True}
        bad = directory / "failed.lisp"
        bad.write_text(theme.read_text() + "\n(defn check () false)")
        assert subprocess.run([host, "publish", directory, "1", bad], timeout=10).returncode != 0
        assert control("status")["renderer"]["pid"] == alive["pid"]
        original = executable.rename(directory / "pinned")
        executable.write_text("#!/bin/sh\ntouch " + str(directory / "unexpected") + "\nexit 1\n")
        executable.chmod(0o700)
        assert subprocess.run([host, "publish", directory, "1", theme], timeout=10).returncode != 0
        assert control("status")["renderer"]["pid"] == alive["pid"]
        os.kill(alive["pid"], signal.SIGKILL)
        assert subprocess.run([host, "probe", directory], timeout=10).returncode != 0
        assert not (directory / "unexpected").exists()
        original.replace(executable)
        assert control("probe") == {"version": 1, "ready": True}
        assert request("/classic/cart", cookie)[0] == cart
        assert control("publish", "1", theme) == 2
        assert control("status")["renderer"]["pid"] != alive["pid"]
        assert request("/classic/cart", cookie)[0] == cart
        assert control("rollback", "2", "1") == 3
        assert request("/classic/cart", cookie)[0] == cart
        current = control("status")["renderer"]
        os.kill(current["pid"], signal.SIGKILL)
        request("/classic/place", cookie, "revision=1")
        request("/classic/place", cookie, "revision=1", 409)
        assert b"Hearts in Atlantis" in request("/classic/order/1002", cookie)[0]
        assert b"is empty" in request("/classic/cart", cookie)[0]
        recovered = control("status")["renderer"]
        assert recovered["restarts"] == recovered["classic_changes"] == 1
        assert recovered["classic_views"] == 3
        _, saved = request("/classic/save", body="id=hearts")
        _, rated = request("/classic/rate", body="id=hearts&stars=4")
        def search(i):
            visitor = [saved, rated, ""][i % 3]
            page, _ = request("/classic/search?q=hearts&q=camera&dept=Books&dept=Electronics", visitor)
            assert b"Hearts in Atlantis" in page and b"dept=Books' aria-current='page'" in page
            assert (b"Remove from Wish List" in page) == (visitor == saved)
            assert (b"Your rating: 4/5" in page) == (visitor == rated)
            marker = f"client-{i:03d}-end"
            body, _ = request("/classic/search?q=" + marker, visitor)
            assert marker.encode() in body and body.count(b"client-") == body.count(marker.encode())

        with ThreadPoolExecutor(max_workers=12) as pool:
            list(pool.map(search, range(48)))
        stats = control("status")["renderer"]
        assert stats["search_requests"] == 96 and 12 <= stats["search_batches"] <= 96
        request("/classic/search?q=" + "x" * 257, status=400)
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
            db.execute("UPDATE classic_sessions SET data=? WHERE json_extract(data, '$.wish.hearts')=1",
                       ("x" * (4 * 1024 * 1024),))
            db.commit()
            assert db.total_changes == 1
            request("/classic/search?q=hearts", saved, status=500)
            assert b"Your rating: 4/5" in request("/classic/search?q=hearts", rated)[0]
            assert control("status")["renderer"]["pid"] == stats["pid"]
            db.execute("UPDATE classic_sessions SET expires=0")
            db.commit()
        assert b"Remove from Wish List" not in request("/classic/search?q=hearts", saved)[0]
        print("Concurrent search isolation, duplicate fields and session expiry passed")
        print("Worker restart, release rejection, rollback, cart persistence and single checkout passed")
    finally:
        app.terminate()
        app.wait(timeout=12)

def deliver(kind, key, data, status=200):
    # Only the throwaway mock store and its own randomly generated secret.
    event = json.dumps(dict(type=kind, id=key, data=dict(object=data))).encode()
    stamp = str(int(time.time()))
    secret = (directory / "mock-webhook.secret").read_bytes()
    mac = hmac.digest(secret, stamp.encode() + b"." + event, "sha256").hex()
    request("/webhooks/stripe", body=event, status=status, headers={
        "Content-Type": "application/json", "Stripe-Signature": f"t={stamp},v1={mac}"})


# Exercise failures after the real worker computes a checkout but before the
# host sees a complete response. Keep all test data in a disposable directory.
with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    directory = Path(tmp)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    (directory / "bazaar.json").write_text(json.dumps({"public_url": origin, "payments": "mock"}))
    proxy = directory / "faults"
    proxy.write_text(f"""#!{sys.executable}
import json, subprocess, sys
from pathlib import Path
fault = Path(__file__).with_name("fault")
with subprocess.Popen([{str(worker)!r}, "renderer"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    for line in sys.stdin.buffer:
        child.stdin.write(line)
        child.stdin.flush()
        reply = child.stdout.readline()
        if fault.exists() and fault.read_text() == "saved" and b'"merchant/render"' in line:
            assert json.loads(line)[1][1][3][2] == "1"
            fault.unlink()
        if any(op in line for op in (b'"cart/add"', b'"cart/edit"', b'"cart/paid"', b'"cart/retain"')):
            seq, (op, (before, items)) = json.loads(line)
            for rows in (before, items):
                assert all(len(row) == 2 and all(type(n) is int for n in row) for row in rows)
            if fault.exists() and fault.read_text() == op:
                fault.unlink()
                reply = json.dumps([seq, [[99, 1]]], separators=(",", ":")).encode() + b"\\n"
        if b'"payment/session"' in line or b'"payment/refunds"' in line:
            seq, (op, (total, facts)) = json.loads(line)
            if total == 101:
                fault.with_name(op.split("/")[1] + ".probe").touch()
            else:
                assert total == 3400
                if op == "payment/session":
                    assert facts == dict(status="complete", payment="paid", amount=3400, usd=True, intent=True)
                else:
                    assert facts == dict(rows=[dict(amount=3400, status="succeeded")])
            if fault.exists() and fault.read_text() == op:
                fault.unlink()
                wrong = ["expired", 0] if op == "payment/session" else ["refunded", 3399]
                reply = json.dumps([seq, wrong], separators=(",", ":")).encode() + b"\\n"
        if b'"merchant/preview"' in line and fault.exists():
            assert fault.read_text() == "draft"
            fault.unlink()
            seq, result = json.loads(reply)
            result[1] += 1
            reply = json.dumps([seq, result], separators=(",", ":")).encode() + b"\\n"
        if b'"merchant/checkout"' in line:
            seq, (op, (source, store, rows, expected)) = json.loads(line)
            if store["id"]:
                assert rows == [[1,1999,2,5]] and expected == 3400
                assert b"bz_cart" not in line and b"shop@example.test" not in line
            if fault.exists() and fault.read_text() in ("unit", "reserved", "variant", "probe-stock"):
                mode = fault.read_text()
                fault.unlink()
                seq, result = json.loads(reply)
                if mode == "unit":
                    result[3][0] += 1
                else:
                    result[4][1][0][int(mode == "reserved")] += 1
                reply = json.dumps([seq, result], separators=(",", ":")).encode() + b"\\n"
        if b'"classic/search"' in line and fault.exists():
            action = fault.read_text()
            fault.unlink()
            seq, rows = json.loads(reply)
            if action == "slot":
                rows[0][0] += 1
            else:
                rows.pop()
            reply = json.dumps([seq, rows], separators=(",", ":")).encode() + b"\\n"
        if b'"classic/change"' in line and fault.exists():
            action = fault.read_text()
            fault.unlink()
            seq, result = json.loads(reply)
            assert result[:2] == [303, "/classic/order/1002"]
            if action == "truncate":
                sys.stdout.buffer.write(reply[:12])
                sys.stdout.buffer.flush()
                child.stdin.close()
                break
            if action == "foreign":
                result[2]["wish"]["camera"] = True
            elif action == "stale":
                seq -= 1
            reply = json.dumps([seq, result], separators=(",", ":")).encode() + b"\\n"
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
    child.stdin.close()
""")
    proxy.chmod(0o700)
    app = subprocess.Popen([host, "bazaar", theme, directory, str(port)],
                           env=dict(os.environ, LISP_RATTLE_RENDERER=str(proxy)),
                           stdout=subprocess.PIPE, text=True)
    try:
        assert select.select([app.stdout], [], [], 15)[0] and app.stdout.readline().strip() == origin
        _, cookie = request("/classic/add", body="id=hearts")
        fault = directory / "fault"
        for action in ("stale", "foreign"):
            fault.write_text(action)
            request("/classic/place", cookie, "revision=1", 500)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            assert b"Hearts in Atlantis" in request("/classic/checkout", cookie)[0]
        fault.write_text("truncate")
        request("/classic/place", cookie, "revision=1")
        assert not fault.exists() and control("status")["renderer"]["restarts"] == 3
        request("/classic/place", cookie, "revision=1", 409)
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db, db:
            db.executescript("""
                INSERT INTO merchants VALUES(1,'shop@example.test','-',0);
                INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'kiln','Kiln','market','ink');
                INSERT INTO products VALUES(1,1,'cup','Cup','Handmade','wave','active',0);
                INSERT INTO variants VALUES(1,1,0,'',1999,5);
            """)
            db.execute("INSERT INTO designs(store, version, name, headline, theme, accent, source, created) "
                       "VALUES(1,1,'Kiln','','market','ink',?,0)",
                       (Path("examples/amazon/summer.lisp").read_text(),))
            session_key = "a" * 64
            db.execute("INSERT INTO sessions VALUES(?,1,?,strftime('%s','now')+600)",
                       (hashlib.sha256(session_key.encode()).hexdigest(), "b" * 64))
        fault.write_text("saved")
        assert b"Summer sale" in request("/s/kiln?view=saved", "bz_saved=1.8.41")[0]
        assert not fault.exists()
        fault.write_text("cart/add")
        request("/s/kiln/cart/add", body="variant=1&quantity=2", status=500)
        assert not fault.exists() and control("status")["renderer"]["pid"] is None
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
            assert db.execute("SELECT COUNT(*) FROM carts").fetchone() == (0,)
        _, buyer = request("/s/kiln/cart/add", body="variant=1&quantity=2")
        for invalid in ("q1=", "q1=1&q1=2", "q1=3&q2=oops", "q1=-1"):
            request("/s/kiln/cart", buyer, invalid, 422)
        fault.write_text("cart/edit")
        request("/s/kiln/cart", buyer, "q1=3", 500)
        assert not fault.exists() and control("status")["renderer"]["pid"] is None
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
            assert db.execute("SELECT variant,quantity FROM cart_items").fetchall() == [(1,2)]
        request("/s/kiln/cart", buyer, "q1=3")
        request("/s/kiln/cart", buyer, "q1=2")
        assert control("status")["renderer"]["cart_checks"] == 3
        cart_page = request("/s/kiln/cart", buyer)[0]
        assert b"$34.00" in cart_page
        review = re.search(rb'name=review value="([a-f0-9]{64})"', cart_page)[1].decode()
        before = control("status")["renderer"]
        assert before["merchant_views"] == 2 and before["merchant_checks"] == 1
        for mime, body, code in [
            ("application/json", '{"total":1}', 415),
            ("application/x-www-form-urlencoded-fake", "total=1", 415),
            ("text/plain", "review=invalid", 415),
            ("Application/X-Www-Form-Urlencoded; charset=UTF-8", "total=bad", 422),
            ("application/x-www-form-urlencoded", "totla=1", 422),
        ]:
            request("/s/kiln/checkout", buyer, body, code, {"Content-Type": mime})
        request("/s/kiln/checkout?review=invalid", buyer, "total=3400", 422)
        # Keep totals intact while altering one price, stock count or variant.
        for action in ("unit", "reserved", "variant"):
            fault.write_text(action)
            request("/s/kiln/checkout", buyer, "total=3400", 500)
            state = control("status")["renderer"]
            assert not fault.exists() and state["pid"] is None and state["checkout_checks"] == 0
            with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
                assert db.execute("SELECT count(*) FROM orders").fetchone() == (0,)
                assert db.execute("SELECT next_order FROM stores").fetchone() == (1001,)
                assert db.execute("SELECT stock FROM variants").fetchone() == (5,)
        # The same price now describes a different product. The old summary
        # must not authorize it. Checkout from the refreshed form succeeds.
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db, db:
            db.execute("UPDATE products SET title='New cup' WHERE id=1")
        stale = request("/s/kiln/checkout", buyer, "total=3400&review=" + review, 409)[0]
        assert b"Your cart changed." in stale
        refreshed = re.search(rb'name=review value="([a-f0-9]{64})"', stale)[1].decode()
        assert refreshed != review
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
            assert db.execute("SELECT COUNT(*) FROM orders").fetchone() == (0,)
            assert db.execute("SELECT stock FROM variants").fetchone() == (5,)
        request("/s/kiln/checkout", buyer, "total=3400&review=" + refreshed, headers={"Content-Type": "Application/X-Www-Form-Urlencoded; charset=utf-8"})
        assert control("status")["renderer"]["merchant_checks"] == 4
        assert control("status")["renderer"]["checkout_checks"] == 2
        fault.write_text("probe-stock")
        failed = subprocess.run([host, "probe", directory], capture_output=True, timeout=12)
        assert failed.returncode != 0 and not fault.exists() and control("status")["renderer"]["pid"] is None
        assert control("probe")["ready"] and control("status")["renderer"]["checkout_checks"] == 2
        print("Checkout rejected wrong price, variant and stock counts without opening an order")
        editor = "bz_session=" + session_key
        page = request("/admin/design", editor)[0].decode()
        revision = re.search(r'name=revision value="([^"]+)"', page).group(1)
        source = Path("examples/amazon/summer.lisp").read_text().replace("Summer sale", "Private sale")
        form = dict(action="publish", csrf="b" * 64, source=source, revision=revision, theme="market",
                    accent="ink", name='Shop "A"', headline="<Draft>", sample="39.98", units=2)
        fault.write_text("draft")
        failed = request("/admin/design", editor, urllib.parse.urlencode(form), 503)[0]
        assert not fault.exists() and b"Nothing was published" in failed and b"Private sale" in failed
        assert b"&lt;Draft&gt;" in failed and b"Shop &quot;A&quot;" in failed
        assert b"Summer sale" in request("/s/kiln?q=cup")[0]
        request("/admin/design", editor, urllib.parse.urlencode(form))
        assert b"Private sale" in request("/s/kiln?q=cup")[0]
        for action in ["slot", "missing"]:
            fault.write_text(action)
            request("/classic/search?q=camera", status=500)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            assert b"/classic/camera.jpg" in request("/classic/search?q=camera")[0]
        print("Mismatched and missing search replies rejected, fresh worker recovered")

        # Supply provider snapshots explicitly to avoid racing the mock's background webhooks.
        with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
            session_id, payload = db.execute("SELECT id,body FROM mock_sessions").fetchone()
            payload = dict(json.loads(payload), status="complete", payment_status="paid",
                           payment_intent="pi_fixture", customer_details={"email": "private@example.test"})
            event = ("checkout.session.completed", "evt_settle")
            for invalid in [dict(payment_status="no_payment_required"), dict(payment_intent=None),
                            dict(currency="eur"), dict(amount_total=3399), dict(status="expired")]:
                deliver(*event, dict(payload, **invalid), 500)
            event = ("checkout.session.async_payment_succeeded", "evt_settle")
            deliver(*event, dict(payload, payment_status="unpaid"), 500)
            deliver("checkout.session.expired", "evt_mixed", payload, 500)
            deliver("checkout.session.expired", "evt_mixed",
                    dict(payload, status="expired", payment_status="unpaid", amount_total=3300), 500)
            assert db.execute("SELECT count(*) FROM events").fetchone() == (0,)
            db.execute("UPDATE mock_sessions SET body=?,intent='pi_fixture' WHERE id=?",
                       (json.dumps(payload), session_id))
            db.commit()
            fault.write_text("payment/session")
            deliver(*event, payload, 500)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            assert db.execute("SELECT status FROM orders").fetchone() == ("pending",)
            assert db.execute("SELECT stock FROM variants").fetchone() == (3,)
            assert db.execute("SELECT quantity FROM cart_items").fetchone() == (2,)
            assert db.execute("SELECT count(*) FROM events").fetchone() == (0,)
            fault.write_text("cart/paid")
            deliver(*event, payload, 500)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            assert db.execute("SELECT status FROM orders").fetchone() == ("pending",)
            assert db.execute("SELECT quantity FROM cart_items").fetchone() == (2,)
            assert db.execute("SELECT COUNT(*) FROM events").fetchone() == (0,)
            fault.write_text("cart/retain")
            request("/s/kiln/cart", buyer, "q1=2&remove=1", 500)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            assert db.execute("SELECT quantity FROM cart_items").fetchall() == [(2,)]
            assert db.execute("SELECT count(*) FROM cart_deductions").fetchone() == (0,)
            request("/s/kiln/cart", buyer, "q1=2&remove=1")
            assert db.execute("SELECT units FROM cart_deductions").fetchall() == [(0,)]
            request("/s/kiln/cart/add", buyer, "variant=1&quantity=1")
            deliver(*event, payload)
            deliver(*event, payload)
            assert db.execute("SELECT status FROM orders").fetchone() == ("paid",)
            assert db.execute("SELECT quantity FROM cart_items").fetchall() == [(1,)]
            assert db.execute("SELECT quantity FROM order_items").fetchall() == [(2,)]
            assert db.execute("SELECT count(*) FROM cart_deductions").fetchone() == (0,)
            assert control("status")["renderer"]["cart_checks"] == 7
            assert db.execute("SELECT count(*) FROM events").fetchone() == (1,)
            db.execute("INSERT INTO mock_refunds(id,intent) VALUES('re_fixture','pi_fixture')")
            db.commit()
            refund = ("charge.refunded", "evt_refund", dict(payment_intent="pi_fixture"))
            fault.write_text("payment/refunds")
            deliver(*refund, 503)
            assert not fault.exists() and control("status")["renderer"]["pid"] is None
            ledger = "SELECT status,refunded_amount,refund_sync FROM orders"
            assert db.execute(ledger).fetchone() == ("paid", 0, 1)
            assert db.execute("SELECT count(*) FROM events").fetchone() == (1,)
            deliver(*refund)
            deliver(*refund)
            assert db.execute(ledger).fetchone() == ("refunded", 3400, 0)
            assert db.execute("SELECT count(*) FROM events").fetchone() == (2,)
            assert control("status")["renderer"]["payment_checks"] == 3
        assert control("probe")["ready"]
        assert (directory / "session.probe").exists() and (directory / "refunds.probe").exists()
        assert control("status")["renderer"]["payment_checks"] == 3
        fault.write_text("payment/refunds")
        failed = subprocess.run([host, "probe", directory], capture_output=True, timeout=12)
        assert failed.returncode != 0 and not fault.exists() and control("status")["renderer"]["pid"] is None
        assert control("probe")["ready"]
        assert control("status")["renderer"]["payment_checks"] == 3
        fault.write_text("cart/edit")
        failed = subprocess.run([host, "probe", directory], capture_output=True, timeout=12)
        assert failed.returncode and not fault.exists() and control("status")["renderer"]["pid"] is None
        assert control("probe")["ready"]
        assert control("status")["renderer"]["cart_checks"] == 7
        print("Incorrect cart writes and paid deductions rolled back, new additions survived settlement")
        print("Readiness rejects a faulty refund calculation and recovers with a fresh worker")
        print("Payment and refund discrepancies blocked, private fields omitted, retries applied exactly once")
    finally:
        app.terminate()
        app.wait(timeout=12)
    with closing(sqlite3.connect(directory / "bazaar.sqlite3")) as db:
        [(body,)] = db.execute("SELECT data FROM classic_sessions")
        session = json.loads(body)
        assert session["rev"] == 2 and session["cart"] == {} and session["wish"] == {}
        assert [order["number"] for order in session["orders"]] == [1002]
        assert db.execute("SELECT total,savings FROM orders").fetchall() == [(3400, 598)]
        assert db.execute("SELECT stock FROM variants").fetchone() == (3,)
    print("Saved IDs scoped to active products, draft mismatch returned a retryable 503 without publishing")
    print("Incorrect unit price rejected before reservation, fresh worker recalculated one merchant order")
    print("Stale and foreign results rejected, truncated reply retried with one durable order")
