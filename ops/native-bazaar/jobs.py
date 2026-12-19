#!/usr/bin/env python3
"""Collect native store health and verify new mock backups from the Mac."""
import argparse
from contextlib import closing
import fcntl
from functools import cached_property
import http.client
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit

from export import checksum, directory, private, sync, write

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from maintain import backup_metrics, monitor

SHOP = "/state/private/shop"
SETTINGS = ("COMPOSE_PROJECT_NAME", "STORE_VOLUME", "STORE_BINARY", "STORE_DIGEST",
            "STORE_ORIGIN", "STORE_HOST", "STORE_PORT", "STORE_USER")


def storage_id(path):
    directory(path)
    info = path.stat()
    return [info.st_dev, info.st_ino]


def prepare(root, archives):
    env = {key: os.environ[key] for key in SETTINGS}
    project = env["COMPOSE_PROJECT_NAME"]
    if (not re.fullmatch("[a-z0-9][a-z0-9_-]*", project)
            or not Path(env["STORE_BINARY"]).is_absolute()
            or env["STORE_USER"] != f"{os.getuid()}:{os.getgid()}"):
        raise SystemExit("expected a named Compose project, absolute binary and current service user")
    if root in archives.parents or archives in root.parents or root == archives or ":" in str(archives):
        raise SystemExit("use separate report and archive directories")
    docker = shutil.which("docker")
    if not docker or not os.path.isabs(docker):
        raise SystemExit("missing absolute Docker executable")
    endpoint = subprocess.check_output([docker, "context", "inspect", "--format",
                                        "{{.Endpoints.docker.Host}}"], text=True, timeout=10).strip()
    if not endpoint.startswith("unix:///") or not Path(endpoint[7:]).is_socket():
        raise SystemExit("local Docker socket required")
    config = dict(env=env, docker=docker, endpoint=endpoint, archives=str(archives), storage=storage_id(archives))
    config["created"] = Store.volume_created(config)
    root.mkdir(mode=0o700)
    write(root / "config.json", json.dumps(config).encode())
    for action, seconds in (("monitor", 30), ("backup", 3600)):
        agent = dict(Label=f"local.lisp-rattle.{project}.{action}",
                     ProgramArguments=[sys.executable, "-EB", str(HERE / "jobs.py"), action, str(root)],
                     RunAtLoad=True, StartInterval=seconds, ProcessType="Background",
                     StandardErrorPath=str(root / f"{action}.log"))
        write(root / f"{action}.log", b"")
        write(root / f"{action}.plist", plistlib.dumps(agent))
    sync(root)
    sync(root.parent)


class Store:
    def __init__(self, root):
        self.root = root
        self.owner = None

    @cached_property
    def config(self):
        # Load inside monitor's failure handler, including on malformed input.
        return json.loads(private(self.root / "config.json").read_bytes())

    @property
    def env(self):
        return self.config["env"]

    @staticmethod
    def volume_created(config):
        return subprocess.check_output(
            [config["docker"], "--host", config["endpoint"], "volume", "inspect",
             "--format", "{{.CreatedAt}}", config["env"]["STORE_VOLUME"]],
            env={"HOME": str(Path.home())}, text=True, timeout=10).strip()

    def docker(self, *args, timeout=12):
        # launchd does not inherit an interactive shell. Ignore ambient
        # Docker contexts, overrides and Compose settings on manual runs too.
        env = dict(self.env, HOME=str(Path.home()), PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin")
        return subprocess.check_output([self.config["docker"], "--host", self.config["endpoint"], *args],
                                       text=True, env=env, timeout=timeout, stdin=subprocess.DEVNULL)

    def compose(self, *args, **opts):
        return self.docker("compose", "--env-file", "/dev/null", "-f", HERE / "compose.yaml", *args, **opts)

    def service(self, name):
        # Ignore one-off Compose jobs, including a backup in progress.
        ident = self.docker("ps", "-q", "--no-trunc",
                            "--filter", "label=com.docker.compose.project=" + self.env["COMPOSE_PROJECT_NAME"],
                            "--filter", "label=com.docker.compose.service=" + name,
                            "--filter", "label=com.docker.compose.oneoff=False").strip()
        if not re.fullmatch("[0-9a-f]{64}", ident):
            raise RuntimeError(f"expected one running {name}")
        info, = json.loads(self.docker("inspect", "--type", "container", ident))
        return info

    def identify(self):
        info = self.service("owner")
        actual = dict(item.split("=", 1) for item in info["Config"]["Env"])
        mounts = {m["Destination"]: m for m in info["Mounts"]}
        if (self.volume_created(self.config) != self.config["created"]
                or mounts["/state"].get("Name") != self.env["STORE_VOLUME"]
                or info["HostConfig"]["NetworkMode"] != "none"
                or any(actual.get(k) != self.env[k] for k in ("STORE_ORIGIN", "STORE_DIGEST", "STORE_USER"))):
            raise RuntimeError("running owner differs from scheduled store")
        return info["Id"]

    def probe(self, operation, instance):
        if self.owner is None:
            self.owner = self.identify()
        result = self.docker("exec", self.owner, "/native", operation, instance)
        if operation == "probe":
            edge = self.service("edge")
            ports = edge["NetworkSettings"]["Ports"]
            volume, = [m for m in edge["HostConfig"]["Mounts"] if m["Target"] == "/edge"]
            if (ports.get("8080/tcp") != [{"HostIp": "127.0.0.1", "HostPort": self.env["STORE_PORT"]}]
                    or volume["Source"] != self.env["STORE_VOLUME"] or not volume["ReadOnly"]
                    or volume["VolumeOptions"]["Subpath"] != "edge"):
                raise RuntimeError("running edge differs from scheduled store")
            with closing(http.client.HTTPConnection("127.0.0.1", int(self.env["STORE_PORT"]), timeout=5)) as client:
                client.request("GET", "/healthz", headers={"Host": urlsplit(self.env["STORE_ORIGIN"]).netloc})
                response = client.getresponse()
                if response.status != 200 or response.read(3) != b"ok":
                    raise RuntimeError("loopback edge unavailable")
        return result

    def backup(self):
        archives = Path(self.config["archives"])
        if storage_id(archives) != self.config["storage"]:
            raise RuntimeError("archive directory changed")
        self.identify()
        # Grant this one job access only to its new directory. Old backups
        # and the external digest records stay out of every container.
        batch = Path(tempfile.mkdtemp(prefix="export-", dir=archives))
        result = self.compose("run", "--rm", "-T", "--no-deps", "-v", f"{batch}:/archives",
                              "owner", "backup", timeout=420)
        receipt = verify_archive(batch, result)
        sync(archives)
        write(self.root / (batch.name + ".json"), json.dumps(receipt, sort_keys=True).encode())
        sync(self.root)
        backup_metrics(self.root, receipt)
        print(json.dumps(receipt, sort_keys=True))


def verify_archive(batch, result):
    receipt = json.loads(result)
    name = Path(receipt.pop("archive"))
    if (name.parent.parent != Path("/archives") or name.parent.name == ".."
            or name.name != "image.sqlite3" or set(receipt) != {"kind", "sha256", "version"}
            or receipt["kind"] != "bazaar" or type(receipt["version"]) is not int or receipt["version"] < 1):
        raise RuntimeError("invalid archive receipt")
    archive = batch / name.parent.name
    directory(archive)
    if (receipt != json.loads(private(archive / "receipt.json").read_bytes())
            or checksum(archive / name.name) != receipt["sha256"]):
        raise RuntimeError("host archive verification failed")
    sync(archive)
    sync(batch)
    return dict(receipt, archive=str(archive / name.name))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("prepare", "monitor", "backup"))
    parser.add_argument("reports", type=Path)
    parser.add_argument("archives", type=Path, nargs="?")
    args = parser.parse_args()
    if not os.getuid() or (args.action == "prepare") != bool(args.archives):
        parser.error("use a non-root account and supply ARCHIVES only for prepare")
    os.umask(0o077)
    root = args.reports.absolute()
    if args.action == "prepare":
        return prepare(root.parent.resolve(strict=True) / root.name, args.archives.resolve(strict=True))
    directory(root)
    with private(root / f"{args.action}.plist").open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        store = Store(root)
        if args.action == "monitor":
            monitor(SHOP, root, store.probe)
        else:
            store.backup()


if __name__ == "__main__":
    main()
