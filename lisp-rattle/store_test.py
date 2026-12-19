"""Exercise the native Classic process on disposable stores, including a real host handoff."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from hashlib import sha256
import http.client
import json
from pathlib import Path
import select
import socket
import sqlite3
import subprocess
import sys
import tempfile
from threading import Barrier

from fastcgi_client import connect, exchange

binary = Path(sys.argv[1]).resolve(strict=True)
assets = Path("examples/amazon/classic").resolve(strict=True)
origin = "https://classic.test"


@contextmanager
def running(root, url=origin):
    args = [binary, "serve", assets, root, url]
    with subprocess.Popen(args, stdout=subprocess.PIPE) as proc:
        try:
            assert select.select([proc.stdout], [], [], 10)[0] and proc.stdout.readline() == b"ready\n"
            assert (root / "classic.sock").stat().st_mode & 0o777 == 0o600
            yield args
        finally:
            proc.kill()
            proc.wait(timeout=8)


def request(root, path, body=None, cookie="", status=200, url=origin, extra=()):
    fields = [("REQUEST_METHOD", "GET" if body is None else "POST"),
              ("REQUEST_URI", path), ("HTTP_ORIGIN", url), ("HTTP_COOKIE", cookie),
              ("CONTENT_TYPE", "application/x-www-form-urlencoded"),
              ("CONTENT_LENGTH", str(len(body or b""))), *extra]
    head, data = exchange(root, "classic.sock", fields, body or b"")
    assert int(head["Status"].split()[0]) in ((status,) if isinstance(status, int) else status), (path, head["Status"])
    assert int(head["Content-Length"]) == len(data)
    if not head["Content-Type"].startswith("image/"):
        assert head["Cache-Control"] == "private, no-store"
    return head, data


def command(root, text):
    with connect(root, "classic-control.sock") as peer:
        peer.sendall(text.encode())
        peer.shutdown(socket.SHUT_WR)
        with peer.makefile("rb") as stream:
            return stream.read().decode().strip()


def test(root):
    subprocess.run([binary, "init", root], check=True)
    file = root / "classic.sqlite3"
    assert file.stat().st_mode & 0o777 == 0o600
    assert subprocess.run([binary, "init", root], capture_output=True).returncode != 0
    with running(root) as args:
        duplicate = subprocess.run(args, capture_output=True, timeout=10)
        assert duplicate.returncode and b"already running" in duplicate.stderr
        home = request(root, "/classic")[1]
        head, data = exchange(root, "classic.sock", [("REQUEST_METHOD", "HEAD"), ("REQUEST_URI", "/classic")], b"")
        assert data == b"" and int(head["Content-Length"]) == len(home)
        head, _ = exchange(root, "classic.sock", [("REQUEST_METHOD", "PUT"), ("REQUEST_URI", "/classic")], b"")
        assert head["Status"].startswith("405") and head["Allow"] == "GET, HEAD, POST"
        assert home == request(root, "/")[1] and b"Shopping Cart" in home
        assert b"Hearts in Atlantis" in request(root, "/classic/search?q=Hearts+in+Atlantis")[1]
        for item in json.loads((assets / "catalog.json").read_text()):
            filename = item["id"] + ".jpg"
            image = (assets / "photos" / filename).read_bytes()
            path = "/classic/" + filename + "?v=" + sha256(image).hexdigest()[:32]
            head, data = request(root, path)
            assert image == data and "immutable" in head["Cache-Control"]
            assert path.encode() in request(root, "/classic/item/" + item["id"])[1]
        request(root, "/classic/search?q=%xz", status=400)
        request(root, "/classic/../owner.lock", status=404)
        request(root, "/classic/add", b"id=hearts", status=403, url="null")
        request(root, "/classic/add", b"id=hearts", status=403, url="https://other.test")
        request(root, "/classic/add", b"id=hearts", status=400, extra=[("HTTP_ORIGIN", origin)])
        # A slow peer cannot hold the SQLite owner hostage.
        with connect(root, "classic.sock"):
            head, _ = request(root, "/classic/add", b"id=hearts", status=303)
        assert head["Location"] == "/classic/cart" and "SameSite=Lax" in head["Set-Cookie"]
        cookie = head["Set-Cookie"].split(";")[0]
        assert cookie.startswith("__Host-bz_classic=") and "; Secure" in head["Set-Cookie"]
        assert b"Hearts in Atlantis" in request(root, "/classic/cart", cookie=cookie)[1]
        assert b"Hearts in Atlantis" not in request(root, "/classic/cart")[1]
        assert command(root, "status") == "ok 1"
        assert command(root, "publish 1\n(ns classic) (defn render (v d) 42)").startswith("err ")
        assert request(root, "/classic")[1] == home
        modified = (assets / "store.lisp").read_text().replace("Mock shopping only", "Live basket test")
        with ThreadPoolExecutor(max_workers=2) as pool:
            replies = list(pool.map(lambda _: command(root, "publish 1\n" + modified), range(2)))
        assert sorted(replies) == ["err release changed", "ok 2"], replies
        assert b"Live basket test" in request(root, "/classic")[1]
        assert b"Hearts in Atlantis" in request(root, "/classic/cart", cookie=cookie)[1]
        root.chmod(0o755)
        request(root, "/classic/add", b"id=hearts", cookie, 503)
        root.chmod(0o700)
        moved = root.with_name("moved")
        root.rename(moved)
        try:
            request(moved, "/classic/add", b"id=hearts", cookie, 503)
        finally:
            moved.rename(root)
    with closing(sqlite3.connect(file)) as db, db:
        key, before = db.execute("SELECT token,data FROM classic_sessions").fetchone()
        assert key == sha256(cookie.split("=")[1].encode()).hexdigest() and json.loads(before)["rev"] == 1
        db.execute("CREATE TRIGGER fault BEFORE UPDATE ON classic_sessions BEGIN SELECT RAISE(ABORT,'fault'); END")
    with running(root):
        assert command(root, "status") == "ok 2"
        assert b"Live basket test" in request(root, "/classic")[1]
        with closing(sqlite3.connect(file)) as db, db:
            db.execute("CREATE TRIGGER no_release BEFORE INSERT ON classic_releases BEGIN SELECT RAISE(ABORT,'fault'); END")
        assert command(root, "rollback 2").startswith("err ")
        assert command(root, "status") == "ok 2" and b"Live basket test" in request(root, "/classic")[1]
        with closing(sqlite3.connect(file)) as db, db:
            db.execute("DROP TRIGGER no_release")
        assert command(root, "rollback 2") == "ok 3"
        assert request(root, "/classic")[1] == home
        head, _ = request(root, "/classic/place", b"revision=1", cookie, 503)
        assert "Location" not in head and "Set-Cookie" not in head
        with closing(sqlite3.connect(file)) as db, db:
            assert db.execute("SELECT data FROM classic_sessions").fetchone() == (before,)
            db.execute("DROP TRIGGER fault")
        # A reader in rollback-journal mode permits BEGIN IMMEDIATE and
        # the small update but prevents promotion to an exclusive COMMIT.
        with closing(sqlite3.connect(file)) as reader:
            assert reader.execute("PRAGMA journal_mode").fetchone() == ("delete",)
            reader.execute("BEGIN")
            assert reader.execute("SELECT data FROM classic_sessions").fetchone() == (before,)
            head, _ = request(root, "/classic/place", b"revision=1", cookie, 503)
            assert "Location" not in head and "Set-Cookie" not in head
            reader.rollback()
            assert reader.execute("SELECT data FROM classic_sessions").fetchone() == (before,)

        def pay(_):
            return request(root, "/classic/place", b"revision=1", cookie, (303, 409))[0].get("Location")
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(pay, range(12)))
        assert results.count("/classic/order/1002") == 1 and results.count(None) == 11
    with running(root):
        assert command(root, "status") == "ok 3" and request(root, "/classic")[1] == home
        assert b"Hearts in Atlantis" in request(root, "/classic/order/1002", cookie=cookie)[1]
        request(root, "/classic/place", b"revision=1", cookie, 409)
    with closing(sqlite3.connect(file)) as db, db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert len(json.loads(db.execute("SELECT data FROM classic_sessions").fetchone()[0])["orders"]) == 1
        db.execute("UPDATE classic_sessions SET expires=0")
    with running(root):
        request(root, "/classic/order/1002", cookie=cookie, status=404)
        fresh, _ = request(root, "/classic/add", b"id=hearts", cookie, 303)
        assert fresh["Set-Cookie"].split(";")[0] != cookie
    with closing(sqlite3.connect(file)) as db:
        assert db.execute("SELECT count(*) FROM classic_sessions").fetchone() == (1,)
        # An earlier standalone file may have visitor sessions and no release table.
        db.execute("DROP TABLE classic_releases")
        db.execute("PRAGMA user_version=1")
    with running(root):
        assert command(root, "status") == "ok 1"
        assert b"Hearts in Atlantis" in request(root, "/classic/cart", cookie=fresh["Set-Cookie"].split(";")[0])[1]
    with closing(sqlite3.connect(file)) as db:
        assert db.execute("PRAGMA user_version").fetchone() == (2,)
    changed = root.with_name("changed")
    changed.mkdir()
    (changed / "catalog.json").write_text((assets / "catalog.json").read_text() + " ")
    result = subprocess.run([binary, "serve", changed, root, origin], capture_output=True, timeout=8)
    assert result.returncode and b"catalog changed" in result.stderr
    print("Classic assets, HTTP policy, directory checks, publication race, rollback, aborted write, 12 checkouts, restart and expiry passed")


def live_reload(root):
    """Check whole pages, retained sessions and bounded history during publication."""
    source = (assets / "store.lisp").read_text()
    alternate = source.replace("Mock shopping only", "New mock offer")
    barrier = Barrier(5, timeout=15)

    def read_basket():
        page = request(root, "/classic/cart", cookie=cookie)[1]
        assert b"Hearts in Atlantis" in page
        assert (b"Mock shopping only" in page) != (b"New mock offer" in page)
        return b"New mock offer" in page

    def reader():
        barrier.wait()
        for _ in range(120):
            read_basket()

    subprocess.run([binary, "init", root], check=True)
    with running(root):
        head, _ = request(root, "/classic/add", b"id=hearts", status=303)
        cookie = head["Set-Cookie"].split(";")[0]
        with ThreadPoolExecutor(max_workers=4) as clients:
            futures = [clients.submit(reader) for _ in range(4)]
            barrier.wait()
            for version in range(1, 41):
                next_source = alternate if version % 2 else source
                assert command(root, f"publish {version}\n" + next_source) == f"ok {version + 1}"
                assert read_basket() == bool(version % 2)
            for future in futures:
                future.result()
        assert command(root, "rollback 41") == "ok 42"
    with running(root):
        assert command(root, "status") == "ok 42" and read_basket()
    with closing(sqlite3.connect(root / "classic.sqlite3")) as db:
        assert db.execute("SELECT min(version),max(version),count(*) FROM classic_releases").fetchone() == (10, 42, 33)
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    print("480 cart reads across 40 publications, rollback, forced restart and 33-release retention passed")


def switch(root, host):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    root.mkdir(mode=0o700)
    (root / "bazaar.json").write_text(json.dumps(dict(public_url=url, payments="mock")))

    @contextmanager
    def rust(seed):
        with subprocess.Popen([host, "bazaar", seed, root, str(port)], stdout=subprocess.PIPE) as proc:
            try:
                assert select.select([proc.stdout], [], [], 10)[0] and proc.stdout.readline().strip().decode() == url
                yield
            finally:
                proc.kill()
                proc.wait(timeout=10)

    def fetch(path, cookie="", body=None):
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=8)) as conn:
            conn.request("POST" if body else "GET", path, body=body, headers={
                "Origin": url, "Cookie": cookie, "Content-Type": "application/x-www-form-urlencoded"})
            res = conn.getresponse()
            assert res.status == (303 if body else 200), (path, res.status)
            return res.read(), res.getheader("Set-Cookie", "").split(";")[0]

    paths = ["/classic", "/classic/cart", "/classic/search?dept=Electronics", "/classic/item/hearts"]
    with rust("examples/amazon/theme.lisp"):
        _, cookie = fetch("/classic/add", body="id=hearts")
        expected = [fetch(path, cookie)[0] for path in paths]
    with running(root, url):
        for path, page in zip(paths, expected):
            assert request(root, path, cookie=cookie, url=url)[1] == page, path
        head, _ = request(root, "/classic/place", b"revision=1", cookie, 303, url)
        assert head["Set-Cookie"].split(";")[0] == cookie
        receipt = request(root, head["Location"], cookie=cookie, url=url)[1]
    with rust("-"):
        assert fetch(head["Location"], cookie)[0] == receipt and b"Hearts in Atlantis" in receipt
        assert b"Hearts in Atlantis" not in fetch("/classic/cart", cookie)[0]
    with closing(sqlite3.connect(root / "bazaar.sqlite3")) as db, db:
        db.execute("INSERT INTO merchants VALUES(1,'seller@example.test','-',0)")
        db.execute("INSERT INTO stores(merchant,slug,name,theme,accent) VALUES(1,'test','Test','market','ink')")
        db.execute("""INSERT INTO orders(store,number,token,status,subtotal,shipping,total,created,expires)
                      VALUES(1,1,'hold','pending',100,0,100,0,unixepoch()+1800)""")
    result = subprocess.run([binary, "serve", assets, root, url], capture_output=True, timeout=8)
    assert result.returncode and b"finish payment reconciliation" in result.stderr
    print("Rust basket to Rattle checkout to Rust receipt survived two forced stops with byte-identical pages")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        test(Path(tmp) / "classic")
        live_reload(Path(tmp) / "publishing")
        if len(sys.argv) > 2:
            switch(Path(tmp) / "bazaar", Path(sys.argv[2]).resolve(strict=True))
