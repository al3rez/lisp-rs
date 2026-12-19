# Operating a single-store image

## Scope and trust

Run one trusted Lisp application per private directory, process and loopback
port. The store example has one merchant credential per instance and a public
catalog. The merchant can edit products. Only the OS owner can use the control
socket to publish code. Keep separate stores under separate OS identities and
browser origins if they have different owners. Do not let merchants submit Lisp.

This design has one writer and one local disk. A host failure requires recovery.
The example covers catalog editing and presentation. It does not process orders,
payments or customer accounts. No public listener, certificate management,
off-machine backup destination, process supervisor or external monitoring is
installed by this project.

## Application contract

A release is a UTF-8 file up to 1 MiB. Supply these names in the user namespace.

- `(defonce state (object))` holds durable JSON-compatible data. Keep the
  initializer independent of external resources. Every other binding is rebuilt
  from the release source. Use pure initialization and a stable state schema.
- `(defn check () ...)` must return true without writing globals. Exercise the
  critical paths, including the current state. Strict compilation catches missing
  globals. It cannot prove the correctness of runtime branches or argument types.
- `(defn request (method path body) ...)` receives a method string, origin-form
  request target including the query string, and decoded JSON or nil. Match paths
  exactly or parse the query in the application. Return `(list 200 "json" value)`.
  Status options are 200, 201, 400, 403, 404, 409, 422, 500 and 503. Response
  types are json, text, html, editor, javascript and css. HTML uses a restrictive
  content policy. Editor pages additionally allow scripts and fetches from the
  same origin. Only serve trusted release assets as scripts or styles. Escape
  untrusted text in HTML with `html/escape`. Avoid interpolating it in URLs,
  attributes, JavaScript or styles.

GET is read-only. POST, PUT and DELETE require `Content-Type: application/json`
and a bearer credential from `write.token`. A write can change only `user/state`.
The host validates the response and the proposed state before committing.
Failure, cancellation, an invalid response or a non-2xx result discards the fork.
A lost connection can hide a committed response. Read the current state before
retrying a mutation. The editor checks the previous product value to reject
conflicting edits. An edit must have exactly two keys, `expected` and `next`.
Use JSON null for a missing prior product on creation, or for `next` on a
deliberate deletion. Duplicate JSON keys are rejected. The direct PUT and
DELETE API is for trusted local use.

## Startup, monitoring and shutdown

Follow the [README](README.md) for first startup. Use a short local path for the
Unix socket. Give the service identity a private directory with mode 0700 on a
local filesystem with hard links and directory fsync. The service holds an exclusive lock and uses SQLite with WAL
and FULL synchronization. Keep source, state, snapshots and credentials private.
For ordinary restarts use `target/release/lisp-rs app - instance 8080`.

The server prints its loopback URL after binding. Send SIGTERM or Ctrl-C to
stop admission and drain accepted work. A hard kill can leave a stale socket.
The next owner recovers from SQLite and replaces the socket after acquiring
the lock. Do not run a second writer or edit the live database by hand.

Use `GET /health` for the shop's HTTP path. The owner has three deeper checks.

- `lisp-rs status instance` shows current and oldest releases, dispatched
  requests and image 5xx responses. Counters reset on restart.
- `lisp-rs probe instance` checks the database identity, available filesystem
  blocks and mount flags, obtains a SQLite writer lock, compares durable code
  and state with the running image and invokes its read-only check. It exits
  nonzero on failure. It cannot guarantee that a future commit fits or that a
  disk will sync. Monitor free space, quotas and I/O errors independently.
- `lisp-rs metrics instance` reads process counters and latency histograms
  over the owner socket, bypassing the job queue. HTTP timing ends before
  response transmission. Also collect latency, auth failures and 5xx rates at
  the proxy. Never log access tokens or request bodies.

Use `lisp-rs cancel instance` to request cooperative interruption of the currently
executing Lisp transaction. The signal bypasses the job queue. It does not
preempt Rust callbacks or reverse a completed database commit. Check status
after any timeout. Keep a second terminal available for recovery.

## Releases and recovery

1. Check `lisp-rs status instance` and record the current version. Take a
   verified backup as below. A local `lisp-rs snapshot instance before-change`
   also works for an extra on-disk copy, but shares the instance failure domain.
2. Publish the complete release with `lisp-rs publish instance 1 app.lisp`
   using the actual current version in place of 1. A stale version is rejected.
   The server re-expands every macro and runs the check before changing the live
   version. Verify the storefront and an authenticated edit.
3. To restore code, run `lisp-rs rollback instance 2 1` using current and target
   versions. The server keeps 32 versions, validates the older code against
   current state and creates a new version. Rollback preserves catalog changes.
   An incompatible release is rejected. Plan a separate data migration when
   schemas diverge.

### Backup and restore drill

Run these as the owner. Use a private, independently protected backup directory.
The commands below use temporary paths to rehearse locally. The online backup
uses SQLite [VACUUM INTO](https://sqlite.org/lang_vacuum.html), then checks
integrity, release history and the application before installing the archive.
Keep its printed digest in a separate trusted record. A digest supplied by an
untrusted source does not authenticate code. Only restore trusted Lisp images.

```sh
bin=target/release/lisp-rs
store=$(mktemp -d /tmp/shop-backup.XXXXXXXX)
archive="$store/image.sqlite3"
"$bin" backup instance "$archive" > "$store/receipt.json"
digest=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["sha256"])' < "$store/receipt.json")
"$bin" verify-backup "$archive" "$digest"
rehearsal=$(mktemp -d /tmp/shop-drill.XXXXXXXX)
"$bin" restore "$archive" "$digest" "$rehearsal/restored"
"$bin" app - "$rehearsal/restored" 8081
```

Verify the restored shop, release number, expected catalog, readiness and an
authorized test edit on the isolated copy. Restore requires a new directory.
It checks a private copy against the expected SHA-256 before executing the
release, ignoring any journal files next to the archive. Do not overwrite a
live database. For real recovery, account for edits since the backup, stop
the old writer before cutover, keep its directory for investigation and
switch traffic only after validation. Securely dispose of drill copies.

The archive includes application data and release history. It excludes the
write token. First boot creates a fresh key. To rotate an existing credential,
stop the service, move the old token to protected storage, restart and test
the new key. Send it to the merchant through a secure channel.

### Optional Linux supervision

[Service templates](ops/systemd) target a single Linux store. They are examples
for operator review. Running the test scripts does not install or enable units.

1. Provide a dedicated `lisp-rs` user and group, a root-owned Linux binary at
   `/usr/local/bin/lisp-rs`, Python 3.9+ and executable [maintain.py](ops/maintain.py)
   as `/usr/local/libexec/lisp-maintain`. Initialize or restore
   `/var/lib/lisp-rs` as the service user before starting the service. Stop the
   bootstrap process. The service reopens an existing database on port 8080.
2. Provide a separate, protected POSIX volume at `/mnt/lisp-backup` with a
   service-owned `store` subdirectory (0700). The hourly timer refuses a missing
   mount. The job verifies each archive independently and writes `receipt.json`
   only on success. Incomplete directories are ineligible for recovery. Record
   the receipt separately, configure retention and immutable off-host copies,
   monitor capacity and rehearse restores. The job never deletes older backups.
3. Give the service write access to `/var/lib/lisp-metrics` and the node_exporter
   textfile collector read access. The monitor atomically refreshes `lisp.prom`
   every 30 seconds. A failed probe writes readiness zero. A failed backup
   leaves the last successful timestamp unchanged. Install the service and
   timers under the supervisor only after reviewing paths, limits and owners.
4. Configure [alert rules](ops/alerts.yml) for a single store per monitoring
   scope. Route and test notifications. Check availability and storage first
   on a critical alert. For stale backups verify mount health, capacity and
   the latest successful receipt. On overload check queue and proxy latency
   before adjusting admission limits. Inspect logs for failed release versions.

## Live evaluation

`lisp-rs repl DIR` connects to `DIR/control.sock` and evaluates each complete
form in the running image. `lisp-rs eval DIR [FILE]` reads one batch from stdin
or a file and prints the last value. Both send `LISP/1 EVAL` followed by a
newline and the source.

The owner thread clones the current image, evaluates the batch in the clone and
runs `user/check` with writes forbidden. A failed compile, runtime error or
failed check leaves the original image and state untouched. A successful batch
replaces the image. If `user/state` changed, the owner saves its canonical JSON
to SQLite using the current release version. Other bindings stay in memory.

`LISP/1 STATUS` includes `live_edits`. The flag becomes true after a successful
evaluation and clears on publish, rollback or restart. A restart drops
unpublished definitions and keeps committed state. Snapshots capture the
published release and committed state. If a write asks the host to rebuild from
source while `live_edits` is true, the request fails until the edits are
published. The socket is private to the operating user. Anyone who can write to
it can run Lisp in the process.

```mermaid
sequenceDiagram
    participant Client as lisp-rs repl
    participant Owner as owner thread
    participant DB as SQLite
    Client->>Owner: LISP/1 EVAL source
    Owner->>Owner: clone image and evaluate fork
    alt rejected
        Owner-->>Client: error; keep image and state
    else accepted
        opt state changed
            Owner->>DB: UPDATE live SET state
        end
        Owner->>Owner: swap image, set live_edits
        Owner-->>Client: ok value
    end
```

## Transport limits

The application listens on IPv4 loopback. The versioned Unix socket checks peer
UID and directory permissions. A client sends one command followed by a write
half-close and reads `ok` or `error` through EOF. Commands start with `LISP/1`
followed by STATUS, PROBE, METRICS, CANCEL, SNAPSHOT name, ROLLBACK current
target, PUBLISH current plus a newline and complete source, or EVAL plus a
newline and source. The development command `serve` uses raw evaluation instead
of this publication protocol.

The host caps HTTP connections at 64, control connections at 4 and queued jobs
at 32. Excess connections can close immediately. A full job queue returns 503
or a busy control response. Each connection serves one request. Headers have a
three-second deadline and connections have an eight-second deadline. Paths are
limited to 4,096 bytes, request bodies to 128 KiB and responses to 1 MiB.
A Lisp transaction has a two-second cooperative deadline, 10 million VM
instructions, 1,024 macro expansions and a 64 MiB value-work budget. These are
work limits, not a process memory sandbox. Apply host resource limits.

[The Caddy configuration](ops/Caddyfile) is a loopback TLS reference. It accepts
the shop's read routes and POST /edit and refuses other API methods. Supply
STORE_HOST, STORE_CERT, STORE_KEY and optionally STORE_PORT. It expects the app
on port 8080. See Caddy's [TLS](https://caddyserver.com/docs/caddyfile/directives/tls)
and [bind](https://caddyserver.com/docs/caddyfile/directives/bind) references.
The isolated test uses a disposable private certificate. A real launch still
requires the intended ingress, certificate renewal, rate limits, access policy,
monitoring and tested backup destination.

## Reproducing the checks

- `scripts/verify.sh` uses Cargo, rustfmt, Clippy, cargo-audit, Python 3.9+, Bash and curl.
  It runs the suites, recovery drill and packed editor load test, then audits
  the lockfile against refreshed RustSec data. Use
  `LISP_SOAK_ROUNDS=100000 scripts/verify.sh` for 400,000 requests. Four clients
  each update one product every tenth request while an operator alternates
  releases. Latencies include loopback connection setup and queueing. The test
  verifies counters, history retention and final values after a forced restart.
  The separate `python3 scripts/recovery-test.py` drill interrupts 12 pairs of
  publication and edit requests before reading either reply. It verifies the
  recovered catalog, version and template, then retries the conditional edit.
  By default the load test preloads 96 products and adds four more. It serves the
  storefront and editor and checks optimistic POST updates at full capacity.
- `scripts/linux-amd64.sh` uses Docker, Python 3 and Cargo. It vendors locked
  sources in a temporary directory. The pinned Linux container runs with
  networking disabled and a read-only source mount. It runs the release suite,
  proxy smoke test with hostname verification, a disk-full test on a disposable
  tmpfs, the load test and benchmarks. On an ARM Mac this is emulated x86-64 and provides portability evidence only.
- `scripts/verify-ops.sh` checks systemd syntax, all five Prometheus alert
  expressions, exported metrics and the recovery drill. Docker builds a local
  Debian validator with systemd unless `LISP_SYSTEMD_IMAGE` names one. The
  containers run offline after images are prepared. Syntax checks do not
  exercise actual supervisor restarts or notification routing.
- Build the release binary, then run `node scripts/browser-test.cjs` with
  Playwright 1.59.1 available to Node. Set CHROME_PATH to a Chrome executable
  or use Playwright's Chromium. This uses temporary state and checks the editor
  across a live publication, stale edit conflict, delete confirmation and narrow
  and wide layouts. Rebuild the checked-in stylesheet after source changes with
  `cd tests/fixtures/editor && tailwindcss -i style.css -o store.css --minify` using
  Tailwind CLI 4.3.3.
- The deterministic mutation corpus and generated arithmetic tests supplement
  focused reader and VM tests. They do not substitute for long-running fuzzing,
  a security review or a workload-specific endurance test on the target host.
