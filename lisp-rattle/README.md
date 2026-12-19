# lisp-rattle

An in-progress port of the Lisp engine and storefront to [Rattle](https://github.com/anthropics/rattle). Most modules use its [Rust dialect](https://github.com/anthropics/rattle/blob/3237c1496bb7566637d2bacf51c67d8c984d4e56/rattle/tests/dialect/README.md). The reader, compiler, VM, work accounting and JSON parser use [a plain Rattle function with a contract](src/budget.rt). It specifies when a debit fails and how much allowance remains after success.

## Run the portable preview

From the repository root with Python 3 and Rust 1.94 or later on macOS or Linux, run

```sh
export PATH="$HOME/.cargo/bin:$PATH"
python3 lisp-rattle/preview.py --test
bin=target/lisp-rattle-preview/lisp-rattle-preview
echo '(defn twice (x) (+ x x)) (twice 21)' | "$bin" -
"$bin" offer examples/amazon/summer.lisp 3000 1
```

The preview uses rustc on a temporary copy with dialect and proof annotations removed. It has no Cargo dependencies. It exercises the executable body of the resource check. Only the native toolchain can check the contract.

With no argument the CLI starts the REPL. For a local live-reload demo, start the server in one terminal and use the printed socket path in another. Open the HTTP URL before and after sending an update. The visit count survives.

```sh
dir=$(mktemp -d)
echo "$dir/control"
"$bin" serve tests/fixtures/counter.lisp "$dir/control"
```

```sh
bin=target/lisp-rattle-preview/lisp-rattle-preview
"$bin" send "$socket" < tests/fixtures/reload.lisp
"$bin" metrics "$socket"
```

Set `socket` to the path printed in the first terminal. The server listens on loopback. Anyone with access to the owner socket can execute Lisp. Use a fresh private directory and trusted code. Remove the socket and directory after stopping the process.

## Application and commerce

`app FILE` reads one JSON array per line from stdin. Each response gives the HTTP status, MIME type and body string. A reload takes the complete new source text. Failed checks keep the previous code and state live. The session keeps the previous 32 source versions in memory. It accepts versioned owner commands such as `["control","LISP/1 ROLLBACK 2 1"]`. Reverting code creates a new version and leaves current data intact. Exiting loses the session.

```sh
"$bin" app tests/fixtures/shop.lisp <<'END'
["PUT","/products",{"sku":"m1","title":"Mug","cents":305}]
["GET","/",null]
["GET","/products",null]
END
```

### Durable applications and the owner socket

Use a dedicated private directory on a local filesystem with working file locks,
atomic rename, hard links, file sync and directory sync. Keep the parent path
and all its contents under one trusted operator. Every client that can access
the socket can publish code and modify data. Keep it private.

```sh
bin=lisp-rattle/bazel-bin/cli/lisp_rattle_cli
dir=$(mktemp -d)
"$bin" app-server tests/fixtures/shop.lisp "$dir" &
owner=$!
socket="$dir/owner.sock"
for attempt in $(seq 1 100); do
    [ -S "$socket" ] && break
    sleep 0.05
done
echo 'LISP/1 PROBE' | "$bin" send "$socket"
echo '["PUT","/products",{"sku":"m1","title":"Mug","cents":305}]' | "$bin" send "$socket"
python3 - <<'PY' | "$bin" send "$socket"
import json, pathlib
code = "".join(pathlib.Path("examples", f).read_text() for f in ("shop.lisp", "shop-feature.lisp"))
print(json.dumps(["control", "LISP/1 PUBLISH 1\n" + code]))
PY
echo '["GET","/",null]' | "$bin" send "$socket"
backup=$(echo '["control","LISP/1 SNAPSHOT first"]' | "$bin" send "$socket")
trusted_digest=$(printf '%s' "$backup" | python3 -c 'import json,sys; print(json.load(sys.stdin)[2])')
printf '%s\n' "$backup"
echo '["control","LISP/1 ROLLBACK 2 1"]' | "$bin" send "$socket"
"$bin" metrics "$socket"
kill "$owner"
wait "$owner" || true
```

Use `app-server - "$dir"` to restart. The lock permits one process per image.
A new owner replaces the reserved stale socket only after acquiring that lock.
The same image works with `app tests/fixtures/shop.lisp "$dir"` to initialize a
fresh directory and `app - "$dir"` to reopen it over stdin. Choose one
transport at a time. The CLI reserves the process working directory for storage.

An owner serves one command per connection in order of acceptance. Send one
JSON array of at most 1 MiB, then close the write side. Raw `LISP/1 STATUS`
reports the current version. `LISP/1 PROBE` additionally verifies both records,
runs the application check and syncs a temporary write. Each read and reply
has a three-second I/O deadline. The socket requires an expected version for
publication and rollback. A lost reply can follow a successful commit. Reopen
an uncertain image and inspect the version **and** application data before
deciding whether to retry. There is no automatic replay or general deduplication.

The snapshot reply contains a filename and lowercase SHA-256 digest. Record
the digest independently at creation time. A restore runs trusted Lisp from
the snapshot. Provide the original digest and a private, owner-readable
regular file in trusted storage. Restore verifies the same bytes it decodes.

```sh
copy=$(mktemp -d)
"$bin" restore "$dir/snapshot-first.image" "$trusted_digest" "$copy"
echo '["GET","/products",null]' | "$bin" app - "$copy"
```

Use a fresh empty directory for every initialization and restore. If the
first write was interrupted, preserve the directory and try reopening with
`-`. If no head committed, initialize or restore into a different empty
directory. Never guess which source bank was current. A valid head with
damaged records requires a known-good backup. Keep backups and trusted
digests separately. This single-machine format (`LISP-IMAGE-2`) rejects
the earlier experimental CRC format. Bazaar has its own SQLite backup and
restore procedures. The formats are independent.

### Serve the editor over HTTPS

On Linux, use a native CLI built below and a trusted Caddy 2 process running
as the same dedicated user. Use absolute paths for a loopback certificate
and key valid for the host. In the repository root, with `STORE_CERT` and
`STORE_KEY` already set, start a fresh private shop.

```sh
bin=lisp-rattle/bazel-bin/cli/lisp_rattle_cli
export STORE_CERT STORE_KEY STORE_HOST=localhost STORE_PORT=8443
work=$(mktemp -d)
dir="$work/image"
mkdir -m 700 "$dir"
export STORE_SOCKET="$dir/web.sock"
python3 tests/fixtures/editor/pack.py > "$work/editor.lisp"
"$bin" web "$work/editor.lisp" "$dir" &
owner=$!
while [ ! -S "$dir/owner.sock" ] || [ ! -S "$STORE_SOCKET" ]; do
    kill -0 "$owner" || break
    sleep 0.05
done
echo 'LISP/1 PROBE' | "$bin" send "$dir/owner.sock" &&
caddy run --adapter caddyfile --config ops/Caddyfile.rattle
```

Open `https://localhost:8443/edit`. Supply the contents of the private
`write.token` file in the key field. The browser sends this key on writes.
Keep both Unix sockets and the key inside the private directory. Caddy and
every process with access to the owner socket are fully trusted. The
[loopback configuration](../ops/Caddyfile.rattle) exposes six GET paths
and only POST to `/edit`. The [FastCGI transport](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy#the-fastcgi-transport)
connects to `web.sock`. Never proxy `owner.sock`.

Restart with `"$bin" web - "$dir"`. The operator can publish the output of
`python3 tests/fixtures/editor/pack.py --feature` through the versioned owner
protocol above. Rollback keeps the current catalog. A restored image receives
a new write key. To rotate a key, stop the owner, remove the old key in
trusted storage and restart. A changed or missing key blocks writes until
the owner reopens the image.

Use `LISP/1 PROBE` for readiness and `"$bin" metrics "$dir/owner.sock"`
for counters. The probe checks the application, committed records, socket
identities, credentials and capacity to stage the current state. A larger
edit can still exhaust space. GET /health checks the running application.
After an uncertain commit, reopen the image and read back state before
retrying. An unconfirmed browser save disables further saves and deletes
until the catalog refreshes successfully.

The [responder](cli/src/fastcgi.rt) handles one request per connection.
It accepts up to 64 KiB of parameters, a 4,096-byte URI and 128 KiB of
body. Send JSON writes with a definite content length. Request and reply
I/O each have a three-second deadline. Waiting jobs expire after three
seconds. These limits cannot interrupt a stuck filesystem call.

For a disposable test, use the digest recorded by the native builder.
The wrapper runs Caddy and the Linux executable in network-disabled Docker
containers. It needs the pinned Caddy and Debian Rust images. Add
`--browser` with Playwright available to Node and optionally set
`CHROME_PATH`. Run the load test directly on Linux from the repository root.

```sh
scripts/verify-native-web.sh "$bin" "$digest" --browser
python3 -B lisp-rattle/web_load.py "$bin"
```

### Commerce commands

`catalog MERCHANT` accepts a JSON object containing a store, up to 200 products, optional query fields and saved product IDs on stdin. It applies the merchant program, ranks featured items, paginates and adds captions. Pipe its result to the theme renderer.

```sh
"$bin" catalog examples/amazon/summer.lisp < catalog.json | "$bin" render examples/amazon/theme.lisp home
```

`render THEME VIEW` takes an object with `store` and `data` on stdin. It runs the release check and prints rendered HTML. `orders FILE` takes an object with `store` and `orders`. `offer FILE CENTS UNITS` evaluates a restricted merchant promotion. [The executable examples](session_test.py) cover all of these commands and reload a running shop.

The [Cargo adapter](../crates/lisp/src/lib.rs) compiles the shared modules with rustc and uses `checked_sub` for the contracted debit. Cargo also builds the existing operational host. The paired deployment uses that host for storage, authentication, recovery, networking and payment transport. [Native mock Bazaar](#native-mock-bazaar) has a separate single-writer implementation with SQLite and local payment simulation. The Rattle CLI does not replace those services. It rejects `LISP_MAX_AS_MIB` because the host memory limiter is unavailable there. Rattle panics abort the process. Keep untrusted workloads isolated and keep using the existing service for Bazaar data.

### Test checkout

Run `"$bin" checkout` with one JSON command per line. `["start", fields]` accepts the ordered payment form pairs produced by `Pending::fields`. Repeated country names are significant. `["view"]`, `["pay", fields]`, `["expire"]` and `["tick"]` act on the current mock session. A tick advances its clock one second from time zero. An accepted command returns the event (or null), session and HTML. A rejected command prints `["error"]` and writes a diagnostic to stderr. Use synthetic data only. [The round trip](session_test.py) includes declined and accepted test numbers. No network, credentials or persistent records are involved.

Bazaar runs these same checkout functions inside its SQLite transaction and request handlers. The private `status` command identifies the shared engine source, host compiler and optional `LISP_BUILD_REVISION` recorded at compile time. A host reporting `rustc` has no Rattle proof verdict.

### Classic shopping demo

Run a single mock shopper in memory with the bundled classic catalog and Lisp templates. Each line supplies the method, path and text fields. A response contains a status and either HTML, a redirect path or an error. This command renders pages and links to assets. The Cargo HTTP host serves the image and CSS bytes and persists sessions.

```sh
"$bin" classic examples/amazon/classic <<'END'
["GET","/classic/search",{"dept":"Electronics"}]
["POST","/classic/add",{"id":"hearts"}]
["POST","/classic/place",{"revision":"1"}]
["GET","/classic/order/1002",{}]
END
```

## Build and check with Rattle

Use a disposable **x86-64 Linux environment with AVX2**, Bash 4.4+, GNU utilities, gcc, rustup, Python 3 and Bazelisk as `bazel`. The [upstream bootstrap guide](https://github.com/anthropics/rattle/blob/3237c1496bb7566637d2bacf51c67d8c984d4e56/rattle/README.md#building-from-source) recommends 32 GiB and estimates four to six hours on 12 cores. Start with a clean `target/rt-lab`. The source script verifies the upstream archive checksum on download and preserves any existing source directory. Cargo clean removes this directory.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
./lisp-rattle/source.sh
(cd target/rt-lab/upstream/antt && rustup target add x86_64-unknown-linux-musl)
(cd target/rt-lab/upstream/rattle && ./bootstrap.sh)
./lisp-rattle/native.sh
```

The native gate builds the CLI with proofs enabled, runs the Rattle tests and feeds the resulting binary to the external client tests. It fails if the compiler is absent. The HTTP test client itself is built with rustc. Bazel analysis alone (`--nobuild`) checks dependencies and target definitions only. Do not treat a preview pass or grammar acceptance as a native build or proof.

## Standalone Classic

The `classic_store` target owns the Classic mock exhibit, including the
catalog, product photos, bids, shopping sessions, receipts and live Lisp.
Caddy terminates HTTPS and sends FastCGI to a private socket. This binary
links SQLite through [a small C binding](cli/src/sqlite.rt) and the
Argon2 library through [the account module](cli/src/auth.rt). Its Bazel target explicitly disables proofs. The separate
CLI verdict cannot establish properties of this executable.

After [bootstrapping](#build-and-check-with-rattle) on Linux, run from the
repository root with a fresh directory name for the instance.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo fetch --locked
./lisp-rattle/native-store.sh
store="$PWD/lisp-rattle/bazel-bin/cli/classic_store"
cli="$PWD/lisp-rattle/bazel-bin/cli/lisp_rattle_cli"
dir="$PWD/instance/classic"
mkdir -p instance
"$store" init "$dir"
"$store" serve examples/amazon/classic "$dir" https://classic.test:8443
```

The build script verifies the SHA-256 of the SQLite amalgamation from
`libsqlite3-sys` 0.41.0 before use. You can supply the same file through
`SQLITE_AMALGAMATION` on an offline builder. The ignored copy is
`lisp-rattle/cli/sqlite3.c`. An unexpected file stops the build.
The same build checks the static Argon2 archive from Debian 13 amd64
`libargon2-dev` version `0~20190702+dfsg-4+b2`. Supply its path as
`ARGON2_ARCHIVE` when unpacked outside the system library directory.
Both ignored dependencies must match the digests in `native-store.sh`.
The portable `python3 -B lisp-rattle/preview.py --store --test` uses
development libraries for SQLite and Argon2, including Homebrew Argon2.

Use [the loopback Caddy configuration](../ops/Caddyfile.classic) under the
same user. Set `STORE_SOCKET` to the absolute path of `$dir/classic.sock`,
`STORE_HOST=classic.test`, `STORE_PORT=8443`, and `STORE_CERT` and
`STORE_KEY` to the TLS certificate and key paths. The browser's origin
must exactly match the final argument to `serve`. The only supported
cleartext origin is an explicit port on 127.0.0.1. The [isolated TLS
test](../scripts/verify-native-classic.sh) takes the binary path and its
expected SHA-256 and supplies temporary credentials.

### Publish a Classic release

Use the CLI on the same machine with the same `cli` and `dir` variables.
Only a trusted operator may access `classic-control.sock`. Keep this socket
out of the proxy configuration. On first serve, the store seeds release 1
from `store.lisp`. Thereafter SQLite selects the source on restart.

```sh
control="$dir/classic-control.sock"
printf 'status' | "$cli" send "$control"
{ printf 'publish 1\n'; cat examples/amazon/classic/store.lisp; } | "$cli" send "$control"
printf 'rollback 2' | "$cli" send "$control"
```

The numbers are the expected current version. A stale publisher fails.
Rollback publishes the previous source as a new version. Up to 33 versions
remain available in the database. Check status after a lost response before
retrying a write. Publication replaces the Lisp source only. Static fragments,
CSS, photos and the fixed catalog are operator-supplied assets loaded at
startup. Changing the catalog requires a cart migration.

### Check interoperability

Set `LISP_RATTLE_HOST` to a compatible Cargo-built executable before
running `native-store.sh` to exercise both hosts in sequence. The fixture
creates its own mock data. The `serve` command can serve Classic from an
offline, private Bazaar v3 directory with its original `bazaar.sqlite3`.
It takes the exclusive `owner.lock` and refuses pending orders or refund
synchronization. Use a disposable copy for rehearsals. This mode leaves
Bazaar's release tables alone and has no Classic control socket. Merchant
pages, administrative tools, webhooks and reconciliation require the
Bazaar host. Never run both owners against the same data simultaneously.

## Native mock Bazaar

For container supervision, loopback routing, automatic restarts, recovery
drills and the 48-hour test, see [the operator guide](../ops/native-bazaar/README.md).

The native binary handles merchant signup, login, sessions, inventory,
settings, live design previews, publishing, history, carts, checkout,
fulfillment and full mock refunds. It also serves the Classic exhibit.
All payments are simulated. For a new private instance, use a directory
that does not exist yet.

```sh
store="$PWD/lisp-rattle/bazel-bin/cli/classic_store"
dir="$PWD/instance/merchant"
origin=https://shop.test:8443
mkdir -p instance
"$store" init-bazaar examples/amazon "$dir" "$origin"
"$store" bazaar examples/amazon "$dir" "$origin"
```

Use Caddy with the same origin and `STORE_SOCKET=$dir/classic.sock`.
Open `/signup` to create a store and `/admin/design` to preview and
publish changes while the buyer session stays open. If initialization
is interrupted, preserve the partial directory for inspection. Choose
a fresh path for another initialization. Never initialize over a backup.

To exercise the entire flow without a Cargo executable, run from the
project root with the digest printed by the native build. Browser tests
use Docker, Chrome, OpenSSL and Node with `playwright-core`.

```sh
scripts/verify-native-market.sh "$store" "$sha256" --merchant target/native-shots
python3 -B lisp-rattle/merchant_endurance.py "$store" --seconds 60
```

The browser test pins a disposable loopback certificate key. The
workload alternates promotion releases during payment, checks each
original quote, ships, refunds every second purchase and reopens the
same private store after forced stops. For 48 hours use
`--seconds 172800 --interval 300 --restart-every 12`. Require the final
`pass` event and a zero exit code.

For an isolated rehearsal on Linux with a compatible Cargo host and the
native toolchain, run from the repository root.

```sh
cargo build --locked --release
export LISP_RATTLE_HOST="$PWD/target/release/lisp-rs"
./lisp-rattle/native-store.sh
store="$PWD/lisp-rattle/bazel-bin/cli/classic_store"
python3 -B lisp-rattle/market_test.py "$store" "$LISP_RATTLE_HOST" --endurance 60
```

The test creates its own shops and sends mock orders in both directions
across forced stops. The optional duration in seconds adds an idle expiry
check and a continuous workload. Require exit code zero after reopening
the last receipt with the Cargo host. Expect three injected statement
failures during the rollback tests. For browser coverage install Chrome
and make `playwright-core` available to Node, then run
`scripts/verify-native-market.sh "$store" "$sha256"` with the digest from
the native build. This shorter buyer test uses a Cargo-seeded fixture. The separate
`scripts/verify-native-classic.sh` checks certificate and hostname trust.

To open an existing **test copy**, use
`"$store" bazaar examples/amazon "$copy" "$origin"`. Use a canonical
origin matching the configured mock URL, such as
`https://shop.test:8443`. Use the [Caddy configuration](../ops/Caddyfile.classic)
with `STORE_SOCKET` pointing to the absolute path of `$copy/classic.sock`.
Keep the original mock key, webhook secret and database together in the
private directory. Never open a live database with a second host. Take
a consistent offline backup first. Startup can release expired inventory.
To switch back, stop the native owner completely and run
`"$LISP_RATTLE_HOST" bazaar - "$copy" "$port"` with the same configuration.
Use the reconciler in that host if native startup refuses pending work.

### Operate a native mock store

Use the same account as the service. Keep the 0700 instance directory
and its parents under trusted control. The 0600 `control.sock` accepts
LISP/1 commands. Only expose the separate FastCGI socket to Caddy.
The examples below assume the new instance above is on release 1.

```sh
"$store" probe "$dir"
"$store" status "$dir"
"$store" metrics "$dir"
"$store" publish "$dir" 1 examples/amazon/theme.lisp
"$store" rollback "$dir" 2 1
"$store" snapshot "$dir" before-change
```

Use the actual version returned by `status` as the first version argument.
Publication checks the stylesheet, release check, catalog options and
design API. A rollback rechecks the chosen source against current data.
Keep the last 32 versions in mind when choosing a target. A disconnected
client can miss a successful commit. Check status before retrying.
Snapshots never replace existing files. If a digest is lost, create a
new snapshot with a fresh label. Protect the snapshot like customer data.

For scheduled exports use a separate private backup volume and a
node-exporter textfile directory. Use absolute paths. The backup job
restores a temporary copy inside the private instance before publishing
its receipt. Allow space for the live store, WAL growth and an extra database copy
on the instance volume. The export removes its local snapshot before
creating the verification copy. A crash or lost reply can leave a
`snapshot-export-*.sqlite3` file. Inspect it after the job has stopped,
keep it private and confirm a newer verified backup before cleanup.
Never rely on an archive without a complete receipt and separately
trusted digest. Monitor errors replace the readiness gauge with zero.

```sh
export LISP_BIN="$store"
python3 ops/maintain.py monitor "$dir" "$collector"
python3 ops/maintain.py bazaar-backup "$dir" "$collector" "$archives" \
  --assets "$PWD/examples/amazon" --origin "$origin"
```

Keep the returned SHA-256 in a separate trusted log. Preserve the
approved asset bundle and copies of `bazaar.json`, `mock-stripe.key`
and `mock-webhook.secret` in a separate private recovery directory.
Both secrets require mode 0600. The nonsecret config can also use
0640 or 0644. The archive alone cannot recover the mock origin binding.
Test restore with an unused destination under a trusted parent.

```sh
"$store" restore-bazaar examples/amazon "$archive" "$trusted_sha256" \
  "$credentials_dir" "$new_dir" "$origin"
```

Compare the printed release with the receipt. Preserve incomplete
directories after errors and retry with a new path. Stop the old writer
before routing any traffic to the restored instance. A rehearsal copy
must stay isolated. Recovery restores point-in-time data and can lose
writes accepted after the snapshot. Verify receipts and inventory before
reopening. To exercise these commands on disposable data, run

```sh
python3 -B lisp-rattle/ops_test.py "$store"
python3 -B lisp-rattle/merchant_endurance.py "$store" --operations --seconds 60
```

## Parser checks on other architectures

The upstream AnTT syntax grammar can run independently of the Rattle backend. After running `source.sh`, use

```sh
(cd target/rt-lab/upstream/antt && cargo build --locked --release --package antt)
python3 -m venv target/rt-lab/syntax-venv
target/rt-lab/syntax-venv/bin/pip install tree-sitter==0.27.0 tree-sitter-rust==0.24.2
target/rt-lab/syntax-venv/bin/python lisp-rattle/grammar.py
```

Tree-sitter locates function boundaries. AnTT receives the original bytes for the module and each located function body. This check excludes macro expansion, resolution, type and borrow checking, code generation and proofs.

## Rendering in the durable store

Build the host with `cargo build --release --locked` at the repository root.
Run this integration gate on the Linux builder before selecting the renderer.

```sh
LISP_RATTLE_HOST="$PWD/target/release/lisp-rs" ./lisp-rattle/native.sh
```

Set `LISP_RATTLE_RENDERER` to the absolute path of the verified
`lisp-rattle/bazel-bin/cli/lisp_rattle_cli` when starting Bazaar. Leave it
unset for embedded rendering. Use a trusted, immutable local executable.
The worker runs as the store owner, so a separate process provides crash
containment but no privilege isolation. It receives theme code, assets and
page data over a private socket pair, including the data needed to display
orders. It receives no inherited environment or database credentials.

Each release loads its catalog once. The host requires matching
`classic/2`, `merchant/1`, `search/1`, `payments/2`, `cart/2` and `checkout/1` capabilities,
stylesheet and theme options before switching.
Deploy the host and worker as a pair. Earlier workers fail the handshake.

For Classic, the worker takes path segments, ordered fields and one visitor's
current state. It computes the page or a proposed update, including bids,
wishlists and mock orders. The host binds each response to a sequence
number and checks proposed writes against the same pure transition compiled
by rustc. Both the full next session and destination must match before a
single commit. Malformed replies retire the worker. A disconnect can retry a pure computation
with the original inputs. A failed restart fails the request. The host owns
cookies, expiry, persistence, authentication and merchant payment processing.

For uncached Classic keyword searches, a bounded queue drains up to eight
waiting reads without a timer. Each slot carries its own first query and
department fields and unexpired session. The host checks the sequence,
count and ordered slots before delivering any page. Large groups split to
fit the frame budget. Invalid sessions and theme errors fail only their
own slot. Writes never enter this queue. `search_requests` and
`search_batches` count decoded results and their completed groups.

`status` reports the process ID, executable SHA-256, renders and restarts.
`classic_views` counts successful uncached pages and `classic_changes` counts
accepted change responses, including no-op redirects. They reset when a
release is installed and do not count durable orders.
For merchant stores, the native worker filters and ranks products, paginates,
runs merchant components and renders the page. The host sends the current
source on each calculation. The worker caches up to 16 programs by store ID
and exact source. Private drafts never enter that cache. Design previews
and checkout require agreement with the host's independent execution of
the shared functions. A quote includes subtotal, savings, shipping and each
discounted unit price. Disagreement fails before reservation. Shared logic
bugs can still affect both executions.

Merchant cart additions, form edits, pending-checkout reductions and paid
receipt deductions use [shared transitions](src/cart.rt). The native
worker receives only sorted pairs of variant IDs and quantities. For each
operation the host requires an exact match on the resulting rows before
committing. The same transaction covers every changed line, the pending
deductions and any change in payment status. A bad worker response retires
that process. Payment events remain retryable. `cart_checks` counts matched
calculations, including unchanged results. A single transaction may perform
multiple checks. Readiness probes cover all four actions separately and
leave that counter unchanged.

The `merchant/checkout` command receives the merchant design, store,
inventory rows (variant, price, units, nullable stock) and expected total.
The worker recalculates discounted prices and shipping. It proposes an
exact reservation per variant, or reports the reason to refuse. Unlimited
stock reserves zero. A mismatch aborts the transaction before any order
or stock change. `checkout_checks` counts matching plans including refusals.
Those checks also count toward `merchant_checks`. Readiness tries both a
reservation and a shortage without incrementing shopper counters.

Existing databases keep their published theme across binary upgrades.
Publish [the updated theme](../examples/amazon/theme.lisp) to include a
basket review field on checkout. Test publication, restart and rollback
on a disposable mock store copy with a published product first.

```sh
python3 scripts/check-bazaar-upgrade.py "$store" --binary "$host" \
    --renderer "$launcher" --checkout-theme examples/amazon/theme.lisp
```

A changed basket returns 409 with a fresh summary. Empty and total-only
legacy POSTs remain supported and cannot detect equal-total substitutions.
The review digest detects changes for the shipped form. Authorization still
depends on the cart cookie and origin check. The server always recomputes
the order from stored data. Invalid, duplicate or unsupported submissions
fail before reservation. Existing-product edits need the current revision
including variant stock. Refresh a form opened before the upgrade.

Adding more units of an existing variant works at the 50-line limit.
The maximum quantity per line is 99. Invalid quantities or ambiguous
duplicate controls reject the entire form with HTTP 422. Zero in an
edit removes that line. A remove button takes precedence over its valid
quantity field.

The additive `cart_deductions` table tracks original units that remain in
a pending checkout after a cart reduction. Re-adding units cannot increase
the deduction. Payment and expiry clear the tracking rows. The receipt
and reservation quantities remain unchanged. A legacy store can recover
reductions still visible in its cart at startup. If a shopper had already
removed and re-added units before the upgrade, old records cannot distinguish
them. Drain pending checkouts before upgrading or rolling back to an older
host that does not read deductions. Keep a verified snapshot of the previous
store alongside its original host and worker.

For a new local mock checkout the host fingerprints the encoded request in
the reservation transaction. The authenticated mock API asks the image
owner to check the request against that pending order. The `payment/start`
command checks an open, unpaid USD session against its expected total.
The host records the session and attaches it to the order in one SQLite
transaction. `start_checks` counts matching worker decisions, including a
decision followed by a failed database commit. The fixed readiness example
does not increment it.

A shopper who missed the redirect can retry checkout from the same cart
and follow **Resume checkout** while the session remains open. A provider
failure before attachment releases the reservation. If the caller disappears,
the first eligible reconciliation sweep after 30 seconds can release it.
Restart also recovers unclaimed requests. This early release depends on
the local ledger and never applies to an external provider. Drain pending
orders before downgrading to an older host.

Run the interruption and migration fixtures on disposable local data with

```sh
python3 -B lisp-rattle/handoff_test.py "$host" "$LISP_RATTLE_RENDERER"
```

The host authenticates checkout responses, identifies the pending order
and checks that the refund history is complete and belongs to the original
payment. For payment decisions it sends only the expected total, amounts,
status fields and facts about currency and intent validity. The native
worker and host must agree on both the state and the exact amount before
the order can settle, expire or record refund credit. A discrepancy leaves
the event retryable. The `probe` command runs fixed paid and partially
refunded examples through the worker without issuing any payment request.
Only real reconciliations increment `payment_checks`. This counter includes
pending responses and is independent of the number of completed orders.

`merchant_views` counts successful uncached merchant catalog, product and
cart pages. `merchant_checks` counts matching quotes, checkout plans and draft calculations.
Match the hash with the binary produced by the native gate. A process ID
alone cannot distinguish the portable preview from a native build.

### Local Linux worker on a different host architecture

With a trusted local Docker engine that runs Linux amd64 and an existing
amd64 image containing `/bin/sh` and `sha256sum`, generate a private
launcher. Use the SHA-256 of the CLI from the trusted native build. Keep
its binary and launcher at fixed paths in an owner-controlled directory.

```sh
python3 scripts/local-renderer.py "$cli" "$digest" "$launcher" --image "$local_image"
python3 lisp-rattle/renderer_test.py target/release/lisp-rs "$launcher"
python3 scripts/bazaar-endurance.py --renderer "$launcher"
```

The launcher pins the local image ID, never pulls, and checks the mounted
executable inside each container. It mounts only that executable read-only.
The container has no network, a read-only root, no Linux capabilities, one
CPU and 512 MiB of memory. The worker must be executable by UID 65534.
The host and Docker engine remain trusted. Verify the container can start
within the host's three-second handshake deadline. Docker availability
becomes a store dependency. Test forced shutdown and confirm containers
exit on lost stdin before enabling this mode.

With a launcher, the PID, hash and RSS observed by the host refer to the
launcher or Docker client. Check container memory separately. Run the
tests with the exact binary that will serve the store. A portable build
can exercise emulation and isolation but cannot verify native compilation.
