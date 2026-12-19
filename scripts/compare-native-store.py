#!/usr/bin/env python3
"""Compare a private mock store to an isolated restore of its current release."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import select
import sqlite3
import subprocess as sp
import sys
from urllib.parse import urlsplit

IMAGE = "python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016"
KEYS = ("bazaar.json", "mock-stripe.key", "mock-webhook.secret")
LIMIT = 32 * 1024 * 1024


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def digest(data):
    return sha256(data).hexdigest()


def snapshot(source, origin):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ops/native-bazaar"))
    from export import CONFIG, directory, private

    directory(source)
    require(not os.path.lexists(source / "stripe.key"), "Refusing non-mock credentials")
    config = private(source / CONFIG, (0o600, 0o640, 0o644))
    require(config.stat().st_size <= 65536, "Oversized mock configuration")
    keys = {CONFIG: config.read_text()}
    for name, prefix in zip(KEYS[1:], ("sk_test_mock_", "whsec_mock_")):
        path = private(source / name)
        require(path.stat().st_size == len(prefix) + 64, "Invalid mock credential length")
        keys[name] = path.read_text()
        require(re.fullmatch(prefix + "[a-fA-F0-9]{64}", keys[name]), "Expected mock credentials")
    settings = json.loads(keys[CONFIG])
    origins = {origin}
    if urlsplit(origin).port is None:
        origins.add(origin + ":443")
    require(settings.get("payments") == "mock" and settings.get("public_url", "").removesuffix("/") in origins,
            "Unexpected mock origin or payment mode")
    uri = private(source / "bazaar.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as live, closing(sqlite3.connect(":memory:")) as db:
        live.execute("PRAGMA query_only=ON")
        size = live.execute("PRAGMA page_size").fetchone()[0]

        def progress(status, remaining, pages):
            require(pages * size <= LIMIT, "Snapshot exceeds the 32 MiB rehearsal limit")

        live.backup(db, pages=128, progress=progress)
        require(db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                and not db.execute("PRAGMA foreign_key_check").fetchone(), "Store integrity check failed")
        require(not db.execute("SELECT 1 FROM orders WHERE status='pending' LIMIT 1").fetchone(),
                "Pending mock payments could change on startup. Retry after settlement.")
        version, = db.execute("SELECT version FROM live WHERE id=1").fetchone()
        paths = []
        for slug, handle in db.execute("""SELECT s.slug,p.handle FROM stores s JOIN products p ON p.store=s.id
                                        WHERE s.published=1 AND p.status='active' ORDER BY s.id,p.id LIMIT 201"""):
            require(all(re.fullmatch("[a-z0-9-]+", part) for part in (slug, handle)), "Unexpected store path")
            paths.append(f"/s/{slug}/p/{handle}")
        require(0 < len(paths) <= 200, "Expected 1 to 200 published products")
        return dict(url=origin, version=version, keys=keys, image=base64.b64encode(db.serialize()).decode()), paths


def responses(origin, products, assets):
    def get(path):
        response = sp.check_output(["curl", "-q", "--fail", "--silent", "--show-error", "--noproxy", "*",
                                    "--max-time", "12", "--max-filesize", "8388608",
                                    "--write-out", "%{http_code}", origin + path])
        require(response[-3:] == b"200", f"Expected live HTTP 200 at {path}")
        return response[:-3]

    catalog = json.loads((assets / "classic/catalog.json").read_bytes())
    paths = ["/classic", *products]
    for item in catalog:
        key = item["id"]
        require(re.fullmatch("[a-zA-Z0-9_-]+", key), "Invalid Classic item ID")
        paths.extend([f"/classic/item/{key}", f"/classic/{key}.jpg"])
    for tab in "Auctions Art zShops Tools Garden Books Music Video Electronics Software Toys".split():
        paths.append("/classic/search?dept=" + tab)
    result = {}
    for shop in sorted({p.split("/p/")[0] for p in products}):
        page = get(shop)
        result[shop] = digest(page)
        match = re.search(rb"href='(" + re.escape(shop.encode()) + rb"/theme.css\?v=[0-9a-f]{32})'", page)
        require(match, "No versioned stylesheet")
        path = match[1].decode()
        result[path] = digest(get(path))
        require(path.endswith(result[path][:32]), "Live CSS fingerprint mismatch")
    with ThreadPoolExecutor(4) as pool:
        result.update(zip(paths, pool.map(lambda p: digest(get(p)), paths)))
    return result


def compare_tables():
    with closing(sqlite3.connect("file:store/bazaar.sqlite3?mode=ro", uri=True)) as db:
        db.execute("ATTACH DATABASE 'file:snap?mode=ro' AS prior")
        names = [name for name, in db.execute(
            "SELECT name FROM prior.sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'")]
        for name in names:
            require(re.fullmatch("[a-zA-Z0-9_]+", name), "Invalid table name")
            for a, b in [("main", "prior"), ("prior", "main")]:
                # Group by all columns so duplicate counts matter as well.
                count = len(db.execute(f'SELECT * FROM prior."{name}" LIMIT 0').description)
                cols = ",".join(map(str, range(1, count + 1)))
                query = f'SELECT *,count(*) FROM {{}}."{name}" GROUP BY {cols}'
                require(not db.execute(query.format(a) + " EXCEPT " + query.format(b) + " LIMIT 1").fetchone(),
                        f"Restored table differs in {name}")
        return len(names)


def isolated():
    # Runs only inside the networkless container. Input and generated files
    # stay in memory. The source directory is never mounted into the guest.
    sys.path.insert(0, "/client")
    from fastcgi_client import exchange
    os.umask(0o077)
    os.chdir("/state")
    data = json.load(sys.stdin)
    Path("keys").mkdir()
    for name in KEYS:
        Path("keys", name).write_text(data["keys"][name])
    raw = base64.b64decode(data["image"], validate=True)
    Path("snap").write_bytes(raw)
    version = sp.check_output(["/native", "restore-bazaar", "/assets", "/state/snap", digest(raw),
                               "/state/keys", "/state/store", data["url"]])
    require(int(version) == data["version"], "Unexpected restore version")
    tables = compare_tables()
    with sp.Popen(["/native", "bazaar", "/assets", "/state/store", data["url"]], stdout=sp.PIPE) as proc:
        try:
            require(select.select([proc.stdout], [], [], 15)[0] and proc.stdout.readline().strip() == b"ready",
                    "Native startup failed")
            probe = json.loads(sp.check_output(["/native", "probe", "/state/store"]))
            require(probe == dict(ready=True, version=data["version"]), "Native probe failed")
            for path, expected in data["pages"].items():
                fields = [("REQUEST_METHOD", "GET"), ("REQUEST_URI", path),
                          ("HTTP_ORIGIN", data["url"]), ("CONTENT_LENGTH", "0")]
                headers, body = exchange(Path("store"), "classic.sock", fields, b"")
                require(headers["Status"].split()[0] == "200" and digest(body) == expected,
                        f"Native response differs at {path}")
            require(compare_tables() == tables, "Restored table count changed")
            print(f"Release {int(version)} matched {tables} source tables and {len(data['pages'])} public responses")
        finally:
            proc.kill()
            proc.wait(timeout=8)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("source", type=Path)
    parser.add_argument("origin")
    args = parser.parse_args()
    require(hasattr(sqlite3.Connection, "serialize"), "Use Python 3.11+ with SQLite serialization support")
    base = Path(__file__).resolve().parents[1]
    binary = args.binary.resolve(strict=True)
    require(digest(binary.read_bytes()) == args.sha256, "Native binary digest mismatch")
    require(re.fullmatch(r"https://[a-z0-9.-]+\.ts\.net(:[0-9]+)?", args.origin)
            and urlsplit(args.origin).hostname, "Expected a private Tailscale HTTPS origin")
    ep = sp.check_output(["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"], text=True).strip()
    require(ep.startswith("unix:///") and Path(ep[7:]).is_socket(), "Local Docker socket required")
    uid, gid = os.getuid(), os.getgid()
    require(uid and gid, "Expected an unprivileged account")
    data, products = snapshot(args.source.absolute(), args.origin)
    assets = base / "examples/amazon"
    data["pages"] = responses(args.origin, products, assets)
    cmd = ["docker", "--host", ep, "run", "--rm", "--init", "--network", "none", "--pull", "never",
           "--read-only", "--platform", "linux/amd64", "--log-driver", "none", "--cap-drop", "ALL",
           "--security-opt", "no-new-privileges", "--memory", "1g", "--memory-swap", "1g", "--ulimit", "core=0",
           "--user", f"{uid}:{gid}", "--tmpfs", f"/state:rw,noexec,nosuid,nodev,size=128m,mode=0700,uid={uid},gid={gid}",
           "-v", f"{binary}:/native:ro", "-v", f"{assets}:/assets:ro",
           "-v", f"{base}/lisp-rattle/fastcgi_client.py:/client/fastcgi_client.py:ro",
           "-v", f"{Path(__file__).resolve()}:/check.py:ro", "-i", IMAGE, "python3", "-IB", "/check.py", "--isolated"]
    sp.run(cmd, input=json.dumps(data).encode(), check=True, timeout=120)


if __name__ == "__main__":
    if sys.argv[1:] == ["--isolated"] and Path(__file__).resolve() == Path("/check.py"):
        isolated()
    else:
        main()
