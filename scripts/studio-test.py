#!/usr/bin/env python3
"""Exercise the packed studio and proxy trust boundary without a tailnet."""
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit

if not __debug__:
    raise RuntimeError("test assertions require Python without -O")

os.chdir(Path(__file__).resolve().parents[1])
exe = (Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "release/lisp-rs").resolve()
host = "store.test-example.ts.net:9443"
owner = "store@example.com"
identity = {"Host": host, "Tailscale-User-Login": owner, "X-Forwarded-Proto": "https"}
origin = "https://" + host


def test(port):
    def request(path, data=None, status=200, headers=None, method=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            h = {**identity, "Origin": origin, "Content-Type": "application/json", **(headers or {})}
            conn.request(method or ("GET" if data is None else "POST"), path,
                         json.dumps(data) if data is not None else None, h)
            res = conn.getresponse()
            assert res.status == status, (path, status, res.status)
            return res.read().decode()
        finally:
            conn.close()

    for header in [{"Tailscale-User-Login": ""}, {"Tailscale-User-Login": "other@example.com"},
                   {"Host": "other.test-example.ts.net"}, {"X-Forwarded-Proto": "http"}]:
        request("/edit", status=403, headers=header)
        request("/_image/journal", 1, 403, headers=header)
    for path in ["/edit", "/_image/journal"]:
        request(path, 1, 403, headers={"Origin": "https://another.ts.net"})
        request(path, 1, 403, headers={"Origin": ""})
        request(path, 1, 415, headers={"Content-Type": "text/plain"})
    request("/products", {}, 403, method="PUT")
    request("/_image/unknown", 1, 403)
    request("/_image/journal", "(set! state nil)", 400)
    assert request("/_image") == "1"
    assert "Store editor" in request("/edit")
    old = json.loads(request("/store"))
    changed = dict(old["details"], name="Tea & <coffee>")
    settings = dict(kind="details", expected=old["details"], next=changed)
    request("/edit", settings)
    request("/edit", settings, 409)
    assert "Tea &amp; &lt;coffee&gt;" in request("/")
    previous = old["products"]["FP-01"]
    item = dict(previous, cents=7201, title="A <print>")
    request("/edit", dict(kind="product", expected=previous), 422)
    request("/edit", dict(kind="product", expected=previous, next=dict(item, art="unknown")), 422)
    request("/edit", dict(kind="product", expected=previous, next=item))
    assert request("/_image/journal", 1) == "2"
    request("/_image/gallery", 1, 409)
    journal = request("/")
    assert "<article>" in journal and "$72.01" in journal and "A &lt;print&gt;" in journal
    assert json.loads(request("/store"))["details"] == changed
    request("/edit", dict(kind="product", expected=previous, next=None), 409)
    request("/edit", dict(kind="product", expected=item, next=None))
    assert request("/_image/gallery", 2) == "3"
    assert "$72.01" not in request("/") and len(json.loads(request("/store"))["products"]) == 5


with tempfile.TemporaryDirectory(dir="/tmp", prefix="studio-") as temp:
    root = Path(temp)
    templates = ["gallery", "journal"]
    for layout in templates:
        (root / (layout + ".lisp")).write_bytes(subprocess.check_output(
            [sys.executable, "examples/studio/pack.py", layout]))
    (root / "tailnet.json").write_text(json.dumps(dict(host=host, login=owner, templates=templates)))
    app = subprocess.Popen([exe, "tailnet", root / "gallery.lisp", root, "0"],
                           stdout=subprocess.PIPE, text=True)
    try:
        url = urlsplit(app.stdout.readline().strip())
        assert url.hostname == "127.0.0.1"
        test(url.port)
        assert json.loads(subprocess.check_output([exe, "probe", root])) == {"version":3, "ready":True}
    finally:
        app.terminate()
        assert app.wait(timeout=10) == 0
    print("Verified owner, host and origin checks, safe edits, stale release handling and both templates.")
