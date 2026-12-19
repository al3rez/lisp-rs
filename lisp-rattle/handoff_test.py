"""Interrupt the mock Checkout API on either side of its SQLite commit."""
from contextlib import closing, contextmanager
import http.client
import json
import os
from pathlib import Path
import re
import select
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.parse

host, worker = [Path(p).resolve(strict=True) for p in sys.argv[1:]]
seed = Path("examples/bazaar/theme.lisp").resolve()


def wait_for(condition):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if condition():
            return
        time.sleep(0.01)
    raise AssertionError("mock checkout did not reach expected state")


def exercise(directory):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    (directory / "bazaar.json").write_text(json.dumps(dict(public_url=origin, payments="mock")))
    # Proxy the disposable worker, leaving the production code free of test hooks.
    fault = directory / "fault"
    paused = directory / "paused"
    proxy = directory / "proxy"
    proxy.write_text(f"""#!{sys.executable}
import os, json, subprocess, sys, time
from pathlib import Path
fault = Path(__file__).with_name("fault")
parent = os.getppid()
with subprocess.Popen([{str(worker)!r}, "renderer"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    for line in sys.stdin.buffer:
        child.stdin.write(line)
        child.stdin.flush()
        reply = child.stdout.readline()
        if b'"payment/start"' in line:
            seq, (op, payload) = json.loads(line)
            total = payload[0]
            assert total in (101, 1500)
            assert payload == [total, dict(status="open", payment="unpaid", amount=total, usd=True, intent=False)]
            if fault.exists():
                action = fault.read_text()
                fault.unlink()
                if action == "hold":
                    fault.with_name("paused").touch()
                    until = time.monotonic() + 5
                    while os.getppid() == parent and time.monotonic() < until:
                        time.sleep(0.01)
                    break
                assert action == "wrong"
                reply = json.dumps([seq, ["attach", total + 1]], separators=(",", ":")).encode() + b"\\n"
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
    child.stdin.close()
""")
    proxy.chmod(0o700)

    def control(action):
        return json.loads(subprocess.check_output([host, action, directory], timeout=12))

    @contextmanager
    def running(source="-"):
        with subprocess.Popen([host, "bazaar", source, directory, str(port)],
                              env=dict(os.environ, LISP_RATTLE_RENDERER=str(proxy)),
                              stdout=subprocess.PIPE, text=True) as proc:
            try:
                assert select.select([proc.stdout], [], [], 15)[0] and proc.stdout.readline().strip() == origin
                assert control("probe")["ready"]
                yield proc
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=10)

    def send(path, cookie, body):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=12)
        conn.request("GET" if body is None else "POST", path, body=body, headers={
            "Origin": origin, "Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie})
        return conn

    def request(path, cookie="", body=None, status=200):
        with closing(send(path, cookie, body)) as conn:
            res = conn.getresponse()
            data = res.read().decode()
            assert res.status == status, (path, res.status)
            return data, res.getheader("Set-Cookie", "").split(";")[0], res.getheader("Location")

    file = directory / "bazaar.sqlite3"
    checkout = "/s/clay/checkout"
    with running(seed):
        with closing(sqlite3.connect(file)) as db, db:
            db.executescript("""
                INSERT INTO merchants VALUES(1,'merchant@example.test','-',0);
                INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'clay','Clay','market','ink');
                INSERT INTO products VALUES(1,1,'cup','Cup','Handmade','wave','active',0);
                INSERT INTO variants VALUES(1,1,0,'',1500,1);
            """)
        _, cookie, _ = request("/s/clay/cart/add", body="variant=1&quantity=1", status=303)
        page = request("/s/clay/cart", cookie)[0]
        review = re.search(r'name=review value="([0-9a-f]{64})"', page)[1]
        body = "total=1500&review=" + review

        # The first host dies after stock and intent commit, while verification
        # of the mock session is in flight. No redirect has been returned.
        fault.write_text("hold")
        with closing(send(checkout, cookie, body)) as conn:
            wait_for(paused.exists)
            assert state(file) == (0, 1, 0, 1, 0, 0)
    with running():
        assert state(file) == (1, 0, 0, 0, 1, 0)
    # Downgrade expiry restored inventory but left a marker. Do not restock twice.
    with closing(sqlite3.connect(file)) as db, db:
        db.execute("INSERT INTO mock_handoffs VALUES(1,hex(zeroblob(32)))")
    with running():
        assert state(file) == (1, 0, 0, 0, 1, 0)
        assert "Cup" in request("/s/clay/cart", cookie)[0]
        # Reject an incorrect provider calculation. Stock is immediately usable.
        fault.write_text("wrong")
        request(checkout, cookie, body, 502)
        assert not fault.exists() and state(file) == (1, 0, 0, 0, 2, 0)
        # Fail the last insert after the tentative attachment and marker delete.
        with closing(sqlite3.connect(file)) as db, db:
            db.execute("""CREATE TRIGGER stop_create BEFORE INSERT ON mock_sessions
                BEGIN SELECT RAISE(ABORT,'injected mock write failure'); END""")
        request(checkout, cookie, body, 502)
        assert state(file) == (1, 0, 0, 0, 3, 0)
        with closing(sqlite3.connect(file)) as db, db:
            db.execute("DROP TRIGGER stop_create")
        # Lose the redirect after the durable commit and stop the whole host.
        with closing(send(checkout, cookie, body)):
            wait_for(lambda: state(file) == (0, 0, 1, 1, 3, 0))
    with running():
        assert state(file) == (0, 0, 1, 1, 3, 0)
        retry = request(checkout, cookie, body, 409)[0]
        link = re.search(r"href='(/mock-stripe/pay/cs_test_mock_[a-f0-9]+)'>Resume checkout", retry)[1]
        assert "Pay $15.00" in request(link)[0]
        assert request(checkout, "", body, 303)[2] == "/s/clay/cart"
        assert control("status")["renderer"]["start_checks"] == 0
    # Reproduce the pre-handoff host dying after the ledger commit. A
    # mismatched provider record must fail closed, even after tentative repair.
    with closing(sqlite3.connect(file)) as db, db:
        db.execute("UPDATE orders SET session=NULL WHERE status='pending'")
        db.execute("DROP TABLE mock_handoffs")
        db.execute("UPDATE mock_sessions SET body=json_set(body,'$.amount_total',1499)")
    result = subprocess.run([host, "bazaar", "-", directory, str(port)], capture_output=True,
                            env=dict(os.environ, LISP_RATTLE_RENDERER=str(proxy)), timeout=15)
    assert result.returncode != 0 and b"mock checkout history does not match orders" in result.stderr
    with closing(sqlite3.connect(file)) as db, db:
        assert db.execute("SELECT session FROM orders WHERE status='pending'").fetchone() == (None,)
        db.execute("UPDATE mock_sessions SET body=json_set(body,'$.amount_total',1500)")
    with running():
        assert state(file) == (0, 0, 1, 1, 3, 0)
        assert link in request(checkout, cookie, body, 409)[0]
        address = dict(email="buyer@example.test", name="Buyer", line1="1 Main", city="Portland",
                       postal="97205", country="US", card="4242 4242 4242 4242")
        receipt = request(link, body=urllib.parse.urlencode(address), status=303)[2]
        assert receipt.startswith(origin) and "Payment received" in request(receipt[len(origin):], cookie)[0]
        assert state(file) == (0, 0, 1, 0, 3, 1)
        assert "Your cart is empty" in request("/s/clay/cart", cookie)[0]
    with running():
        assert state(file) == (0, 0, 1, 0, 3, 1)
        request(link, status=410)
    print("Interrupted checkout, wrong worker total, aborted ledger insert, upgrade, rollback, resumed redirect and single payment passed")


def state(file):
    with closing(sqlite3.connect(file)) as db:
        return db.execute("""SELECT stock, (SELECT count(*) FROM mock_handoffs),
            (SELECT count(*) FROM mock_sessions), (SELECT count(*) FROM orders WHERE status='pending'),
            (SELECT count(*) FROM orders WHERE status='expired'), (SELECT count(*) FROM orders WHERE status='paid')
            FROM variants WHERE id=1""").fetchone()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        exercise(Path(tmp))
