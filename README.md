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

The [store example](examples/amazon/README.md) is an executable example of
[Graham's Viaweb idea](https://paulgraham.com/avg.html). It includes the April
2000 Amazon.com storefront replica at `/classic` and a multi-merchant store
builder. Merchants edit a catalogue in a browser while developers extend the
routing language and templates in Lisp, test a complete release and swap it
under live traffic.

For concurrent CPU work, use `ImagePool`. For a small stateful application
shared between independent processes, see [replica setup and failover tests](REPLICAS.md).
The SQLite storefront remains the default. [Release review](SECURITY-REVIEW.md)
lists the checks and remaining deployment decisions.

The [standalone Rattle web server](lisp-rattle/README.md#serve-the-editor-over-https)
can run the single-catalog shop and browser editor behind Caddy on Linux.
It keeps its own image on disk. Bazaar still uses the host and worker above.

## Run the store example

On macOS or Linux use Rust 1.94+ and a C compiler for bundled SQLite.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
dir="$HOME/.local/share/lisp-rs/amazon-demo"; mkdir -m 700 -p "$dir"
echo '{"public_url":"http://127.0.0.1:8080","payments":"mock"}' > "$dir/bazaar.json"
target/release/lisp-rs bazaar examples/amazon/theme.lisp "$dir" 8080
```

Open <http://127.0.0.1:8080/classic> for the Amazon.com replica or <http://127.0.0.1:8080/>
for the store builder. Use the test card `4242 4242 4242 4242` at checkout.
See [the store example](examples/amazon/README.md) for merchant accounts,
design publication, checkout and operation.

The supported design is one store per private directory and process with
trusted Lisp developers. See [operations](OPERATIONS.md) for safety
boundaries, TLS, backups, failure handling and verification. See
[architecture](ARCHITECTURE.md) for the design.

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

## Live evaluation

The `app` command keeps a durable image behind a private owner socket. You can
evaluate Lisp in that running image without rebuilding or restarting it. Start
the app in one terminal and attach in another:

```sh
target/release/lisp-rs app target/shop.lisp instance 8080
target/release/lisp-rs repl instance
```

The prompt accepts complete forms and continues on `....> ` when a form is
unfinished. Definitions and macros apply to the next HTTP request. For scripts,
send one batch with `eval`:

```sh
target/release/lisp-rs eval instance < change.lisp
```

```text
  lisp-rs repl instance
          |
          |  LISP/1 EVAL + source
          v
  +-------------------+
  | owner thread      |   fork current image
  | Transaction       |--> compile, expand macros, evaluate
  +---------+---------+
            |
      +-----+------+
      |            |
   error         success
      |            |
  keep old     run user/check read-only
  image            |
             state changed?
              /         \
            yes          no
             |            |
       UPDATE live      keep fork
       SET state            |
             \____________/
                    |
             swap image, set live_edits
```

`LISP/1 EVAL` runs on a copy of the current image first. A syntax error,
runtime error or failed `user/check` discards the copy. On success, changes to
`user/state` are written to SQLite. Other definitions stay in process memory.
`status` reports `live_edits: true` until a publish, rollback or restart. A
publish or rollback rebuilds from released source and clears the flag. Snapshots
store the published release and committed state, not unpublished definitions.
If a write needs to rebuild from source while live edits exist, it fails with a
500 response until you publish those edits.

The store example also publishes full Lisp storefront themes, promotions and
designs to the running server. See [the store example](examples/amazon/README.md)
for that walkthrough.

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
test, recovery drill and cargo-audit. The optional browser and network-isolated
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

## Store example

[examples/amazon](examples/amazon/README.md) contains the April 2000
Amazon.com storefront replica and a multi-merchant store builder built on the
live image. It has merchant accounts, products with options and
stock, carts, hosted checkout (Stripe test mode or a built-in simulator),
orders, fulfilment and refunds. Storefront themes are a Lisp release published
to the running server. Start it with `lisp-rs bazaar THEME DIR PORT`.
Open **Design** to edit a storefront in place, preview a [sample sale](examples/amazon/summer.lisp)
and publish or restore store-specific Lisp without restarting.

The prelude includes `defcomponent`, `element`, `html/render`, `empty?`,
`second`, integer comparisons, `seq/map`, `seq/filter`, `seq/reduce` and
`seq/reverse`. Components compose as data and render in one escaping pass.

```lisp
(defcomponent label (name) (element strong name))
(html/render (label "Clay & Stone"))  ; "<strong>Clay &amp; Stone</strong>"
```
