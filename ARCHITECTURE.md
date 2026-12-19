# lisp-rs architecture

The unit of deployment during development is a definition in a running image.
Our test of [Graham's Viaweb argument](https://paulgraham.com/avg.html) is whether
an application can gain a language construct and change behavior between two
requests without losing its data.

## Decisions

- **Compile immediately to portable stack bytecode.** Every expression, including
  a REPL submission and a macro body, uses one compiler and one VM. Resolve lexical
  references to local or capture indices. Emit branches and explicit tail calls.
  The VM owns its frames, replaces the current frame for a tail call, and retains
  instruction spans for errors. The compiler marks local/integer operations so the
  VM can fuse a load, literal and call when the original primitive is still bound.
  The original instructions handle overflow, host overrides and budget boundaries.
  Self-tail calls test closure identity on every iteration. Baseline throughput and reload latency come before
  native code. Add Cranelift only for measured hot functions, keyed by code version.
- **Use safe tagged Rust values.** Integers are checked i64s. Strings, symbols,
  immutable lists, prototypes and closures use single-threaded reference counting.
  Captures are immutable and globals are integer indices into the owning image.
  This keeps the object graph acyclic even for mutually recursive functions. A saved
  closure can retain old code intentionally. Introduce a tracing heap with explicit
  VM, host and compiler roots before adding arbitrary mutable object graphs.
- **Late-bind global reads.** Each image owns a table of stable slots. A call
  loads the current value, and active frames pin the version they entered.
  A direct function value is a snapshot. A function that calls a global by name
  follows updates. One owner serializes submissions between calls. Journal slot
  writes during evaluation, including macro execution. Publish the entire batch
  on success and undo it on error. External host effects cannot be rolled back.
  Use `defonce` for state, `def` for replacement, and `set!` for explicit updates.
- **Expand Lisp with Lisp.** Read UTF-8 into forms with half-open byte ranges.
  Expand outermost first during compilation, passing raw forms to ordinary bytecode
  closures in a separate macro namespace. Quasiquote tracks nesting and splices
  lists. Macros are deliberately unhygienic. Replacement affects future
  compilations. Re-submit existing dependents to change their expansions.
- **Modules are namespaces.** A submission starts in `user`. Top-level `(ns app)`
  qualifies subsequent definitions and references as `app/name` within that
  submission. Explicit qualified references cross namespaces. Built-ins live in
  `core`. No ambient filesystem search. A module reload updates definitions in
  place, retaining omitted names and state. Explicit unloading comes later.

## Reference trade-offs

[Steel](https://github.com/mattwparas/steel) demonstrates an embeddable bytecode
VM and Rust bindings. We choose procedural macros over Scheme syntax rules.
[0xekez/lisp](https://github.com/0xekez/lisp) demonstrates the appeal of Cranelift
for arithmetic, but native code would make code lifetime and invalidation part
of the first release. [scheme-rs](https://github.com/vishpat/scheme-rs) uses
LLVM and type hints for some arguments. We want a small toolchain and dynamic
redefinition. [Zezaye](https://github.com/xlambein/zezaye) emits x86-64 directly,
which would exclude native execution on this arm64 development machine.
These are design references only.

## Milestones and exit criteria

1. **Working image.** Reader, diagnostics, procedural macros, bytecode, lexical
   closures, tail calls, namespaces, atomic reload, REPL. Prove in one process that
   old callers see new definitions, state survives and failed edits roll back.
2. **Application loop.** Harden the Unix control socket and loopback HTTP
   demo for sustained load. Define a versioned protocol, authentication, cancellation,
   host capability boundaries, typed Rust adapters for JSON, files and HTTP, and
   bounded message passing to workers. Add catchable conditions and macro backtraces.
3. **Release gates.** Fuzz reader and compiler, bound memory and work, soak-test
   reloads, test concurrent clients, measure p50/p99 pauses and throughput on arm64
   and x86-64. Profile dispatch, allocation and call sites before choosing a JIT.
   Require differential tests against bytecode and invalidation on global updates
   for any specialization. Treat all input as trusted until isolation is proven.

## Rattle migration

The [shared engine](lisp-rattle/src/lib.rt) uses Rattle's Rust dialect.
The native Bazel target loads its own contracted budget check. Cargo imports
the shared sources by path and implements that operation with checked subtraction.
The image uses a bounded, exact-integer JSON codec. Only the Cargo adapter
accepts structured serde values. Both paths check depth, weight and integer range.

The shared modules build and validate a release, evaluate a request and return
an optional candidate image with its canonical state. SQLite and etcd adapters
decide whether to commit it. Theme compilation, merchant rules, page rendering,
pricing and refund totals run independently of those adapters. The standalone
CLI can keep the image in memory or use [a local directory](lisp-rattle/README.md#durable-applications-and-the-owner-socket).
The private owner socket serializes commands through the same application runner.

In [web mode](lisp-rattle/README.md#serve-the-editor-over-https), Caddy
terminates TLS and forwards allowed requests to a private FastCGI socket.
Four I/O threads handle framing, admission and responses. A separate thread
accepts trusted operator commands. Each thread can queue one job. The image
owner serializes all five callers, rejects expired jobs before evaluation
and acknowledges writes after commit. A slow reader occupies one responder.
An expensive evaluation or blocked disk can still delay the whole image.

In a durable image the state record selects a source bank by release parity
and SHA-256. A publication stages the current source and up to 32 previous
sources in the inactive bank, then syncs the bank and directory. A data edit
skips that step. Both commit via a synced temporary state file, atomic rename
and directory sync before acknowledgment. An ambiguous commit blocks the
session until reopen. Rollback creates a new version using current data.
Snapshots copy one committed pair and return a digest for the operator to
keep independently. These records serve a single trusted process on local
storage. They provide no distributed consensus or replication.

The [standalone Classic server](lisp-rattle/README.md#standalone-classic)
is a separate Rattle executable with a narrow SQLite C binding. It shares
the editor's FastCGI framing. Four responders pass admitted requests to one
image owner. That owner reads and updates visitor sessions in a transaction
and emits redirects only after commit. The active database name is fixed.
Classic stores the hash of the visitor token. The catalog digest is
pinned because a session revision does not capture independent price changes.

In a standalone directory a fifth caller may propose a Lisp release over
the private control socket. The owner compiles from clean asset bindings,
exercises representative pages and conditionally inserts the next source
against the expected version. A trigger bounds history to 33 rows. The
owner swaps images only after the insert succeeds. Restart uses the greatest
committed version. Rollback appends a new copy of the preceding source.

For compatibility tests the same executable can take the exclusive lock
on a quiescent Bazaar v3 copy and update only Classic sessions. The Cargo
host must be stopped. This mode does not migrate Bazaar or run merchant
services. The private storefront continues to use the paired deployment.

The `init-bazaar` command validates the theme and assets before creating
a new private store. It applies the same ordered SQL as Cargo and commits
the initial release and mock credential binding with the schema. The
configuration is written last. The `bazaar` command serves Classic and
both sides of a mock v3 store. It verifies the configured origin and credential binding,
checks relationships and attached sessions, then expires overdue holds.
It keeps Bazaar's existing cart and receipt tokens so a buyer can cross a
host change. It loads the published Lisp release at startup. Shop queries
select the tenant before applying catalog and price rules. JSON aggregates
are explicitly decoded as arrays across SQLite subqueries.

The Bazaar owner accepts LISP/1 commands on a private control socket.
It compiles base themes against a clean asset image, checks the catalog
and design API against all stores, then commits the new release, head
and 32-version retention window together. A rollback appends historical
source at the next version. Only a confirmed commit swaps the image and
stylesheets. Account throttles and shopper state survive the swap.
Merchant designs have a separate publication history.

A control thread opens a read-only WAL connection for online SQLite
backups. A copy must pass integrity, mock, catalog, asset and live theme
checks before installation under a new label. The digest covers the
standalone file. Restore verifies the staged bytes against a separately
trusted digest before opening the database. It requires the original
mock credentials and origin. Only a new private directory can receive
the recovered instance. No backup is an automatic failover mechanism.

One owner serializes POSTs and expiration batches with BEGIN IMMEDIATE.
Opening checkout writes stock, order, items and the local mock session
together. Payment commits the intent, receipt and remaining cart together.
Expiry restores reserved stock once. A bounded sweep handles up to 32
expired holds every five seconds. No external payment call occurs. An
unresolved handoff must return to the paired host for reconciliation.
Refunds use the shared payment rules to verify a complete local ledger
and commit the refund and order in the same transaction.

Two of the four responders may perform Argon2 work concurrently. Shared
admission limits bound the aggregate rate and attempts per normalized
email. The owner verifies the account still matches the result before
inserting a hashed session token. Every merchant mutation requires a
matching origin, session and CSRF token. The owner derives the tenant,
checks revisions and validates inventory rows before writing.

The visual editor compiles tenant Lisp in a restricted image and renders
a customer page before publishing. It appends the design and updates
store fields together. Readers reload the program from committed history
after cache eviction. Restoring an old draft appends another version.
The base site theme and the per-merchant design are separate. Changing
the base theme in this mode still requires the paired management path.

For durable Bazaar stores the host can select a native worker for one
immutable release. A sequence number binds each response to its request.
A worker restart reloads the release and retries a pure computation once.
Only the host writes to SQLite. It checks the complete Classic transition
and requires an exact match on merchant draft calculations and unit prices
before publication or stock reservation. This costs a second execution of
the shared rules on those paths. Regular merchant views use the worker's
result directly. A worker never receives the SQLite file or a payment key.

The shared [cart module](lisp-rattle/src/cart.rt) computes the complete
next cart from ordered integer pairs. The host compares the worker output,
then writes the changed rows in one transaction. During a pending checkout,
reductions can lower the original units that remain in the cart. Increases
cannot raise that number. The host persists this limit separately from the
immutable receipt and reserved inventory. Settlement consumes only the
remaining original units. Expiry returns the full stock reservation.
Both operations remove the temporary limits in the same transaction.

The [checkout plan](lisp-rattle/src/checkout.rt) prices the basket and
decides how many units of each variant to reserve. The worker and host
compare every unit price, variant ID, reserved quantity and refusal before
the host allocates an order number. The transaction covers the cart read,
all inventory updates and the pending receipt. Browser checkout compares
the reviewed basket with the recalculated offer, including product identity
and quantity. The product editor independently checks its displayed stock
and product revision in the save transaction. A stale edit cannot replenish
a reservation or undo a cancellation.

Local mock checkout uses two commits. The stock reservation includes a
digest of the exact provider request in `mock_handoffs`. On the authenticated
loopback call, the owner verifies that request, checks the opening session
with the native worker when configured, and atomically attaches the order,
writes the provider ledger and consumes the digest. Recovery can release
an unclaimed reservation or resume an attached checkout. A late creator
cannot claim released stock. The external provider has no shared transaction.

For an attached checkout the host finds the pending order by session ID.
Shared Rattle rules classify authenticated events and project the provider
record into amounts, status fields and two validity flags. The worker and
host must agree on the outcome and amount before recording payment or
releasing the reservation. An unattached external reservation stays held until
its deadline. Refund refreshes use the complete provider history for
one payment. The host checks record identities before stripping them and
guards the final write by refund revision. A disagreement leaves the
refresh pending. The mock processor has its own durable ledger, so a
successful provider action may precede the corresponding store update.

The worker holds up to 16 compiled merchant designs. A hit requires both
the store ID and the exact source. Preview code has a separate image.
A restored design replaces the cache entry on next use. Catalog data,
visitor state and cart lines come from the current request, so a replacement
worker can serve the same release without migrating process memory.

The Classic keyword search queue holds at most 128 waiting reads. Its
dispatcher drains up to eight already waiting searches per owner call.
There is no timer. The owner checks expiry against SQLite and chooses
one release for the whole group. A search can observe a write that runs
before this owner call. Updates never enter the search queue. The worker
echoes each slot inside a sequenced reply. The host checks all positions
before returning any results and divides groups that exceed the wire
budget. A lone oversized result gets a 500. The template calls the tab
function at runtime so a live redefinition applies on the next request.

## Application release boundary

Milestone 2 uses Hyper for HTTP/1, Tokio for bounded concurrent I/O, serde_json
for data conversion and bundled SQLite for the durable single-writer store.
The REPL still supports partial redefinition. An application publication compiles
a complete candidate with the current JSON state, resolves global references and
runs its read-only check. This also re-expands macros and removes stale names.
The owner commits the release and current version together before swapping images.
Old code can be recompiled against current state as a new release.

GET rejects writes. A write handler runs on a fork with shared immutable code.
Only a valid 2xx response may commit a change to `user/state`. The host encodes
and decodes the proposed JSON and runs the read-only check before every commit.
Strict compilation records which globals were actually read or assigned while
loading, including through macros and functions. If loading touched the state,
the host rebuilds from source with the new state, as recovery would. Otherwise
it reuses the compiled fork with canonical state. A dormant reference in a
handler does not require recompilation. This assumes deterministic startup code
and a single durable binding. Adding new host capabilities or persisted globals
requires revisiting this rule. Recovery always builds from committed source
and state. No native pointers or live stacks are serialized.

The writer publishes only after a SQLite WAL commit with FULL synchronization.
An independent reader can export a consistent copy while the writer serves
requests. Restore checks the expected digest and runs the boot checks in
isolation before installing a fresh database. Readiness traverses the owner
queue. Metrics and cancellation bypass it so they work during a slow call.

The browser example packages the editor, styles, JavaScript and Lisp together.
A merchant submits data only. The Lisp route generator, catalog validation and
page templates execute inside the image. Operations and remaining release
limitations are in [OPERATIONS.md](OPERATIONS.md).

## Live evaluation

The Cargo host accepts `LISP/1 EVAL` on the owner socket. The owner clones the
current image, evaluates the source in the clone and runs its read-only check.
A successful result swaps the clone into service. If `user/state` changed, the
owner commits its canonical JSON to SQLite first. Other definitions and macros
stay in memory until a publish, rollback or restart; `status` reports this with
`live_edits`. A publish or rollback rebuilds from the committed source and clears
the flag. If a state-changing write needs a source rebuild while unpublished
edits exist, the host rejects the write instead of dropping them.

```mermaid
flowchart TD
    A[lisp-rs repl or eval] -->|LISP/1 EVAL| B[owner thread]
    B --> C[clone current image]
    C --> D[compile, expand and evaluate]
    D -->|error| E[discard clone, keep live image]
    D -->|ok| F[run user/check read-only]
    F -->|false or error| E
    F -->|true| G{user/state changed?}
    G -->|yes| H[UPDATE live SET state]
    G -->|no| I[keep clone]
    H --> I
    I --> J[swap image and set live_edits]
    J --> K[return last value]
```

Publishing a full release still rebuilds from source with the current state.
Debugging definitions from a live session do not leak into snapshots or a
restart. Persist code by publishing a complete release.

## Shared application host

Demo, durable image and Bazaar share the HTTP and Unix socket listener, bounded
owner queue, and response builder. Each keeps its access policy and timeouts.
Network tasks submit owned work to the thread holding the image and SQLite.
A dropped reply cancels queued image edits. Bazaar finishes accepted work even
after a disconnect so payment callbacks can complete. The image owner retains
only small, empty VM stacks between calls. Bazaar owns a bounded catalog cache
per release (128 entries of up to 64 KiB each). Publishing or rolling back
replaces the cache together with the image.

Classic checks session expiry before lookup and hashes the complete session.
Merchant keys include the route, query, cart and saved items plus SQLite's
connection change count and external data version. A write can therefore cause
a miss even on unrelated stores. Free-text search, account pages,
orders, editor drafts and mutations bypass the cache. Browser cache policy is
unchanged.
