#!/usr/bin/env python3
"""Exercise the operator jobs against a live packed editor and isolated backup volume."""
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import subprocess
import socket
import sys
import time
import tempfile
from urllib.parse import urlsplit

if not __debug__:
    raise RuntimeError("recovery assertions require Python without -O")

os.chdir(Path(__file__).resolve().parents[1])
exe = (Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "release/lisp-rs").resolve()
os.environ["LISP_BIN"] = str(exe)
operator = [sys.executable, "ops/maintain.py"]


def run(*args, fail=False):
    result = subprocess.run(args, text=True, capture_output=True, timeout=25)
    if (result.returncode != 0) != fail:
        raise RuntimeError(f"{args[0]} returned {result.returncode}: {result.stderr}")
    return result.stdout


@contextmanager
def serving(instance, seed="-"):
    app = subprocess.Popen([exe, "app", seed, instance], stdout=subprocess.PIPE, text=True)
    try:
        url = urlsplit(app.stdout.readline().strip())
        assert url.hostname == "127.0.0.1"
        yield app, url.port
    finally:
        if app.poll() is None:
            app.terminate()
            assert app.wait(timeout=15) == 0
            assert not (instance / "control.sock").exists()


def request(port, path, body=None, token=None, status=200):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        if body is None:
            conn.request("GET", path)
        else:
            conn.request("POST", path, json.dumps(body), {
                "Authorization": "Bearer " + token, "Content-Type": "application/json",
            })
        reply = conn.getresponse()
        assert reply.status == status, (path, reply.status)
        return reply.read().decode()
    finally:
        conn.close()


def check(work, out):
    database, backups, restored = work / "live", work / "archives", work / "restored"
    backups.mkdir(mode=0o700)
    seed = work / "store.lisp"
    seed.write_text(run(sys.executable, "tests/fixtures/editor/pack.py"))
    updated = work / "next.lisp"
    updated.write_text(run(sys.executable, "tests/fixtures/editor/pack.py", "--feature"))
    with serving(database, seed) as (app, port):
        key = (database / "write.token").read_text()
        product = {"sku": "001", "title": "Tea & toast", "cents": 765}
        edit = {"expected": None, "next": product}
        request(port, "/edit", edit, "invalid", 401)
        request(port, "/edit", edit, key)
        assert run(exe, "publish", database, "1", updated).strip() == "2"
        page = request(port, "/")
        assert "<mark>$7.65</mark>" in page
        receipt = json.loads(run(*operator, "backup", database, out, backups))
        assert receipt["version"] == 2
        success = (out / "lisp_backup.prom").read_text()
        run(*operator, "backup", database, out, work / "unmounted", fail=True)
        assert success == (out / "lisp_backup.prom").read_text()
        # A change after the backup must survive a process crash, while the
        # independent recovery copy keeps the earlier state.
        change = {"expected": product, "next": dict(product, cents=880)}
        request(port, "/edit", change, key)
        app.kill()
        app.wait(timeout=10)
    run(*operator, "monitor", database, out, fail=True)
    assert "lisp_ready 0\n" in (out / "lisp.prom").read_text()
    with serving(database) as (_, port):
        assert "<mark>$8.80</mark>" in request(port, "/")
        assert run(exe, "rollback", database, "2", "1").strip() == "3"
        assert "<mark>" not in request(port, "/")
        request(port, "/edit", edit, key, 409)
        run(*operator, "monitor", database, out)
        metrics = (out / "lisp.prom").read_text()
        assert "lisp_ready 1\n" in metrics and "lisp_release_version 3\n" in metrics
        assert key not in metrics and "Tea" not in metrics
    run(exe, "restore", receipt["archive"], receipt["sha256"], restored)
    with serving(restored) as (_, port):
        assert request(port, "/") == page
        request(port, "/edit", change, key, 401)
        assert "Store editor" in request(port, "/edit")
    print("Verified backup receipt, collector, forced restart, rollback and isolated restore.")


def interrupted_edits(work):
    """Lose both HTTP and publication replies. Each transaction must be whole."""
    database = work / "interrupted"
    releases = [(work / filename).read_bytes() for filename in ("store.lisp", "next.lisp")]
    previous = None
    version = 1
    committed = {"edits": 0, "releases": 0}
    delays = [0, 0.0001, 0.0003, 0.0006, 0.001, 0.005] * 2
    for round_no, delay in enumerate(delays):
        with serving(database, work / "store.lisp" if not round_no else "-") as (app, port):
            key = (database / "write.token").read_text()
            # Acknowledged baseline must survive every subsequent SIGKILL.
            baseline = {"sku": "m", "title": "Mint", "cents": 100 + round_no}
            request(port, "/edit", {"expected": previous, "next": baseline}, key)
            proposed = dict(baseline, cents=200 + round_no)
            edit = {"expected": baseline, "next": proposed}
            client = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as control:
                    control.settimeout(5)
                    control.connect(str(database / "control.sock"))
                    client.request("POST", "/edit", json.dumps(edit), {
                        "Authorization": "Bearer " + key, "Content-Type": "application/json",
                    })
                    control.sendall(f"LISP/1 PUBLISH {version}\n".encode() + releases[version % 2])
                    control.shutdown(socket.SHUT_WR)
                    if delay:
                        time.sleep(delay)
                    app.kill()
                    app.wait(timeout=10)
            finally:
                client.close()
        with serving(database) as (_, port):
            current = json.loads(run(exe, "probe", database))["version"]
            assert current in (version, version + 1)
            committed["releases"] += current - version
            version = current
            products = json.loads(request(port, "/products"))
            assert products in ({"m": baseline}, {"m": proposed})
            saved = products["m"] == proposed
            committed["edits"] += int(saved)
            page = request(port, "/")
            assert ("<mark>" in page) == (version % 2 == 0)
            assert f'${products["m"]["cents"] // 100}.{round_no:02}' in page
            # Replaying the conditional edit either completes it or detects it.
            request(port, "/edit", edit, key, 409 if saved else 200)
            previous = proposed
    print(f"Verified {len(delays)} interrupted edit/publication pairs. Commits before restart: {committed}")


with tempfile.TemporaryDirectory(dir="/tmp", prefix="lisp-recovery-") as temp:
    root = Path(temp)
    collector = root / "metrics"
    collector.mkdir()
    check(root, collector)
    interrupted_edits(root)
    if os.environ.get("LISP_CHECK_PROMETHEUS"):
        samples = "".join(p.read_text() for p in sorted(collector.glob("*.prom")))
        subprocess.run([
            "docker", "run", "--rm", "-i", "--platform", "linux/amd64", "--network", "none",
            "--entrypoint", "/bin/promtool", os.environ["LISP_CHECK_PROMETHEUS"],
            "check", "metrics"
        ], input=samples, text=True, check=True)
