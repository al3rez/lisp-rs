"""Compare durable HTTP writes for local binaries, checking recovery each time."""
import http.client
import json
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager

ROOT = Path(__file__).resolve().parents[1]
WRITES = 350


@contextmanager
def running(binary, source, directory):
    with subprocess.Popen([binary, "app", source, directory], stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, text=True) as process:
        try:
            url = process.stdout.readline().strip()
            if not url.startswith("http://127.0.0.1:"):
                raise RuntimeError(f"{binary} failed to start with {source}")
            yield url.removeprefix("http://")
        finally:
            process.terminate()
            process.wait(timeout=10)


def products(address, token, product=None):
    client = http.client.HTTPConnection(address, timeout=5)
    try:
        headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
        body = json.dumps(product) if product else None
        client.request("PUT" if product else "GET", "/products", body, headers)
        response = client.getresponse()
        if response.status != 200:
            raise RuntimeError(f"HTTP {response.status} for {product}")
        return json.loads(response.read())
    finally:
        client.close()


def sample(binary, source):
    with tempfile.TemporaryDirectory() as directory:
        with running(binary, source, directory) as address:
            token = Path(directory, "write.token").read_text()
            for cents in range(WRITES + 8):
                if cents == 8:
                    start = time.perf_counter()
                product = dict(sku="x", title="Updated", cents=cents)
                if products(address, token, product) != product:
                    raise RuntimeError("write response mismatch")
            rate = WRITES / (time.perf_counter() - start)
        with running(binary, "-", directory) as address:
            if products(address, token)["x"] != product:
                raise RuntimeError("committed state lost after restart")
        return round(rate)


def compare(source):
    rates = {binary: [] for binary in sys.argv[1:]}
    for i in range(5):
        for binary in list(rates)[::1 if i % 2 == 0 else -1]:
            rates[binary].append(sample(binary, source))
    for binary, samples in rates.items():
        print(source.name, binary, samples, statistics.median(samples), "writes/s", flush=True)


if __name__ == "__main__":
    if not sys.argv[1:]:
        sys.exit("usage: python3 scripts/bench-writes.py BINARY [BINARY ...]")
    compare(ROOT / "tests/fixtures/shop.lisp")
    with tempfile.TemporaryDirectory() as tmp:
        editor = Path(tmp, "editor.lisp")
        editor.write_bytes(subprocess.check_output([sys.executable, "tests/fixtures/editor/pack.py"], cwd=ROOT))
        compare(editor)
