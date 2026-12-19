"""Black-box recovery tests. All data and failure injection stay in temporary directories."""
from contextlib import contextmanager
import errno
import json
import os
from pathlib import Path
import select
import socket
from concurrent.futures import ThreadPoolExecutor
import shutil
import subprocess
import sys
import tempfile
import time
from hashlib import sha256

binary = sys.argv[1]
seed = Path("tests/fixtures/shop.lisp")
shop = seed.read_text()
feature = shop + Path("tests/fixtures/shop-feature.lisp").read_text()
product = {"sku": "p1", "title": "手作り <cup>", "cents": 305}
error = ["error"]


def ctl(command):
    return ["control", "LISP/1 " + command]


def put(cents):
    return ["PUT", "/products", dict(product, cents=cents)]


def send(p, cmd):
    p.stdin.write(json.dumps(cmd) + "\n")
    p.stdin.flush()


def request(p, cmd):
    send(p, cmd)
    assert select.select([p.stdout], [], [], 15)[0], "reply timed out"
    line = p.stdout.readline()
    assert line, p.stderr.read()
    return json.loads(line)


def contents(p):
    result = request(p, ["GET", "/products", None])
    assert result[:2] == [200, "application/json"], result
    return json.loads(result[2])


def check(p, version, cents, marked=False):
    assert request(p, ctl("PROBE")) == ["ready", version]
    assert contents(p) == {"p1": dict(product, cents=cents)}
    page = request(p, ["GET", "/", None])[2]
    assert ("<mark>" in page) == marked and "手作り &lt;cup&gt;" in page


@contextmanager
def session(root, initial="-"):
    with subprocess.Popen([binary, "app", initial, root], text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        try:
            yield p
            if p.poll() is None:
                p.stdin.close()
                assert p.wait(timeout=10) == 0, p.stderr.read()
        finally:
            if p.poll() is None:
                p.kill()
                p.wait(timeout=10)


def reject(*args):
    run = subprocess.run([binary, *args], text=True, input="", capture_output=True, timeout=15)
    assert run.returncode == 1 and run.stderr, (args, run)


def directory(path):
    path.mkdir(mode=0o700)
    return path


def digest(snapshot):
    return sha256(snapshot.read_bytes()).hexdigest()


def restore(snapshot, target):
    subprocess.run([binary, "restore", snapshot, digest(snapshot), target], timeout=15, check=True)


def lifecycle(tmp):
    root = directory(tmp / "live")
    reject("app", "-", root)
    root.chmod(0o755)
    reject("app", seed, root)
    root.chmod(0o700)
    link = tmp / "link"
    link.symlink_to(root)
    reject("app", seed, link)
    bad = tmp / "bad.lisp"
    bad.write_text(shop + "\n(defn check () false)")
    reject("app", bad, root)
    assert not list(root.iterdir())
    stage = root / ".rattle-stage"
    snap = root / "snapshot-alpha.image"
    with session(root, seed) as p:
        assert request(p, ctl("STATUS")) == ["ready", 1]
        reject("app", "-", root)
        assert request(p, put(305))[0] == 200
        check(p, 1, 305)
        stage.mkdir()
        assert request(p, put(400)) == error
        assert request(p, ctl("PROBE")) == error
        assert request(p, ["reload", feature]) == error
        stage.rmdir()
        inactive = root / "releases-0"
        inactive.mkdir()
        assert request(p, ["reload", feature]) == error
        inactive.rmdir()
        check(p, 1, 305)
        assert request(p, ctl("PUBLISH 1\n" + feature)) == ["reloaded", 2]
        assert request(p, ctl("PUBLISH 1\n" + shop)) == error
        assert request(p, ["reload", bad.read_text()]) == error
        assert request(p, put(-1))[0] == 422
        check(p, 2, 305, True)
        assert request(p, ctl("SNAPSHOT ../escape")) == error
        assert request(p, ctl("SNAPSHOT alpha")) == ["snapshot", snap.name, digest(snap)]
        assert request(p, put(410))[0] == 200
        assert request(p, ctl("SNAPSHOT alpha")) == error
        p.kill()
        p.wait(timeout=10)
    assert all(f.stat().st_mode & 0o077 == 0 for f in root.iterdir())
    reject("app", seed, root)
    reject("restore", snap, digest(snap), root)
    os.link(snap, stage)  # interrupted snapshot publication
    with session(root) as p:
        check(p, 2, 410, True)
        assert not stage.exists()
        assert request(p, ctl("ROLLBACK 2 1")) == ["reloaded", 3]
        check(p, 3, 410)
    marker = root / ".owner-0"
    marker.write_text("stale")
    stage.touch(mode=0o600)
    stage.write_text("partial")
    with session(root) as p:
        check(p, 3, 410)
        assert marker.read_text() == "stale"
        assert not stage.exists()
        root.rename(tmp / "detached")
        directory(root)
        assert request(p, ctl("STATUS")) == error
        assert request(p, put(411)) == error
        assert not list(root.iterdir())
    snap = tmp / "detached" / snap.name
    restore(snap, root)
    with session(root) as p:
        check(p, 2, 305, True)
        assert request(p, ctl("ROLLBACK 2 1")) == ["reloaded", 3]
        check(p, 3, 305)
    return root, snap


def corruption(tmp, root, snap):
    empty = directory(tmp / "empty")
    reject("restore", snap, "0" * 64, empty)
    link = tmp / "alias"
    link.symlink_to(snap)
    reject("restore", link, digest(snap), empty)
    snap.chmod(0o644)
    reject("restore", snap, digest(snap), empty)
    snap.chmod(0o600)
    broken = tmp / "broken"
    broken.touch(mode=0o600)
    data = snap.read_bytes()
    for bad in (b"", data[:-1], data + b"!", b"1\n\xff", b"2\n" + "手".encode(),
                data.replace(b"305", b"306"), b"9999999999999999999999999\n"):
        broken.write_bytes(bad)
        reject("restore", broken, digest(broken), empty)
        assert not list(empty.iterdir())
    for name in ("state", "releases-1"):
        path = root / name
        backup = root / "copy"
        path.rename(backup)
        reject("app", "-", root)
        path.symlink_to(backup)
        reject("app", "-", root)
        path.unlink()
        os.link(backup, path)
        reject("app", "-", root)
        path.unlink()
        path.touch(mode=0o600)
        path.write_bytes(backup.read_bytes()[:-1])
        reject("app", "-", root)
        backup.replace(path)
    with session(root) as p:
        check(p, 3, 305)
        head = root / "state"
        copy = root / "replacement"
        shutil.copy(head, copy)
        copy.replace(head)
        assert request(p, put(900)) == error
    # If initialization died before the first head, never infer a commit.
    shutil.copy(root / "releases-1", empty)
    reject("app", seed, empty)
    reject("app", "-", empty)


def history(tmp):
    root = directory(tmp / "history")
    old = os.umask(0o777)
    try:
        with session(root, seed) as p:
            assert request(p, put(305))[0] == 200
            assert request(p, ctl("SNAPSHOT strict"))[0] == "snapshot"
    finally:
        os.umask(old)
    assert all(f.stat().st_mode & 0o777 == 0o600 for f in root.iterdir())
    # Cover all SHA-256 padding boundaries against the system library.
    with session(root) as p:
        sizes = set()
        lengths = [len(shop.encode()) + 5]
        for version in range(2, 66):
            code = feature if version == 33 else shop
            size = 5000 + (version - sum(lengths[-32:]) - 5 - 5000) % 64
            lengths.append(size + 5)
            code += " " * (size - len(code.encode()))
            assert request(p, ["reload", code]) == ["reloaded", version]
            bank = (root / f"releases-{version % 2}").read_bytes()
            assert sha256(bank).hexdigest().encode() == (root / "state").read_bytes().split(b"\n")[2]
            sizes.add(len(bank) % 64)
        assert len(sizes) == 64
        assert request(p, ctl("SNAPSHOT history"))[0] == "snapshot"
    clone = directory(tmp / "clone")
    restore(root / "snapshot-history.image", clone)
    with session(clone) as p:
        assert request(p, ctl("ROLLBACK 65 32")) == error
        assert request(p, ctl("ROLLBACK 65 33")) == ["reloaded", 66]
        check(p, 66, 305, True)


def kill_writers(tmp):
    root = directory(tmp / "kills")
    with session(root, seed) as p:
        assert request(p, put(305))[0] == 200
    v, price = 1, 305
    for delay in (0, 0.0001, 0.001, 0.005, 0.02):
        for release in (False, True):
            with session(root) as p:
                check(p, v, price, v % 2 == 0)
                send(p, ["reload", feature if v % 2 else shop] if release else put(price + 1))
                time.sleep(delay)
                p.kill()
                p.wait(timeout=10)
                reply = p.stdout.read()
            with session(root) as p:
                status = request(p, ctl("PROBE"))
                assert status[0] == "ready"
                new = status[1], contents(p)["p1"]["cents"]
                target = (v + 1, price) if release else (v, price + 1)
                assert new in ((v, price), target)
                if reply.endswith("\n"):
                    assert json.loads(reply)[0] in ("reloaded", 200) and new == target
                v, price = new
                check(p, v, price, v % 2 == 0)


def client(endpoint, command, ok=True):
    data = command if isinstance(command, str) else json.dumps(command)
    result = subprocess.run([binary, "send", endpoint], input=data, text=True,
                            capture_output=True, timeout=12)
    if ok:
        assert result.returncode == 0, result
        return json.loads(result.stdout)
    assert result.returncode == 1 and result.stderr, result


@contextmanager
def owner(root, source):
    endpoint = root / "owner.sock"
    with subprocess.Popen([binary, "app-server", source, root], stderr=subprocess.PIPE) as p:
        try:
            end = time.monotonic() + 15
            while True:
                if p.poll() is not None:
                    raise AssertionError(p.stderr.read())
                assert time.monotonic() < end, "owner failed to become ready"
                with socket.socket(socket.AF_UNIX) as stream:
                    try:
                        stream.connect(str(endpoint))
                        break
                    except (ConnectionRefusedError, FileNotFoundError):
                        time.sleep(0.01)
            assert client(endpoint, "LISP/1 PROBE")[0] == "ready"
            assert endpoint.stat().st_mode & 0o777 == 0o600
            yield endpoint
        finally:
            p.kill()
            p.wait(timeout=10)


def clients(tmp):
    # An interrupted success reply must never look like an acknowledgment.
    fake = tmp / "partial.sock"
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(str(fake))
        listener.listen()
        listener.settimeout(10)
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(subprocess.run, [binary, "send", fake], text=True, input="LISP/1 STATUS",
                                 capture_output=True, timeout=12)
            with listener.accept()[0] as peer:
                peer.settimeout(5)
                while peer.recv(1024):
                    pass
                peer.sendall(b'ok ["ready",')
            result = future.result()
            assert result.returncode == 1 and not result.stdout and "outcome unknown" in result.stderr
    root = directory(tmp / "owner")
    with owner(root, seed) as endpoint:
        assert client(endpoint, "LISP/1 PROBE") == ["ready", 1]
        reject("app-server", "-", root)
        reject("app", "-", root)
        client(endpoint, ["reload", feature], ok=False)
        client(endpoint, "LISP/1 PUBLISH 1\n" + feature, ok=False)
        client(endpoint, json.dumps(ctl("PUBLISH 1\n" + feature))[:-1], ok=False)
        assert client(endpoint, put(305))[0] == 200

        def add(index):
            item = dict(product, sku=str(index))
            result = client(endpoint, ["PUT", "/products", item])
            assert result[0] == 200 and json.loads(result[2]) == item

        def publish(_):
            return subprocess.run([binary, "send", endpoint], text=True, timeout=12,
                                  input=json.dumps(ctl("PUBLISH 1\n" + feature)), capture_output=True)

        with ThreadPoolExecutor(max_workers=6) as pool:
            list(pool.map(add, range(20)))
            races = list(pool.map(publish, range(6)))
        assert sum(r.returncode == 0 for r in races) == 1
        assert sum("stale release" in r.stderr for r in races) == 5
        assert client(endpoint, "LISP/1 STATUS") == ["ready", 2]
        assert "<mark>" in client(endpoint, ["GET", "/", None])[2]
        metrics = subprocess.check_output([binary, "metrics", endpoint], text=True, timeout=10)
        assert "lisp_release_version 2\n" in metrics
        assert len(json.loads(client(endpoint, ["GET", "/products", None])[2])) == 21
        snapshot = client(endpoint, ctl("SNAPSHOT clients"))
        assert snapshot == ["snapshot", "snapshot-clients.image", digest(root / "snapshot-clients.image")]
        # A client can disappear before receiving a complete reply. Observe
        # its first byte to distinguish this from closing before acceptance.
        with socket.socket(socket.AF_UNIX) as lost:
            lost.connect(str(endpoint))
            lost.sendall(json.dumps(put(407)).encode())
            lost.shutdown(socket.SHUT_WR)
            lost.settimeout(8)
            first = lost.recv(1)
            assert first == b"o", first + lost.recv(512)
        assert json.loads(client(endpoint, ["GET", "/products", None])[2])["p1"]["cents"] == 407
    with owner(root, "-") as endpoint:
        assert client(endpoint, "LISP/1 PROBE") == ["ready", 2]
        assert client(endpoint, ctl("ROLLBACK 2 1")) == ["reloaded", 3]
        assert "<mark>" not in client(endpoint, ["GET", "/", None])[2]
        assert len(json.loads(client(endpoint, ["GET", "/products", None])[2])) == 21
        assert json.loads(client(endpoint, ["GET", "/products", None])[2])["p1"]["cents"] == 407
        # Pause across multiple Darwin receive timeouts before finishing a
        # fragmented command. Only EOF can authorize a complete frame.
        with socket.socket(socket.AF_UNIX) as slow:
            slow.settimeout(8)
            slow.connect(str(endpoint))
            slow.sendall(b"LISP/1 STA")
            assert not select.select([slow], [], [], 0.2)[0]
            slow.sendall(b"TUS")
            slow.shutdown(socket.SHUT_WR)
            with slow.makefile("rb") as reply:
                assert json.loads(reply.read().removeprefix(b"ok ")) == ["ready", 3]
        with socket.socket(socket.AF_UNIX) as stalled:
            stalled.settimeout(8)
            stalled.connect(str(endpoint))
            stalled.sendall(json.dumps(put(601)).encode())
            assert b"err " in stalled.recv(1024)
        assert json.loads(client(endpoint, ["GET", "/products", None])[2])["p1"]["cents"] == 407
    endpoint.unlink()
    endpoint.write_text("unrelated")
    reject("app-server", "-", root)
    assert endpoint.read_text() == "unrelated"
    print("Concurrent owner edits, publication race, socket restart and rollback passed")


def pressure(base):
    # Opt in only on a dedicated, disposable small tmpfs.
    assert shutil.disk_usage(base).total <= 8 * 1024 * 1024 and not list(base.iterdir())
    with tempfile.TemporaryDirectory(dir=base) as tmp:
        root = directory(Path(tmp) / "image")
        filler = Path(tmp) / "pad"
        with session(root, seed) as p:
            assert request(p, put(305))[0] == 200
            with filler.open("wb", buffering=0) as f:
                try:
                    for _ in range(130):
                        f.write(b"." * 65536)
                except OSError as exc:
                    assert exc.errno == errno.ENOSPC
                else:
                    raise AssertionError("expected full disk")
            assert request(p, put(505)) == error
            assert request(p, ["reload", feature]) == error
            assert request(p, ctl("SNAPSHOT low")) == error
            assert request(p, ctl("PROBE")) == error
            assert contents(p) == {"p1": product}
            # Leave exactly enough space to sync the new source bank.
            # The commit record must still fail without switching versions.
            page = os.statvfs(base).f_frsize
            bytes_needed = sum(len(code.encode()) + 5 for code in (feature, shop))
            with filler.open("r+b") as pad:
                pad.truncate(filler.stat().st_size - ((bytes_needed + page - 1) // page) * page)
            old = (root / "state").read_bytes()
            assert request(p, ["reload", feature]) == error
            assert (root / "releases-0").stat().st_size == bytes_needed
            assert (root / "state").read_bytes() == old
            assert request(p, ctl("STATUS")) == ["ready", 1]
            filler.unlink()
            check(p, 1, 305)
        with session(root) as p:
            check(p, 1, 305)
            assert request(p, put(505))[0] == 200
            assert request(p, ["reload", feature]) == ["reloaded", 2]
        with session(root) as p:
            check(p, 2, 505, True)
    print("Full disk rejected edits, publications and snapshots, then recovered")


with tempfile.TemporaryDirectory() as scratch:
    tmp = Path(scratch)
    root, snap = lifecycle(tmp)
    corruption(tmp, root, snap)
    history(tmp)
    kill_writers(tmp)
    clients(tmp)
print("Durable image locking, restart, rollback, snapshot integrity and SIGKILL recovery passed")
if len(sys.argv) == 4 and sys.argv[2] == "--pressure":
    pressure(Path(sys.argv[3]))
