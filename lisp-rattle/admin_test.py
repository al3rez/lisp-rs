"""Merchant acceptance checks on the disposable cross-host market_test fixture."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import re


def hidden(body, key):
    return re.search(rb'name=' + key.encode() + rb' value="?([0-9a-f]{64})', body)[1].decode()


def exercise(native, rust, request, fetch, sql, equal, customer, review):
    account = dict(name="Ceramics & Co", slug="ceramics", email="seller@example.test", password="Ceramics sample 3")
    login = {k: account[k] for k in ("email", "password")}
    new = "/admin/products/new"
    product = "/admin/products/5"
    paths = ["/admin", "/admin/products", product, "/admin/orders", "/admin/settings", "/s/ceramics",
             "/admin/design", "/admin/design.css", "/admin/design?sample=summer", "/"]
    with native():
        assert request("/admin", status=303)[1] == "/login"
        request("/signup", dict(account, password="short"), 422)
        request("/signup", dict(account, slug="other"), 409)
        _, dest, headers = request("/signup", account)
        session = headers["Set-Cookie"].split(";")[0]
        assert session.startswith("bz_session=") and dest == "/admin"
        assert account["password"].encode() not in request("/signup", account, 409)[0]
        request("/login", dict(login, password="incorrect"), 401)
        request("/admin", status=400, visitor=session + "; " + session)

        def admin(path, form=None, status=None):
            return request(path, form, status, visitor=session)

        csrf = hidden(admin("/admin")[0], "csrf")
        item = dict(csrf=csrf, title="Clay Bowl", description="Stoneware", status="active",
                    art="wave", vname="", vprice="14.00", vstock="4")
        admin(new, dict(item, csrf="0" * 64), 403)
        admin(new, list(item.items()) + [("csrf", csrf)], 403)
        admin(new, dict(item, vprice="invalid"), 422)
        admin(new, dict(item, vid="1"), 422)
        assert admin(new, item)[1] == "/admin/products?m=created"
        admin(new, item, 422)
        admin("/admin/products/1", status=404)
        admin("/admin/orders/1", status=404)
        admin("/admin/orders/1/fulfil", dict(csrf=csrf), 404)
        admin("/admin/orders/1/refund", dict(csrf=csrf, confirm=1), 404)
        admin("/admin/settings", dict(csrf=csrf), 409)
        settings = dict(csrf=csrf, revision=hidden(admin("/admin/settings")[0], "revision"), name="Ceramics", headline="Fired by hand", published=1, theme="market",
                        accent="clay", shipping="2.00", free_over="50")
        admin("/admin/settings", dict(settings, theme="invalid"), 422)
        admin("/admin/settings", settings)
        pages = {path: admin(path)[0] for path in paths}
        revision = hidden(pages[product], "revision")
        assert b"Fired by hand" in pages["/s/ceramics"]
        assert b"Speckled Mug" not in pages["/admin/products"]
    assert sql("SELECT count(*) FROM merchants") == 3
    assert sql("SELECT token FROM sessions WHERE merchant=3") == sha256(session.split("=")[1].encode()).hexdigest()
    assert sql("SELECT password FROM merchants WHERE id=3").startswith("$argon2id$v=19$m=19456,t=2,p=1$")
    with rust():
        for path in paths:
            equal(path, pages[path], fetch(path, visitor=session)[0])
        _, second, redirect = fetch("/login", login)
        assert second != session and redirect == "/admin"
        second_csrf = hidden(fetch("/admin", visitor=second)[0], "csrf")
        other = dict(account, email="fourth@example.test", slug="new-merchant")
        fetch("/signup", other)
    with native():
        editor = "/admin/design"
        revision_v0 = hidden(pages[editor], "revision")
        assert b"Summer sale" in pages[editor + "?sample=summer"]
        draft = dict(settings, revision=revision_v0, source="(", action="publish")
        admin(editor, draft, 422)
        from pathlib import Path
        draft.update(source=Path("examples/amazon/summer.lisp").read_text(), headline="New release")
        assert b"Summer sale" in admin(editor, dict(draft, action="preview"), 200)[0]
        assert b"Summer sale" not in request("/s/ceramics")[0]
        with ThreadPoolExecutor(max_workers=4) as pool:
            replies = list(pool.map(lambda _: admin(editor, draft, (303,409)), range(8)))
        assert sum(dest == editor + "?m=published" for _, dest, _ in replies) == 1
        stale = dict(settings, revision=hidden(pages["/admin/settings"], "revision"), shipping="9.00")
        admin("/admin/settings", stale, 409)
        assert b"Summer sale" in request("/s/ceramics")[0]
        published = admin(editor)[0]
        v0 = admin(editor + "?restore=0")[0]
        assert b"Fired by hand" in v0 and b"Summer sale" in request("/s/ceramics")[0]
    with rust():
        equal(editor, published, fetch(editor, visitor=session)[0])
        equal(editor + "?restore=0", v0, fetch(editor + "?restore=0", visitor=session)[0])
    with native():
        draft.update(source=Path("lisp-rattle/src/starter.lisp").read_text(), headline=settings["headline"],
                     revision=hidden(v0, "revision"))
        assert admin(editor, draft)[1] == editor + "?m=published"
        assert b"Summer sale" not in request("/s/ceramics")[0]
        admin(editor, draft, 409)
        other_cookie = request("/login", other)[2]["Set-Cookie"].split(";")[0]
        request(product, status=404, visitor=other_cookie)
        assert second_csrf == hidden(request("/admin", visitor=second)[0], "csrf")
        edit = dict(item, revision=revision, vid="5", vstock="7")
        admin(product, dict(edit, vid="1"), 422)
        admin(product, edit)
        admin(product, edit, 409)
        edit["revision"] = hidden(admin(product)[0], "revision")
        buyer = request("/s/ceramics/cart/add", dict(variant=5, quantity=2), visitor="")[2]["Set-Cookie"].split(";")[0]
        confirm = review(request("/s/ceramics/cart", visitor=buyer)[0])
        assert confirm["total"] == "3000"
        pay = request("/s/ceramics/checkout", confirm, visitor=buyer)[1]
        admin(product, edit, 409)
        current = dict(edit, revision=hidden(admin(product)[0], "revision"))
        for field in ("vid", "vstock", "vprice", "vname"):
            admin(product, {k: v for k, v in current.items() if k != field}, 422)
        rejected = admin(product, {k: v for k, v in current.items() if k != "vstock"}, 422)[0]
        rows = [(k.decode(), v.decode()) for k, v in re.findall(
            rb'<input[^>]*name=(vid|vname|vprice|vstock) [^>]*?value="([^"]*)"', rejected)]
        assert rows[:4] == [("vid", "5"), ("vname", ""), ("vprice", "14.00"), ("vstock", "5")], rows
        retry = [(k, v) for k, v in current.items() if not k.startswith("v")] + rows
        assert admin(product, retry)[1].endswith("?m=saved")
        for bad in ("", "005", "5x", "-1"):
            admin(product, dict(current, vid=bad), 422)
        assert review(request("/s/ceramics/cart", visitor=buyer)[0]) == confirm
        assert hidden(admin(product)[0], "revision") == current["revision"]
        receipt = request(pay, customer, visitor=buyer)[1]
        assert b"Clay Bowl" not in request("/s/ceramics/cart", visitor=buyer)[0]
        assert b"Payment received" in request(receipt)[0]
    assert sql("SELECT stock FROM variants WHERE id=5") == 5
    order = "/admin/orders/" + str(sql("SELECT id FROM orders WHERE store=3"))
    refund = order + "/refund"
    with native():
        admin(order + "/fulfil", dict(tracking="X" * 61, csrf=csrf), 422)
        admin(order + "/fulfil", dict(tracking="Parcel <123>", csrf=csrf))
        admin(order + "/fulfil", dict(tracking="Wrong parcel", csrf=csrf), 409)
        assert b"Parcel &lt;123&gt;" in admin(order)[0]
        request(order, status=404, visitor=other_cookie)
        admin(refund, dict(csrf=csrf, confirm=0))
        assert b"Shipped." in request(receipt)[0]
    sql("CREATE TRIGGER fail BEFORE UPDATE OF refunded_amount ON orders BEGIN SELECT RAISE(ABORT,'fault'); END")
    with native():
        admin(refund, dict(csrf=csrf, confirm=1), 503)
    sql("DROP TRIGGER fail")
    assert sql("SELECT count(*) FROM mock_refunds") == 0
    with native():
        with ThreadPoolExecutor(max_workers=4) as pool:
            dests = list(pool.map(lambda _: admin(refund, dict(csrf=csrf, confirm=1))[1], range(8)))
        assert dests.count(order + "?m=refunded") == 1 and dests.count(order) == 7
        after = admin(order)[0]
        assert b"refunded" in request(receipt)[0]
        admin("/logout", dict(csrf="x"), 403)
        admin("/admin")
        assert admin("/logout", dict(csrf=csrf))[1] == "/login"
        assert admin("/admin", status=303)[1] == "/login"
        for _ in range(8):
            request("/login", dict(login, password="incorrect"), 401)
        request("/login", login, 429)
    assert sql("SELECT count(*) FROM mock_refunds") == 1
    assert sql("SELECT refunded_amount FROM orders WHERE store=3") == 3000
    assert sql("SELECT count(*) FROM orders WHERE store=1 AND status='refunded'") == 0
    assert sql("PRAGMA integrity_check") == "ok" and sql("PRAGMA foreign_key_check") is None
    with rust():
        equal(order, after.replace(csrf.encode(), second_csrf.encode()), fetch(order, visitor=second)[0])
        assert b"refunded" in fetch(receipt)[0]
    sql("UPDATE sessions SET expires=0")
    with native():
        assert request("/admin", status=303, visitor=second)[1] == "/login"
        for _ in range(60):
            request("/signup", {}, 422)
        request("/signup", account, 429)
    print("Merchant sessions, Argon2, limits, tenant isolation, stock revisions, shipping and 8-way refund replay passed")
