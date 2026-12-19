"""Execute the portable subset with rustc on machines without a Rattle toolchain.

Only strips the dialect and proof annotations and maps module extensions in
a temporary directory. Never links the Cargo library or invokes lisp-rs.
"""
import argparse
import os
from pathlib import Path
import re
import shutil
import sys
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent
OUT = ROOT.parent / "target/lisp-rattle-preview"


def translate(folder, dest):
    dest.mkdir()
    for src in folder.iterdir():
        if src.suffix != ".rt":
            shutil.copyfile(src, dest / src.name)
            continue
        text = re.sub(r"(?m)^#!\[dialect\((Rust|Rattle)\)\]$|^#\[total\]$|^    ensures \{.*\}$", "", src.read_text())
        (dest / src.with_suffix(".rs").name).write_text(text)


def build(test, store):
    OUT.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        translate(ROOT / "src", work / "engine")
        translate(ROOT / "cli/src", work / "cli")
        compiler = ["rustc", "--edition=2024", "-C", "overflow-checks=yes", "-O", "-Dwarnings"]
        lib = work / "liblisp_rattle.rlib"
        subprocess.run(compiler + ["--crate-name", "lisp_rattle", "--crate-type=lib",
                                   work / "engine/lib.rs", "-o", lib], check=True)
        binary = OUT / "lisp-rattle-preview"
        subprocess.run(compiler + ["--extern", f"lisp_rattle={lib}", work / "cli/main.rs", "-o", binary], check=True)
        if store:
            search = [os.environ.get("ARGON2_ARCHIVE"), "/opt/homebrew/opt/argon2/lib/libargon2.a",
                      "/usr/local/opt/argon2/lib/libargon2.a", "/usr/lib/x86_64-linux-gnu/libargon2.a"]
            archive = next((Path(a).resolve() for a in search if a and Path(a).is_file()), None)
            argon = ["-C", f"link-arg={archive}"] if archive else ["-l", "argon2"]
            standalone = OUT / "classic-store-preview"
            subprocess.run(compiler + ["--extern", f"lisp_rattle={lib}", work / "cli/store.rs",
                                       "-l", "sqlite3", *argon, "-o", standalone], check=True)
            if test:
                for suite in ("store_test.py", "ops_test.py"):
                    subprocess.run([sys.executable, "-B", ROOT / suite, standalone], check=True, cwd=ROOT.parent)
            print(standalone)
        if test:
            project = ROOT.parent / "crates/lisp"
            for name in ("lib", "runtime", "image", "limits", "corpus"):
                args = ([work / "engine/lib.rs"] if name == "lib" else
                        ["--extern", f"lisp_rs={lib}", project / f"tests/{name}.rs"])
                tests = work / name
                subprocess.run(compiler + ["--test", *args, "-o", tests], check=True)
                subprocess.run([tests], cwd=project, check=True)
            subprocess.run([ROOT / "test.sh", binary], check=True)
        print(binary)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test", action="store_true")
    parser.add_argument("--store", action="store_true", help="also link standalone Classic with local SQLite")
    args = parser.parse_args()
    build(args.test, args.store)
