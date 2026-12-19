"""Verify a pinned merchant endurance run without touching the running container."""
from datetime import datetime
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys
import time

DURATION, INTERVAL, RESTART = 48 * 3600, 300, 12
IMAGE = "python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016"
COMMAND = ["python3", "-B", "lisp-rattle/merchant_endurance.py", "/native", "--supervised",
           "--seconds", str(DURATION), "--interval", str(INTERVAL), "--restart-every", str(RESTART)]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def timestamp(value):
    # Docker emits RFC3339Nano. Python 3.9 only accepts 3 or 6 fractional digits.
    value = re.sub(r"\.(\d{1,9})(?=Z$|[+-]\d\d:\d\d$)",
                   lambda m: "." + m[1][:6].ljust(6, "0"), value)
    stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(stamp.tzinfo is not None, "missing Docker timezone")
    return stamp.timestamp()


def checkout(root, revision, digest):
    require(root.is_dir() and not root.is_symlink(), "missing pinned checkout")
    native = root / "native"
    require(native.is_file() and not native.is_symlink()
            and hashlib.sha256(native.read_bytes()).hexdigest() == digest, "mounted executable changed")
    # Check the actual mounted tree, including untracked importable modules.
    files = subprocess.check_output(["git", "ls-tree", "-rz", revision, "--", "lisp-rattle",
                                     "examples/amazon", "ops/native-bazaar", "ops/maintain.py"])
    expected = {}
    for entry in files.rstrip(b"\0").split(b"\0"):
        meta, name = entry.decode().split("\t", 1)
        expected[root / name] = meta.split()[2]
    actual = set()
    for path in root.rglob("*"):
        require(not path.is_symlink(), "symlink in pinned checkout")
        if not path.is_dir() and path != native:
            require(path.is_file(), "unexpected file type in pinned checkout")
            actual.add(path)
    require(actual == expected.keys(), "pinned checkout file list changed")
    hashes = subprocess.check_output(["git", "hash-object", "--no-filters", "--stdin-paths"],
                                     text=True, input="".join(f"{p}\n" for p in expected)).splitlines()
    require(hashes == list(expected.values()), "pinned workload or assets changed")


def container(info, name, digest):
    cfg, host = info["Config"], info["HostConfig"]
    revision = cfg["Labels"]["lisp.revision"]
    require(re.fullmatch("[a-f0-9]{40}", revision) and cfg["Labels"]["lisp.sha256"] == digest
            and info["Name"] == "/" + name, "wrong container or revision")
    require(cfg["Cmd"] == COMMAND and cfg["Image"] == IMAGE and not cfg["Entrypoint"]
            and cfg["WorkingDir"] == "/src", "wrong workload command or image")
    require(host["NetworkMode"] == "none" and host["ReadonlyRootfs"] and host["Init"]
            and host["Memory"] == host["MemorySwap"] == 1024**3 and host["NanoCpus"] == 2_000_000_000
            and host["PidsLimit"] == 96 and "ALL" in host["CapDrop"]
            and "no-new-privileges" in host["SecurityOpt"] and re.fullmatch(r"[1-9]\d*:[1-9]\d*", cfg["User"]),
            "unexpected runtime constraints")
    mounts = {m["Destination"]: Path(m["Source"]) for m in info["Mounts"] if m["Type"] == "bind" and not m["RW"]}
    root = mounts["/src"]
    require(re.fullmatch(r"soak\.[a-zA-Z0-9]{8}", root.name)
            and name == f"lisp-native-{revision[:7]}-{root.suffix[1:]}"
            and len(info["Mounts"]) == 3
            and mounts == {"/src": root, "/native": root / "native", "/assets": root / "examples/amazon"},
            "wrong workload mounts")
    checkout(root, revision, digest)


def history(lines, digest, started, duration=DURATION, interval=INTERVAL):
    cycles = requests = restarts = elapsed = samples = 0
    stamp = started
    last = None
    for line in lines:
        raw, payload = line.split(" ", 1)
        current = timestamp(raw)
        row = json.loads(payload)
        final = row["event"] == "pass"
        require(row["event"] in ("checkpoint", "pass") and (not last or last["event"] != "pass"),
                "unexpected event after checkpoint or pass")
        require(row["sha256"] == digest and row["supervised"] is True, "workload changed")
        require(all(type(row[k]) is int for k in ("requests", "cycles", "refunds", "base_version", "backups", "restarts")),
                "invalid counters")
        seconds = row["elapsed_s"]
        require(type(seconds) in (int, float) and math.isfinite(seconds)
                and 0 < seconds - elapsed <= 2 * interval and 0 < current - stamp <= 2 * interval
                and abs(current - started - seconds) <= interval, "missing or inconsistent checkpoint time")
        if not final:
            require(elapsed <= duration, "order started after deadline")
            cycles += 1
        require(cycles > 0 and row["cycles"] == cycles and row["refunds"] == cycles // 2
                and row["base_version"] == cycles + 1 and row["backups"] == 1 + cycles // RESTART + final,
                "incomplete order, refund, release or backup history")
        # A restart may cross the deadline just before the next order.
        extra = (final and cycles % RESTART == 0 and cycles * interval < duration
                 and elapsed <= duration and row["restarts"] == restarts + 1)
        require(row["restarts"] == (cycles - 1) // RESTART + extra, "missing supervisor restart")
        # Each order makes 11 calls. Signup adds three, a refund adds two
        # and each reopen verifies two sessions. Idle reads come in threes.
        calls = 2 if final else 11 + 3 * (cycles == 1) + 2 * (cycles % 2 == 0)
        idle = row["requests"] - requests - calls - 2 * (row["restarts"] - restarts)
        # Times are rounded to hundredths. The last order can finish
        # after the deadline, in which case only the final reopen remains.
        available = min(interval, duration - elapsed + .005, seconds - elapsed + .01)
        require(0 <= idle <= 3 * max(0, math.ceil(available)) and idle % 3 == 0
                and (final or (idle == 0) == (cycles == 1)), "invalid request progression")
        samples += idle // 3
        if final:
            # Allow startup and planned restarts to displace one order.
            # Leave 5% of the once-per-second read budget for work and jitter.
            require(seconds >= duration and current - started >= duration
                    and restarts >= 1 and 0 <= math.ceil(duration / interval) - cycles <= 1,
                    "incomplete endurance run")
            require(samples * 100 >= 95 * duration, "insufficient background traffic")
        else:
            require(seconds >= (cycles - 1) * interval and (cycles - 1) * interval < duration,
                    "order ran before its scheduled interval")
        last, stamp, elapsed = row, current, seconds
        requests, restarts = row["requests"], row["restarts"]
    return last, stamp


def check(info, lines, digest):
    state = info["State"]
    require(not info["RestartCount"] and not state["OOMKilled"] and not state["Error"]
            and not state["Dead"] and not state["Restarting"], "workload container failed or restarted")
    started = timestamp(state["StartedAt"])
    row, stamp = history(lines, digest, started)
    if state["Running"]:
        print(json.dumps(dict(status=state["Status"], age_s=round(time.time() - stamp), latest=row)))
        if time.time() - stamp > 2 * INTERVAL:
            print("Checkpoint overdue. Inspect the existing workload.", file=sys.stderr)
        return 2
    require(state["Status"] == "exited" and state["ExitCode"] == 0 and row and row["event"] == "pass"
            and 0 <= timestamp(state["FinishedAt"]) - stamp <= INTERVAL, "no verified 48-hour result")
    print(json.dumps(dict(status="verified", container=info["Id"], revision=info["Config"]["Labels"]["lisp.revision"],
                          result=row)))
    return 0


def main(endpoint, name, digest):
    engine = ["docker", "--host", endpoint]
    info, = json.loads(subprocess.check_output([*engine, "inspect", "--type", "container", name], timeout=20))
    container(info, name, digest)
    # Read logs by immutable ID even if the name is reused during inspection.
    logs = subprocess.check_output([*engine, "logs", "--timestamps", info["Id"]], text=True,
                                   stderr=subprocess.STDOUT, timeout=30)
    return check(info, logs.splitlines(), digest)


if __name__ == "__main__":
    try:
        sys.exit(main(*sys.argv[1:]))
    except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"Endurance result unverified: {error}")
