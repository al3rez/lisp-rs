"""Check files and braced function bodies with upstream Rattle's AnTT grammar.

Tree-sitter locates bodies because Grammar.file only parses their boundaries.
This is a parser test, separate from the compiler's type checker and proofs.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from tree_sitter import Language, Parser
import tree_sitter_rust

BASE = Path(__file__).resolve().parent
UPSTREAM = Path(os.environ.get("RATTLE_ROOT", BASE.parent / "target/rt-lab/upstream")).resolve()
ANTT = os.environ.get("ANTT", UPSTREAM / "antt/target/release/antt")
SYNTAX = UPSTREAM / "rattle/reference/mounts/syntax"
PARSER = Parser(Language(tree_sitter_rust.language()))
PREAMBLE = """
from Prim.Native.Nat use ℕ
from Rattle.syntax.specs.Grammar use file, body
from Rattle.syntax.specs.Input use from_source
from std.List use List, [], ◌∷◌, ◌++◌
from std.Option use some, none
from std.Bool use Bool, true, false
abbrev module_ok : List ℕ → Bool
module_ok source = elim (file source) [ some _ ↦ true | none ↦ false ]
abbrev body_ok : List ℕ → Bool
body_ok source = elim (body (from_source source)) [ some _ ↦ true | none ↦ false ]
"""


def cases(path):
    source = path.read_bytes()
    yield "module_ok", path.name, source
    # Hide contracts only from the Rust position finder. AnTT sees the original.
    view = re.sub(rb"(?m)^ +(?:requires|ensures) \{.*\}$", lambda m: b" " * len(m[0]), source)
    root = PARSER.parse(view).root_node
    if root.has_error:
        raise ValueError(f"Could not locate functions reliably in {path}")
    todo = [root]
    while todo:
        node = todo.pop()
        if node.type == "function_item":
            body = node.child_by_field_name("body")
            yield "body_ok", f"{path.name}:{node.start_point.row + 1}", source[body.start_byte:body.end_byte]
        todo.extend(reversed(node.named_children))


def check(folder, path):
    tests = list(cases(path))
    values = []
    for rule, _, data in tests:
        chunks = ["[ " + ", ".join(map(str, data[i:i + 128])) + " ]" for i in range(0, len(data), 128)]
        values.append(rule + " (" + " ++ ".join(chunks) + ")")
    src = folder / "src/Lib.antt"
    src.write_text(PREAMBLE + "abbrev pub answers : List Bool\nanswers = [ " + ", ".join(values) + " ]\n")
    output = subprocess.run(
        [ANTT, "nf", "--no-cache", "--whole", "--step-limit", "400000000000",
         "--process-memory", "5GiB", src, "answers"], capture_output=True, text=True,
    )
    answers = output.stdout.strip().split(" ∷ ")
    if output.returncode or len(answers) != len(tests) + 1 or answers[-1] != "[]":
        subprocess.run([ANTT, "check", "--no-cache", src])
        raise RuntimeError(f"{path}: {output.stderr} {output.stdout[:200]}")
    errors = [label for (_, label, _), verdict in zip(tests, answers) if verdict != "true"]
    print(f"{path.name}: {len(tests)-1} bodies", "rejected " + str(errors) if errors else "ok", flush=True)
    return errors


def main():
    config = json.loads((SYNTAX / "antt-project.json").read_text())
    config["name"] = "LispCheck"
    config["mounts"] = {k: str((SYNTAX / p).resolve()) for k, p in config["mounts"].items()}
    paths = list(map(Path, sys.argv[1:])) or sorted([*BASE.glob("src/*.rt"), *BASE.glob("cli/src/*.rt")])
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        (folder / "src").mkdir()
        (folder / "antt-project.json").write_text(json.dumps(config))
        errors = [error for path in paths for error in check(folder, path)]
        return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
