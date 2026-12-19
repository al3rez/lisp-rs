"""Single native writer supervised inside a networkless Linux container."""
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import stat
import subprocess
import sys
from urllib.parse import urlsplit

from fastcgi_client import exchange

STATE = Path("/state")
SHOP = STATE / "private" / "shop"
EDGE = STATE / "edge"
PUBLIC = EDGE / "store.sock"
ORIGIN = os.environ["STORE_ORIGIN"]
BINARY = "/native"


def initialize_volume():
    # Only this one-shot operation uses root and CAP_CHOWN. Never recurse
    # through an existing instance or silently create a replacement shop.
    uid, gid = map(int, os.environ["STORE_USER"].split(":"))
    if os.geteuid() or uid <= 0 or gid <= 0 or any(STATE.iterdir()):
        raise SystemExit("need a new empty volume and a non-root service account")
    for path in (SHOP.parent, EDGE):
        path.mkdir(mode=0o700)
        os.chown(path, uid, gid)


def verify():
    url = urlsplit(ORIGIN)
    if os.geteuid() == 0 or url.scheme != "https" or url.hostname != os.environ["STORE_HOST"]:
        raise SystemExit("require an unprivileged account and HTTPS origin")
    with open(BINARY, "rb") as binary:
        if hashlib.file_digest(binary, "sha256").hexdigest() != os.environ["STORE_DIGEST"]:
            raise SystemExit("native binary checksum mismatch")
    for path in (SHOP.parent, EDGE):
        info = path.lstat()
        if info.st_mode != stat.S_IFDIR | 0o700 or info.st_uid != os.geteuid():
            raise SystemExit("expected private volume")


def check_http():
    head, page = exchange(EDGE, PUBLIC.name, [("REQUEST_METHOD", "GET"), ("REQUEST_URI", "/healthz")], b"", timeout=4)
    if head["Status"].split()[0] != "200" or page != b"ok":
        raise RuntimeError("health check failed")


def serve():
    # The native process owns owner.lock. Publish its FastCGI endpoint only
    # after it has opened the store, acquired the lock and passed a probe.
    child = subprocess.Popen([BINARY, "bazaar", "/assets", SHOP, ORIGIN], stdout=subprocess.PIPE)
    stopping = False

    def stop(*_):
        nonlocal stopping
        stopping = True
        child.terminate()

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    try:
        if not select.select([child.stdout], [], [], 30)[0] or child.stdout.readline() != b"ready\n":
            raise RuntimeError("native owner did not start")
        probe = json.loads(subprocess.check_output([BINARY, "probe", SHOP], timeout=12))
        if probe.get("ready") is not True:
            raise RuntimeError("store failed startup checks")
        if os.path.lexists(PUBLIC) and not PUBLIC.is_socket():
            raise RuntimeError("unexpected entry in proxy directory")
        os.replace(SHOP / "classic.sock", PUBLIC)
        print("native store ready", probe["version"])
        failures = 0
        while child.poll() is None:
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    check_http()
                    failures = 0
                except Exception:
                    failures += 1
                    print("owner health failures", failures, file=sys.stderr)
                    if failures >= 3:
                        raise RuntimeError("owner unresponsive") from None
        if not stopping:
            raise RuntimeError(f"owner exited unexpectedly ({child.returncode})")
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


def main(args):
    os.umask(0o077)
    if args == ["volume"]:
        return initialize_volume()
    if args == ["check"]:
        # The full probe may queue behind an export. Report unready on
        # failure, but never recycle a healthy writer for a busy control socket.
        check_http()
        result = subprocess.run([BINARY, "probe", SHOP], capture_output=True, timeout=8)
        if result.returncode or json.loads(result.stdout).get("ready") is not True:
            raise SystemExit("private readiness probe failed")
        return
    verify()
    if args == ["serve"]:
        return serve()
    if args == ["create"]:
        os.execv(BINARY, [BINARY, "init-bazaar", "/assets", SHOP, ORIGIN])
    if len(args) == 2 and args[0] == "restore":
        os.execv(BINARY, [BINARY, "restore-bazaar", "/assets", "/input/image.sqlite3", args[1],
                          "/credentials", SHOP, ORIGIN])
    if args == ["credentials"]:
        folder = Path("/credentials")
        info = folder.lstat()
        if (info.st_mode != stat.S_IFDIR | 0o700 or info.st_uid != os.geteuid() or any(folder.iterdir())):
            raise SystemExit("expected a new private directory for recovery credentials")
        subprocess.run([BINARY, "probe", SHOP], check=True, timeout=15, stdout=subprocess.DEVNULL)
        for name in ("bazaar.json", "mock-stripe.key", "mock-webhook.secret"):
            with (folder / name).open("xb") as output:
                output.write((SHOP / name).read_bytes())
                output.flush()
                os.fsync(output.fileno())
        fd = os.open(folder, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        return
    if args == ["backup"]:
        os.execv(sys.executable, [sys.executable, "-B", "/app/maintain.py", "bazaar-backup", SHOP,
                                  SHOP.parent, "/archives", "--assets", "/assets", "--origin", ORIGIN])
    raise SystemExit("expected volume, create, restore SHA256, serve, check or backup")


if __name__ == "__main__":
    main(sys.argv[1:])
