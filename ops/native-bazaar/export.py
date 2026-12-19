#!/usr/bin/env python3
"""Copy a stopped v3 mock store. Explicit retirement also fences the source."""
import argparse
from contextlib import closing, contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import secrets
import sqlite3
import stat
import subprocess

CONFIG = "bazaar.json"
KEYS = ("mock-stripe.key", "mock-webhook.secret")


def private(path, modes=(0o600,)):
    m = path.lstat()
    if not (stat.S_ISREG(m.st_mode) and m.st_uid == os.geteuid()
            and m.st_nlink == 1 and stat.S_IMODE(m.st_mode) in modes):
        raise SystemExit(f"invalid private file {path.name}")
    return path


def directory(path):
    m = path.lstat()
    if m.st_mode != stat.S_IFDIR | 0o700 or m.st_uid != os.geteuid():
        raise SystemExit("expected a private store directory")


def sync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write(path, data):
    with path.open("xb") as out:
        out.write(data)
        out.flush()
        os.fsync(out.fileno())


def checksum(path):
    digest = hashlib.sha256()
    with private(path).open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


@contextmanager
def exclusive(source):
    directory(source)
    path = private(source / "owner.lock", (0o600, 0o400))
    with path.open("rb") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise SystemExit("stop and fence the original writer before export") from None
        if not os.path.samestat(os.fstat(lock.fileno()), path.lstat()):
            raise SystemExit("writer lock changed")
        yield lock


def copy_store(source, archive, credentials):
    private(source / "bazaar.initialized")
    private(source / "owner.lock")
    config = private(source / CONFIG, (0o600, 0o640, 0o644))
    if json.loads(config.read_bytes()).get("payments") != "mock" or os.path.lexists(source / "stripe.key"):
        raise SystemExit("only a mock instance can be moved")
    files = [config, *(private(source / key) for key in KEYS)]
    db = private(source / "bazaar.sqlite3")
    for suffix in ("-wal", "-shm", "-journal"):
        if os.path.lexists(str(db) + suffix):
            private(Path(str(db) + suffix))
    archive.mkdir(mode=0o700)
    credentials.mkdir(mode=0o700)
    image = archive / "image.sqlite3"
    with closing(sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True)) as reader:
        if reader.execute("PRAGMA user_version").fetchone() != (3,):
            raise SystemExit("upgrade to schema 3 first")
        with closing(sqlite3.connect(image)) as copy:
            reader.backup(copy)
            if copy.execute("PRAGMA journal_mode=DELETE").fetchone() != ("delete",):
                raise SystemExit("could not seal database")
            if (copy.execute("PRAGMA integrity_check(1)").fetchone() != ("ok",)
                    or copy.execute("PRAGMA foreign_key_check").fetchone()):
                raise SystemExit("invalid store")
            version, = copy.execute("SELECT version FROM live WHERE id=1").fetchone()
    sync(image)
    for path in files:
        write(credentials / path.name, path.read_bytes())
    for path in (credentials, credentials.parent, archive, archive.parent):
        sync(path)
    return dict(kind="bazaar", version=version, sha256=checksum(image))


def retired_config(source, data):
    # The filename binds this particular atomic rename to the complete
    # receipt. No retirement marker can exist before the config moves.
    return source / (".retired-" + hashlib.sha256(data).hexdigest() + ".json")


def staged_digest(stage, keys):
    directory(stage)
    if ({p.name for p in stage.iterdir()} != {CONFIG, *KEYS, "bazaar.initialized", "bazaar.sqlite3"}
            or private(stage / "bazaar.initialized").stat().st_size
            or any(private(stage / k).read_bytes() != private(keys / k).read_bytes() for k in (CONFIG, *KEYS))):
        raise SystemExit("staged files changed")
    # Restoring switches the sealed snapshot back to WAL mode.
    return checksum(stage / "bazaar.sqlite3")


def fingerprint(data, image, config, keys, stage):
    # The source lock protects the private volume. A shared host directory
    # can still expose a stale read followed by a rename of newer bytes.
    hashes = [hashlib.sha256(b).hexdigest() for b in (data, config, *keys)]
    return hashlib.sha256(("".join(hashes) + image + stage).encode()).hexdigest()


def host_fingerprint(archive, credentials, fallback=None):
    directory(archive)
    directory(credentials)
    markers = [p for p in (archive / "receipt.json", archive / ".pending") if os.path.lexists(p)]
    if len(markers) != 1:
        raise SystemExit("expected one transfer receipt")
    stage = ""
    if fallback is not None:
        directory(fallback)
        entries = list(fallback.iterdir())
        if entries:
            if len(entries) != 1 or not entries[0].name.startswith(".ready-"):
                raise SystemExit("expected empty fallback or one interrupted stage")
            stage = staged_digest(entries[0], credentials)
    return fingerprint(private(markers[0]).read_bytes(), checksum(archive / "image.sqlite3"),
                       private(credentials / CONFIG).read_bytes(),
                       [private(credentials / k).read_bytes() for k in KEYS], stage)


def verify_retired(source, archive, credentials, origin, expected=None, stage=""):
    if os.path.lexists(source / CONFIG):
        raise SystemExit("original store is still configured")
    directory(archive)
    directory(credentials)
    marker = archive / "receipt.json"
    if not os.path.lexists(marker):
        marker = archive / ".pending"
    data = private(marker).read_bytes()
    receipt = json.loads(data)
    config = private(retired_config(source, data), (0o600, 0o640, 0o644)).read_bytes()
    keys = [private(source / k).read_bytes() for k in KEYS]
    if (receipt.get("retired") is not True or receipt.get("origin") != origin
            or receipt.get("kind") != "bazaar"
            or checksum(archive / "image.sqlite3") != receipt["sha256"]
            or private(credentials / CONFIG).read_bytes() != config
            or [private(credentials / k).read_bytes() for k in KEYS] != keys):
        raise SystemExit("retirement data changed")
    if expected is not None and expected != fingerprint(data, receipt["sha256"], config, keys, stage):
        raise SystemExit("host files disagree with the retired store")
    return receipt


def export(source, archive, credentials, retire_for=None, validate=None, resume=None):
    paths = [p.resolve() for p in (source, archive, credentials)]
    if any(a == b or a in b.parents for i, a in enumerate(paths) for j, b in enumerate(paths) if i != j):
        raise SystemExit("use three separate directories")
    if retire_for is not None and (not os.geteuid() or not validate):
        raise SystemExit("retirement requires a non-root operator and native validation")
    with exclusive(source) as lock:
        pending = archive / ".pending"
        marker = archive / "receipt.json"
        if retire_for is not None and not os.path.lexists(source / CONFIG):
            # A timeout or power loss after the fence can only finish the
            # matching transfer. Never recopy or re-enable a previous writer.
            receipt = verify_retired(source, archive, credentials, retire_for, resume)
            if os.path.lexists(marker):
                sync(archive)
                return receipt
        else:
            if resume:
                raise SystemExit("cannot resume before retirement")
            receipt = copy_store(source, archive, credentials)
            if retire_for is not None:
                receipt.update(retired=True, origin=retire_for, transfer=secrets.token_hex(16))
                # A terminal payment awaiting delivery must be reconciled.
                # Only the chosen native volume gets the matching reservation.
                validate(archive, credentials, receipt)
            data = (json.dumps(receipt) + "\n").encode()
            write(pending, data)
            sync(archive)
            if retire_for is not None:
                if not os.path.samestat(os.fstat(lock.fileno()), (source / "owner.lock").lstat()):
                    raise SystemExit("writer lock changed")
                target = retired_config(source, data)
                if os.path.lexists(target):
                    raise SystemExit("retirement destination occupied")
                os.rename(source / CONFIG, target)
        if retire_for is not None:
            sync(source)
            os.fchmod(lock.fileno(), 0o400)
            os.fsync(lock.fileno())
        os.rename(pending, marker)
        sync(archive)
        return receipt


def validate_local(archive, credentials, receipt):
    # Local Docker only. Mount the export read-only, never the original.
    endpoint = subprocess.check_output(["docker", "context", "inspect", "--format",
                                        "{{.Endpoints.docker.Host}}"], text=True).strip()
    if not endpoint.startswith("unix:///") or not Path(endpoint[7:]).is_socket():
        raise SystemExit("expected a local Docker Unix socket")
    if os.environ.get("STORE_ORIGIN") != receipt["origin"]:
        raise SystemExit("retirement must use the target STORE_ORIGIN")
    mounts = []
    for folder, target in ((archive, "/input"), (credentials, "/credentials")):
        if ":" in str(folder.resolve()):
            raise SystemExit("unsupported mount path")
        mounts.extend(["-v", f"{folder.resolve()}:{target}:ro"])
    target = subprocess.check_output([
        "docker", "--host", endpoint, "compose", "--env-file", "/dev/null",
        "-f", Path(__file__).with_name("compose.yaml"), "run", "--rm", "-T",
        "--no-deps", *mounts, "owner", "validate", receipt["sha256"], str(receipt["version"]),
        receipt["transfer"]], timeout=300, text=True).strip()
    if len(target) != 32 or not all(c in "0123456789abcdef" for c in target):
        raise SystemExit("native volume did not confirm reservation")
    receipt["target"] = target


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, nargs="?")
    parser.add_argument("archive", type=Path)
    parser.add_argument("credentials", type=Path)
    parser.add_argument("--retire-for", metavar="ORIGIN",
                        help="verify with local native Compose, then disable the stopped source")
    parser.add_argument("--fingerprint", action="store_true", help="check the host view before resume or return")
    parser.add_argument("--fallback", type=Path)
    os.umask(0o077)
    args = parser.parse_args()
    if args.fingerprint and args.source is None and not args.retire_for:
        print(host_fingerprint(args.archive, args.credentials, args.fallback))
    elif args.source and not args.fingerprint and not args.fallback:
        print(json.dumps(export(args.source, args.archive, args.credentials, args.retire_for, validate_local)))
    else:
        parser.error("use SOURCE ARCHIVE CREDENTIALS or --fingerprint ARCHIVE CREDENTIALS [--fallback DIR]")
