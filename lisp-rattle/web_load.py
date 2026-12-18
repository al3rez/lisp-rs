"""Mixed-load check on the private FastCGI socket, excluding TLS and Caddy."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier
from time import monotonic
from web_test import control, edit, feature, request, service, source


def exercise(tmp):
    seed = tmp / "editor.lisp"
    seed.write_text(source)
    root = tmp / "image"
    root.mkdir(mode=0o700)
    clients, rounds, releases = 8, 500, 40
    start = Barrier(clients + 1)
    with service(root, seed) as pid:
        key = (root / "write.token").read_text()

        def client(index):
            previous = None
            timings = []
            start.wait(timeout=10)
            for i in range(rounds):
                before = monotonic()
                if i % 10 == 0:
                    item = dict(sku=str(index), title="Mint", cents=i + 100)
                    result = request(root, "POST", "/edit", edit(item, previous), key)
                    assert json.loads(result) == item
                    previous = item
                elif i % 2:
                    assert json.loads(request(root, path="/products"))[str(index)] == previous
                else:
                    assert "Mint" in request(root)
                timings.append((monotonic() - before) * 1000)
            return previous, timings

        with ThreadPoolExecutor(max_workers=clients) as pool:
            tasks = [pool.submit(client, i) for i in range(clients)]
            start.wait(timeout=10)
            before = monotonic()
            for version in range(1, releases + 1):
                code = feature if version % 2 else source
                assert control(root, ["control", f"LISP/1 PUBLISH {version}\n{code}"]) == ["reloaded", version + 1]
            results = [task.result() for task in tasks]
            seconds = monotonic() - before
        items = {item["sku"]: item for item, _ in results}
        assert json.loads(request(root, path="/products")) == items
        stat = Path(f"/proc/{pid}/status")
        if stat.exists():
            print(next(row for row in stat.read_text().splitlines() if row.startswith("VmHWM:")))
    with service(root):
        assert control(root, "LISP/1 PROBE") == ["ready", 1 + releases]
        assert json.loads(request(root, path="/products")) == items
    timings = sorted(t for _, samples in results for t in samples)
    n = len(timings)
    print(f"{n} requests ({n//10} writes) with {releases} publications, {clients} clients, "
          f"{n/seconds:.1f} req/s, p50 {timings[n//2]:.2f} ms, p99 {timings[n*99//100]:.2f} ms. "
          "Restart state verified.")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    with TemporaryDirectory(dir="/tmp") as tmp:
        exercise(Path(tmp))
