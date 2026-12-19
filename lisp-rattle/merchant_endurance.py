"""Run a disposable merchant and buyer on a pinned native executable, without Cargo."""
import argparse
from contextlib import closing, contextmanager
from hashlib import sha256
import json
import os
import sys
from pathlib import Path
import select
import signal
import sqlite3
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from admin_test import hidden
from fastcgi_client import exchange
from market_test import assets, customer, review, running


def maintenance(root, binary, origin, version, cycles):
    env = dict(os.environ, LISP_BIN=str(binary))
    with tempfile.TemporaryDirectory(dir=root.parent) as work:
        collector = Path(work)
        archives = collector / "archives"
        archives.mkdir(mode=0o700)

        def job(action, *args):
            return subprocess.check_output([sys.executable, "-B", "ops/maintain.py", action, root,
                                            collector, *args], env=env, timeout=250, text=True)

        job("monitor")
        metrics = (collector / "lisp.prom").read_text().splitlines()
        assert "lisp_ready 1" in metrics and f"lisp_release_version {version}" in metrics
        receipt = json.loads(job("bazaar-backup", archives, "--assets", assets, "--origin", origin))
        archive = Path(receipt.pop("archive"))
        assert receipt == json.loads((archive.parent / "receipt.json").read_text())
        assert receipt["sha256"] == sha256(archive.read_bytes()).hexdigest()
        assert receipt["version"] == version and receipt["kind"] == "bazaar"
        assert f"lisp_backup_release_version {version}" in (collector / "lisp_backup.prom").read_text().splitlines()
        assert not list(root.glob("snapshot-export-*"))
        with closing(sqlite3.connect(archive.as_uri() + "?mode=ro", uri=True)) as db:
            assert db.execute("SELECT count(*) FROM orders").fetchone() == (cycles,)
            assert db.execute("SELECT version FROM live").fetchone() == (version,)


@contextmanager
def supervised(origin, fingerprint, version):
    # The container init reaps both processes after a simulated crash.
    env = dict(os.environ, STORE_HOST="merchant.test", STORE_ORIGIN=origin, STORE_DIGEST=fingerprint,
               PYTHONPATH=str(Path("lisp-rattle").resolve()))
    service = [sys.executable, "-Bu", "ops/native-bazaar/service.py"]
    with subprocess.Popen([*service, "serve"], env=env, stdout=subprocess.PIPE, start_new_session=True) as app:
        try:
            assert select.select([app.stdout], [], [], 40)[0]
            assert app.stdout.readline().decode().strip() == f"native store ready {version}"
            subprocess.run([*service, "check"], check=True, env=env, timeout=20)
            yield app
        finally:
            if app.poll() is None:
                os.killpg(app.pid, signal.SIGKILL)
            app.wait(timeout=10)


def exercise(root, binary, duration, interval, restart, operations=False, supervisor=False, orders=None):
    origin = "https://merchant.test"
    fingerprint = sha256(binary.read_bytes()).hexdigest()
    subprocess.run([binary, "init-bazaar", assets, root, origin], check=True, timeout=25)
    control = [binary, "bazaar", assets, root, origin]
    summer = (assets / "summer.lisp").read_text()
    starter = Path("lisp-rattle/src/starter.lisp").read_text()
    shop = "/s/kiln"
    cart = shop + "/cart"
    requests = cycles = restarts = refunded = backups = 0
    version = 1
    if operations:
        from ops_test import command
        theme = (assets / "theme.lisp").read_text()
    socket = (Path("/state/edge"), "store.sock") if supervisor else (root, "classic.sock")

    def launch():
        return supervised(origin, fingerprint, version) if supervisor else running(control, "ready")

    session = buyer = last_receipt = ""
    start = time.monotonic()
    until = start + duration

    def finished():
        if orders is not None:
            return cycles >= orders
        return cycles > 0 and time.monotonic() >= until

    def request(path, cookie="", form=None, status=None):
        nonlocal requests
        body = urlencode(form).encode() if form is not None else b""
        fields = [("REQUEST_METHOD", "GET" if form is None else "POST"), ("REQUEST_URI", path),
                  ("HTTP_ORIGIN", origin), ("HTTP_COOKIE", cookie),
                  ("CONTENT_TYPE", "application/x-www-form-urlencoded"), ("CONTENT_LENGTH", str(len(body)))]
        head, data = exchange(*socket, fields, body)
        assert int(head["Status"].split()[0]) == (status or (200 if form is None else 303)), (path, head["Status"])
        assert int(head["Content-Length"]) == len(data)
        requests += 1
        return data, head.get("Location"), head.get("Set-Cookie", "").split(";")[0]

    def verify(event):
        with closing(sqlite3.connect((root / "bazaar.sqlite3").as_uri() + "?mode=ro", uri=True)) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert not db.execute("PRAGMA foreign_key_check").fetchone()
            assert db.execute("SELECT stock FROM variants").fetchone() == (10000 - cycles,)
            assert db.execute("SELECT max(version) FROM designs").fetchone() == (cycles,)
            assert db.execute("SELECT count(*) FROM mock_refunds").fetchone() == (refunded,)
            assert db.execute("SELECT count(*) FROM mock_sessions WHERE intent IS NOT NULL").fetchone() == (cycles,)
            assert db.execute("SELECT count(*) FROM orders WHERE status='paid'").fetchone() == (cycles - refunded,)
            assert db.execute("SELECT count(*) FROM orders WHERE status='refunded'").fetchone() == (refunded,)
            assert db.execute("SELECT count(*) FROM cart_items").fetchone() == (0,)
        print(json.dumps(dict(event=event, sha256=fingerprint, elapsed_s=round(time.monotonic() - start, 2),
                              requests=requests, cycles=cycles, restarts=restarts, refunds=refunded,
                              base_version=version, backups=backups, supervised=supervisor)), flush=True)

    while not finished():
        assert sha256(binary.read_bytes()).hexdigest() == fingerprint
        with launch() as app:
            if not session:
                _, dest, session = request("/signup", form=dict(email="maker@example.test", slug="kiln",
                                           name="Kiln", password="Disposable test shop"))
                assert dest == "/admin" and session.startswith("__Host-bz_session=")
                csrf = hidden(request("/admin", session)[0], "csrf")
                request("/admin/products/new", session, dict(csrf=csrf, title="Dinner plate", art="sun",
                        status="active", vid="", vname="", vprice="40", vstock="10000"))
            else:
                restarts += 1
                assert hidden(request("/admin", session)[0], "csrf") == csrf
                assert b"Dinner plate" in request(last_receipt, buyer)[0]
            for _ in range(restart):
                if finished():
                    break
                next_cycle = min(until, time.monotonic() + interval)
                _, _, new_cookie = request(cart + "/add", buyer, dict(variant=1))
                buyer = new_cookie or buyer
                assert buyer.startswith("__Host-bz_cart=")
                confirmation = review(request(cart, buyer)[0])
                assert confirmation["total"] == ("3400" if cycles % 2 else "4500")
                pay = request(shop + "/checkout", buyer, confirmation)[1]
                if operations:
                    # Publish a base theme while the same cart has a pending quote.
                    if cycles % 2:
                        message = f"ROLLBACK {version} {version - 1}"
                    else:
                        message = f"PUBLISH {version}\n{theme}\n; cycle {cycles}\n"
                    assert command(root, message) == str(version + 1)
                    version += 1
                    assert json.loads(command(root, "PROBE")) == dict(ready=True, version=version)
                editor = "/admin/design"
                revision = hidden(request(editor, session)[0], "revision")
                draft = dict(csrf=csrf, revision=revision, action="publish", name="Kiln", headline="Clay",
                             theme="market", accent="ink", source=starter if cycles % 2 else summer)
                assert request(editor, session, draft)[1] == editor + "?m=published"
                request(editor, session, draft, 409)
                cycles += 1
                assert (b"Summer sale" in request(shop)[0]) == bool(cycles % 2)
                # Payment must honour the previous release's quote.
                last_receipt = request(pay, buyer, customer)[1]
                request(pay, buyer, customer, 410)
                receipt = request(last_receipt, buyer)[0]
                assert b"Payment received" in receipt and (b"$45.00" if cycles % 2 else b"$34.00") in receipt
                order = "/admin/orders/" + str(cycles)
                request(order + "/fulfil", session, dict(csrf=csrf, tracking="Shipment " + str(cycles)))
                if cycles % 2 == 0:
                    request(order + "/refund", session, dict(csrf=csrf, confirm=1))
                    assert b"refunded" in request(last_receipt, buyer)[0]
                    refunded += 1
                if operations and (cycles == 1 or cycles % restart == 0):
                    maintenance(root, binary, origin, version, cycles)
                    backups += 1
                verify("checkpoint")
                while orders is None and time.monotonic() < next_cycle:
                    assert app.poll() is None
                    assert b"Dinner plate" in request(shop)[0]
                    assert b"Dinner plate" in request(last_receipt, buyer)[0]
                    assert b"Shopping Cart" in request("/classic")[0]
                    time.sleep(max(0, min(1, next_cycle - time.monotonic())))
    with launch():
        assert b"Dinner plate" in request(last_receipt, buyer)[0]
        request("/admin/orders", session)
        if operations:
            maintenance(root, binary, origin, version, cycles)
            backups += 1
    verify("pass")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    limit = parser.add_mutually_exclusive_group()
    limit.add_argument("--seconds", type=int, default=60)
    limit.add_argument("--orders", type=int, help="run this many orders back-to-back without idle reads")
    parser.add_argument("--interval", type=int, default=5)
    parser.add_argument("--restart-every", type=int, default=4)
    parser.add_argument("--operations", action="store_true", help="publish base themes, collect metrics and restore backups")
    parser.add_argument("--supervised", action="store_true", help="use the service watchdog in a disposable container")
    args = parser.parse_args()
    if not __debug__ or min(args.seconds, args.interval, args.restart_every) < 1:
        parser.error("positive parameters and assertions required")
    if args.orders is not None and not 1 <= args.orders <= 10000:
        parser.error("order count must fit the 10,000 units of test inventory")
    binary = args.binary.resolve(strict=True)
    if args.supervised:
        state = Path("/state")
        if (binary != Path("/native") or not state.is_mount() or any(state.iterdir())
                or not Path("/assets").samefile(assets)):
            parser.error("requires /native, the fixture assets and a new empty /state mount")
        for name in ("private", "edge"):
            (state / name).mkdir(mode=0o700)
        exercise(state / "private/shop", binary, args.seconds, args.interval, args.restart_every, True, True, args.orders)
    else:
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            exercise(Path(tmp) / "shop", binary, args.seconds, args.interval, args.restart_every,
                     args.operations, orders=args.orders)
