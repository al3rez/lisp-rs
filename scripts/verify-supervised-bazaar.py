#!/usr/bin/env python3
"""Exercise the loopback Tailscale upstream, using only synthetic mock data."""
import argparse
from contextlib import closing, contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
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


def run(*args, env=None, timeout=120, fail=False):
    result = subprocess.run(args, env=env, capture_output=True, text=True, timeout=timeout)
    if (result.returncode == 0) == fail:
        raise RuntimeError(f"unexpected exit {result.returncode} for {args[:3]}\n{result.stderr[-900:]}")
    return result.stdout.strip()


def listen_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(port, path, cookie="", form=None, status=None, origin=ORIGIN, host=HOST):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
        headers = {"Origin": origin, "Host": host, "Cookie": cookie,
                   "Content-Type": "application/x-www-form-urlencoded"}
        conn.request("POST" if form else "GET", path, urlencode(form) if form else None, headers)
        res = conn.getresponse()
        body = res.read()
        assert res.status == (status or (303 if form else 200)), (path, res.status)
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

    def backup(self, destination):
        destination.mkdir(mode=0o700)
        receipt = json.loads(self.job("backup", mounts=[f"{destination}:/archives"]))
        archive = destination / Path(receipt.pop("archive")).parent.name
        assert receipt == json.loads((archive / "receipt.json").read_text())
        assert receipt["sha256"] == hashlib.sha256((archive / "image.sqlite3").read_bytes()).hexdigest()
        return archive, receipt["sha256"]


def drill(factory, folder, previous, hangs):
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
        _, _, buyer = first.request("/s/kiln/cart/add", form={"variant":1})
        confirmation = review(first.request("/s/kiln/cart", buyer)[0])
        pay = first.request("/s/kiln/checkout", buyer, confirmation)[1]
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
        archive, digest = first.backup(folder / "archives")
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
    if previous:
        # Use a fresh private copy. The source is sealed and its digest was verified above.
        import shutil
        old = folder / "previous"
        shutil.copytree(creds, old)
        shutil.copy2(archive / "image.sqlite3", old / "bazaar.sqlite3")
        (old / "bazaar.initialized").touch(mode=0o600)
        port = listen_port()
        final = folder / "final"
        bundle = folder / "bundle"
        export = [sys.executable, "-B", CONFIG.parent / "export.py", old, final, bundle]
        with running([previous, "bazaar", "-", old, str(port)], f"http://127.0.0.1:{port}"):
            run(*export, fail=True)
            assert not final.exists() and not bundle.exists()
            assert run(previous, "rollback", old, "3", "2") == "4"
            assert call(port, receipt, buyer)[0] == page
            assert hidden(call(port, "/admin", merchant)[0], "csrf") == csrf
            call(port, pay, buyer, customer, 410)
        print("Fallback to previous host preserved receipt, session and replay protection.")
        info = json.loads(run(*export))
        assert info["version"] == 4
        with factory().volume() as third:
            third.job("restore", info["sha256"], mounts=[f"{bundle}:/credentials:ro", f"{final}:/input:ro"])
            third.start()
            assert third.ctl("probe") == dict(ready=True, version=4)
            assert third.request(receipt, buyer)[0] == page
            assert hidden(third.request("/admin", merchant)[0], "csrf") == csrf
            third.request(pay, buyer, customer, 410)
        print("Offline export refused a running writer and retained the fallback host's latest release.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("digest")
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--hangs", action="store_true")
    args = parser.parse_args()
    if not __debug__ or not os.getuid() or not os.getgid():
        parser.error("requires a non-root user and assertions enabled")
    if hashlib.sha256(args.binary.read_bytes()).hexdigest() != args.digest:
        parser.error("native binary digest mismatch")
    endpoint = run("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    if not endpoint.startswith("unix:///") or not Path(endpoint[7:]).is_socket():
        parser.error("expected a local Docker Unix socket")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        drill(lambda: Instance(["docker", "--host", endpoint], args.binary.resolve(), args.digest),
              Path(tmp), args.previous, args.hangs)
