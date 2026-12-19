"""Emit a self-contained Lisp release. The server never needs a static file root."""
import argparse
import json
from pathlib import Path

editor = Path(__file__).resolve().parent
parser = argparse.ArgumentParser()
parser.add_argument("--feature", action="store_true", help="highlight storefront prices")
args = parser.parse_args()
print((editor.parent / "shop.lisp").read_text(encoding="utf-8"))
for key, filename in (("html", "index.html"), ("css", "store.css"), ("js", "editor.js")):
    text = (editor / filename).read_text(encoding="utf-8")
    print(f"(def editor-{key} {json.dumps(text, ensure_ascii=False)})")
print((editor / "editor.lisp").read_text(encoding="utf-8"))
if args.feature:
    print((editor.parent / "shop-feature.lisp").read_text(encoding="utf-8"))
