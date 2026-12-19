#!/usr/bin/env python3
"""Local jobs for a single service account. No network client or credentials."""
import argparse
import datetime
import json
import os
import secrets
import shutil
from pathlib import Path
import subprocess
import tempfile
import time

BINARY = os.environ.get("LISP_BIN", "/usr/local/bin/lisp-rs")


def call(*args, timeout=12):
    result = subprocess.run(
        [BINARY, *args], text=True, capture_output=True, timeout=timeout, check=False
    )
    if result.returncode:
        # Errors returned over the owner socket can contain Lisp source.
        raise RuntimeError(f"{args[0]} failed (exit {result.returncode})")
    return result.stdout


def write_metrics(path, contents):
    # The node exporter textfile collector only scans files ending in .prom.
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as out:
        tmp = Path(out.name)
        try:
            out.write(contents)
            out.flush()
            os.fchmod(out.fileno(), 0o644)
            os.fsync(out.fileno())
            os.replace(tmp, path)
        finally:
            tmp.unlink(missing_ok=True)


def monitor(instance, collector, invoke=call):
    ready = 0
    samples = ""
    try:
        samples = invoke("metrics", instance)
        if json.loads(invoke("probe", instance))["ready"] is not True:
            raise RuntimeError("image is not ready")
        ready = 1
    finally:
        # Replace stale success even when the listener is down or times out.
        write_metrics(
            collector / "lisp.prom",
            samples
            + f"# HELP lisp_ready Last database and application probe succeeded.\n# TYPE lisp_ready gauge\nlisp_ready {ready}\n"
            + "# HELP lisp_collected_timestamp_seconds Unix timestamp of the last monitor attempt.\n# TYPE lisp_collected_timestamp_seconds gauge\n"
            + f"lisp_collected_timestamp_seconds {int(time.time())}\n",
        )


def bazaar_export(instance, archive, assets, origin):
    # Verify the copy by restoring into an isolated directory.
    # Keep the verification database and credentials off the archive volume.
    label = "export-" + secrets.token_hex(16)
    snapshot = instance / f"snapshot-{label}.sqlite3"
    info = json.loads(call("snapshot", instance, label, timeout=120))
    if snapshot.is_symlink() or snapshot.resolve() != Path(info["path"]):
        raise RuntimeError("unexpected snapshot location")
    try:
        with snapshot.open("rb") as source, archive.open("xb") as out:
            os.fchmod(out.fileno(), 0o600)
            shutil.copyfileobj(source, out)
            out.flush()
            os.fsync(out.fileno())
    finally:
        snapshot.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(dir=instance) as scratch:
        restored = call("restore-bazaar", assets, archive, info["sha256"],
                        instance, Path(scratch) / "copy", origin, timeout=120)
    if int(restored) != info["version"]:
        raise RuntimeError("restored release does not match snapshot")
    return dict(sha256=info["sha256"], version=info["version"], kind="bazaar")


def backup(instance, collector, destination, bazaar=None):
    if not destination.is_dir() or destination.is_symlink():
        raise RuntimeError("backup directory must already exist")
    if destination.stat().st_mode & 0o077 or destination.stat().st_uid != os.geteuid():
        raise RuntimeError("backup directory must be private and owned by this user")
    if destination.resolve().is_relative_to(instance.resolve()):
        raise RuntimeError("keep backups outside the instance directory")
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    store = Path(tempfile.mkdtemp(prefix=stamp + "-", dir=destination))
    archive = store / "image.sqlite3"
    if bazaar:
        receipt = bazaar_export(instance, archive, *bazaar)
    else:
        receipt = json.loads(call("backup", instance, archive, timeout=120))
        verified = json.loads(call("verify-backup", archive, receipt["sha256"], timeout=120))
        if verified != receipt:
            raise RuntimeError("backup verification did not match the export")
    # Only an archive with a complete receipt is eligible for restore.
    with (store / ".receipt").open("x") as out:
        json.dump(receipt, out, sort_keys=True)
        out.write("\n")
        out.flush()
        os.fsync(out.fileno())
    os.rename(store / ".receipt", store / "receipt.json")
    for directory in (store, destination):
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    backup_metrics(collector, receipt)
    # Keep this digest in a separate trusted log for later verification.
    print(json.dumps({"archive": str(archive), **receipt}, sort_keys=True))


def backup_metrics(collector, receipt):
    write_metrics(
        collector / "lisp_backup.prom",
        "# HELP lisp_backup_last_success_timestamp_seconds Unix timestamp of the last verified export.\n# TYPE lisp_backup_last_success_timestamp_seconds gauge\n"
        + f"lisp_backup_last_success_timestamp_seconds {int(time.time())}\n"
        + "# HELP lisp_backup_release_version Release contained in the last verified export.\n# TYPE lisp_backup_release_version gauge\n"
        + f'lisp_backup_release_version {receipt["version"]}\n',
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["monitor", "backup", "bazaar-backup"])
    parser.add_argument("instance", type=Path)
    parser.add_argument("collector", type=Path)
    parser.add_argument("destination", type=Path, nargs="?")
    parser.add_argument("--assets", type=Path)
    parser.add_argument("--origin")
    args = parser.parse_args()
    os.umask(0o077)
    if args.command == "monitor":
        monitor(args.instance, args.collector)
    elif args.destination is None:
        parser.error("backup requires a destination")
    elif args.command == "bazaar-backup":
        if not args.assets or not args.origin:
            parser.error("bazaar-backup requires --assets and --origin")
        backup(args.instance, args.collector, args.destination, (args.assets, args.origin))
    else:
        backup(args.instance, args.collector, args.destination)
