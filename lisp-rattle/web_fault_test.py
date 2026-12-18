"""Build a disposable preview that fails directory sync just after state rename."""
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def build(tmp):
    # Keep injected code out of the native executable and the normal preview.
    src = Path(__file__).resolve().parent
    copy = tmp / "lisp-rattle"
    for name in ("cli/src", "src"):
        shutil.copytree(src / name, copy / name)
    shutil.copyfile(src / "preview.py", copy / "preview.py")
    disk = copy / "cli/src/durable.rt"
    original = disk.read_text()
    before = "fs::rename(STAGE, HEAD)?;\n        self.lock.sync_all()?;"
    assert original.count(before) == 1
    disk.write_text(original.replace(before, '''fs::rename(STAGE, HEAD)?;
        if Path::new("fail-next-directory-sync").exists() {
            return Err(std::io::Error::other("injected directory sync failure").into());
        }
        self.lock.sync_all()?;'''))
    return subprocess.check_output([sys.executable, copy / "preview.py"], text=True).strip()


def exercise(tmp):
    sys.argv = [sys.argv[0], build(tmp)]
    from web_test import control, edit, request, service, source
    root = tmp / "image"
    root.mkdir(mode=0o700)
    seed = tmp / "editor.lisp"
    seed.write_text(source)
    marker = root / "fail-next-directory-sync"
    item = dict(sku="t", title="Tea", cents=300)
    with service(root, seed):
        key = (root / "write.token").read_text()
        marker.touch()
        assert "unconfirmed" in request(root, "POST", "/edit", edit(item), key, status=503)
        marker.unlink()
        control(root, "LISP/1 PROBE", False)
        request(root, "GET", "/products", status=503)
        request(root, "POST", "/edit", edit(None, item), key, status=503)
    with service(root):
        assert control(root, "LISP/1 PROBE") == ["ready", 1]
        assert json.loads(request(root, path="/products")) == {"t": item}
        request(root, "POST", "/edit", edit(item), key, status=409)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires assertions")
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        exercise(Path(tmp))
    print("Injected failure after rename blocked traffic, recovered the edit and rejected a duplicate")
