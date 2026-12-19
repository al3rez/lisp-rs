#!/usr/bin/env python3
"""Exercise the loopback Tailscale upstream, using only synthetic mock data."""
import argparse
from contextlib import closing, contextmanager
import hashlib
import http.client
import json
import os
import plistlib
import re
from pathlib import Path
import secrets
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
sys.path.insert(0, str(ROOT / "lisp-rattle"))
from admin_test import hidden
from market_test import customer, review, running

HOST = "bazaar.test:9445"
ORIGIN = "https://" + HOST
SHOP = "/state/private/shop"
CONFIG = ROOT / "ops/native-bazaar/compose.yaml"


def run(*args, env=None, timeout=120, fail=False, contains=None, stdin=None):
    result = subprocess.run(args, input=stdin, env=env, capture_output=True, text=True, timeout=timeout)
    if (result.returncode == 0) == fail or (contains and contains not in result.stderr):
        raise RuntimeError(f"unexpected exit {result.returncode} for {args[:3]}\n{result.stderr[-900:]}")
    return result.stdout.strip()


def listen_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(port, path, cookie="", form=None, status=None, origin=ORIGIN, host=HOST, cache=None):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
        headers = {"Origin": origin, "Host": host, "Cookie": cookie,
                   "Content-Type": "application/x-www-form-urlencoded"}
        conn.request("POST" if form else "GET", path, urlencode(form) if form else None, headers)
        res = conn.getresponse()
        body = res.read()
        expected = status or (303 if form else 200)
        assert res.status in (expected if isinstance(expected, tuple) else (expected,)), (path, res.status)
        if cache:
            assert cache in res.getheader("Cache-Control", ""), (path, res.getheader("Cache-Control"))
        value = res.getheader("Set-Cookie", "")
        if value:
            assert value.startswith("__Host-") and "Secure" in value
        return body, res.getheader("Location"), value.split(";")[0]


class Instance:
    def __init__(self, docker, binary, digest):
        self.docker = docker
        self.name = "native-drill-" + secrets.token_hex(8)
        self.port = listen_port()
        self.env = dict(os.environ, STORE_VOLUME=self.name, STORE_BINARY=str(binary),
                        STORE_DIGEST=digest, STORE_USER=f"{os.getuid()}:{os.getgid()}",
                        STORE_PORT=str(self.port), STORE_ORIGIN=ORIGIN, STORE_HOST="bazaar.test")

    def compose(self, *args, **opts):
        return run(*self.docker, "compose", "--env-file", "/dev/null", "-p", self.name, "-f", CONFIG,
                   *args, env=self.env, **opts)

    def inspect(self, service):
        return json.loads(run(*self.docker, "inspect", self.name + "-" + service + "-1"))[0]

    def job(self, *args, mounts=(), **opts):
        flags = [arg for mount in mounts for arg in ("-v", mount)]
        return self.compose("run", "--rm", "-T", "--no-deps", *flags, "owner", *args, **opts)

    @contextmanager
    def volume(self):
        run(*self.docker, "volume", "create", "--label", "drill=" + self.name, self.name)
        try:
            self.compose("run", "--rm", "-T", "--no-deps", "--user", "0:0", "--cap-add", "CHOWN", "owner", "volume")
            yield self
        finally:
            self.compose("down", "--timeout", "12")
            # Clean up only the uniquely tagged disposable data volume.
            label = run(*self.docker, "volume", "inspect", "--format", "{{.Labels.drill}}", self.name)
            if label == self.name:
                run(*self.docker, "volume", "rm", self.name)

    def start(self):
        self.compose("up", "-d", "--wait", "--wait-timeout", "50")
        owner, edge = self.inspect("owner"), self.inspect("edge")
        assert owner["HostConfig"]["NetworkMode"] == "none"
        assert edge["NetworkSettings"]["Ports"]["8080/tcp"] == [{"HostIp": "127.0.0.1", "HostPort":str(self.port)}]
        for info in (owner, edge):
            cfg = info["HostConfig"]
            assert cfg["ReadonlyRootfs"] and cfg["RestartPolicy"]["Name"] == "unless-stopped"
            assert info["Config"]["User"] == self.env["STORE_USER"]
        assert self.compose("exec", "-T", "edge", "ls", "-A", "/edge") == "store.sock"
        assert all(not mount["RW"] for mount in edge["Mounts"] if mount["Type"] != "tmpfs")
        assert self.request("/healthz")[0] == b"ok"
        assert not self.request("/classic", host="wrong.test")[0]
        assert self.request("/classic")[0].count(b"Shopping Cart") > 0

    def ctl(self, op, *args):
        return json.loads(self.compose("exec", "-T", "owner", "/native", op, SHOP, *args))

    def request(self, *args, **kwargs):
        return call(self.port, *args, **kwargs)

    def readiness(self):
        before = self.inspect("owner")["RestartCount"]
        change = ("exec", "-T", "owner", "chmod")
        key = SHOP + "/mock-stripe.key"
        self.compose(*change, "0644", key)
        try:
            assert self.request("/healthz")[0] == b"ok"
            self.compose("exec", "-T", "owner", "python3", "-B", "/app/service.py", "check", fail=True)
        finally:
            self.compose(*change, "0600", key)
        self.compose("exec", "-T", "owner", "python3", "-B", "/app/service.py", "check")
        assert self.inspect("owner")["RestartCount"] == before
        print("A readable store with invalid key permissions lost readiness and recovered without restart.")

    def crash(self, service, sig="KILL"):
        before = self.inspect(service)
        start = time.monotonic()
        if service == "owner":
            script = """from pathlib import Path
import os,signal,sys
[pid] = [int(p.parent.name) for p in Path('/proc').glob('[0-9]*/comm') if p.read_text().strip()=='native']
os.kill(pid, getattr(signal, 'SIG'+sys.argv[1]))"""
            self.compose("exec", "-T", "owner", "python3", "-c", script, sig)
        else:
            self.compose("exec", "-T", "edge", "sh", "-ec", 'kill -"$1" "$(pidof caddy)"', "sh", sig)
        while time.monotonic() - start < 100:
            after = self.inspect(service)
            if after["RestartCount"] > before["RestartCount"] and after["State"]["Status"] == "running":
                try:
                    if self.request("/healthz")[0] == b"ok":
                        print(service, sig, "recovered after", round(time.monotonic()-start, 2), "seconds", flush=True)
                        return
                except (OSError, http.client.HTTPException, AssertionError):
                    pass
            time.sleep(.25)
        raise AssertionError(f"{service} failed to recover")

    def scheduled_backup(self, folder, launchd):
        archives, reports = folder / "archives", folder / "reports"
        archives.mkdir(mode=0o700)
        cli = [sys.executable, "-EB", CONFIG.parent / "jobs.py"]
        run(*cli, "prepare", reports, archives, env=dict(self.env, COMPOSE_PROJECT_NAME=self.name))
        for action, interval in (("monitor", 30), ("backup", 3600)):
            path = reports / f"{action}.plist"
            agent = plistlib.loads(path.read_bytes())
            assert agent["RunAtLoad"] and agent["StartInterval"] == interval
            assert agent["Label"] == f"local.lisp-rattle.{self.name}.{action}"
            if launchd:
                run_agent(path, agent["Label"])
            else:
                run(*agent["ProgramArguments"])

        health = reports / "lisp.prom"
        backup = reports / "lisp_backup.prom"
        assert "lisp_ready 1" in health.read_text().splitlines()
        assert "lisp_release_version 3" in health.read_text().splitlines()
        assert "lisp_backup_release_version 3" in backup.read_text().splitlines()
        if image := os.getenv("LISP_CHECK_PROMETHEUS"):
            subprocess.run([*self.docker, "run", "--pull", "never", "--rm", "-i", "--network", "none",
                            "--platform", "linux/amd64", "--entrypoint", "/bin/promtool", image, "check", "metrics"],
                           input=health.read_bytes() + backup.read_bytes(), timeout=30, check=True)
        last = backup.read_bytes()
        record, = reports.glob("export-*.json")
        receipt = json.loads(record.read_bytes())
        archive = Path(receipt.pop("archive")).parent
        assert archive.parent.parent.samefile(archives) and record.stem == archive.parent.name
        assert receipt == json.loads((archive / "receipt.json").read_text())
        assert receipt["sha256"] == hashlib.sha256((archive / "image.sqlite3").read_bytes()).hexdigest()
        config = reports / "config.json"
        with corrupt(config):
            config.write_text("{")
            run(*cli, "monitor", reports, fail=True)
            assert "lisp_ready 0" in health.read_text().splitlines()
        run(*cli, "monitor", reports)
        assert "lisp_ready 1" in health.read_text().splitlines()
        with Instance(self.docker, self.env["STORE_BINARY"], self.env["STORE_DIGEST"]).volume() as other:
            other.job("create")
            other.start()
            settings = json.loads(config.read_bytes())
            settings["env"]["STORE_PORT"] = str(other.port)
            with corrupt(config):
                config.write_text(json.dumps(settings))
                assert other.request("/healthz")[0] == b"ok"
                run(*cli, "monitor", reports, fail=True, contains="running edge differs")
                assert "lisp_ready 0" in health.read_text().splitlines()
        print("Readiness refused malformed settings and a healthy edge belonging to a different shop.")

        archives.rename(folder / "saved")
        archives.mkdir(mode=0o700)
        run(*cli, "backup", reports, fail=True, contains="archive directory changed")
        assert not any(archives.iterdir()) and backup.read_bytes() == last
        archives.rmdir()
        (folder / "saved").rename(archives)
        self.compose("stop", "edge")
        assert self.ctl("probe") == {"ready":True, "version":3}
        run(*cli, "monitor", reports, fail=True)
        assert "lisp_ready 0" in health.read_text().splitlines()
        self.start()
        run(*cli, "monitor", reports)
        assert "lisp_ready 1" in health.read_text().splitlines()
        self.compose("stop", "owner")
        run(*cli, "monitor", reports, fail=True)
        run(*cli, "backup", reports, fail=True)
        assert "lisp_ready 0" in health.read_text().splitlines()
        assert backup.read_bytes() == last and list(reports.glob("export-*.json")) == [record]
        print("Monitor detected unavailable edge and owner. Failed backups left the last success intact.")
        return archive, receipt["sha256"]


def run_agent(path, label):
    domain = f"gui/{os.getuid()}"
    run("plutil", "-lint", path)
    run("launchctl", "bootstrap", domain, path)
    try:
        first = None
        until = time.monotonic() + 90
        while time.monotonic() < until:
            status = run("launchctl", "print", f"{domain}/{label}")
            code = re.search(r"last exit code = (\d+)", status)
            if code and code[1] == "0":
                if path.stem == "monitor":
                    health = (path.parent / "lisp.prom").read_text()
                    stamp = int(re.search(r"^lisp_collected_timestamp_seconds (\d+)$", health, re.M)[1])
                    first = first or stamp
                    if "state = not running" not in status or stamp <= first:
                        time.sleep(1)
                        continue
                    print("Collector refreshed after", stamp - first, "seconds")
                print("Temporary launchd job passed", path.name)
                return
            if code:
                raise RuntimeError(f"launchd exit {code[1]}\n" + path.with_suffix(".log").read_text()[-800:])
            time.sleep(0.25)
        raise RuntimeError("temporary launchd job timed out")
    finally:
        run("launchctl", "bootout", f"{domain}/{label}")


def reserved(store):
    _, _, visitor = store.request("/s/kiln/cart/add", form={"variant": 1})
    confirmation = review(store.request("/s/kiln/cart", visitor)[0])
    path = store.request("/s/kiln/checkout", visitor, confirmation)[1]
    assert path.startswith("/mock-stripe/pay/")
    return visitor, path


def interrupt_transfer(store, mounts, *args):
    # Kill only the disposable transfer process. Leave normal deployment
    # code unaware of faults, including whether the caller saw a reply.
    code = """
import os, sys
from pathlib import Path
sys.path.insert(0, "/app")
import service
rename = os.rename
def stop(src, dst):
    rename(src, dst)
    if Path(src).name == 'bazaar.json' or Path(dst).name == '.return.json':
        print("interrupted", flush=True)
        os._exit(72)
os.rename = stop
service.main(sys.argv[1:])
"""
    flags = [arg for mount in mounts for arg in ("-v", mount)]
    result = store.compose("run", "--rm", "-T", "--no-deps", *flags, "--entrypoint", "python3",
                           "owner", "-B", "-c", code, *args, fail=True)
    assert result == "interrupted"


@contextmanager
def corrupt(path):
    # Sync and replace the entry before exposing it to a new bind mount.
    def replace(data):
        new = path.with_suffix(".new")
        with new.open("xb") as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        new.replace(path)
    original = path.read_bytes()
    try:
        replace(original + b" ")
        print("Checking rejection of changed", path.name)
        yield
    finally:
        replace(original)


def transfer_back(store, folder, stale_digest, merchant):
    archive, keys, out = [folder / name for name in ("retirement", "keys", "fallback")]
    for path in (archive, keys, out):
        path.mkdir(mode=0o700)
    source = [f"{archive}:/archives", f"{keys}:/credentials"]
    target = [f"{archive}:/archives:ro", f"{keys}:/credentials:ro", f"{out}:/fallback"]
    store.job("retire", mounts=source, fail=True)
    assert not any(archive.iterdir()) and not any(keys.iterdir())
    # Pages independent of the release rollback must match the paired host
    # byte for byte, including the nested settings form and its revision.
    admin_paths = ["/admin/settings", "/admin/products", "/admin/orders"]
    admin_pages = {path: store.request(path, merchant)[0] for path in admin_paths}
    store.compose("stop", "edge")
    store.compose("stop", "owner")
    store.job("return", stale_digest, "0"*64, mounts=target, fail=True)
    assert not any(out.iterdir())
    interrupt_transfer(store, source, "retire")
    assert not (archive / "final/receipt.json").exists()
    store.job("serve", timeout=15, fail=True)
    fingerprint = [sys.executable, "-B", CONFIG.parent / "export.py", "--fingerprint",
                   archive / "final", keys / "final"]
    original = run(*fingerprint)
    store.job("retire", mounts=source, fail=True)
    store.job("resume", "0"*64, mounts=source, fail=True, contains="host files disagree")
    for path in (keys / "final/mock-stripe.key", archive / "final/image.sqlite3", archive / "final/.pending"):
        with corrupt(path):
            changed = run(*fingerprint)
            assert changed != original
            store.job("resume", changed, mounts=source, fail=True)
            assert not (archive / "final/receipt.json").exists()
    assert run(*fingerprint) == original
    receipt = json.loads(store.job("resume", original, mounts=source))
    assert json.loads(store.job("resume", run(*fingerprint), mounts=source)) == receipt
    digest = receipt["sha256"]
    assert receipt["retired"] is True and receipt["origin"] == ORIGIN and digest != stale_digest
    assert receipt == json.loads((archive / "final/receipt.json").read_text())
    assert hashlib.sha256((archive / "final/image.sqlite3").read_bytes()).hexdigest() == digest
    store.job("serve", timeout=15, fail=True)
    fingerprint.extend(["--fallback", out])
    assert run(*fingerprint) == original
    store.job("return", stale_digest, original, mounts=target, fail=True)
    assert not any(out.iterdir())
    other = folder / "other"
    other.mkdir(mode=0o700)
    alternate = [*target[:-1], f"{other}:/fallback"]
    interrupt_transfer(store, target, "return", digest, original)
    assert not (out / "shop").exists()
    staged = run(*fingerprint)
    assert staged != original
    store.job("return", digest, original, mounts=target, fail=True, contains="host files disagree")
    store.job("return", digest, staged, mounts=alternate, fail=True)
    stage, = out.glob(".ready-*")
    for path in (stage / "bazaar.sqlite3", stage / "mock-stripe.key"):
        with corrupt(path):
            if path.name == "bazaar.sqlite3":
                store.job("return", digest, run(*fingerprint), mounts=target, fail=True)
            else:
                run(*fingerprint, fail=True)
            assert not (out / "shop").exists()
    sidecar = stage / "bazaar.sqlite3-wal"
    sidecar.touch()
    run(*fingerprint, fail=True)
    sidecar.unlink()
    assert run(*fingerprint) == staged
    assert json.loads(store.job("return", digest, staged, mounts=target)) == receipt
    store.job("return", digest, staged, mounts=alternate, fail=True)
    assert not any(other.iterdir())
    print("Interrupted retirement and return resumed only with the matching data and destination.")
    store.job("return", digest, staged, mounts=target, fail=True)
    old = out / "shop"
    for name in ("bazaar.json", "mock-stripe.key", "mock-webhook.secret"):
        assert (old / name).read_bytes() == (keys / "final" / name).read_bytes()
    with closing(sqlite3.connect((old / "bazaar.sqlite3").as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
        assert db.execute("SELECT stock FROM variants").fetchall() == [(0,)]
        assert db.execute("SELECT status FROM orders ORDER BY id").fetchall() == [("paid",), ("paid",), ("pending",)]
    print("Retirement refused an active owner, blocked restart and rejected the earlier backup.")
    return old, admin_pages


def drill(factory, folder, previous, hangs, launchd):
    creds = folder / "credentials"
    creds.mkdir(mode=0o700)
    with factory().volume() as first:
        first.compose("run", "--rm", "-T", "--no-deps", "-e", "STORE_DIGEST=" + "0" * 64,
                      "owner", "create", fail=True)
        first.job("create")
        first.job("create", fail=True)
        # No new FastCGI endpoint before credential and writer checks.
        def offline(code):
            first.compose("run", "--rm", "-T", "--no-deps", "--entrypoint", "sh", "owner", "-ec", code)

        offline(f"cd {SHOP}; mv mock-stripe.key missing")
        first.job("serve", timeout=15, fail=True)
        offline(f"test ! -e /state/edge/store.sock; cd {SHOP}; mv missing mock-stripe.key")
        first.start()
        first.readiness()
        first.job("serve", timeout=15, fail=True)
        first.request("/control.sock", status=404)
        first.job("credentials", mounts=[f"{creds}:/credentials"])
        assert first.ctl("probe") == {"ready":True, "version":1}
        first.request("/signup", form={"slug":"wrong"}, origin="https://other.test", status=403)
        _, _, merchant = first.request("/signup", form=dict(slug="kiln", email="maker@example.test",
                                         name="Kiln", password="Disposable test shop"))
        csrf = hidden(first.request("/admin", merchant)[0], "csrf")
        first.request("/admin/products/new", merchant, dict(csrf=csrf, title="Plate", art="sun",
                      status="active", vid="", vname="", vprice="40", vstock="3"))
        buyer, pay = reserved(first)
        assert first.ctl("publish", "1", "/assets/theme.lisp") == 2
        first.crash("owner")
        assert first.ctl("status")["pending_orders"] == 1
        assert hidden(first.request("/admin", merchant)[0], "csrf") == csrf
        first.crash("edge")
        receipt = first.request(pay, buyer, customer)[1]
        first.request(pay, buyer, customer, 410)
        page = first.request(receipt, buyer)[0]
        assert b"Payment received" in page
        first.compose("down")
        first.start()
        if hangs:
            first.crash("owner", "STOP")
            first.crash("edge", "STOP")
        assert first.request(receipt, buyer)[0] == page
        assert first.ctl("rollback", "2", "1") == 3
        archive, digest = first.scheduled_backup(folder, launchd)
    with factory().volume() as second:
        mounts = [f"{creds}:/credentials:ro", f"{archive}:/input:ro"]
        second.job("restore", digest, mounts=mounts)
        second.start()
        status = second.ctl("status")
        assert (status["version"],status["paid_orders"],status["pending_orders"]) == (3,1,0)
        assert second.request(receipt, buyer)[0] == page
        assert hidden(second.request("/admin", merchant)[0], "csrf") == csrf
        second.request(pay, buyer, customer, 410)
        print("New volume restored after removal of the first volume. Buyer and merchant sessions passed.")
        if not previous:
            return
        # These orders did not exist in the scheduled backup we restored.
        late_buyer, late_pay = reserved(second)
        late_order = second.request(late_pay, late_buyer, customer)[1]
        late_page = second.request(late_order, late_buyer)[0]
        waiting, pending = reserved(second)
        old, admin_pages = transfer_back(second, folder, digest, merchant)
    with factory().volume() as third:
        env = dict(third.env, COMPOSE_PROJECT_NAME=third.name)
        port = listen_port()
        final = folder / "final"
        bundle = folder / "bundle"
        export = [sys.executable, "-B", CONFIG.parent / "export.py", old, final, bundle, "--retire-for", ORIGIN]
        # The mock processor has expired the session but the ledger has not
        # yet applied its event. An otherwise intact copy must stay recoverable.
        broken = folder / "unsettled"
        shutil.copytree(old, broken)
        (broken / "owner.lock").touch(mode=0o600)
        with closing(sqlite3.connect(broken / "bazaar.sqlite3")) as db, db:
            changed = db.execute("UPDATE mock_sessions SET body=json_set(body,'$.status','expired') "
                                 "WHERE id IN (SELECT session FROM orders WHERE status='pending')")
            assert changed.rowcount == 1
        run(*export[:3], broken, folder / "unsettled-archive", folder / "unsettled-keys",
            "--retire-for", ORIGIN, env=env, fail=True, contains="resolve outstanding payment work")
        assert (broken / "bazaar.json").exists() and not (folder / "unsettled-archive/receipt.json").exists()
        print("Native preflight refused unreconciled payment history before fencing.")
        with running([previous, "bazaar", "-", old, str(port)], f"http://127.0.0.1:{port}"):
            run(*export, fail=True)
            assert not final.exists() and not bundle.exists()
            assert run(previous, "rollback", old, "3", "2") == "4"
            assert call(port, receipt, buyer)[0] == page
            assert hidden(call(port, "/admin", merchant)[0], "csrf") == csrf
            for path, expected in admin_pages.items():
                assert call(port, path, merchant)[0] == expected, f"paired host differs at {path}"
            call(port, pay, buyer, customer, 410)
            assert call(port, late_order, late_buyer)[0] == late_page
            call(port, late_pay, late_buyer, customer, 410)
            last_order = call(port, pending, waiting, customer)[1].removeprefix(ORIGIN)
            last_page = call(port, last_order, waiting)[0]
            assert b"Payment received" in last_page
            call(port, pending, waiting, customer, 410)
        print("Fallback retained the late payment and settled the pending checkout exactly once.")
        copy = folder / "copy"
        snapshot = json.loads(run(*export[:4], copy, folder / "copy-keys"))
        assert snapshot == json.loads((copy / "receipt.json").read_bytes())
        assert snapshot["version"] == 4 and "retired" not in snapshot and (old / "bazaar.json").exists()
        run(*export[:4], folder / "wrong", folder / "wrong-keys", "--retire-for", "https://other.test", fail=True)
        assert (old / "bazaar.json").is_file() and not list(old.glob(".retired-*.json"))
        info = json.loads(run(*export, env=env))
        assert info["version"] == 4 and info["retired"] is True
        assert json.loads(run(*export, env=env)) == info
        assert len(list(old.glob(".retired-*.json"))) == 1
        assert not (old / "bazaar.json").exists() and (old / "owner.lock").stat().st_mode & 0o777 == 0o400
        run(previous, "bazaar", "-", old, str(port), fail=True, timeout=8)
        incoming = [f"{bundle}:/credentials:ro", f"{final}:/input:ro"]
        third.job("create", fail=True)
        third.job("restore", digest, mounts=mounts, fail=True)
        with factory().volume() as other:
            other.job("restore", info["sha256"], mounts=incoming, fail=True, contains="reserved volume")
        marker = final / "receipt.json"
        marker.rename(final / ".pending")
        third.job("restore", info["sha256"], mounts=incoming, fail=True)
        (final / ".pending").rename(marker)
        with corrupt(bundle / "mock-stripe.key"):
            third.job("restore", info["sha256"], mounts=incoming, fail=True)
        third.job("restore", info["sha256"], mounts=incoming)
        print("Only the prepared volume accepted the final receipt. Stale and incomplete copies failed.")
        third.start()
        assert third.ctl("probe") == dict(ready=True, version=4)
        assert third.request(receipt, buyer)[0] == page
        assert hidden(third.request("/admin", merchant)[0], "csrf") == csrf
        third.request(pay, buyer, customer, 410)
        assert third.request(late_order, late_buyer)[0] == late_page
        assert third.request(last_order, waiting)[0] == last_page
        third.request(pending, waiting, customer, 410)
        state = third.ctl("status")
        assert state["paid_orders"] == 3 and state["pending_orders"] == 0
    print("Offline export refused a running writer and retained the fallback host's latest release.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("digest")
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--hangs", action="store_true")
    parser.add_argument("--launchd", action="store_true", help="bootstrap and unload temporary macOS jobs")
    parser.add_argument("--buyers", type=int, help="run the concurrent mock checkout and theme swap drill alone")
    args = parser.parse_args()
    if args.buyers is not None and (not 2 <= args.buyers <= 64 or args.buyers % 2 or args.hangs or args.launchd or args.previous):
        parser.error("--buyers requires an even count from 2 to 64 and no other flags")
    if not __debug__ or not os.getuid() or not os.getgid():
        parser.error("requires a non-root user and assertions enabled")
    if hashlib.sha256(args.binary.read_bytes()).hexdigest() != args.digest:
        parser.error("native binary digest mismatch")
    endpoint = run("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    if not endpoint.startswith("unix:///") or not Path(endpoint[7:]).is_socket():
        parser.error("expected a local Docker Unix socket")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        def factory():
            return Instance(["docker", "--host", endpoint], args.binary.resolve(), args.digest)

        if args.buyers:
            from native_shoppers import exercise
            with factory().volume() as store:
                exercise(store, Path(tmp), SHOP, args.buyers)
        else:
            drill(factory, Path(tmp), args.previous, args.hangs, args.launchd)
