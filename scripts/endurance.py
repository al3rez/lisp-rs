#!/usr/bin/env python3
"""Low-impact, time-based endurance run. Only uses fresh temporary app data."""

import argparse
import http.client
import json
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def exercise(work, ticks, interval, restart_every):
    # Pin the executable and application for the whole run, even during builds.
    binary = shutil.copy2(ROOT / "target/release/lisp-rs", work / "lisp-rs")
    seed = work / "shop.lisp"
    seed.write_bytes(sp.check_output(["python3", ROOT / "tests/fixtures/editor/pack.py"], cwd=ROOT))
    feature = work / "feature.lisp"
    feature.write_bytes(seed.read_bytes() + (ROOT / "tests/fixtures/shop-feature.lisp").read_bytes())
    db = work / "instance"
    version = 1
    previous = None
    requests = restarts = max_rss = 0
    start = time.monotonic()

    def control(cmd, *args):
        return sp.check_output([binary, cmd, db, *args], text=True, timeout=12).strip()

    def report(event):
        print(
            json.dumps(
                {
                    "event": event,
                    "elapsed_s": round(time.monotonic() - start, 2),
                    "requests": requests,
                    "version": version,
                    "restarts": restarts,
                    "rss_kib": rss,
                    "peak_sample_kib": max_rss,
                }
            ),
            flush=True,
        )

    def request(path, edit=None):
        nonlocal requests
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            if edit is None:
                conn.request("GET", path)
            else:
                conn.request(
                    "POST",
                    path,
                    json.dumps(edit),
                    {"Authorization": "Bearer " + token, "Content-Type": "application/json"},
                )
            response = conn.getresponse()
            body = response.read().decode()
            if response.status != 200:
                raise RuntimeError(f"{path} status {response.status}")
            requests += 1
            return body
        finally:
            conn.close()

    def verify():
        probe = json.loads(control("probe"))
        assert probe == {"ready": True, "version": version}, probe
        assert json.loads(request("/products")) == ({"probe": previous} if previous else {})

    def launch(source):
        nonlocal app, port, token
        app = sp.Popen([binary, "app", source, db], stdout=sp.PIPE, text=True, stdin=sp.DEVNULL)
        port = int(app.stdout.readline().strip().rsplit(":", 1)[1])
        token = (db / "write.token").read_text()
        verify()

    app = port = token = None
    try:
        launch(seed)
        for tick in range(ticks):
            begin = time.monotonic()
            if tick and tick % restart_every == 0:
                app.kill()
                app.wait(timeout=10)
                launch("-")
                restarts += 1
            if tick % 10 == 0:
                item = {"sku": "probe", "title": "Endurance", "cents": tick % 100000}
                assert json.loads(request("/edit", {"expected": previous, "next": item})) == item
                previous = item
            if tick % 60 == 0:
                result = control("publish", str(version), feature if version % 2 else seed)
                version += 1
                assert int(result) == version
                verify()
                rss = int(sp.check_output(["ps", "-o", "rss=", "-p", str(app.pid)]))
                max_rss = max(max_rss, rss)
                assert rss < 512 * 1024, rss
                report("checkpoint")
            page = request("/")
            assert "Endurance" in page and ("<mark>" in page) == (version % 2 == 0)
            time.sleep(max(0, interval - (time.monotonic() - begin)))
        app.kill()
        app.wait(timeout=10)
        launch("-")
        restarts += 1
        report("pass")
    finally:
        if app is not None:
            app.kill()
            app.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ticks", type=int, default=172800)
    parser.add_argument("--interval", type=float, default=1)
    parser.add_argument("--restart-every", type=int, default=21600)
    args = parser.parse_args()
    if not __debug__ or args.ticks < 1 or args.interval < 0 or args.restart_every < 1:
        parser.error("requires enabled assertions, positive counts and nonnegative interval")
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="lisp-life-") as root:
        exercise(Path(root), args.ticks, args.interval, args.restart_every)
