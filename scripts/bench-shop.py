"""Compare two local release binaries with the same catalog and real HTTP clients."""
import hashlib
import http.client
import json
import multiprocessing
from pathlib import Path
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = json.loads((ROOT / "examples/bazaar/classic/catalog.json").read_text())
# A browsing cycle includes all SKUs, department and keyword searches, a cart
# and the home page. Hash bodies so a fast error/empty response cannot win.
PATHS = ["/classic/item/" + item["id"] for item in PRODUCTS] + [
    "/classic", "/classic/search", "/classic/cart", "/classic/search?q=star+wars",
    "/classic/search?dept=Books", "/classic/search?dept=Electronics",
]
CLIENTS = 8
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


def browse(port, workload, index):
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
    paths = paths[index:] + paths[:index]
    digest = hashlib.sha256()
    for cycle in range(CYCLES + 1):
        if cycle == 1:
            barrier.wait(timeout=10)
            start = time.perf_counter()
        for path in paths:
            c.request("GET", path, headers=headers)
            reply = c.getresponse()
            assert reply.status == 200, (path, reply.status)
            digest.update(reply.read())
    end = time.perf_counter()
    c.close()
    return start, end, digest.digest()


def ready(sync):
    global barrier
    barrier = sync


def sample(pool, binary, workload):
    with tempfile.TemporaryDirectory() as directory:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        Path(directory, "bazaar.json").write_text(json.dumps({"payments": "mock", "public_url": url}))
        app = subprocess.Popen([binary, "bazaar", "examples/bazaar/theme.lisp", directory, str(port)],
                               cwd=ROOT, stdout=subprocess.PIPE, text=True)
        try:
            assert app.stdout.readline().strip() == url
            paths = WORKLOADS[workload]
            if workload == "merchant":
                seed(directory)
            runs = pool.starmap(browse, [(port, workload, i) for i in range(CLIENTS)])
            starts, ends, checksums = zip(*runs)
            return CLIENTS * CYCLES * len(paths) / (max(ends) - min(starts)), checksums
        finally:
            app.terminate()
            app.wait(timeout=10)


if __name__ == "__main__":
    binaries = sys.argv[1:] or ["target/release/lisp-rs"]
    with multiprocessing.Pool(CLIENTS, ready, (multiprocessing.Barrier(CLIENTS),)) as pool:
        for workload in WORKLOADS:
            print(workload, flush=True)
            runs = {b: [] for b in binaries}
            reference = None
            for i in range(3):
                for binary in binaries[::(-1 if i % 2 else 1)]:
                    rate, bodies = sample(pool, binary, workload)
                    if reference is None:
                        reference = bodies
                    assert bodies == reference, "response body mismatch"
                    runs[binary].append(rate)
            for binary, rates in runs.items():
                print(binary, round(statistics.median(rates)), "requests/s", [round(r) for r in rates], flush=True)
