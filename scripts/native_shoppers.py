"""Run through loopback HTTP with independent visitors and a disposable store."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from hashlib import sha256
import json
from math import ceil
from pathlib import Path
import re
import sqlite3
from threading import Barrier, Event
from time import perf_counter

from admin_test import hidden
from market_test import customer, review


def exercise(store, folder, root, buyers):
    store.job("create")
    store.start()
    request = store.request
    base = "/s/kiln"
    product = base + "/p/plate"
    stock = buyers // 2
    _, _, merchant = request("/signup", form=dict(slug="kiln", email="maker@example.test",
                                                   name="Kiln", password="Disposable test shop"))
    csrf = hidden(request("/admin", merchant)[0], "csrf")
    request("/admin/products/new", merchant, dict(csrf=csrf, title="Plate", art="sun",
            status="active", vid="", vname="", vprice="40", vstock=str(stock)))

    def prepare(_):
        visitor = request(base + "/cart/add", form={"variant": 1})[2]
        return visitor, review(request(base + "/cart", visitor)[0])

    def style(page, path, cookie=""):
        url = re.search(rb"href='(" + re.escape(path.encode()) + rb"\?v=[a-f0-9]{32})'", page)[1].decode()
        body = request(url, cookie, cache="private, no-store" if cookie else "immutable")[0]
        assert url.endswith(sha256(body).hexdigest()[:32]), url
        return url, body

    original = request(product)[0]
    assert b"Add to cart" in original
    edit = request("/admin/design", merchant)[0]
    admin_url, admin_css = style(edit, "/admin/design.css", merchant)
    request(admin_url, status=303)
    source = Path("examples/amazon/theme.lisp").read_text()
    change = source.replace("Add to cart", "Buy today").replace(
        "(str base-css market-css atelier-css)", '(str base-css market-css atelier-css "/* swap */")')
    publish = ("exec", "-T", "owner", "/native", "publish", root)
    stop = Event()
    ready = Barrier(buyers + 1, timeout=20)

    def browse():
        timings = []
        while not stop.is_set():
            start = perf_counter()
            style(request(product)[0], base + "/theme.css")
            timings.append(perf_counter() - start)
        return timings

    def reserve(cart):
        visitor, form = cart
        ready.wait()
        start = perf_counter()
        body, pay, _ = request(base + "/checkout", visitor, form, (303, 409))
        elapsed = perf_counter() - start
        if pay:
            assert pay.startswith("/mock-stripe/pay/")
        else:
            assert b"Only 0 of Plate left" in body
        return visitor, pay, elapsed

    def settle(pair):
        visitor, pay = pair
        start = perf_counter()
        receipt = request(pay, visitor, customer)[1]
        elapsed = perf_counter() - start
        request(pay, visitor, customer, 410)
        page = request(receipt, visitor)[0]
        assert b"Payment received" in page and b"Portland" in page
        return receipt, visitor, page, elapsed

    with ThreadPoolExecutor(buyers + 4) as pool:
        carts = list(pool.map(prepare, range(buyers)))
        assert len({c for c, _ in carts if c}) == buyers
        readers = [pool.submit(browse) for _ in range(4)]
        try:
            assert store.compose(*publish, "1", "-", stdin=change) == "2"
            assert b"Buy today" in request(product)[0]
            public_url, old = style(original, base + "/theme.css")
            current_url, new = style(request(product)[0], base + "/theme.css")
            assert new == old + b"/* swap */"
            assert request(admin_url, merchant, cache="private, no-store")[0] == admin_css
            assert style(request("/admin/design", merchant)[0], "/admin/design.css", merchant)[0] != admin_url
            reservations = [pool.submit(reserve, cart) for cart in carts]
            ready.wait()
            assert store.ctl("rollback", "2", "1") == 3
            results = [job.result() for job in reservations]
            winners = [(visitor, pay) for visitor, pay, _ in results if pay]
            assert len(winners) == len({p for _, p in winners}) == stock
            payments = [pool.submit(settle, pair) for pair in winners]
            store.compose(*publish, "3", "-", stdin="(def broken", fail=True)
            receipts = [job.result() for job in payments]
            assert len({r[0] for r in receipts}) == stock
            assert store.ctl("probe") == {"version": 3, "ready": True}
        finally:
            stop.set()
        views = [t for reader in readers for t in reader.result()]

    backup = json.loads(store.job("backup", mounts=[f"{folder}:/archives"]))
    image, = folder.glob("*/image.sqlite3")
    assert backup["version"] == 3 and backup["sha256"] == sha256(image.read_bytes()).hexdigest()
    with closing(sqlite3.connect(f"file:{image}?mode=ro", uri=True)) as db:
        def row(sql):
            return db.execute(sql).fetchone()
        assert row("PRAGMA integrity_check") == ("ok",) and not row("PRAGMA foreign_key_check")
        assert row("SELECT count(*),sum(stock) FROM variants") == (1, 0)
        assert row("SELECT count(*),sum(quantity),sum(quantity*price) FROM order_items") == (stock, stock, 4000*stock)
        assert row("SELECT count(*),sum(status='paid'),count(DISTINCT payment_intent) FROM orders") == (stock,)*3
        assert row("SELECT count(*),count(DISTINCT intent) FROM mock_sessions") == (stock, stock)
    store.compose("down")
    store.start()
    assert request(public_url)[0] == old and request(current_url)[0] == new
    assert b"Sold out" in request(product)[0]
    for receipt, visitor, page, _ in receipts:
        assert request(receipt, visitor)[0] == page
    print(f"{buyers} shoppers, {stock} paid once, {stock} stock refusals. Backup and restart verified.")
    for name, samples in (("product + CSS", views), ("checkout", [r[-1] for r in results]),
                          ("payment", [r[-1] for r in receipts])):
        samples.sort()
        print(f"{name} n={len(samples)}", *(f"p{p}={samples[ceil(len(samples)*p/100)-1]*1000:.1f}ms"
                                            for p in (50, 95, 99)))
