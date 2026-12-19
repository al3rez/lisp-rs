"""Black-box checks of the standalone CLI with real storefront programs."""
import json
from pathlib import Path
import subprocess
import sys

binary = sys.argv[1]


def offer(cents):
    out = subprocess.check_output([binary, "offer", "examples/amazon/summer.lisp", str(cents), "2"])
    return json.loads(out)


assert offer(2999) == {"percent": 0, "free_shipping": False}
assert offer(3000) == {"percent": 15, "free_shipping": True}
bad = subprocess.run([binary, "offer", "-", "3000", "1"], text=True, capture_output=True,
                     input='(defcomponent banner (headline) (if true headline (fs/read "secret")))')
assert bad.returncode and "unsupported operation" in bad.stderr, bad

shop = Path("tests/fixtures/shop.lisp").read_text()
feature = Path("tests/fixtures/shop-feature.lisp").read_text()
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
session = subprocess.run([binary, "app", "tests/fixtures/shop.lisp"], text=True, capture_output=True,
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
home = subprocess.check_output([binary, "render", "examples/amazon/theme.lisp", "home"],
                               text=True, input=json.dumps({"store": store, "data": {"products": [item]}}))
assert all(t in home for t in ["Sample &lt;Shop&gt;", "Mug &lt;one&gt;", "$18.00", "theme.css"])
assert "Mug <one>" not in home
print("Bazaar theme validation and storefront rendering passed")


def catalog(query):
    products = [dict(item, id=i, title=f"Item {i}", price_from=3000 + i) for i in range(1, 18)]
    products.append(dict(item, id=18, title="茶 & 50%+"))
    payload = {"store": store, "products": products, "query": query, "saved": "3.18"}
    return json.loads(subprocess.check_output(
        [binary, "catalog", "examples/amazon/summer.lisp"], text=True, input=json.dumps(payload)))


first = catalog({})
assert [p["id"] for p in first["data"]["featured"]] == [18]
assert first["data"]["next"] == 2 and len(first["data"]["products"]) == 15
assert [p["id"] for p in catalog({"page": "2"})["data"]["products"]] == [16, 17]
saved = catalog({"view": "saved", "sort": "high"})
assert [p["id"] for p in saved["data"]["products"]] == [3, 18]
search = catalog({"q": "茶 & 50%+", "ignore": "X"})
assert search["data"]["suffix"] == "?q=%E8%8C%B6+%26+50%25%2B&page=1"
assert search["data"]["count"] == 1
html = subprocess.check_output([binary, "render", "examples/amazon/theme.lisp", "home"],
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
result = subprocess.check_output([binary, "classic", "examples/amazon/classic"], input=data, text=True)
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

fields = [
    ["mode", "payment"], ["expires_at", "2"],
    ["line_items[0][quantity]", "2"], ["line_items[0][price_data][currency]", "usd"],
    ["line_items[0][price_data][unit_amount]", "1400"],
    ["line_items[0][price_data][product_data][name]", "Book <paper>"],
    ["shipping_options[0][shipping_rate_data][fixed_amount][amount]", "500"],
    ["shipping_address_collection[allowed_countries][]", "US"],
    ["shipping_address_collection[allowed_countries][]", "CA"],
]
ship = [["name", "Ada"], ["email", "ada@example.test"], ["line1", "1 Test Road"],
        ["city", "Toronto"], ["postal", "A1A 1A1"], ["country", "CA"]]
pay = ["pay", ship + [["card", "4242424242424242"]]]
requests = [["start", fields], ["pay", ship + [["card", "4000000000000002"]]], ["view"],
            pay, pay, ["expire"], ["start", fields], ["tick"], ["tick"], pay, ["view"]]
result = subprocess.run([binary, "checkout"], input="".join(json.dumps(c) + "\n" for c in requests),
                        capture_output=True, text=True, timeout=30, check=True)
assert "declined" in result.stderr
assert all(card not in result.stdout + result.stderr for card in ["4000000000000002", "4242424242424242"])
rows = [json.loads(line) for line in result.stdout.splitlines()]
assert len(rows) == len(requests)
assert rows[0][1]["amount_total"] == 3300 and "Pay $33.00" in rows[0][2] and "&lt;paper&gt;" in rows[0][2]
assert rows[1] == rows[4] == rows[9] == ["error"]
assert rows[2][1]["status"] == "open" and rows[3][1]["payment_status"] == "paid"
assert rows[3][1] == rows[5][1] and rows[10][1]["status"] == "expired"
assert [r[0] for r in rows if len(r) == 3 and r[0]] == ["checkout.session.completed", "checkout.session.expired"]
print("Hosted mock checkout, decline, payment replay, deadline and event checks passed")

theme = Path("examples/amazon/theme.lisp").read_text()
setup = [9, theme, '(ns classic) (defn render (view data) (if (= (map/get data "q") "bad") nil (str view header)))',
         {"classic/header": " keeps its release"}, "theme.css", "/admin/design.css"]
setup.append(Path("examples/amazon/classic/catalog.json").read_text())
render = ["user/render", ["home", store, {"products": [item]}]]
guest = dict(rev=0, signed=False, cart={}, wish={}, orders=[], ratings={}, bids={})
view = ["classic/view", [["search"], [["q", "heart"]], guest]]
add = ["classic/change", [["add"], [["id", "hearts"], ["id", "poster"]], guest]]
basket = dict(guest, cart={"hearts": 1}, rev=1)
place = ["classic/change", [["place"], [["revision", "1"]], basket]]
requests = [setup[:-1], setup[:-1] + ["bad catalog"], setup, ["probe", []], render, view,
            ["user/check", []], setup, render, add, add, place, place,
            ["classic/change", [["place"], [["revision", "0"]], basket]],
            ["classic/change", [["add"], [["id"]], guest]],
            ["classic/view", [["missing"], [], guest]], view,
            ["classic/search", [[3, "茶🌻", "", None], [4, "x" * 257, "", None],
                                [5, "cam", "", "{"], [6, "camera", "Electronics", json.dumps(basket)]]],
            ["classic/search", []], ["classic/search", [[i, "a", "", None] for i in range(9)]],
            ["classic/search", [[-1, "a", "", None]]],
            ["classic/search", [[i, "a", "", None] for i in range(8)]],
            ["classic/search", [[0, "a", "", None], [1, "bad", "", None], [2, "a", "", None]]]]
requests[3:] = [[i, cmd] for i, cmd in enumerate(requests[3:], 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in requests),
                        capture_output=True, text=True, timeout=30, check=True)
rows = [json.loads(line) for line in result.stdout.splitlines()]
assert len(rows) == len(requests) and rows[:2] == [["error"]] * 2, result.stderr
for i in range(3, len(rows)):
    if rows[i] != ["error"]:
        assert rows[i][0] == requests[i][0]
        rows[i] = rows[i][1]
assert rows[2][0] == 9 and len(rows[2][1]) > 100 and rows[2][-6:] == ["classic/2", "merchant/1", "search/1", "payments/2", "cart/2", "checkout/1"] and rows[3] == "ready"
assert rows[4] == home.rstrip("\n") and rows[5] == [200, "search keeps its release"], result.stderr
assert rows[6:8] == [["error"], ["error"]] and rows[8] == rows[4]
assert rows[9] == rows[10] == [303, "/classic/cart", basket]
assert rows[11] == rows[12] and rows[11][:2] == [303, "/classic/order/1002"]
paid = rows[11][2]
assert paid["rev"] == 2 and paid["cart"] == {} and len(paid["orders"]) == 1
assert rows[13][0] == 409 and rows[14] == ["error"] and rows[15][0] == 404 and rows[16] == rows[5]
assert [r[:2] for r in rows[17]] == [[3, 200], [4, 400], [5, 500], [6, 200]]
assert rows[17][0][1:] == rows[17][3][1:] == rows[5]
assert rows[18:21] == [["error"]] * 3 and rows[21] == [[i, *rows[5]] for i in range(8)]
assert rows[22] == [[0, *rows[5]], [1, 500, "Unable to render search"], [2, *rows[5]]]
# A legal page can exceed the wire budget only after JSON escaping.
wide = setup.copy()
wide[2] = ('(ns classic) (defn render (view data) (if (= (map/get data "q") "wide") '
           '(str pad pad pad pad pad pad pad pad) (if (= (map/get data "q") "long") (str pad pad) "small")))')
wide[3] = {"classic/pad": "\x01" * 100_000}
group = [[2, "a", "", None], [3, "wide", "", None], [4, "b", "", None]]
overflow = [[i, "long", "", None] for i in range(4)]
messages = [wide, [1, ["classic/search", group]], [2, ["classic/search", overflow]]]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
assert json.loads(result.stdout.splitlines()[1]) == [
    1, [[2, 200, "small"], [3, 500, "Search result too large"], [4, 200, "small"]]
], result.stderr
assert json.loads(result.stdout.splitlines()[2]) == [2, None]
print("Renderer handshake, restricted entry points, output parity and replayable Classic transitions passed")

paid_facts = dict(status="complete", payment="paid", amount=3400, usd=True, intent=True)
refund_rows = [dict(status="succeeded", amount=200), dict(status="requires_action", amount=3200)]
cases = [
    ["payment/session", [3400, paid_facts]],
    ["payment/session", [3400, dict(paid_facts, payment="unpaid")]],
    ["payment/session", [3400, dict(paid_facts, status="expired", payment="unpaid", intent=False)]],
    ["payment/session", [0, dict(paid_facts, amount=0, payment="no_payment_required", intent=False)]],
    ["payment/refunds", [3400, dict(rows=refund_rows)]],
    ["payment/refunds", [3400, dict(rows=refund_rows[:1])]],
    ["payment/session", [3399, paid_facts]],
    ["payment/session", [3400, dict(paid_facts, intent=False)]],
    ["payment/session", [3400, dict(paid_facts, payment="no_payment_required")]],
    ["payment/session", [3400, dict(paid_facts, status="expired")]],
    ["payment/refunds", [100, dict(rows=refund_rows)]],
    ["payment/refunds", [3400, dict(rows=[])]],
    ["payment/session", [3400, paid_facts]],
]
messages = [setup] + [[i, cmd] for i, cmd in enumerate(cases, 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
replies = [json.loads(line) for line in result.stdout.splitlines()][1:]
assert replies[:6] == [[1, ["paid", 3400]], [2, ["pending", 0]], [3, ["expired", 0]],
                       [4, ["paid", 0]], [5, ["pending", 200]], [6, ["partial", 200]]]
assert replies[6:12] == [["error"]] * 6 and replies[12:] == [[13, ["paid", 3400]]]
print("Payment decisions, invalid completion rejection and refund accounting passed")

summer = Path("examples/amazon/summer.lisp").read_text()
shop_a = dict(store, id=1)
shop_b = dict(store, id=2, slug="second")
browse = ["merchant/render", [summer, shop_a, "home", [[item], [], ""]]]
quote = ["merchant/quote", [summer, shop_a, [[1999, 2]]]]
draft = summer.replace("Summer sale", "Private preview").replace("discount 15", "discount 20")
# Cover maximum merchant field widths in UTF-8, including every variant.
options = [dict(item["variants"][0], name=str(i) + "茶" * 38) for i in range(12)]
large = [dict(item, id=i, title=str(i) + "花" * 75, variants=options, description="🌻" * 1000) for i in range(1, 201)]
cases = [
    browse, quote,
    ["merchant/preview", [draft, shop_a, {"products": [item]}, 3998, 2]],
    browse, ["merchant/render", [None, shop_b, "home", [[item], [], ""]]],
    ["merchant/quote", [None, shop_b, [[1999, 2]]]],
    ["merchant/render", [draft, shop_a, "home", [[item], [], ""]]],
    ["merchant/quote", [draft, shop_a, [[1999, 2]]]], quote, browse,
    ["merchant/quote", [summer, shop_a, [[-1, 1]]]],
    ["merchant/preview", ['(defcomponent banner (headline) (fs/read "x"))', shop_a, {"products": []}, 0, 1]],
    ["merchant/render", [summer, shop_a, "home", [large, [["page", "13"]], ""]]], browse,
]
messages = [setup] + [[i, cmd] for i, cmd in enumerate(cases, 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c, ensure_ascii=False) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
replies = [json.loads(line) for line in result.stdout.splitlines()][1:]
assert len(replies) == len(cases), result.stderr
for i, reply in enumerate(replies, 1):
    assert reply[0] == i or reply == ["error"]
assert replies[10:12] == [["error"], ["error"]]
assert all(reply != ["error"] for i, reply in enumerate(replies) if i not in (10, 11)), result.stderr
pages = [r[-1] for r in replies]
assert pages[0] == pages[3] == pages[9] == pages[13] and "Summer sale" in pages[0]
assert pages[1] == pages[8] == [3400, 598, 0, [1700]]
assert pages[2][1:] == [20, True] and "Private preview" in pages[2][0]["banner_html"]
assert "Summer sale" not in pages[4] and pages[5] == [3998, 0, 500, [1999]]
assert "Private preview" in pages[6] and pages[7] == [3200, 798, 0, [1600]]
assert "200花" in pages[12] and "192花" not in pages[12]
print("Merchant design isolation, maximum catalog, draft validation, per-unit pricing and restore passed")

full = [[i, 1] for i in range(1, 51)]
changes = [
    ["cart/add", [[], [[3, 2]]]],
    ["cart/edit", [[[3, 2], [4, 6]], [[3, 0], [4, 7], [5, 1]]]],
    ["cart/paid", [[[1, 5], [2, 7]], [[1, 3], [2, 8]]]],
    ["cart/add", [full, [[51, 1]]]],
    ["cart/edit", [[[1, 1]], [[1, 1], [1, 2]]]],
    ["cart/add", [[], [[3, "1"]]]],
    ["cart/paid", [[], [[3, 0]]]],
    ["cart/edit", [[], [[1, 1, 2]]]],
    ["cart/add", [full, [[1, 99]]]],
]
messages = [setup] + [[i, cmd] for i, cmd in enumerate(changes, 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
replies = [json.loads(line) for line in result.stdout.splitlines()][1:]
assert replies[:3] == [[1, [[3, 2]]], [2, [[4, 7]]], [3, [[1, 2]]]], result.stderr
assert replies[3:-1] == [["error"]] * 5 and replies[-1] == [9, [[1, 99]] + full[1:]]
print("Native cart add, quantity edits, receipt deduction, row limits and rejection recovery passed")

def checkout(rows, expected=None, program=None):
    return ["merchant/checkout", [program, shop_a, rows, expected]]


basket = [[10, 1999, 2, 2]]
unlimited = [[9, 101, 2, None], [2, 200, 1, 5]]
plans = [
    checkout(basket, 3400, summer),
    checkout(unlimited, 902),
    checkout([[10, 1999, 2, 1]], 3400, summer),
    checkout(basket, 3401, summer),
    checkout([[1, 10_000_000, 10, None]]),
    checkout([]),
    checkout(basket * 2), checkout([[1, 25, 1, -1]]), checkout([[1, 25, 0, None]]),
    checkout([[1, 25, 100, None]]), checkout([[i, 101, 1, 1] for i in range(1, 52)]),
    checkout([[1, 25, 1, "unknown"]]), checkout(basket, -1), checkout(basket, "3400"),
    checkout([[2, 1, 1, 0], [3, 1, 1, None]], 502),
    checkout(basket, 3400, summer),
]
messages = [setup] + [[i, cmd] for i, cmd in enumerate(plans, 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
replies = [json.loads(line) for line in result.stdout.splitlines()][1:]
assert replies[:6] == [
    [1, [3400, 598, 0, [1700], ["reserve", [[10, 2]]]]],
    [2, [402, 0, 500, [101, 200], ["reserve", [[9, 0], [2, 1]]]]],
    [3, [3400, 598, 0, [1700], ["short", 10]]],
    [4, [3400, 598, 0, [1700], "changed"]],
    [5, [100_000_000, 0, 0, [10_000_000], "large"]],
    [6, [0, 0, 0, [], "empty"]],
], replies[:6]
assert replies[6:14] == [["error"]] * 8, replies[6:14]
assert replies[14:] == [[15, [2, 0, 500, [1, 1], ["short", 2]]], [16, replies[0][1]]]
print("Checkout stock, unlimited inventory, exact units, stale price and invalid baskets passed")

opening = dict(status="open", payment="unpaid", amount=123, usd=True, intent=False)
proposals = [opening, dict(opening, amount=124), dict(opening, usd=False), dict(opening, intent=True),
             dict(opening, status="expired"), dict(opening, payment="paid"), {}, opening]
messages = [setup] + [[i, ["payment/start", [123, facts]]] for i, facts in enumerate(proposals, 1)]
result = subprocess.run([binary, "renderer"], input="".join(json.dumps(c) + "\n" for c in messages),
                        capture_output=True, text=True, timeout=30, check=True)
replies = [json.loads(line) for line in result.stdout.splitlines()][1:]
assert replies == [[1, ["attach", 123]]] + [["error"]] * 6 + [[8, ["attach", 123]]], replies
print("Mock provider opening status, currency and amount verification passed")
