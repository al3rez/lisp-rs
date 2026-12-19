"""Compare release binaries or rendering modes with the same catalog and HTTP clients."""
import argparse
import hashlib
import http.client
import json
import multiprocessing
import os
from pathlib import Path
import socket
import sqlite3
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = json.loads((ROOT / "examples/amazon/classic/catalog.json").read_text())
# A browsing cycle includes all SKUs, department and keyword searches, a cart
# and the home page. Hash bodies so a fast error/empty response cannot win.
PATHS = ["/classic/item/" + item["id"] for item in PRODUCTS] + [
    "/classic", "/classic/search", "/classic/cart", "/classic/search?q=star+wars",
    "/classic/search?dept=Books", "/classic/search?dept=Electronics",
]
CYCLES = 80
HANDLES = ["speckled-mug", "bud-vase", "serving-bowl", "linen-napkins", "arch-planter", "tile-coasters"]
SHOP = ["/s/fieldwork/p/" + handle for handle in HANDLES] + [
    "/s/fieldwork", "/s/fieldwork?category=decor", "/s/fieldwork?sort=low", "/s/fieldwork/cart",
]


WORKLOADS = {
    "classic": PATHS,
    "classic with cart": PATHS,
    "merchant": SHOP,
    "uncached search": ["/classic/search?q=" + term for term in
                        ("star+wars", "toys", "king", "camera", "music", "pokemon", "dvd", "garden")],
}


def seed(directory):
    with sqlite3.connect(Path(directory, "bazaar.sqlite3")) as db:
        db.execute("INSERT INTO merchants VALUES (1, 'bench@example.org', '-', 0)")
        db.execute("""INSERT INTO stores (merchant, slug, name, theme, accent)
                   VALUES (1, 'fieldwork', 'Fieldwork', 'market', 'ink')""")
        for i, handle in enumerate(HANDLES, 1):
            title = handle.replace("-", " ").title()
            db.execute("INSERT INTO products VALUES (?,1,?,?,?,'wave','active',0)",
                       (i, handle, title, 'Handmade ' + title))
            db.execute("INSERT INTO variants VALUES (?,?,0,'',?,20)", (i, i, 1000 * i))


def browse(port, workload, index, latency):
    # One process per connection keeps the Python interpreter lock out of the hot path.
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    headers = {}
    if workload == "classic with cart":
        c.request("POST", "/classic/add", "id=hearts", {
            "Origin": f"http://127.0.0.1:{port}",
            "Content-Type": "application/x-www-form-urlencoded",
        })
        reply = c.getresponse()
        assert reply.status == 303
        headers["Cookie"] = reply.getheader("Set-Cookie").split(";")[0]
        reply.read()
    paths = WORKLOADS[workload]
    index %= len(paths)
    paths = paths[index:] + paths[:index]
    digest = hashlib.sha256()
    times = []
    for cycle in range(CYCLES + 1):
        if cycle == 1:
            barrier.wait(timeout=10)
            start = time.perf_counter()
        for path in paths:
            if latency:
                sent = time.perf_counter()
            c.request("GET", path, headers=headers)
            reply = c.getresponse()
            assert reply.status == 200, (path, reply.status)
            data = reply.read()
            if latency and cycle:
                times.append((time.perf_counter() - sent) * 1e6)
            digest.update(data)
    end = time.perf_counter()
    c.close()
    return start, end, digest.digest(), times


def ready(sync):
    global barrier
    barrier = sync


def sample(pool, binary, workload, renderer, clients, latency, previous):
    with tempfile.TemporaryDirectory() as directory:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        Path(directory, "bazaar.json").write_text(json.dumps({"payments": "mock", "public_url": url}))
        env = dict(os.environ)
        if renderer is not None:
            if renderer:
                env["LISP_RATTLE_RENDERER"] = renderer
            else:
                env.pop("LISP_RATTLE_RENDERER", None)
        app = subprocess.Popen([binary, "bazaar", "examples/amazon/theme.lisp", directory, str(port)],
                               cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True)
        try:
            assert app.stdout.readline().strip() == url
            paths = WORKLOADS[workload]
            if workload == "merchant":
                seed(directory)
            runs = pool.starmap(browse, [(port, workload, i, latency) for i in range(clients)])
            starts, ends, checksums, timings = zip(*runs)
            if renderer is not None:
                state = json.loads(subprocess.check_output([binary, "status", directory], cwd=ROOT, timeout=10))
                worker = state["renderer"]
                if renderer:
                    assert worker["mode"] == "process" and worker["renders"] > 0 and worker["restarts"] == 0
                    if workload == "uncached search":
                        count = clients * (CYCLES + 1) * len(paths)
                        assert worker["classic_views"] == count
                        if not previous or "search_requests" in worker:
                            assert worker["search_requests"] == count
                            assert (count + 7) // 8 <= worker["search_batches"] <= count
                            print(count, "searches in", worker["search_batches"], "worker calls", flush=True)
                    assert worker["sha256"] == hashlib.sha256(Path(renderer).read_bytes()).hexdigest()
                else:
                    assert worker["mode"] == "embedded"
            if latency:
                times = sorted(t for client in timings for t in client)
                print(binary, "p50/p95/p99 µs", [round(times[int(len(times) * p)]) for p in (.5, .95, .99)])
            return clients * CYCLES * len(paths) / (max(ends) - min(starts)), checksums
        finally:
            app.terminate()
            app.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="*", default=["target/release/lisp-rs"])
    parser.add_argument("--renderer", type=Path, help="compare one host in embedded and worker modes")
    parser.add_argument("--previous", nargs=2, type=Path, metavar=("HOST", "RENDERER"),
                        help="compare an earlier host and worker against the supplied --renderer pair")
    parser.add_argument("--clients", type=int, default=8)
    parser.add_argument("--workload", choices=WORKLOADS)
    parser.add_argument("--latency", action="store_true", help="time individual requests in each run")
    args = parser.parse_args()
    if not __debug__:
        parser.error("requires Python assertions")
    if args.clients < 1 or args.clients > 128:
        parser.error("choose between 1 and 128 clients")
    if args.previous and not args.renderer:
        parser.error("--previous requires --renderer")
    if args.renderer:
        if len(args.binaries) != 1:
            parser.error("--renderer requires a single host")
        cases = {}
        if args.previous:
            cases["previous"] = tuple(str(p.resolve(strict=True)) for p in args.previous)
        else:
            cases["embedded"] = (args.binaries[0], "")
        cases["worker"] = (args.binaries[0], str(args.renderer.resolve(strict=True)))
    else:
        cases = {binary: (binary, None) for binary in args.binaries}
    with multiprocessing.Pool(args.clients, ready, (multiprocessing.Barrier(args.clients),)) as pool:
        for workload in ([args.workload] if args.workload else WORKLOADS):
            print(workload, flush=True)
            runs = {b: [] for b in cases}
            reference = None
            for i in range(3):
                for label in (reversed(cases) if i % 2 else cases):
                    binary, renderer = cases[label]
                    rate, bodies = sample(pool, binary, workload, renderer, args.clients, args.latency,
                                          bool(args.previous) and label == "previous")
                    if reference is None:
                        reference = bodies
                    assert bodies == reference, "response body mismatch"
                    runs[label].append(rate)
            for binary, rates in runs.items():
                print(binary, round(statistics.median(rates)), "requests/s", [round(r) for r in rates], flush=True)
