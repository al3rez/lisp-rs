"""Black-box checks of the standalone CLI with real storefront programs."""
import json
from pathlib import Path
import subprocess
import sys

binary = sys.argv[1]


def offer(cents):
    out = subprocess.check_output([binary, "offer", "examples/bazaar/summer.lisp", str(cents), "2"])
    return json.loads(out)


assert offer(2999) == {"percent": 0, "free_shipping": False}
assert offer(3000) == {"percent": 15, "free_shipping": True}
bad = subprocess.run([binary, "offer", "-", "3000", "1"], text=True, capture_output=True,
                     input='(defcomponent banner (headline) (if true headline (fs/read "secret")))')
assert bad.returncode and "unsupported operation" in bad.stderr, bad

shop = Path("examples/shop.lisp").read_text()
feature = Path("examples/shop-feature.lisp").read_text()
product = {"sku": "p1", "title": "手作り <cup>", "cents": 305}
commands = [
    ["PUT", "/products", product],
    ["GET", "/", None],
    ["reload", shop + feature],
    ["GET", "/", None],
    ["reload", shop + "\n(defn check () false)"],
    ["reload", shop + "\n(set! state (object))"],
    ["PUT", "/products", {"sku": "p1", "title": "Invalid", "cents": -1}],
    ["GET", "/", None],
    ["GET", "/products", None],
    ["control", "LISP/1 ROLLBACK 1 1"],
    ["control", "LISP/1 STATUS"],
    ["control", "LISP/1 ROLLBACK 2 1"],
    ["GET", "/", None],
    ["control", "LISP/1 PUBLISH 3\n" + shop + feature],
    ["GET", "/", None],
    ["DELETE", "/products", {"sku": "p1"}],
    ["GET", "/products", None],
]
session = subprocess.run([binary, "app", "examples/shop.lisp"], text=True, capture_output=True,
                         input="".join(json.dumps(c) + "\n" for c in commands), timeout=30, check=True)
rows = [json.loads(line) for line in session.stdout.splitlines()]
assert len(rows) == len(commands), session
assert rows[0][0] == 200 and json.loads(rows[0][2]) == product
assert "手作り &lt;cup&gt;" in rows[1][2] and "<mark>" not in rows[1][2]
assert rows[2] == ["reloaded", 2] and "<mark>$3.05</mark>" in rows[3][2]
assert rows[4:6] == [["error"], ["error"]]
assert "check did not return true" in session.stderr and "replace persisted state" in session.stderr
assert rows[6][0] == 422 and rows[7] == rows[3]
assert json.loads(rows[8][2]) == {"p1": product}
assert rows[9:12] == [["error"], ["ready", 2], ["reloaded", 3]]
assert rows[12] == rows[1] and rows[13] == ["reloaded", 4] and rows[14] == rows[3]
assert rows[15][0] == 200 and json.loads(rows[16][2]) == {}
sample = {"store": {"name": "Pots & Pans", "slug": "pots"},
          "orders": [{"id": 1, "number": 42, "email": "<test>", "status": "paid", "total": 120050}]}
page = subprocess.check_output([binary, "orders", "-"], text=True, input=json.dumps(sample))
assert all(text in page for text in ["Pots &amp; Pans", "&lt;test&gt;", "#42", "$1,200.50"])
print("Storefront edits, reload, rollback, promotions and order rendering passed")

store = {"slug": "sample", "name": "Sample <Shop>", "headline": "Hello & welcome",
         "theme": "market", "accent": "ink", "free_over": 5000, "shipping": 500,
         "cart_count": 2, "release": 1}
item = {"id": 1, "handle": "mug", "title": "Mug <one>", "description": "Glazed.",
        "art": "wave", "status": "active", "price_from": 1800, "available": True,
        "variants": [{"id": 7, "name": "Blue", "price": 1800, "stock": 3, "available": True}]}
home = subprocess.check_output([binary, "render", "examples/bazaar/theme.lisp", "home"],
                               text=True, input=json.dumps({"store": store, "data": {"products": [item]}}))
assert all(t in home for t in ["Sample &lt;Shop&gt;", "Mug &lt;one&gt;", "$18.00", "theme.css"])
assert "Mug <one>" not in home
print("Bazaar theme validation and storefront rendering passed")


def catalog(query):
    products = [dict(item, id=i, title=f"Item {i}", price_from=3000 + i) for i in range(1, 18)]
    products.append(dict(item, id=18, title="茶 & 50%+"))
    payload = {"store": store, "products": products, "query": query, "saved": "3.18"}
    return json.loads(subprocess.check_output(
        [binary, "catalog", "examples/bazaar/summer.lisp"], text=True, input=json.dumps(payload)))


first = catalog({})
assert [p["id"] for p in first["data"]["featured"]] == [18]
assert first["data"]["next"] == 2 and len(first["data"]["products"]) == 15
assert [p["id"] for p in catalog({"page": "2"})["data"]["products"]] == [16, 17]
saved = catalog({"view": "saved", "sort": "high"})
assert [p["id"] for p in saved["data"]["products"]] == [3, 18]
search = catalog({"q": "茶 & 50%+", "ignore": "X"})
assert search["data"]["suffix"] == "?q=%E8%8C%B6+%26+50%25%2B&page=1"
assert search["data"]["count"] == 1
html = subprocess.check_output([binary, "render", "examples/bazaar/theme.lisp", "home"],
                               text=True, input=json.dumps(first))
assert "Summer sale" in html and "Ready to ship" in html
print("Catalog selection, links, pagination and merchant theme rendering passed")

classic = [
    ["GET", "/classic", {}],
    ["GET", "/classic/search", {}],
    ["GET", "/classic/search", {"dept": "Electronics", "q": "camera"}],
    ["GET", "/classic/item/camera", {"dept": "Music"}],
    ["POST", "/classic/add", {"id": "hearts"}],
    ["POST", "/classic/quantity", {"id": "hearts", "quantity": "100"}],
    ["POST", "/classic/place", {"revision": "0"}],
    ["GET", "/classic/cart", {}],
    ["POST", "/classic/place", {"revision": "1"}],
    ["POST", "/classic/place", {"revision": "1"}],
    ["GET", "/classic/order/1002", {}],
    ["POST", "/classic/bid", {"id": "poster"}],
    ["GET", "/classic/item/poster", {}],
    ["POST", "/classic/save", {"id": "hearts"}],
    ["GET", "/classic/wish", {}],
    ["POST", "/classic/rate", {"id": "hearts", "stars": "4"}],
    ["GET", "/classic/community", {}],
]
data = "".join(json.dumps(req) + "\n" for req in classic)
result = subprocess.check_output([binary, "classic", "examples/bazaar/classic"], input=data, text=True)
pages = [json.loads(row) for row in result.splitlines()]
assert [p[0] for p in pages] == [200, 200, 200, 200, 303, 400, 409, 200, 303, 409, 200, 303, 200, 303, 200, 303, 200]
assert "Friday, April 7, 2000" in pages[0][1]
assert pages[1][1].count("loading=eager") == 5 and pages[1][1].count("loading=lazy") == 29
for _, page in pages[2:4]:
    assert "dept=Electronics' aria-current='page'" in page and "/classic/camera.jpg" in page
assert pages[8][1] == "/classic/order/1002"
assert "$13.50" in pages[12][1]
for index in [7, 10, 14, 16]:
    assert "Hearts in Atlantis" in pages[index][1]
print("Classic shop navigation, cart, checkout, bidding, wish list and ratings passed")
