"""Package a complete, standalone print store image for the private demo."""
import argparse
import json
from pathlib import Path

root = Path(__file__).resolve().parent
parser = argparse.ArgumentParser()
parser.add_argument("layout", choices=["gallery", "journal"])
args = parser.parse_args()
items = [
    ("sun", "Last light", 4800, "Layers of red rock at sunset in the high desert."),
    ("wave", "Blue hour", 5200, "A white moon and a rising tide, printed in three blues."),
    ("pear", "Market day", 3800, "A ripe pear from the Saturday market, in late summer."),
    ("green", "The long way", 4800, "A ribbon of road winding through the hills."),
    ("arch", "Portico", 5600, "Sunlight falling across the steps of a coastal courtyard."),
    ("bloom", "Wildflower", 4200, "A single stem against a clear spring sky."),
]
products = {}
for i, (art, title, cents, description) in enumerate(items, 1):
    sku = f"FP-0{i}"
    products[sku] = dict(sku=sku, title=title, art=art, cents=cents, description=description)
initial = {"details": {"name": "Fieldwork Press", "headline": "Prints for your walls.",
                       "intro": "A collection of small edition prints inspired by landscapes, objects and everyday rituals."},
           "products": products}


def read(name):
    return (root / name).read_text(encoding="utf-8")


def literal(value):
    return json.dumps(value, ensure_ascii=False)


print(f"(defonce state (json/parse {literal(literal(initial))}))")
print(f"(def layout {literal(args.layout)})")
for name, file in [("sprites", "prints.svg"), ("css", "store.css"), ("editor", "index.html"), ("js", "editor.js")]:
    print(f"(def {name} {literal(read(file))})")
print(read("store.lisp"))
print(read(args.layout + ".lisp"))
