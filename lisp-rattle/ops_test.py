"""Private native release and crash recovery drills. Disposable mock orders only."""
import http.client
import json
import shutil
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from hashlib import sha256
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
from urllib.parse import urlencode

from fastcgi_client import connect, exchange
from market_test import assets, add, cart, checkout, customer, review, running, seed, shop


def command(root, msg, ok=True):
    with connect(root, "control.sock") as peer:
        peer.sendall(("LISP/1 " + msg).encode())
        peer.shutdown(socket.SHUT_WR)
        with peer.makefile("rb") as reader:
            data = reader.read().decode()
    assert data.endswith("\n"), data[:120]
    if ok is None:
        return data
    assert data.startswith("ok " if ok else "err "), (msg[:30], data[:180])
    return data.partition(" ")[2].rstrip()


def request(root, url, path, cookie="", form=None, status=None):
    body = urlencode(form).encode() if form else b""
    fields = [("REQUEST_METHOD", "POST" if form else "GET"), ("REQUEST_URI", path),
              ("HTTP_ORIGIN", url), ("HTTP_COOKIE", cookie), ("CONTENT_LENGTH", str(len(body))),
              ("CONTENT_TYPE", "application/x-www-form-urlencoded")]
    head, page = exchange(root, "classic.sock", fields, body)
    assert int(head["Status"].split()[0]) == (status or (303 if form else 200)), (head, page[:120])
    return head, page


def test(folder, binary, host=None):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    invalid = folder / "invalid"
    shutil.copytree(assets, invalid)
    (invalid / "assets/design.css").write_bytes(bytes([255]))
    refused = subprocess.run([binary, "init-bazaar", invalid, folder / "refused", url],
                             capture_output=True, timeout=20)
    assert refused.returncode == 1 and b"UTF-8 design.css" in refused.stderr, refused.stderr
    assert not (folder / "refused").exists()
    root = folder / "live"
    subprocess.run([binary, "init-bazaar", assets, root, url], check=True)
    source = (assets / "theme.lisp").read_text()
    changed = source.replace("Add to cart", "Buy today")
    changed = changed.replace("(str base-css market-css atelier-css)", '(str base-css market-css atelier-css "/* new */")')
    product = shop + "/p/speckled-mug"
    file = root / "bazaar.sqlite3"
    seed(file)
    (root / "bazaar.json").chmod(0o644)  # Cargo setup with umask 022

    def cli(op, *args):
        return subprocess.check_output([binary, op, root, *args], text=True, timeout=20).strip()


    def start(path):
        return running([binary, "bazaar", assets, path, url], "ready")

    def sql(query):
        with closing(sqlite3.connect(file)) as db, db:
            return db.execute(query).fetchone()

    assert sql("PRAGMA journal_mode=DELETE") == ("delete",)
    sql("CREATE TRIGGER fault BEFORE UPDATE ON live BEGIN SELECT RAISE(ABORT,'fault'); END")
    with start(root):
        assert sql("PRAGMA journal_mode") == ("wal",)
        command(root, "PUBLISH 1\n" + changed, False)
        assert b"Add to cart" in request(root, url, product)[1]
        assert sql("SELECT count(*) FROM releases") == (1,)
    assert not sql("SELECT 1 FROM sqlite_schema WHERE name='release_styles'")
    sql("DROP TRIGGER fault")
    with start(root):
        assert (root / "control.sock").stat().st_mode & 0o777 == 0o600
        assert json.loads(cli("probe")) == dict(ready=True, version=1)
        status = json.loads(cli("status"))
        assert status["products"] == 4
        assert status["unresolved"] == {"count": 0, "oldest_seconds": None, "orders": []}
        for bad in ["(def broken", source.replace('"wave" ', '"cloud" ', 1),
                    source.replace("(def design-api 1)", "(def design-api 0)")]:
            command(root, "PUBLISH 1\n" + bad, False)
        cookie = request(root, url, add, form=dict(variant=1, quantity=2))[0]["Set-Cookie"].split(";")[0]
        confirmation = review(request(root, url, cart, cookie)[1])
        css = request(root, url, shop + "/theme.css")[1]
        prior = shop + "/theme.css?v=" + sha256(css).hexdigest()[:32]
        with ThreadPoolExecutor(4) as pool:
            outcomes = list(pool.map(lambda _: command(root, "PUBLISH 1\n" + changed, None), range(4)))
        assert outcomes.count("ok 2\n") == 1 and sum("stale" in out for out in outcomes) == 3, outcomes
        assert b"Buy today" in request(root, url, product)[1]
        assert request(root, url, shop + "/theme.css")[1] == css + b"/* new */"
        headers, saved = request(root, url, prior)
        assert saved == css and "immutable" in headers["Cache-Control"]
        assert cli("rollback","2","1") == "3"
        assert b"Add to cart" in request(root, url, product)[1]
        assert command(root, "ROLLBACK 3 2") == "4"
        pay = request(root, url, checkout, cookie, confirmation)[0]["Location"]
        assert pay.startswith("/mock-stripe/pay/")
        assert json.loads(command(root, "STATUS"))["pending_orders"] == 1
        sql("UPDATE orders SET retry_count=2, retry_after=50")
        pending = json.loads(cli("status"))["unresolved"]
        assert pending["count"] == 1 and pending["orders"] == [{"order": 1, "failures": 2, "retry_at": 50}]
        sql("UPDATE orders SET retry_count=0, retry_after=0")
        (root / "snapshot-link.sqlite3").symlink_to("absent")
        for label in ["../unsafe", "link", "X" * 65]:
            command(root, "SNAPSHOT " + label, False)
        assert not (root / "absent").exists()
        key = root / "mock-stripe.key"
        key.chmod(0o644)
        command(root, "PROBE", False)
        command(root, "SNAPSHOT rejected", False)
        key.chmod(0o600)
        assert not (root / "snapshot-rejected.sqlite3").exists()
        with ThreadPoolExecutor(2) as pool:
            job = pool.submit(cli, "snapshot", "pending")
            for _ in range(8):
                request(root, url, add, form=dict(variant=2, quantity=1))
                assert b"Buy today" in request(root, url, product)[1]
            info = json.loads(job.result())
        snap = root / "snapshot-pending.sqlite3"
        assert Path(info["path"]) == snap.resolve() and info["version"] == 4
        command(root, "SNAPSHOT pending", False)
        assert snap.stat().st_mode & 0o777 == 0o600 and not list(root.glob(".backup-*"))
        assert info["sha256"] == sha256(snap.read_bytes()).hexdigest()
        assert key.read_bytes() not in snap.read_bytes()
        for i in range(4, 37):
            assert command(root, f"ROLLBACK {i} {i}") == str(i + 1)
        command(root, "ROLLBACK 37 5", False)
        metrics = cli("metrics").splitlines()
        assert "lisp_release_version 37" in metrics and "lisp_releases_total 36" in metrics
        assert "lisp_probe_failures_total 1" in metrics
        assert "lisp_release_failures_total 7" in metrics
        assert "lisp_queue_depth 0" in metrics
        assert sql("SELECT count(*),min(version),max(version) FROM releases") == (32, 6, 37)
        assert sql("SELECT count(*),min(version),max(version) FROM release_styles") == (62, 6, 36)
        headers, fallback = request(root, url, prior)
        assert fallback != css and "no-store" in headers["Cache-Control"]
    with start(root):
        assert json.loads(command(root, "PROBE"))["version"] == 37
        assert cli("publish", "37", assets / "theme.lisp") == "38"
    print("Native live publish, stale and incompatible releases, abort, pruning, backup and restart passed")

    def restore(dest, digest=info["sha256"], src=snap, credentials=root, good=False):
        run = subprocess.run([binary, "restore-bazaar", assets, src, digest, credentials, dest, url],
                             capture_output=True, timeout=30)
        if good:
            assert (run.returncode, run.stdout.strip()) == (0, b"4"), run.stderr[:250]
        else:
            assert run.returncode == 1, run
            if dest != root:
                assert not (dest / "bazaar.json").exists() and not (dest / "bazaar.sqlite3").exists()

    restore(root)
    restore(folder / "bad", "0" * 64)
    link = folder / "link"
    link.symlink_to(snap)
    restore(folder / "alias", src=link)
    other = folder / "other"
    subprocess.run([binary, "init-bazaar", assets, other, url], check=True)
    restore(folder / "wrong", credentials=other)
    broken = folder / "broken"
    broken.write_bytes(snap.read_bytes())
    broken.chmod(0o600)
    with closing(sqlite3.connect(broken)) as db, db:
        db.execute("DELETE FROM releases WHERE version=2")
    restore(folder / "history", sha256(broken.read_bytes()).hexdigest(), broken)
    recovered = folder / "new"
    restore(recovered, good=True)
    assert recovered.stat().st_mode & 0o777 == 0o700
    with start(recovered):
        assert b"Buy today" in request(recovered, url, product)[1]
        assert request(recovered, url, prior)[1] == css
        order = request(recovered, url, pay, cookie, customer)[0]["Location"]
        request(recovered, url, pay, cookie, customer, 410)
        receipt = request(recovered, url, order, cookie)[1]
        assert b"Portland" in receipt
    with start(recovered):
        status = json.loads(command(recovered, "STATUS"))
        assert (status["version"], status["pending_orders"], status["paid_orders"]) == (4, 0, 1)
        assert request(recovered, url, order, cookie)[1] == receipt
    if host:
        with running([host, "bazaar", "-", recovered, str(port)], url):
            assert json.loads(command(recovered, "PROBE"))["version"] == 4
            assert json.loads(command(recovered, "STATUS"))["paid_orders"] == 1
            with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=8)) as conn:
                conn.request("GET", prior)
                response = conn.getresponse()
                assert response.status == 200 and response.read() == css
                assert "immutable" in response.getheader("Cache-Control")
    assert sql("SELECT status FROM orders") == ("pending",)
    print("Native trusted restore, refusal cases, single settlement, durable receipt and original isolation passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        test(Path(folder), *sys.argv[1:])
