# Release review

**Decision on 2026-12-19** — suitable for private evaluation with trusted
operators. Public deployment, untrusted general-purpose Lisp execution and
real-money commerce remain outside the verified scope. A separate local AI
review assessed commit `79b6d01`. Its findings and the subsequent author-run
regressions are recorded below. External certification and a fresh independent
assessment of the amended candidate remain outstanding.

## Bazaar review follow-up

Run `cargo test --locked --bin lisp-rs --test commerce` with disposable
fixtures. The tests use the built-in mock and a loopback Stripe double.

| Original finding | Regression coverage |
| --- | --- |
| Payment competing with expiry | Synchronized completions in both orders, concurrent attempts, deadline recheck, one event and restart |
| Stale session attachment or release | Delayed creation across a zero-grace pass, guarded updates, single stock return and restart with missing sessions |
| Missing processor history on restore | Legacy import, key loss and rotation, verified fresh-directory restore, paid, pending and refunded orders, missing refund records |
| Reconciliation starvation | Two stores, 53 orders, one inaccessible session, 49 open sessions, backoff and status reporting |
| Login over-admission | Canceled hash waiter, reserved attempts, cache pressure and a process-wide admission limit |
| Ambiguous configured destinations | Parser fixtures for credentials, alternate hosts, paths, fragments, ports and queries |
| Cancellation on read | GET, HEAD, wrong store, missing origin, missing confirmation and successful POST |
| Premature refund completion | Delayed, partial, failed, duplicate, stale and out-of-order updates, incomplete lists and currency mismatch |
| SQLite ownership and readiness | Missing, replaced, hard-linked and symbolically linked files, orphaned sidecars, conflicting owners and failed probe |

See [Bazaar recovery instructions](examples/bazaar/README.md#operate) for the
schema change and the required credential backup. These tests leave the
deployment and the pinned endurance run unchanged.

## Native worker review

A separate local AI reviewer inspected `ecedfd2` on 2026-12-19. It identified
two medium-priority gaps and one missing recovery test. After author-run
regressions, the reviewer rechecked the source at `7a35b0f` and confirmed
that all three findings were addressed. This review covered the changes
listed below. It did not include operational testing or external certification.

| Finding | Change and evidence |
| --- | --- |
| A plausible response for the wrong visitor could pass the revision check | Sequence every command and compare the full proposed state and destination against the requested transition. The host discards stale and altered replies and retires the worker. |
| Rehearsal could select the new worker with the previous host | Pin the two launchers separately. Check their hashes and read the same synthetic cart in both disposable copies. |
| Killing a worker before dispatch left a gap in recovery coverage | Cut the response after the worker has calculated an order. Reopen SQLite and require one order, one revision increment and an empty cart. |

The worker and host run the same transition source. Agreement detects a
transport or execution discrepancy. A shared business logic error could
still pass both checks. The worker remains trusted to generate HTML.
When using a wrapper, the upgrade rehearsal checks the launcher digest.
The live verification separately checked the executable inside the running
container. The truncated-reply test exercises a worker disconnect before
persistence. It does not interrupt SQLite itself during commit.

## Native merchant review

A separate local AI reviewer inspected `7163c4d` and rechecked both fixes
at `cb2d9a2`. This was a scoped source review. The author ran the fault,
browser and deployment checks recorded in [verification](VERIFICATION.md#native-merchant-execution).

| Finding | Resolution |
| --- | --- |
| Worker disagreement reported as a merchant input error | A standalone 503 form retains the escaped draft. Publication requires a successful preview check and customer render. Invalid merchant code still returns 422. |
| A browser's saved IDs for unrelated stores were sent to the worker | Only IDs in the requested store's active catalog cross the socket. The original cookie remains intact. |

The host checks discounted unit prices as well as the totals. An injected
one-cent difference with unchanged totals left inventory and orders intact.
The worker and host share pricing source. This comparison cannot detect an
incorrect rule implemented identically in both executions.

## Native search review

A separate local AI reviewer inspected the changes in `ebf014a` and
rechecked the fixes in `181fa2d` and `c4696fc`. The review covered visitor
isolation, failure handling, reload and protocol compatibility. The author
ran the [release and deployment checks](VERIFICATION.md#native-search-and-live-reload).

| Finding | Resolution |
| --- | --- |
| One bad template call could fail other searches | Return a generic 500 for that visitor. An invalid render between two successful queries leaves both neighbors intact. |
| A large session or escaped page could exceed the socket limit | Split large groups and isolate a singleton that cannot fit. The CLI fixtures exercise both an escaped page and an aggregate overflow. The HTTP test checks an oversized stored session. |
| The interface description was missing grouped reads | Document the required `search/1` capability, ordered slots, failure behavior and counters. |

The host rejects missing and misnumbered results before delivering any page
from a group. Slot and sequence checks depend on the trusted renderer
associating each HTML body with the right input. All visitors share one
worker, so a worker crash can still interrupt multiple simultaneous reads.
No external audit or public deployment approval is implied.

## Payment decision review

A separate local AI reviewer examined `cf43bbe` against `6ab11d0` for
the mock store. It found one low-severity retry flaw. A notification of
asynchronous payment success carrying an unpaid session could consume
the event ID. The order would wait for polling even after a corrected
notification. The reviewer rechecked the fix in `29f9de4`. The
[host integration fixture](lisp-rattle/renderer_test.py) exercises an
inconsistent notification, a corrected delivery with the same ID and a
duplicate. The engine test separately accepts ordinary unpaid completion
as pending. No blocker remained in the scoped source review.

The payment commands omit provider identifiers, URL, address and customer
details. Page rendering remains a separate trusted operation that receives
order data. Both executions of the payment rules share source, so agreement
alone cannot rule out an incorrect policy. The [author-run checks](VERIFICATION.md#native-payment-decisions)
used mock records and disposable credentials. Public commerce remains
outside this review.

## What the reviewer receives

Use a clean checkout of the candidate commit or a local `git archive` of
that commit. Include the commit ID, archive SHA-256, platform, versions,
[architecture](ARCHITECTURE.md), [operator guide](OPERATIONS.md),
[replica guide](REPLICAS.md) and test results. Use disposable credentials
and fixtures only. The archive contains sample store imagery and private
host references. Check redistribution rights and remove identifying
references before any external handoff.

## Trust boundaries to examine

| Boundary | Expected behavior | Evidence and residual risk |
| --- | --- | --- |
| Source to VM | Reader, expansion, calls and data conversion have work and depth limits | CLI tests include oversized interactive input. Native callbacks and compilation still require process isolation. |
| Concurrent callers | Workers execute separately and reject global changes | Pool tests cover failed reload and concurrent calls. Threads share a heap. |
| Operator to image | Only the service owner can submit control commands | Review directory ownership, Unix peer checks, file replacement and local proxy assumptions. The development REPL is privileged. |
| Shopper to merchant | Sessions, origins, escaped output and store identity constrain each request | Commerce tests cover isolation, attempts to reuse webhooks and mock checkout. Review merchant expressions separately from trusted operator macros. |
| Replica to storage | Mutual TLS, no redirects, revision checks and bounded responses | Test rejects an untrusted CA, a missing client certificate, stale initialization and stale publication. A compromised cluster client can replace code. |
| Failure during a write | A replacement becomes visible only after commit | Test covers worker loss, leader election, loss of quorum and recovery. A lost acknowledgement requires reconciliation. |
| Disk or machine loss | A fresh installation can recover from an independently verified backup | SQLite recovery has been exercised locally. The target etcd backup, restore, fencing, network partition and ingress failover require field verification. |

## Reproduction

Run in isolated environments. See the two operator guides for prerequisites.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
LISP_SOAK_ROUNDS=100000 bash scripts/verify.sh
bash scripts/verify-ops.sh
bash scripts/fuzz.sh 100 2
python3 scripts/replica-test.py
python3 scripts/endurance.py --ticks 130 --interval .01 --restart-every 45
# Separate Linux process test, deliberately triggers a worker abort
scripts/memory-test.sh target/release/lisp-rs
# Sustained run with 172800 iterations, at least 48 hours
python3 scripts/endurance.py >target/endurance.jsonl 2>target/endurance.log
```

The sustained run copies the executable and packs the editor before starting
a disposable SQLite instance. It checks page contents each tick, writes every
ten ticks, publishes and samples process RSS every 60 ticks, and kills and
reopens the owner every 21,600 ticks. It checks the stored state and version
again after a final restart. Require a terminal `pass` event and successful
exit. A checkpoint alone establishes progress. This test does not exercise
the replicated storage backend or Bazaar.

## Independent sign-off

An independent reviewer should identify the exact commit reviewed, state the
threat model, record the environments and methods used, and report findings
with impact, remediation and retest results. Record unresolved risks and an
explicit deployment decision. The author-run tests and RustSec dependency
scan do not fulfill this requirement.

## Native application image review, 2026-12-19

A separate local AI reviewer inspected the native directory store and private
owner protocol through `078eead`. The initial review identified directory
rotation, restrictive file creation masks, unverified backup provenance and
an interrupted first commit. Follow-up review identified ambiguous final
verification, file replacement during load, partial socket acknowledgments
and interrupted owner checks. The reviewer confirmed the code fixes after
reinspection. Interrupted initialization still requires the operator to
[reopen or start in a fresh directory](lisp-rattle/README.md#durable-applications-and-the-owner-socket).

The review was limited to source inspection. The author ran the process
tests in [the verification record](VERIFICATION.md#durable-native-applications).
Only trusted operators may access the image directory, backup digest record
and socket. A trusted digest protects against accidental substitution of a
backup. Someone who controls the operator account could replace both the
backup and the digest or publish arbitrary Lisp directly. Use an external
process supervisor and independent storage for backups. No public admission
layer, remote authorization or cross-machine fencing was tested for this CLI.

## Merchant cart review, 2026-12-19

The independent local AI review of `d801e43` found that removing items,
adding them again and then settling an earlier checkout could consume the
later additions. Follow-up review of `ee4c07d` found the same problem for
legacy pending orders that had already been reduced at upgrade time.
The reviewer confirmed the fixes through `0c845e8` by source inspection.
The new fixtures cover removal, partial reduction, re-addition, reopening,
a second upgrade, duplicate settlement and expiry. The legacy limitation
and deployment procedure are in the [worker guide](lisp-rattle/README.md).
The local review covers those findings only. External certification remains
outstanding.

## Standalone Rattle editor review 2026-12-19

The private web mode trusts one operator, the owner directory, Caddy and
the application source. A process with the same filesystem access can read
the write key and issue owner commands. Keep this service on loopback. Use
a separate operating-system user and resource limits for each trust domain.
A process abort, a wedged filesystem or saturation of all responders can
interrupt service. This single-owner mode has no automatic failover.

A separate local AI reviewer inspected the initial web implementation,
`d6753c6`, the corrections at `9ff3fe7` and the harness at `333f25c`.
The reviewer found no remaining blocker for private evaluation. I ran the
tests separately. This was a source review with no third-party certification.

- Replacing a socket or write key previously left readiness green. Both
  owner probe formats now check endpoint identities and the key digest.
  Storage guard failures also count toward failed probes.
- The earlier five-byte probe could fit when the next edit would fail.
  Readiness now stages and syncs a copy of the current state. The wire
  suite limits file sizes and the HTTPS test exhausts an isolated tmpfs.
- A failed directory sync after rename may leave a committed edit. The
  worker returns 503 and blocks the uncertain image until reopen. The
  browser requires a successful refresh after an unconfirmed save. The
  [fault test](lisp-rattle/web_fault_test.py) exercises this branch on
  an isolated preview build, with no fault controls in the release binary.
- The listener retries transient accept errors with bounded backoff.
  Persistent errors terminate the service. A supervisor must detect this.
  Monitor both the private probe and an end-to-end request through Caddy.

The Rattle proof applies to the contracted budget operation. The gateway,
storage protocol, application code and payment logic rely on tests and review.

## Checkout and stock review 2026-12-19

The separate local reviewer identified two issues at `96d1287`. A merchant
could load stock of one, wait for the last unit to be reserved, then save
an unrelated title change and silently put the unit back on sale. Also,
a nonempty checkout with an unsupported media type could be treated as
an empty legacy submission. The reviewer inspected `64fcc70` and found
both corrected for private mock use. This was a source review.

The [commerce regression](crates/lisp/tests/commerce.rs) covers stale forms
during a hold, after cancellation and after payment. The product revision
covers ordered variants and stock. Validation failures preserve the revision.
A conflict returns the latest saved values and HTTP 409. The checkout form
includes a digest of the visible items and totals. This is optimistic
concurrency control. It is not a credential or proof of consent. Old clients
can still submit an empty body or a total without the digest. A public
checkout would need a defined compatibility cutoff before requiring review
for every purchase. All paths recalculate prices and check inventory.

The [worker fault suite](lisp-rattle/renderer_test.py) submits malformed
forms and simulates a wrong unit price, variant ID and reserved count.
Each mismatch left the order count, next order number and available stock
unchanged. The readiness probe also rejected an incorrect reservation.
Native and Cargo builds share planning logic. Agreement checks are useful
for transport and execution errors but cannot rule out a shared logic error.

## Mock checkout recovery review, 2026-12-19

A separate local AI reviewer found two upgrade defects in `83f9772`.
A provider session saved by the older host just before a crash could
prevent expiry without ever being reconciled. A downgrade could also
expire a reservation and leave an obsolete handoff marker behind.

The reviewer rechecked `e26ccb8` and cleared both findings for private
mock use. Startup reattaches a pending legacy session only after matching
its idempotency key, order, store, amounts, currency, intent, state, URLs
and expiry. Conflicting histories roll back the repair. A rollback marker
can be discarded without another stock adjustment only when the order
already expired without a session or matching ledger entry.

The [interruption fixture](lisp-rattle/handoff_test.py) exercises both
states, a wrong total, a failed final insert and a missing redirect. A
separate local run used the previous binary to perform the expiry. The
review covered local source. External payment operation, whole-system
security and third-party certification remain outside this evidence.

## Standalone Classic review, 2026-12-19

The separate local AI reviewer cleared the native Classic executable for
private mock evaluation after fixes. The owner requires a private directory
belonging to the effective service UID. It checks its canonical identity,
lock and database before storage operations. The fixed catalog digest
prevents a replacement catalog from silently repricing an old cart. The
compatibility path refuses pending orders and refund work. It cannot run
alongside a Bazaar owner. These checks assume trusted assets, application
code and a private service account.

The reviewer also rechecked the standalone v1 migration and rollback logic.
After a statement failure before COMMIT, SQLite can already have rolled
back the transaction. The host checks autocommit before trying another
rollback. A failed COMMIT with no active transaction leaves the result
uncertain. The process exits and requires reopening in that case. Tests
cover a full volume before COMMIT and a blocked COMMIT with an active
transaction. They do not simulate an ambiguous storage-device failure
after the commit record reaches disk.

SQLite, the C ABI and the serving process remain outside the standalone
compiler proof. The review was local source inspection. Private mock
evaluation does not establish readiness for public orders or real money.

## Native mock Bazaar buyer review, 2026-12-19

A separate local AI reviewer inspected the source at `2e048ad` and
rechecked the corrections at `07222f7`. Two findings affected this mode.

- A nonempty form containing only separators became an empty legacy
  checkout. Admission now returns 415 before any reservation.
- A restored order could reference a different merchant's variant even
  with valid foreign keys. Startup now rejects inconsistent ownership,
  foreign keys, reservation quantities and pending session identifiers
  before automatic expiry can credit inventory.

The [cross-host tests](lisp-rattle/market_test.py) exercise both failures
with disposable data. A cancellation POST without confirmation returns
400. A configured trailing slash or default port can match the canonical
origin used for mock credential binding. HTTPS IPv6 literals and legacy
POSTs without a form content type remain outside this mode.

The reviewer cleared private mock buyer testing. A merchant cutover still
requires the administrative and recovery paths in the paired deployment.
These checks assume trusted local configuration, a private service account
and an authentic v3 database. The native server and SQLite binding are
outside the compiler proof. No external audit or payment certification
was performed.

## Native merchant review, 2026-12-19

The separate local AI reviewer inspected the merchant changes at
`d68dc0a` and `8c98f24`, then rechecked `157ffa2` and `38ebbcc`.
The final verdict covers private mock evaluation. The review found
three data integrity issues in both hosts.

- Malformed option IDs or missing stock fields could replace a variant
  or remove its stock limit. Both paths check the submitted columns and
  account for the complete set of existing IDs before writing. A follow-up
  review caught a retry risk in the error form. Structural errors now
  reload the stored rows. Tests resubmit the returned fields while a
  checkout holds stock.
- A stale settings tab could overwrite a newer published design. Both
  hosts now require the exact settings revision and return 409 on conflict.
  Clients must reload settings after the upgrade.
- A repeated shipment could overwrite tracking. Both paths now reject
  invalid tracking, limit the update to paid, unfulfilled orders and
  return 409 for stale submissions.

The native server uses the Argon2 reference library with a pinned Linux
archive. It accepts the existing host's Argon2id profile. Other stored
profiles require a migration decision. No customer credentials were used
in the tests. New instance creation requires a fresh private directory.
After an interruption preserve the incomplete directory and retry with a
new path. Existing stores need an accepted canonical origin and matching
mock credential binding. Resolve pending payment handoffs and outstanding
refund synchronization on the paired host before rehearsing a switch.

This was local source inspection. It provides no external certification.
Standalone mock mode omits external provider APIs and webhooks.

## Native Bazaar operations review, 2026-12-19

A separate local AI reviewer inspected the private operator socket,
publication transaction and recovery path at `f6c1711`. Two compatibility
findings were resolved and rechecked at `eb4345a`.

- A legacy nonsecret config could pass startup yet fail restoration
  because it had mode 0644. Both now use one owner and permission check.
  The credential files and database still require 0600.
- A manually installed backup could retain DELETE journal mode. An online
  reader could then block order commits. Bazaar now activates WAL before
  serving and checks the mode during the readiness probe. The regression
  fixture starts in DELETE mode and submits cart writes during backup.

The reviewer also caught a missing module in the Cargo entry point.
Commit `4c8654a` fixed the import and the full Cargo gate passed. Subsequent
maintenance and Darwin timeout changes were tested separately. This was
local source review, with no third-party certification. The native store
continues to require an authentic store, trusted operator, original mock
credentials, protected assets and independent storage of backup digests.

The reviewer confirmed the Cargo import fix and found no new blocker in
the socket handling at `ded0beb`. Two operational follow-ups were addressed
in `92fe832`. The original merchant endurance mode is usable without the
new flag, and the export removes its private snapshot after the archive
sync, before restoring the verification copy. Check for private orphan
files after interruptions as described in the
[operator guide](lisp-rattle/README.md#operate-a-native-mock-store).

## Native single-host supervisor, 2026-12-19

A separate local AI reviewer inspected the supervisor, offline export,
migration tests and structured retry status change. The first pass
identified a readiness gap. The HTTP liveness path could keep returning
success when credentials were unusable. The Docker owner check now
also invokes the private probe. HTTP liveness alone governs automatic
restarts, so a slow backup cannot restart a responsive writer merely
by occupying its control socket. The isolated drill exercised this
distinction by temporarily changing synthetic key permissions.

The reviewer cleared the revised code for private mock rehearsal.
Export takes the writer lock only while copying the database. It cannot
prevent the previous service manager from restarting after it exits.
The [runbook](ops/native-bazaar/README.md) requires explicit fencing
during a switch. A buffered digest also avoids requiring Python 3.11 on
the exporting host. The review was local source inspection. It did not
certify a deployment, external payment integration or the Docker host.

## Fenced private handover, 2026-12-19

The separate local AI reviewer found that a final copy could disable
the original host before detecting an unsettled payment. A crash could
also leave retirement incomplete or allow return to two destinations.
The new explicit retirement path holds the writer lock during native
validation and retirement. It binds the final receipt to the renamed
configuration. Return requires the original private files, trusted digest
and a single durable claim. The ordinary copy command still releases
its lock without disabling the original writer.

A follow-up found that a failed restore could occupy the only reserved
volume. Restore now checks the image and version in a temporary directory
on that volume before publishing the shop. The reviewer confirmed this
fix by inspection. The author separately exercised rejection of a changed
key and successful retry on the same volume. The review cleared private
mock rehearsal only. It did not certify the host, payments or deployment.

The [handover instructions](ops/native-bazaar/README.md#interrupted-transfers)
assume one trusted operator with exclusive access to transfer paths.
A pre-claim interruption can leave sensitive partial output. Preserve the
original staging directory after a claim. Losing the volume or manually
starting independent copies requires separate disaster recovery.

Repeated interruption testing also exposed a discrepancy on a shared
Docker mount. The guest could verify old pending receipt bytes and
rename a newer file. The independent reviewer checked the resulting
host fingerprint requirement and found no remaining path for this
failure under the single-operator assumptions. Recompute the fingerprint
on the Mac for each resume or return, including the fallback directory
for a return. Never reuse a fingerprint after modifying transfer files.
The digest checks content consistency. It does not authenticate a user.

## Scheduled native jobs, 2026-12-19

The separate local AI reviewer found two ways the first monitor could
report success incorrectly. A healthy endpoint from another store could
satisfy the HTTP check. Invalid configuration could prevent a failed
probe from clearing the previous success. The scheduler now checks the
running Compose project's owner, volume identity, edge mount and exact
loopback binding. Configuration loading occurs inside the probe failure
handler. The reviewer confirmed both fixes by source inspection.

The [scheduled jobs](ops/native-bazaar/README.md#scheduled-checks-and-backups-on-macos)
require a trusted local operator, Docker engine and private directories.
No container receives the Docker socket. Preserve backup receipts and
mock credentials independently. A GUI agent cannot cover logout or host
loss. No external notification or independent audit was performed.
