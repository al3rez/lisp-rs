"""Single native writer supervised inside a networkless Linux container."""
import hashlib
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import select
import signal
import stat
import subprocess
import sys
import tempfile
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


def private_mount(path):
    folder = Path(path)
    info = folder.lstat()
    if (not folder.is_mount() or info.st_mode != stat.S_IFDIR | 0o700
            or info.st_uid != os.geteuid()):
        raise SystemExit(f"expected a dedicated private mount at {path}")
    return folder


def restore(archive, keys, destination, digest, version):
    result = subprocess.check_output([BINARY, "restore-bazaar", "/assets", archive / "image.sqlite3",
                                      digest, keys, destination, ORIGIN], timeout=240)
    if int(result) != version:
        raise SystemExit("restored release mismatch")


def validate(archive, keys, receipt):
    with tempfile.TemporaryDirectory(dir=SHOP.parent) as scratch:
        restore(archive, keys, Path(scratch) / "copy", receipt["sha256"], receipt["version"])


def provision(args):
    from export import private, sync, write

    # Serialize volume setup across one-off Compose jobs. A final handoff
    # can only be installed on the volume that verified the sealed copy.
    fd = os.open(SHOP.parent, os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if os.path.lexists(SHOP):
            raise SystemExit("expected a fresh volume")
        reservation = SHOP.parent / ".reservation"
        reserved = os.path.lexists(reservation)
        if args == ["create"] and not reserved:
            subprocess.run([BINARY, "init-bazaar", "/assets", SHOP, ORIGIN], check=True, timeout=120)
            return
        if len(args) == 4 and args[0] == "validate" and not reserved:
            receipt = dict(kind="bazaar", version=int(args[2]), sha256=args[1], retired=True,
                           origin=ORIGIN, transfer=args[3], target=secrets.token_hex(16))
            validate(private_mount("/input"), private_mount("/credentials"), receipt)
            write(reservation, json.dumps(receipt).encode())
            sync(SHOP.parent)
            print(receipt["target"])
            return
        if len(args) != 2 or args[0] != "restore":
            raise SystemExit("expected an unused volume or restore SHA256")
        archive = private_mount("/input")
        receipt = json.loads(private(archive / "receipt.json").read_bytes())
        if (receipt.get("kind") != "bazaar" or receipt.get("sha256") != args[1]
                or type(receipt.get("version")) is not int or os.path.lexists(archive / ".pending")):
            raise SystemExit("expected a completed backup with the trusted digest")
        if reserved:
            if receipt != json.loads(private(reservation).read_bytes()) or receipt["origin"] != ORIGIN:
                raise SystemExit("transfer does not match this volume")
        elif set(receipt) != {"kind", "sha256", "version"}:
            raise SystemExit("retired store requires its reserved volume")
        # A failed copy must leave this reserved volume eligible for retry.
        with tempfile.TemporaryDirectory(dir=SHOP.parent) as scratch:
            stage = Path(scratch) / "copy"
            restore(archive, private_mount("/credentials"), stage, args[1], receipt["version"])
            os.rename(stage, SHOP)
            sync(SHOP.parent)
        print(receipt["version"])
    finally:
        os.close(fd)


def return_to_host(digest, proof):
    from export import exclusive, private, staged_digest, sync, verify_retired, write

    archive = private_mount("/archives") / "final"
    keys = private_mount("/credentials") / "final"
    parent = private_mount("/fallback")
    destination = parent / "shop"
    with exclusive(SHOP):
        private(SHOP / "owner.lock", (0o400,))
        private(archive / "receipt.json")
        claim = SHOP / ".return.json"
        record = json.loads(private(claim).read_bytes()) if os.path.lexists(claim) else None
        receipt = verify_retired(SHOP, archive, keys, ORIGIN, proof, record["sha256"] if record is not None else "")
        if receipt["sha256"] != digest or os.path.lexists(destination):
            raise SystemExit("expected the final digest and an unused destination")

        # A crash after the durable claim can only publish the exact staged
        # directory. Once renamed there is no stage left to publish again.
        if record is not None:
            if (record["transfer"] != receipt["transfer"] or parent.stat().st_ino != record["parent"]
                    or not re.fullmatch("[0-9a-f]{32}", record["ticket"])):
                raise SystemExit("return already claimed")
            stage = parent / (".ready-" + record["ticket"])
            if stage.lstat().st_ino != record["stage"] or staged_digest(stage, keys) != record["sha256"]:
                raise SystemExit("staging directory changed")
        else:
            if any(parent.iterdir()):
                raise SystemExit("return requires an empty private directory")
            ticket = secrets.token_hex(16)
            stage = parent / (".ready-" + ticket)
            restore(archive, keys, stage, digest, receipt["version"])
            record = dict(transfer=receipt["transfer"], ticket=ticket, sha256=staged_digest(stage, keys),
                          parent=parent.stat().st_ino, stage=stage.stat().st_ino)
            sync(parent)
            pending = SHOP / (".claim-" + ticket)
            write(pending, json.dumps(record).encode())
            os.rename(pending, claim)
        sync(SHOP)
        os.rename(stage, destination)
        sync(parent)
        print(json.dumps(receipt))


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
    if args and args[0] in ("create", "restore", "validate"):
        return provision(args)
    if args == ["retire"] or (len(args) == 2 and args[0] == "resume" and args[1]):
        from export import export
        receipt = export(SHOP, private_mount("/archives") / "final",
                         private_mount("/credentials") / "final", ORIGIN, validate,
                         args[1] if args[0] == "resume" else "")
        print(json.dumps(receipt))
        return
    if len(args) == 3 and args[0] == "return":
        return return_to_host(args[1], args[2])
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
    raise SystemExit("expected volume, create, restore SHA256, serve, check, credentials, backup, retire, resume PROOF or return SHA256 PROOF")


if __name__ == "__main__":
    main(sys.argv[1:])
