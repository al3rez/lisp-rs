# lisp-rs

A portable bytecode compiler, live Lisp image and Rust application host.
The [lisp-rattle port](lisp-rattle/README.md) shares the engine and parts of
the storefront with this build. The private Bazaar runs the native Rattle
worker for page rendering, Classic shopping, merchant catalog selection,
design previews, cart updates, checkout pricing, stock reservations,
mock session checks, payment settlement and refund calculations.
The Cargo host checks proposed changes and owns HTTP, authentication,
inventory writes, storage, provider communication and the mock processor.
See the [native store verification](VERIFICATION.md#native-mock-checkout-recovery)
for the tested configuration and limits.

[Standalone Classic](lisp-rattle/README.md#standalone-classic) runs the
mock exhibit directly in Rattle with Caddy and SQLite. It can publish Lisp
while shoppers keep their baskets. The same executable now creates
[private mock stores](lisp-rattle/README.md#native-mock-bazaar), handles
merchant accounts, publishes Lisp designs and manages shopping, shipping
and refunds without the Cargo executable. The existing private Tailscale
store still runs the paired deployment described above.

The storefront is an executable example of [Graham's Viaweb idea](https://paulgraham.com/avg.html).
Merchants edit a catalog in a browser. Developers extend the routing language and
templates in Lisp, test a complete release and swap it under live traffic.

[The shop](examples/shop.lisp) defines a `routes` macro that turns a list
of HTTP routes into bytecode branches. [The next release](examples/shop-feature.lisp)
adds a `marked-price` macro and replaces the product card. A developer can
publish this while a merchant has an unsaved edit open. The browser test checks
that the merchant's save succeeds and the new card shows the updated price.

The [private print shop](examples/studio/README.md) also lets an authorized
Tailscale user edit the store name, catalog and prices and publish one of two
preapproved Lisp layouts directly in a browser.

For concurrent CPU work, use `ImagePool`. For a small stateful application
shared between independent processes, see [replica setup and failover tests](REPLICAS.md).
The SQLite storefront remains the default. [Release review](SECURITY-REVIEW.md)
lists the checks and remaining deployment decisions.

The [standalone Rattle web server](lisp-rattle/README.md#serve-the-editor-over-https)
can run the single-catalog shop and browser editor behind Caddy on Linux.
It keeps its own image on disk. Bazaar still uses the host and worker above.

## Run the storefront and editor

On macOS or Linux use Rust 1.94+, a C compiler for bundled SQLite, and Python 3
to pack the editor assets. Run `./examples/run-shop.sh` for the default local
instance, or use the equivalent commands below.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
python3 examples/editor/pack.py > target/shop.lisp
target/release/lisp-rs app target/shop.lisp instance 8080
```

Open [the editor](http://127.0.0.1:8080/edit) and [the storefront](http://127.0.0.1:8080/).
For writes, paste the contents of the private `instance/write.token` into the
access-key field. On macOS use `pbcopy < instance/write.token`. Keep this key
out of source, logs, URLs and chat. The browser keeps it in the form for this page.

In another shell, leave the editor open and publish a template change.
These version numbers assume a new instance. Check `status` first.

```sh
bin=target/release/lisp-rs
"$bin" status instance
"$bin" probe instance
"$bin" snapshot instance before-highlight
python3 examples/editor/pack.py --feature | "$bin" publish instance 1 -
# Reload the storefront to see highlighted prices. Restore the original code with
"$bin" rollback instance 2 1
```

A rollback creates version 3 and keeps current data. Restart with
`target/release/lisp-rs app - instance 8080`. The seed file is only used when
initializing a database. To patch an existing store, repack and publish the
editor at its current version. Rebuilding the binary alone leaves the saved
Lisp release unchanged. Stop with Ctrl-C. Run `./examples/storefront.sh` for an
automated, disposable API demo including restart and rollback.

The supported design is one store per private directory and process with
trusted Lisp developers. The reference shop handles up to 100 products.
See [operations](OPERATIONS.md) for safety boundaries, TLS, backups, failure
handling and verification. See [architecture](ARCHITECTURE.md) for the design.

## Try it

Use Rust 1.94 or newer. From the workspace root, run

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo run --quiet
```

Paste these expressions one at a time. The REPL prints the last result of each
submission and accepts multiline forms. Ctrl-D exits.

```lisp
(defn price (n) (* n 10))
(defn total (n) (+ (price n) 2))
(def old-price price)
(total 3)                   ; 32
(defn price (n) (* n 20))
(list (total 3) (old-price 3))  ; (62 30)
```

Run a file as a single atomic batch with `cargo run --quiet -- path/to/app.lisp`.
An error rolls back all binding changes in that submission. Side effects from
Rust callbacks are outside the transaction. Names in function bodies are resolved
at execution, so forward references work. Application releases additionally
use `eval_strict` to check referenced global slots after compilation.

## Reload a live HTTP handler

On macOS or Linux, run `./examples/live-reload.sh` with Bash and curl. It builds
the release binary, starts one server, verifies the responses below and stops it.
The original `handle` function calls a replaceable `render` function on each GET.

```text
v1 /shop #1
v2 /shop (visit 2)
Rejected edit and rolled back
v2 /shop (visit 3)
```

For a hands-on session use a private directory and keep the shell open.

```sh
cargo build --release
bin=target/release/lisp-rs
dir=$(mktemp -d /tmp/lisp-rs.XXXXXXXX)
"$bin" serve examples/counter.lisp "$dir/control" > "$dir/url" &
pid=$!
while [ ! -s "$dir/url" ] && kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
curl -sS "$(cat "$dir/url")/shop" && echo
"$bin" send "$dir/control" < examples/reload.lisp
curl -sS "$(cat "$dir/url")/shop" && echo
echo 'visits' | "$bin" send "$dir/control"
kill "$pid"
wait "$pid" || true
rm -f "$dir/control" "$dir/url"
rmdir "$dir"
```

The control endpoint is a Unix socket with mode 0600. Send one UTF-8 batch of
up to 1 MiB per connection, shut down the write half, and read `ok ` plus the
value or `error ` plus a diagnostic through EOF. Anyone with socket access can
execute Lisp. The HTTP demo binds an ephemeral port on 127.0.0.1, accepts GET
and passes the request target to `user/handle` as a string. Hyper and Tokio
handle concurrent connections. One image owner serializes calls and edits.
Use `serve` only for trusted development. It allows arbitrary Lisp over the
owner socket and has no persistent state. Use `app` for checked releases.

## Language

- Values include checked signed 64-bit integers, UTF-8 strings, symbols, lists,
  functions, `true`, `false` and `nil`. Only false and nil are falsey. The empty
  list is a distinct value. Semicolons begin line comments.
- Use `(if test yes no)`, `(do expr ...)`, parallel `(let ((x value) ...) body ...)`
  and `(fn (a b & rest) body ...)`. Closures capture immutable lexical values.
  Calls evaluate left to right. Tail calls reuse the current VM frame.
- Top-level `def` replaces a global, `defonce` skips its initializer when bound,
  and `set!` updates an existing global. Each batch starts in `user`. Put
  `(ns shop)` and the module's definitions in the same batch. Call `shop/name`
  from another namespace. Core names are reserved for built-ins and the prelude.
- A `defmacro` transformer receives unevaluated forms. Quote with `'`, use
  backtick for quasiquote, comma for unquote and `,@` for list splicing.
  A macro can return new definitions. Existing expansions stay compiled until
  their callers are resubmitted. Macro authors are responsible for name capture.
  [The prelude](lisp-rattle/src/prelude.lisp) defines `when` and `defn` in Lisp.
- Core functions are `+`, `-`, `*`, `/` (integer division), `<`, `=`, `not`,
  `str`, `list`, `first`, `rest`, `cons`, `count` and `error`.
- `(try expr (catch message body ...))` catches runtime errors across calls.
  Earlier writes stay in the surrounding transaction. Unhandled errors roll it
  back. Cancellation, instruction and work budgets bypass handlers.
- `(object "title" "Tea" "cents" 305)` builds an immutable string-keyed map.
  Use `map/get`, `map/assoc`, `map/dissoc`, `map/keys`, `json/parse`, `json/encode`
  and `html/escape`. JSON supports null, booleans, signed integers, strings,
  arrays and objects with unique keys. Use integer minor units for prices.

```lisp
(defmacro unless (test & body) `(if ,test nil (do ,@body)))
(unless false (+ 20 22))                        ; 42
((macro-function unless) 'ready '(start))       ; (if ready nil (do (start)))
```

## Embedding and verification

For the compiler, VM, data types and Rust FFI alone, set `default-features = false`
on the `lisp-rs` dependency. The default `host` feature adds the command-line
executable, HTTP services, SQLite and bundled storefront. Run
`cargo test --workspace --locked --no-default-features` to check the library in isolation.

`Image::eval` compiles a batch with a diagnostic source name. `Image::call`
invokes a qualified function with typed values. `Image::register` installs a Rust
function taking `&[Value]` and returning `Result<Value, String>`. The image has
one owner. Send messages to that owner to coordinate work across threads.
`Image::interrupt()` returns a thread-safe cancellation handle. `Image::mount_text`
loads one named UTF-8 file snapshot for `(fs/read "name")`. Lisp has no ambient
access to paths. Use `Image::call_restricted` to allowlist writable globals.
Native callbacks are trusted and remain responsible for their own effects.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test --workspace --locked --release
cargo bench --bench image
```

Run `scripts/verify.sh` for the complete local Rust gate, including the load
test, recovery drill, both shell demos and cargo-audit. The optional browser and network-isolated
Linux checks are described in [operations](OPERATIONS.md). See the
[local verification record](VERIFICATION.md) for scope and measurements.

The image benchmarks print local mean times for host calls, tail recursion and full
definition replacement. They exclude network I/O. VM runs have a shared budget
of 10 million instructions and 1,024 macro expansions per submission. The
reader, compiler, values and call stack also have depth limits. Large allocations,
expensive native calls and generated code can still exhaust resources.

For HTTP throughput, save a baseline release binary, rebuild, then run
`python3 scripts/bench-shop.py /path/to/baseline target/release/lisp-rs`.
The comparison uses temporary mock stores, eight independent keep-alive clients
and three alternating runs per binary. It checks status codes and response
body hashes. A warm browsing cycle covers every Classic product, searches and
the cart. Separate workloads cover merchant pages and searches that bypass
the page cache. These measurements exclude payment processing and network latency
outside localhost.

For durable writes, run
`python3 scripts/bench-writes.py /path/to/baseline target/release/lisp-rs`.
It alternates five trials per binary on the sample catalog and editor.
Each trial times 350 authenticated price changes over loopback, checks every
reply and verifies the final product after a restart outside the timed interval.

## Bazaar store builder

[examples/bazaar](examples/bazaar/README.md) is a multi-merchant store builder
built on the live image. It has merchant accounts, products with options and
stock, carts, hosted checkout (Stripe test mode or a built-in simulator),
orders, fulfilment and refunds. Storefront themes are a Lisp release published
to the running server. Start it with `lisp-rs bazaar THEME DIR PORT`.
Open **Design** to edit a storefront in place, preview a [sample sale](examples/bazaar/summer.lisp)
and publish or restore store-specific Lisp without restarting.

The prelude includes `defcomponent`, `element`, `html/render`, `empty?`,
`second`, integer comparisons, `seq/map`, `seq/filter`, `seq/reduce` and
`seq/reverse`. Components compose as data and render in one escaping pass.

```lisp
(defcomponent label (name) (element strong name))
(html/render (label "Clay & Stone"))  ; "<strong>Clay &amp; Stone</strong>"
```
