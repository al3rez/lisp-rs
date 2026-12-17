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
conflicting edits. The direct PUT and DELETE API is for trusted local use.

## Startup, monitoring and shutdown

Follow the [README](README.md) for first startup. Use a short local path for the
Unix socket. Give the service identity a private directory with mode 0700 on a
local filesystem. The service holds an exclusive lock and uses SQLite with WAL
and FULL synchronization. Keep source, state, snapshots and credentials private.
For ordinary restarts use `target/release/lisp-rs app - instance 8080`.

The server prints its loopback URL after binding. Send SIGTERM or Ctrl-C to
stop admission and drain accepted work. A hard kill can leave a stale socket.
The next owner recovers from SQLite and replaces the socket after acquiring
the lock. Do not run a second writer or edit the live database by hand.

Poll `GET /health` in the shop and `lisp-rs status instance`. Status reports the
current and oldest retained release, requests handled by this process and 5xx
responses from the image. Counters reset on restart and exclude rejected
requests before dispatch. Monitor transport errors, latency, 401s and 503s
at the proxy and free disk space on the host. Stderr includes release numbers
and request failure events. Never log access tokens or body contents.

Use `lisp-rs cancel instance` to request cooperative interruption of the currently
executing Lisp transaction. The signal bypasses the job queue. It does not
preempt Rust callbacks or reverse a completed database commit. Check status
after any timeout. Keep a second terminal available for recovery.

## Releases and recovery

1. Check `lisp-rs status instance` and record the current version. Create a
   snapshot with `lisp-rs snapshot instance before-change`. Use a unique name
   with letters, digits or hyphens. Copy the resulting private file to the
   approved backup destination and test its restore separately.
2. Publish the complete release with `lisp-rs publish instance 1 app.lisp`
   using the actual current version in place of 1. A stale version is rejected.
   The server re-expands every macro and runs the check before changing the live
   version. Verify the storefront and an authenticated edit.
3. To restore code, run `lisp-rs rollback instance 2 1` using current and target
   versions. The server keeps 32 versions, validates the older code against
   current state and creates a new version. Rollback preserves catalog changes.
   An incompatible release is rejected. Plan a separate data migration when
   schemas diverge.
4. To restore **data**, use an empty private directory. Do not overwrite a live
   database or mix a snapshot with an old WAL. For example, run the following
   from the project root and check the restored storefront on a separate port.

```sh
restore=$(mktemp -d /tmp/lisp-restore.XXXXXXXX)
install -m 600 instance/snapshot-before-change.sqlite3 "$restore/image.sqlite3"
target/release/lisp-rs app - "$restore" 8081
```

The new directory receives its own access key. A snapshot includes the release
history and application data, excluding the write token. To rotate an instance
credential, stop it, move the old token to protected storage, restart, distribute
the new key through a secure channel and test it. Existing browser forms must
use the replacement key.

## Transport limits

The application listens on IPv4 loopback. The versioned Unix socket checks peer
UID and directory permissions. A client sends one command followed by a write
half-close and reads `ok` or `error` through EOF. Commands start with `LISP/1`
followed by STATUS, CANCEL, SNAPSHOT name, ROLLBACK current target, or PUBLISH
current plus a newline and complete source. The development command `serve`
uses raw evaluation instead of this publication protocol.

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

- `scripts/verify.sh` uses Cargo, rustfmt, Clippy, cargo-audit, Bash and curl.
  It runs the normal suites and the explicitly selected load test, then audits
  the lockfile against refreshed RustSec data. Use
  `LISP_SOAK_ROUNDS=100000 scripts/verify.sh` for 400,000 requests. Four clients
  each update one product every tenth request while an operator alternates
  releases. Latencies include loopback connection setup and queueing. The test
  verifies counters, history retention and final values after a forced restart.
  Use the separate 100-product test to exercise full catalog capacity.
- `scripts/linux-amd64.sh` uses Docker, Python 3 and Cargo. It vendors locked
  sources in a temporary directory. The pinned Linux container runs with
  networking disabled and a read-only source mount. It runs the release suite,
  proxy smoke test with hostname verification, load test and benchmarks. On an
  ARM Mac this is emulated x86-64 and provides portability evidence only.
- Build the release binary, then run `node scripts/browser-test.cjs` with
  Playwright 1.59.1 available to Node. Set CHROME_PATH to a Chrome executable
  or use Playwright's Chromium. This uses temporary state and checks the editor
  across a live publication, stale edit conflict, delete confirmation and narrow
  and wide layouts. Rebuild the checked-in stylesheet after source changes with
  `cd examples/editor && tailwindcss -i style.css -o store.css --minify` using
  Tailwind CLI 4.3.3.
- The deterministic mutation corpus and generated arithmetic tests supplement
  focused reader and VM tests. They do not substitute for long-running fuzzing,
  a security review or a workload-specific endurance test on the target host.
