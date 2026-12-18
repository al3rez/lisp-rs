#!/usr/bin/env python3
"""Prepare an offline Docker launcher for an independently verified Linux worker."""
import argparse
import hashlib
from pathlib import Path
import re
import shlex
import shutil
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("sha256", help="digest recorded on the trusted builder")
parser.add_argument("output", type=Path, help="a new path for the launcher")
parser.add_argument("--image", required=True, help="local amd64 image with sh and sha256sum")
args = parser.parse_args()
binary = args.binary.resolve(strict=True)
if not binary.is_file() or hashlib.sha256(binary.read_bytes()).hexdigest() != args.sha256:
    parser.error("worker checksum mismatch")
if "," in str(binary) or "\n" in str(binary) or '"' in str(binary):
    parser.error("Docker requires an unambiguous bind mount path")
docker = shutil.which("docker")
if not docker:
    parser.error("Docker CLI unavailable")
endpoint = subprocess.check_output([docker, "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
                                   text=True).strip()
if not endpoint.startswith("unix:///") or not Path(endpoint[7:]).is_socket():
    parser.error("use a local Docker engine on a Unix socket")
client = [docker, "--host", endpoint]
image = subprocess.check_output([*client, "image", "inspect", "--format", "{{.Os}}/{{.Architecture}} {{.Id}}",
                                 args.image], text=True).strip()
if not re.fullmatch("linux/amd64 sha256:[0-9a-f]{64}", image):
    parser.error("expected a local Linux amd64 image")
# Bind only the worker. Its hash is checked inside the container before exec.
launch = [*client, "run", "--rm", "--pull", "never", "--platform", "linux/amd64", "--interactive",
          "--label", "lisp-rattle.worker=" + args.sha256, "--read-only", "--network", "none",
          "--memory", "512m", "--memory-swap", "512m", "--pids-limit", "32", "--cpus", "1",
          "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--user", "65534:65534",
          "--ulimit", "core=0", "--mount", f"type=bind,src={binary},dst=/worker,readonly",
          "--entrypoint", "/bin/sh", image.split()[1], "-ec",
          f"echo '{args.sha256}  /worker' | sha256sum -c - >/dev/null; exec /worker renderer"]
with args.output.open("x") as wrapper:
    wrapper.write('#!/bin/sh\n[ "$#" = 1 ] && [ "$1" = renderer ] || exit 2\nexec ' + shlex.join(launch) + '\n')
args.output.chmod(0o700)
print("Worker", args.sha256)
print("Launcher", hashlib.sha256(args.output.read_bytes()).hexdigest(), args.output)
