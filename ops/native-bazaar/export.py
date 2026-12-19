#!/usr/bin/env python3
"""Take the final offline copy of a stopped local v3 mock store for native restore."""
import argparse
from contextlib import closing
import fcntl
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat


def private(path, config=False):
    metadata = path.lstat()
    modes = (0o600, 0o640, 0o644) if config else (0o600,)
    if not (stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid()
            and metadata.st_nlink == 1 and stat.S_IMODE(metadata.st_mode) in modes):
        raise SystemExit(f"invalid private file {path.name}")
    return path


def sync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def export(source, archive, credentials):
    info = source.lstat()
    if info.st_mode != stat.S_IFDIR | 0o700 or info.st_uid != os.geteuid():
        raise SystemExit("require the original private store directory")
    paths = [p.resolve() for p in (source, archive, credentials)]
    if any(a == b or a in b.parents for i, a in enumerate(paths) for j, b in enumerate(paths) if i != j):
        raise SystemExit("use three separate directories")
    with private(source / "owner.lock").open("rb") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise SystemExit("stop and fence the original writer before export") from None
        # Never open a live payment configuration or initialize an empty instance.
        private(source / "bazaar.initialized")
        config = private(source / "bazaar.json", config=True)
        if json.loads(config.read_bytes()).get("payments") != "mock" or os.path.lexists(source / "stripe.key"):
            raise SystemExit("only a mock instance can be moved")
        files = [config, private(source / "mock-stripe.key"), private(source / "mock-webhook.secret")]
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
            out = credentials / path.name
            with out.open("xb") as f:
                f.write(path.read_bytes())
            sync(out)
        for directory in (credentials, credentials.parent, archive, archive.parent):
            sync(directory)
        digest = hashlib.sha256()
        with image.open("rb") as f:
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                digest.update(chunk)
        receipt = dict(kind="bazaar", version=version, sha256=digest.hexdigest())
        marker = archive / "receipt.json"
        marker.write_text(json.dumps(receipt) + "\n")
        sync(marker)
        sync(archive)
        print(json.dumps(receipt))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("credentials", type=Path)
    os.umask(0o077)
    args = parser.parse_args()
    export(args.source, args.archive, args.credentials)
