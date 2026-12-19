# Local release verification

2026-12-17, Rust 1.94.1, Apple silicon, macOS 27.2.1. Scope is a single
trusted Lisp image running the bundled 100-product catalog. No public endpoint
or external deployment was involved.

## What was exercised

- The workspace passed 45 tests in each of debug and release on macOS (51
  after the compiler limit tests added on 2026-12-18). The
  separately selected load test is excluded from that count. Formatting,
  Clippy with warnings denied, shell checks, RustSec audit and both shell demos
  passed. The suite covers reader diagnostics, macro expansion, bytecode,
  tail calls, atomic reload, error recovery and host boundaries.
- Chrome with Playwright exercised an authenticated edit left open across a
  code publication, a highlighted price with the new value, conflict handling
  in a stale tab, cancel and delete. The editor fit 390 and 1280 pixel widths.
- The recovery drill exported and verified a live backup, edited the catalog,
  killed the app and recovered the later edit. Rollback preserved the edit.
  A separate restore returned the earlier data and code and rejected the old
  key. Twelve further forced stops between sending requests and reading replies
  checked that the acknowledged baseline or entire proposed edit survived.
  The publication version always matched the recovered page. The precise
  number of committed operations depends on timing.
- The offline x86-64 Linux container passed all 45 release tests (before the limit tests), another
  4,000 requests with 200 publications, and the Caddy TLS smoke test with
  hostname verification. A limited 4 MiB tmpfs was filled to force SQLite
  errors. Writes, publications and readiness failed. After space was freed
  the prior version survived a forced restart, and retries succeeded.
- The systemd unit verifier and Prometheus sample and rule checks passed,
  including recovery, storage, capacity, stale monitoring and error scenarios.
  These checks did not start a system supervisor or send real alerts.

## Full catalog load

Run `LISP_SOAK_ROUNDS=120000 ./scripts/verify.sh`. Four concurrent loopback
clients each issue sequential requests. Every tenth request edits that client's
product. Others read the shop or the editor. A fifth client publishes alternating
complete Lisp releases as fast as the control socket allows. Timings include
connection setup, waiting for the image, transport and client checks. The 96
initial products and post-run verification are outside the timed interval.

The final run served 480,000 requests in 185.26 seconds (2,591 per second)
with zero handler errors. The test checked all four final prices and full
catalog size after SIGKILL and restart. Sampled server RSS peaked at 9,472 KiB
across 167 samples.

| Operation | Count | Median | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| GET | 432,000 | 1.07 ms | 9.38 ms | 221.39 ms |
| POST /edit | 48,000 | 1.75 ms | 13.09 ms | 230.36 ms |
| Publish | 24,000 | 1.29 ms | 12.49 ms | 145.61 ms |

An earlier run at the same counts before the final probe and metric changes
averaged 4,255 requests per second. Neither run controlled for other host load.
This variation limits their use for capacity planning.

During the final run an independent backup and probe ran while the writer
served traffic. The request counter rose from 140,392 to 141,124 with zero
handler errors. I restored the archive to a fresh directory and verified
readiness at release 24,001, the exact 100 expected SKUs and the four edited
values against the workload's price sequence. The operator commands and RSS
sampling were additional observations outside the script.

## Coverage-guided fuzzing

2026-12-18, nightly Rust with cargo-fuzz 0.13.2 and libFuzzer, on the same Mac.
Run `scripts/fuzz.sh [seconds] [workers]`. Targets are in `fuzz/fuzz_targets`.

| Target | What it checks | Inputs | Edges | Failures |
|---|---|---:|---:|---:|
| `eval` | Arbitrary source, strict then permissive, on one image. A rejected batch keeps a sentinel binding and the image still evaluates. | 6,682,087 | 2,384 | 0 |
| `reload` | Up to 24 batches of redefinitions, macros, `set!`, failing batches, namespaces and calls. A rejected batch restores every binding to the identical value. | 276,331 | 1,852 | 0 |
| `json` | Parsing untrusted JSON never panics, and accepted input survives encode then parse unchanged. | 1,913,795 | n/a | 0 |

The eval run used six workers for 15 minutes with a syntax dictionary. The
reload run used two workers for 8 minutes. Failures include panics, aborts,
native stack overflow, out-of-memory above 4 GiB and inputs running over 10
seconds. Before this campaign, review found that a macro could embed each
previous function version in the next one, so dropping a long chain overflowed
the native stack. It also found that wide parameter lists compiled in quadratic
time. `crates/lisp/tests/limits.rs` covers both. The campaign found no new
failures. Edge counts plateaued, so longer runs of these targets would add
little. The HTTP and SQLite layers are not fuzzed.

## Bazaar store builder

2026-12-18, same Mac. All 60 workspace tests passed, along with formatting
and Clippy with warnings denied. Three of those tests are end-to-end runs of
`lisp-rs bazaar` over HTTP: one against a Stripe double, one with no key,
and one with the built-in payment simulator. `scripts/bazaar-browser.cjs`
passed in headless Chrome against a fresh local instance and against the
Tailscale HTTPS deployment. It covered sign-up, six products, a declined
then accepted test card, two paid orders, fulfilment and phone layouts, with
no console or CSP errors. The run caught one real defect, now fixed:
Chrome ignored the slug `pattern` attributes because of Unicode-sets syntax.
A theme fix was published to the running deployment as release 2, with no
restart. Real Stripe was not exercised because no test key was provided.

## Remaining launch checks

Use a native host of the intended size and a representative request mix
to set throughput, tail latency, memory and recovery targets. Repeat over a
full traffic cycle. The Linux run used emulation. The timed workload used
short local connections, four clients and no public TLS path. RSS sampling
can miss transient peaks. These measurements are local observations.

Before accepting customer traffic, exercise the actual ingress policy and
certificate renewal, supervisor restart, backup retention, independent
recovery destination and alert delivery. Set a maximum tolerable data loss
and restoration time and verify both with a full restore. Review authentication
and access boundaries for the store. The current design has one shared
merchant credential and trusts all Lisp developers. Multi-tenant hosting,
checkout and payment processing are outside the tested application.

## Storefront and VM comparison, 2026-12-18

On the same Mac, the baseline binary matched the previously installed Bazaar
binary (commit `60ab888`). Run `python3 scripts/bench-shop.py BASELINE CANDIDATE`
with both release binaries on the same machine. The script starts a disposable
instance per sample and compares the SHA-256 digest of each client's complete
sequence of response bodies. All requests returned the expected status and
all digests matched. The table shows medians of three samples, in requests/s.

| Eight local HTTP clients | Baseline | Candidate | Ratio |
| --- | ---: | ---: | ---: |
| Classic browsing | 19,665 | 56,782 | 2.89× |
| Classic browsing with cart | 19,402 | 44,793 | 2.31× |
| Six-product merchant | 19,034 | 56,352 | 2.96× |
| Uncached keyword searches | 14,054 | 32,913 | 2.34× |

Each worker warms the routes, then runs 80 cycles over persistent connections.
The cart workload creates eight separate sessions with identical contents before
timing. The result depends on catalog reuse. The slowest candidate cart sample
was 43,766 requests/s and the fastest was 52,940. Writes, remote latency and
payment processing are outside these rates.

In 11 alternating runs of the image benchmark, median time per host call went
from 194 to 87 ns and 1,000 tail calls from 72.816 to 23.886 µs. Recompiling a
definition was effectively unchanged at 1.941 and 1.924 µs.

The local gate passed 69 tests per profile, recovery, both demos, the separate
4,000-request soak with 200 publications, Clippy, formatting and dependency audit.
Chrome checked the merchant and Classic flows. It visited 50 homepage destinations,
verified 11 department tabs and decoded 34 listing and detail photos. Private
Tailscale checks also verified all six Fieldwork photos and identical Classic
homepage pixels after waiting for the background artwork to decode. Payments
remained simulated.

Counting Rust, Lisp, CSS and HTML under `crates/lisp/src` and `examples/amazon`
gives 10,539 lines at `fa9d5d1`, 10,331 at `60ab888` and 10,236 at `0e92bed`.
The count excludes separate test suites, benchmarks and tooling. The 50% goal is still open.

## Shared owner and durable writes, 2026-12-18

The original size baseline is `fa9d5d1`. It passes the original formatting check.
Count every Rust, Lisp, HTML and CSS file under `crates/lisp/src` and
`examples/amazon`, including inline tests, the new guard macro and the store's
templates. Separate test suites, lockfiles, build configuration, scripts,
images and generated artifacts are outside the count.

| Source | Lines | Bytes |
| --- | ---: | ---: |
| Original | 10,539 | 406,830 |
| Candidate | 8,787 | 379,275 |
| Candidate with original rustfmt settings | 10,112 | 395,754 |

The candidate contains 1,841 lines of runtime and compiler source, 1,432
in the shared host, 4,453 in commerce and 1,061 in the bundled store templates
and styles. The 120-column Rust style accounts for 1,325 lines of the difference.
With formatting held constant, 427 lines were removed (4.1%). The target is
5,269 lines. To reproduce the normalized count, copy the source tree into a
temporary directory, omit `crates/lisp/src/rustfmt.toml`, run `cargo fmt --all`
and repeat the same count. The host-free library has five distinct transitive
and direct dependencies on macOS versus 125 for the default build. Compare
`cargo tree --locked -e normal --prefix none --format '{p}'` with and without
`--no-default-features`, stripping repeat markers and counting unique package
versions excluding the root. This dependency reduction is separate from source size.

The library-only build passed 39 tests in each profile. An external Rust client
with default features disabled registered a native callback, preserved a
running total across a reload, and rolled back an invalid update. The full
macOS gate passed 72 tests
in each profile, formatting, Clippy, dependency audit, the recovery and editor
drills, the shell demos and a separate 4,000-request soak during 200 publications.
The suite now exercises state captured by a macro or initializer, an incompatible
state write, disconnect handling and a live change to the Classic tab renderer
followed by rollback. `scripts/verify-ops.sh` verified the systemd definitions,
Prometheus rules and recovery drill locally. Short coverage-guided fuzz runs
used two workers for 30 seconds per target. The final runs recorded
1,965,578 JSON inputs, 63,972 evaluations and 33,755 reload inputs without
a crash, timeout or out-of-memory failure. These were smoke tests.

The network-isolated Linux amd64 run under emulation passed 72 release tests,
the separate 4,000-request load test, TLS hostname and access checks, and
disk-full rejection followed by forced restart and a successful retry.
The emulated timings are excluded from the native comparison.

Chrome visited 50 destinations, tested all 11 Classic tabs, decoded the 34
listing and detail images, and exercised cart, receipt, checkout and merchant
flows. A separate browser test saved an edit left open during publication and
verified rejection of a stale edit. The Classic homepage screenshot matched the previous build's SHA-256
digest. The payment processor was a local simulator. The final soak ran at
6,007 requests/s with p99 of 1.48 ms for reads, 2.57 ms for edits and 2.01 ms
for publishing a release.

### Local timing results

These are local medians, with 15 rounds for the VM, five for durable writes
and three for eight-client browsing. Lower times and higher rates are better.
The original release was rebuilt from a local archive of `fa9d5d1`. The
previous release was `0e92bed`. The write comparison used
`scripts/bench-writes.py` and verified the final product after every restart.

| Workload | Original | Previous | Candidate |
| --- | ---: | ---: | ---: |
| Host call, ns | 207 | 87 | 86 |
| 1,000 tail calls, µs | 72.562 | 23.665 | 22.799 |
| Read through definition replacement, µs | 1.936 | 1.922 | 1.660 |
| Sample app, writes/s | 3,129 | 3,105 | 5,684 |
| Editor, writes/s | 2,146 | 2,202 | 5,864 |

For the byte-for-byte HTTP comparison we used `60ab888` as the baseline.
It includes the same 34 photos as the candidate. The earlier source baseline
had only two product photos and generated different markup. Its standalone
rates in the same workload order were 19,225, 19,149, 18,919 and 13,982
requests/s. All response digests matched across the three full-photo versions.

| Workload in requests/s | Full-photo baseline | Previous | Candidate |
| --- | ---: | ---: | ---: |
| Classic | 19,612 | 56,920 | 53,133 |
| Classic with cart | 19,360 | 48,819 | 49,997 |
| Merchant | 18,948 | 57,213 | 56,860 |
| Uncached search | 14,200 | 32,516 | 39,829 |

Classic and merchant medians fell 6.7% and 0.6% relative to the previous
release in this run. Sample ranges overlapped. Treat cached throughput as
variable and avoid inferring a general speedup from a single workload.

## Replica and isolation checks, 2026-12-19

Tested on the local Apple silicon machine. The host suite passed 76 tests in
each of debug and release and 40 library-only tests. The separate load test
does not count toward these totals. The refreshed RustSec scan of 202 packages
reported no findings. The systemd verifier, five alert rules, backup drill
and twelve interrupted edit and publication pairs passed.

- The Rust pool benchmark ran the same 20 million tail calls with one and
  four workers. Two release runs took 477 and 481 ms with one worker, and
  136 and 188 ms with four. These are CPU measurements, excluding compilation,
  database and network work.
- The [replica test](scripts/replica-test.py) passed on macOS and in a
  network-isolated Linux ARM64 container with a 1024 MiB virtual memory
  limit per Lisp process. Both used three etcd 3.7.5 processes, three Lisp
  processes and one proxy. The test checked the exact recovered catalog
  after losing the leader and then losing a second member. The latter
  refused both reads and edits. No cross-machine partition, physical host
  loss, redundant ingress or off-host restore was tested.
- The [Linux memory test](scripts/memory-test.sh) verified both kernel limits
  on a 512 MiB shop process and its readiness before and after a separate
  64 MiB process aborted on allocation. This does not isolate threads within
  an embedding application.
- The existing JSON, evaluation and reload fuzz targets ran for 100 seconds
  each with two workers. No crash, timeout or out-of-memory event was reported.
  These targets exercise core language paths. They do not cover the new
  etcd client, proxy or worker pool.
- The fast endurance rehearsal verified 150 requests and three forced
  restarts. The full time-based test requires its own terminal result.
  See [review scope](SECURITY-REVIEW.md) for the open checks.

The final local release run of `LISP_SOAK_ROUNDS=100000 bash scripts/verify.sh`
passed 360,000 reads, 40,000 edits and 20,000 concurrent publications in
66.58 seconds on the packed 100-product SQLite editor. It checked request
and error counters, release retention, readiness and recovered catalog values
after a forced restart. This throughput does not describe the replicated mode.

## Native Bazaar rendering

2026-12-19, private mock store, release 6. The macOS arm64 host was built
from `54250b6`. The Rattle executable came from `a429576`, whose only
additional change enabled constant evaluation for the CLI build rule.
The Rattle compiler was built on x86-64 Linux from upstream revision
`3237c1496bb7566637d2bacf51c67d8c984d4e56`. Its stage 4 and 5 builds
matched. The Rattle CLI used O3 and the default proof checks. Rebuilding
from a clean source archive with the same Bazel cache gave the same SHA-256.

| Artifact | SHA-256 |
| --- | --- |
| Rattle compiler | `f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0` |
| Rattle CLI and verdict executable | `1741e909025dab9c1a1ebaf22e84eaa90920c3801f597a664396270b8f8547e3` |
| Cargo store host | `cf4b8d3dec96b988b766632bf605e9b8df9ea75ccd849522bf715ff2ad10c00d` |

The native gate checked the resource debit contract, built the executable
and passed 14 engine tests plus five external CLI tests. The release host
passed 96 tests on each of macOS and Linux. All eight Linux commerce tests
also passed with the verified CLI as the renderer. The Mac ran the same Linux
binary in a local, network-disabled container. A disposable shop retained 12
synthetic paid orders across 12 renderer terminations and five host restarts.
Chrome exercised both shops, 34 photos, 11 departments, eight viewport
widths and two mock payments. A separate 48-hour test started after those
checks. No long-duration pass is claimed here.

On the private store, the executable behind the running worker matched the
verdict hash. Two uncached HTTPS requests to Classic and Fieldwork advanced
the same worker's render count by two. The store, products, variants, orders,
order items, mock sessions, mock refunds, events and releases matched the
pre-switch snapshot in both directions. Payments stayed in mock mode.

### Comparing renderers

From the repository root, use the [native build and launcher instructions](lisp-rattle/README.md)
and run the following against disposable fixtures.

```sh
python3 lisp-rattle/renderer_test.py "$host" "$launcher"
python3 scripts/bench-shop.py "$host" --renderer "$launcher"
python3 scripts/bazaar-endurance.py --host "$host" --renderer "$launcher"
```

Median HTTP requests per second on this Mac with eight loopback clients,
80 measured cycles and three alternating samples. The benchmark checks
response hashes, rendering mode, launcher identity and restart count.

| Workload | Embedded | Native Linux worker on Mac |
| --- | ---: | ---: |
| Classic | 51,741 | 29,749 |
| Classic with cart | 47,603 | 28,799 |
| Merchant | 46,425 | 45,868 |
| Uncached search | 30,558 | 4,318 |

The worker measurements include JSON transport, process scheduling and x86
translation. They cannot establish the cost of the compiler alone. The
container engine must be available when the store starts. Keep the previous
host and configuration for rollback. Both hosts here use schema 3. Switch
back using the current database to preserve subsequent purchases.

**Scope remains private evaluation.** The Rattle verdict covers the compiled
program under the toolchain's assumptions. It does not establish business
correctness, secure deployment or high availability. The trusted Rust host,
SQLite, Docker, the bootstrap and machine translation remain outside the
application proof. See [release review](SECURITY-REVIEW.md) for open checks.

## Native Classic shopping

On 2026-12-19 the private mock store switched to `7a35b0f` with
`classic/2`. The active Lisp release stayed at 6. Use the host and worker
from the same build. The preceding renderer protocol is incompatible.

| Artifact | SHA-256 |
| --- | --- |
| Native Rattle CLI and verdict executable | `7fa71c290a122d8542b0b23314e123a0962ba401f63cb254a0692b1d93144956` |
| macOS arm64 host | `17bedd8f1fa5c76fa923c8ee4a231d85ec3ef7dc85ba72f14a5e1288283125c7` |
| Linux x86-64 host | `38feb21b70881e61f9dc185d3801864810ba287108cc4cf2a4df84412049899a` |

The native build passed the proof check, 14 engine tests, five external CLI
tests and the session suite. The host passed 97 release tests on each OS
and all eight Linux commerce tests with the native worker. The Mac gate
also passed 42 minimal tests, lint, dependency audit and the application
soak with 16,000 HTTP requests and 800 publications. Linux checks included
TLS, disk exhaustion and a separate process under memory pressure.

On both platforms the [fault test](lisp-rattle/renderer_test.py) rejected a
stale sequence and a same-revision foreign update. After a truncated reply,
the reopened database had exactly one Classic order. Each short endurance
run took 11 synthetic merchant orders through 11 worker terminations and
five host restarts. Chrome exercised 11 tabs, 34 photos, eight viewport
widths and two mock payments on a disposable instance. The final build's
48-hour run started at 05:18 Bangkok time on December 19. It remains pending.

The [upgrade rehearsal](scripts/check-bazaar-upgrade.py) paired the previous
host with its own launcher and read a synthetic cart before and after the
candidate restart. The live worker's executable matched the verdict hash.
Two uncached HTTPS requests advanced the process render count from 55 to 57
and the Classic count from 48 to 49. Live checks covered all 34 JPEGs, 11
departments and six Fieldwork products. The nine tables listed above and
`classic_sessions` matched the pre-switch snapshot in both directions.

The same eight-client benchmark checked matching body hashes. Median
loopback throughput in requests per second follows.

| Workload | Embedded | Native Linux worker on Mac |
| --- | ---: | ---: |
| Classic | 51,356 | 31,470 |
| Classic with cart | 46,738 | 30,398 |
| Merchant | 45,172 | 45,327 |
| Uncached search | 30,138 | 4,213 |

Uncached search remains the largest performance gap. The private deployment
continues to depend on Docker, the Rust host and local SQLite. The proof
covers the specified resource accounting contract. Checkout correctness,
host security and availability still require separate evidence.

## Native merchant execution

On 2026-12-19 the private mock store switched to `cb2d9a2` with
`classic/2` and `merchant/1`. Storefront release 6 and SQLite schema 3
stayed in place. These hashes identify the final artifacts.

| Artifact | SHA-256 |
| --- | --- |
| Native Rattle CLI and verdict executable | `d625078d08fa97e2acd491017e2a07b55604abb2e9fc44b0d6b16e5774e0cc84` |
| macOS arm64 host | `2aebc8175856fd87695cd56422cf4ba7122f9fb00f77988479ed5d668504b109` |
| Linux x86-64 host | `463597fdaa423af2fcc29b300c4fefb554e116bc28552a6dbe722b4fa87c2b84` |

The native gate passed the proof checks, 14 engine tests, five external CLI
tests and the [session suite](lisp-rattle/session_test.py). The latter
exercises two stores, separate draft and published programs, design restore,
per-unit discount rounding and 200 products with 12 variants each. The
host passed 97 release tests per OS, 42 minimal tests and all eight commerce
tests with the native worker. Dependency audit, TLS, disk-full recovery and
an isolated Linux allocation failure passed.

On Linux and macOS the [fault suite](lisp-rattle/renderer_test.py) checked
the stale and interrupted Classic cases above. It also injected a one-cent
price mismatch and an incorrect draft offer. A separate local Chrome check
submitted the 503 retry form. Name, headline, source, subtotal and quantity
survived. The shopper saw the prior design until the second submission
succeeded. Chrome also covered both storefronts, eight widths, 34 photos,
11 department tabs and two mock payments.

Both short runs completed 11 synthetic merchant orders, 11 worker kills and
five host restarts. A 48-hour disposable run with the final pair started at
05:28 Bangkok time on December 19. Its first checkpoint passed. The
long-duration result is pending. Separate local tests checked systemd units,
Prometheus rules, backup recovery and the generic application's three-member
replica failover. The private Bazaar store remains a single SQLite host.

After activation the executable inside the network-disabled worker matched
the verifier output. Two live Fieldwork requests advanced merchant renders
from 17 to 19 and checks from 2 to 3. A Classic search advanced Classic
renders from 48 to 49. All 17 sampled Fieldwork pages matched pre-switch
response hashes, including the cart, filters, sorting and all six products.
All 17 application tables matched the pre-switch snapshot in both directions.
No shopper writes were needed to verify the live service.

Median loopback requests per second with the eight-client benchmark above
and matching response hashes follow.

| Workload | Embedded | Native Linux worker on Mac |
| --- | ---: | ---: |
| Classic | 50,663 | 32,354 |
| Classic with cart | 47,129 | 29,793 |
| Merchant | 45,438 | 45,260 |
| Uncached Classic search | 30,535 | 4,398 |

These are warm synthetic workloads except for the search case. They do not
measure production traffic or establish a checkout throughput guarantee.

## Native search and live reload

The private mock store switched to `c4696fc` on 2026-12-19. It uses
`classic/2`, `merchant/1` and `search/1`. The host and worker must be
upgraded together. Storefront version 6 and database schema 3 stayed in
place. The macOS host still runs Rust for HTTP, authentication, persistence
and payment processing.

| Artifact | SHA-256 |
| --- | --- |
| Native Rattle CLI and verdict executable | `ef05bd4305c5e4cc16187e8723ecac07ec054d293539368d2735bf127c872421` |
| macOS arm64 host | `871175baf7194c863d0a6c0b2b9d7ab0f91d1d7e7f09319302b0ce941afad1ef` |
| Linux x86-64 host | `10e4f1ca9c553c267075b4694bb335b137d49fcb07cd9eac01b6397dcd2bfa1d` |

The native proof gate, 15 engine tests, five CLI tests and session fixtures
passed. The host passed 42 minimal tests and 97 debug tests on macOS and
97 release tests on each OS. The eight commerce tests also passed against
the native worker. The release checks covered dependency audit, TLS, disk
exhaustion and a separate Linux allocation failure. The generic app handled
16,000 requests and 800 live publications in its load test.

The initial optimization in `ebf014a` expanded tab links too early. The
existing live redefinition test failed on both systems. The final build
calls the tab function at runtime. Publication and rollback now check
both home and keyword search. [Fault tests](lisp-rattle/renderer_test.py)
verified that equally recent sessions kept their private ratings and wish
lists separate. Missing or misnumbered results retired the worker.
[Independent source review](SECURITY-REVIEW.md#native-search-review)
and the session fixtures cover per-visitor failure handling.

On each OS a disposable short run completed 11 synthetic merchant orders,
11 worker kills and five host restarts. Chrome covered eight viewport
widths, two mock purchases and a failed preview followed by a successful
retry with the five draft fields preserved. A separate 48-hour synthetic
run started at 05:44 Bangkok time. Only its first checkpoint is confirmed.

The upgrade rehearsal opened copies with both host and worker pairs. The
live worker executable matched the verified CLI digest inside the isolated
container. All 31 sampled HTTPS responses matched their pre-switch hashes.
The 34 Classic product images matched the local JPEGs, all 11 department
tabs showed their active state and all six merchant products loaded. Four
rounds of eight synchronized Tailscale searches returned each caller's own
marker. Counters advanced by 32 searches in eight groups without a worker
restart. All 17 application tables matched the pre-switch snapshot.
The live probes were read-only.

### Search measurements

Run the [benchmark](scripts/bench-shop.py) with the two host and launcher
pairs on the same machine. It alternates three samples, verifies body hashes
and launcher identity, and rejects worker restarts. The first cycle warms
the connections and counts toward worker calls only.

```sh
python3 scripts/bench-shop.py "$host" --renderer "$launcher" \
  --previous "$old_host" "$old_launcher" --workload 'uncached search'
for clients in 1 8 16; do
  python3 scripts/bench-shop.py "$host" --renderer "$launcher" \
    --previous "$old_host" "$old_launcher" --workload 'uncached search' \
    --clients "$clients" --latency
done
```

Eight loopback clients reached 4,396 requests/s on `cb2d9a2` and 8,080 on
`c4696fc`. A second comparison gave 4,366 and 7,882 respectively. The
candidate rendered all 5,184 pages per trial in 1,297 calls. It did not
cache query results. The embedded renderer on this Mac still handled
30,321 uncached searches/s in the separate same-host comparison.

With individual latency measurement enabled, median rates and the median
of three per-run p99 measurements were as follows.

| Clients | Previous req/s | Candidate req/s | Previous p99 µs | Candidate p99 µs |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2,969 | 3,120 | 471 | 458 |
| 8 | 4,425 | 7,896 | 2,162 | 1,395 |
| 16 | 4,406 | 9,153 | 4,414 | 2,468 |

At 16 clients the candidate ranged from 4,926 to 10,225 requests/s.
The slowest sample had a 6,172 µs p99. These numbers include architecture
translation, process scheduling and socket traffic on the development Mac.
They provide no guarantee of sustained throughput, checkout latency or
public production readiness.

## Native payment decisions

On 2026-12-19 the private mock store switched to host and worker
`29f9de4`. They require `payments/1` in addition to the earlier capabilities.
The deployment retained storefront release 6 and schema 3. This is a
single-host private evaluation with a Rust HTTP and SQLite host. The
native worker runs in a read-only, network-disabled Linux container on
the Mac.

| Artifact | SHA-256 |
| --- | --- |
| Rattle CLI and verifier output | `4901ce6341a19702f179358891a699f5e7c302d85585b6c373d49376e41450de` |
| macOS arm64 host | `31497de5ceb150866b5c03ae77983e9a5f88936be66ef2ef81dee83a476915a6` |
| Linux x86-64 host | `e32e6e432d152425af328c33ade3b3e7713edf01e718aa11eb28b697f10dafaf` |

The native build passed the compiler checks, 16 engine tests, five CLI
tests and [session fixtures](lisp-rattle/session_test.py). The contract
on the shared budget operation does not prove the checkout rules. The
host passed 97 release tests on each OS, plus 42 minimal and 97 debug
tests on the Mac. Eight commerce tests passed with the native worker.
Dependency audit, TLS, disk exhaustion and isolated Linux allocation
failure checks passed. The generic application load test ran 16,000 HTTP
requests with 800 publications.

In disposable stores, the [fault suite](lisp-rattle/renderer_test.py)
sent authenticated mock notifications through the HTTP handler. A false
expiry left two units reserved, two items in the cart and the order
pending. A one-cent error in a refund response left the order paid with
zero credit and a refresh due. Neither failed attempt consumed the event
ID. Corrected deliveries and duplicate replays produced one paid transition
and one refund of 3,400 cents. The suite also checked the exact fields
crossing the socket, rejection of a positive order marked as requiring
no payment, inconsistent event status, wrong currency and missing intent.
A bad readiness response retired the worker. The next probe succeeded.

Both short endurance runs completed 11 synthetic merchant purchases,
11 worker kills, five host restarts and a final snapshot check. Chrome
covered eight widths, two mock purchases and recovery of a saved draft
after a failed preview. All four benchmark workloads returned matching
response hashes. The eight-client native search median was 7,272 requests
per second during this run, with the short endurance test running too.

The upgrade rehearsal opened disposable copies with the new pair and
the previous pair. All 31 sampled live responses matched their earlier
hashes. All 17 tables matched the snapshot, including four order records.
The 34 JPEGs, 11 department tabs and six Fieldwork product pages passed.
Thirty-two synchronized live keyword searches completed in eight worker
calls. Three consecutive readiness probes checked paid and partial-refund
decisions on the same native process. They left `payment_checks` at zero.
No live shopper transaction was created for verification.

At 05:55 Bangkok time a fresh 48-hour run started on a disposable database
with the same host and CLI digests. Its first checkpoint passed. The final
result is pending. The local evidence directory is
`target/rt-lab/native-settle`. Require a terminal `pass` in `long.log`,
the pinned build and test launcher, and a zero in `long.exit`.

## Durable native applications

On 2026-12-19 the native CLI at `078eead` and its Rattle verifier output
both had SHA-256 `4d61d42d10e0941722f357d15445321f3237216cf596a443013758f4c2e82edd`.
The Linux x86-64 build passed 16 engine tests, five external CLI tests,
the existing session fixtures and [durability tests](lisp-rattle/durable_test.py).
The macOS portable preview passed 58 compiled tests and the Python fixtures.
The compiler checks do not establish the correctness of the filesystem,
digest or socket protocol. The Rust host gate at `e846a02` passed 42 minimal,
97 debug and 97 release tests, dependency audit and 16,000 HTTP requests
with 800 publications. That gate predated a change in the shared socket
client. A subsequent Cargo rebuild found a CLI-only import in that change.
The standalone listener has since moved to its own CLI module. Do not use
the host gate at `e846a02` as evidence for building the host at `078eead`.

- The runner retained an acknowledged edit after SIGKILL. Ten stops with
  varying delays after delivering an edit or publication recovered either
  the complete old or new image. Each complete success reply required the
  new image. These process tests do not simulate a sudden physical power loss.
- A separate network-isolated run with a 4 MiB tmpfs rejected writes,
  snapshots, readiness and publication on a full filesystem. When only the
  inactive source bank fit, the state record stayed byte-identical. After
  freeing space and reopening, the old state was readable and retries worked.
  Reproduce by passing `--pressure /pressure` to the durability test after
  the binary path, with an empty disposable 4 MiB tmpfs mounted there.
- Twenty parallel edits persisted. Six publications raced from one base
  version, one succeeded and five returned stale-version errors. A dropped
  reply preserved the edit through restart. The client rejected a partial
  success reply. An unfinished request timed out without changing data.
- The suite compared bank digests against Python hashlib for all 64
  input-length residues modulo 64. It rejected wrong digests, truncated
  records, symlinks and changed file identities. Both builds produced
  the same snapshot digest in the [documented example](lisp-rattle/README.md#durable-applications-and-the-owner-socket).
- A disposable Bazaar using this native worker passed the renderer fault
  suite with mock payments, including cart retention, rejected price and
  settlement mismatches, refund retry and worker restart. At that point the
  private store was on the separately verified `29f9de4` host and
  worker. Its SQLite database does not use the new directory format.

The short integration run using the `e846a02` host and `078eead` worker passed
869 requests, 17 mock orders, 17 forced worker stops, nine host restarts
and a final snapshot check in 55.55 seconds. This is separate from the
48-hour run of that earlier pair. Local test logs are under
`target/rt-lab/native-durable`.

## Native merchant carts

On 2026-12-19 the private mock Bazaar switched to host and native worker
`0c845e8`. The storefront remained on Lisp release 6. This release adds
`cart/2` to the worker handshake. The Rust host still owns HTTP, credentials,
SQLite and the simulated provider. The native worker checks additions,
edits, remaining receipt units and paid deductions. Readiness exercises
all four operations with fixed data. The host reports `cart_checks` separately
from readiness. The two compilers share cart source, so agreement cannot
establish the business rules independently.

| Artifact | SHA-256 |
| --- | --- |
| Rattle CLI and verifier output | `cb6460b9b557ca00cbf624c50e0be96c8286b4b0ea1375b7f69c90f214ef9440` |
| macOS arm64 host | `2f396e400a15c7e8aee070e9afc7b686c435c67b025433cb5c71544be4bfb51d` |
| Linux x86-64 host | `7e113100efebdedc465d8ce98d4c644c5b66ae1eea8e39c5c620105695a483df` |

The same tree passed 18 native engine tests, five external client tests,
the standalone fixtures and 60 compiled preview tests. A flaky socket test
had closed immediately after sending without confirming that the server
accepted the command. The revised test reads the first reply byte before
disconnecting, then verifies the committed edit across a restart. It passed
three additional runs on macOS and a native run with a full 4 MiB tmpfs.
The shared socket client builds under Cargo again.

The Mac host passed 42 minimal, 101 debug and 101 release tests, formatting,
Clippy, dependency audit and a separate 16,000-request soak with 800
publications. The offline Linux host passed 101 release tests, TLS and
disk exhaustion checks. All eight Linux commerce tests passed again with
the native worker. A disposable store completed 873 requests, 17 purchases,
17 worker kills, nine host restarts and a final snapshot check in 55.61
seconds. Chrome checked 50 homepage destinations, 11 tabs, 34 photos,
eight viewport widths and two merchant mock purchases.

The [fault tests](lisp-rattle/renderer_test.py) supplied incorrect worker
responses for all four cart actions. An incorrect paid deduction left the
order pending, preserved the cart and left the event ID available for retry.
After removal and re-addition, successful settlement and duplicate delivery
preserved the new item. Separate database tests interrupted a multi-line
update, reopened a reduced cart, repeated the legacy upgrade and checked
stock restoration after expiry. The [review record](SECURITY-REVIEW.md#merchant-cart-review-2026-12-19)
describes the historical limits.

Before activation both builds opened disposable store copies. The live
store had zero pending orders. A backup was captured and its digest checked.
After activation all 31 sampled pages matched their previous hashes. All
17 existing tables matched the snapshot, including four orders. The new
`cart_deductions` table was empty. Live verification also checked the worker
digest inside its read-only network-disabled container, all 34 JPEGs, 11
department tabs, six Fieldwork products and 32 concurrent searches in eight
worker calls. No live cart mutation or purchase was needed.

At 06:23 Bangkok time on 2026-12-19 the deployed pair started a separate
48-hour synthetic run. The first checkpoint passed. Its result remains
pending. Local logs are under `target/rt-lab/native-cart`. Require a final
`pass` event in `long.log`, the pinned build and test launcher digests,
and zero in `long.exit`. Earlier runs in other directories use other builds.

## Standalone native web editor

On 2026-12-19 the Linux x86-64 build of `9ff3fe7` and its verifier output
both hashed to `64b23ea88a9dfb6a63193907fae371be8d2c9b2dac1e9d6a19c99efdb02fd3f8`.
The Bazel engine suite passed from cache and all five external client tests
passed. The native CLI passed the session, commerce, storage and FastCGI
fixtures. The portable preview passed 60 compiled tests and the fixtures.
The host passed 42 minimal, 101 debug and 101 release tests, formatting,
Clippy, dependency audit and a 16,000-request HTTP soak with 800 publications.

- [Direct socket test](lisp-rattle/web_test.py) covered fragmented records,
  oversized paths, simultaneous edits, a stalled client, changed credentials
  and sockets, failed staging, a 32-byte file limit, rollback, restart and
  restore with a fresh key. One of 16 competing edits committed. The
  extended fixture occupied all four responders. The owner probe completed
  before their timeouts and the queued catalog request then succeeded.
- [Load test](lisp-rattle/web_load.py) on the native Linux builder completed
  4,000 requests with 400 writes and 40 publications across eight clients.
  One short run measured 11,162 requests/s, p50 0.56 ms, p99 3.26 ms and
  5,144 KiB peak resident memory for the server. The recovered version and
  catalog matched. This measures local FastCGI traffic, excluding Caddy,
  TLS and browser rendering. It is not a sustained capacity estimate.
- [HTTPS and browser harness](scripts/verify-native-web.sh) at `333f25c`
  ran the same binary and Caddy in offline Linux amd64 containers on macOS.
  OpenSSL verified the disposable certificate and name. The test filled a
  4 MiB image volume, observed failed probes and writes, freed space, saved,
  published, killed the owner, reopened and rolled back. Chrome used an
  isolated context accepting the temporary self-signed certificate and a
  loopback relay into the container. Both hosts passed add, edit across
  publication, stale and unconfirmed writes, failed refresh, delete, cancel
  and narrow and wide layouts. Playwright simulated an unconfirmed response
  after a successful commit. `python3 -B lisp-rattle/web_fault_test.py`
  separately injected a post-rename failure in a disposable portable build.
- The same candidate served a **disposable** Bazaar as its native renderer.
  All eight release commerce tests and the worker discrepancy tests passed.
  A 55.57-second synthetic run passed
  1,619 requests, 49 mock orders, 49 worker kills and 25 host restarts.
  Logs are under `target/rt-lab/native-web`.

The private Tailscale Bazaar remains on `0c845e8` at Lisp release 6. Both
storefronts returned 200. A Classic search advanced the running worker's
search and render counters by one. The running container mounted the
verified `cb6460b9…` executable and had networking disabled. The standalone
editor has its own image format. No live database migration or cutover
occurred during the editor tests. The [long run above](#native-merchant-carts)
still applies only to the deployed pair.

## Native checkout and inventory

On 2026-12-19 the private Tailscale Bazaar switched to the host and worker
from `64fcc7074dc7a205d53f3c9d4954355ea5205fb7`. The owner published
`examples/amazon/theme.lisp` from release 6 to release 7. Its source matched
the committed file. This keeps the Rust HTTP and SQLite host and mock
payments. The native worker plans checkout stock and pricing. SQLite
applies the approved reservation atomically.

| Artifact | SHA-256 |
| --- | --- |
| Native Rattle CLI and verifier output | `96e3139fc8a1adadf45a483fa03af0dab3c46f9b7ced4c6f9c97f656ca801e56` |
| macOS host | `b306f5c61b57480a1f177dfa690a4da210cff79b060cf5760bec25416ec63054` |
| Linux host | `98227a31a303f648a5faea76548eb1b50964eb645b792405641cb53f2fe221c8` |

- The native engine, external clients, session, checkout, storage and
  FastCGI fixtures passed. The portable preview passed 60 compiled tests
  and the fixtures. The Mac gate passed formatting, Clippy, 42 minimal,
  102 debug and 102 release tests, dependency audit, and 16,000 requests
  with 800 publications. Linux passed 102 release tests, TLS and disk
  exhaustion checks. All nine commerce tests passed again with the native
  worker on Linux. See the [review findings](SECURITY-REVIEW.md#checkout-and-stock-review-2026-12-19).
- Disposable Chrome tests covered 50 destinations, all 11 department tabs,
  34 photos, eight viewport widths and two mock purchases with basket
  reviews. A separate 71.32-second test completed 2,064 requests, 61 mock
  orders, 61 worker kills, 31 host restarts and a snapshot check.
- On private copies the new pair opened the prior release, published the
  new theme, retained a reviewed cart across restart and rolled back.
  The old pair reopened the original copy. The live snapshot digest was
  checked before activation. After activation all 16 non-release tables
  matched it. Only release 7 and the live pointer changed. HTTP responses
  for 31 sampled pages matched before and after the binary and theme
  changes. Live HTTPS checks verified all 34 JPEGs, 11 active tabs and six
  merchant products. Eight simultaneous clients performed 32 searches in
  eight worker calls. No purchase or cart edit was made on the live store.
- At 06:55 Bangkok time on 2026-12-19 the deployed binaries began a fresh
  48-hour run with a synthetic store. Its first checkpoint included one
  reviewed checkout and one worker kill. Results remain pending. Check
  `target/rt-lab/reserve/long.log` for a final pass with build `64fcc70`
  and the test launcher digest recorded in `smoke.json`, and require zero
  in `long.exit`. Earlier runs use different binaries.

## Native mock checkout recovery

2026-12-19, private Bazaar, host and worker source `e26ccb8`, Lisp release 7.
The pair requires `payments/2`. Rust still owns HTTP, authentication, SQLite,
provider transport and the mock ledger. This rollout keeps payments in mock
mode. The native verdict checks the declared resource contract. It provides
no proof of payment correctness or security of the complete application.

| Artifact | SHA-256 |
| --- | --- |
| macOS host | `511a0a8f7dcdcf461d8c93d144f101fab0c0753e9b632b9849d5d43e599c1db9` |
| Native Linux worker and verdict output | `e0ce626a73ffc453ebf7d016efc9275d39875d262ff6b67bfd57a45f8ea0776c` |
| Installed launcher | `2ac5fa61f82678283bb27d1435fad7fc1f70d9271626131c1b06b74d8faee03f` |
| Test launcher | `27e9b59342e792c9c88d6bdd8558602c1c9e3c9f3c50c57cd596eb88eee72463` |

- The native engine and external fixtures passed. macOS passed 42 minimal,
  103 debug and 103 release tests, formatting, Clippy, audit and 16,000
  catalog requests with 800 publications. Linux passed 103 release tests,
  TLS and full-disk recovery. All nine commerce tests passed again with the
  native worker on Linux.
- The [handoff suite](lisp-rattle/handoff_test.py) passed against the installed
  launcher on disposable data. It interrupted creation before commit, injected
  a wrong total and an insert failure, lost a committed redirect, restored
  the original link and completed a single payment. It also rejected a legacy
  ledger mismatch and exercised both [review findings](SECURITY-REVIEW.md#mock-checkout-recovery-review-2026-12-19).
  A separate disposable run rolled back to `64fcc70` with an outstanding
  marker, advanced the expiry fixture, and returned to `e26ccb8` with exactly
  one stock restoration. The database test covers early recovery eligibility
  at 29 and 30 seconds and protects external and already claimed orders.
- Chrome covered 50 destinations, all 11 departments, eight viewport widths
  and two mock purchases. A 70.56-second run passed with 2,112 requests,
  62 mock purchases, 62 worker kills and 31 host restarts.
- The previous host reopened a pre-upgrade copy. The live switch started
  with zero pending orders or unresolved events. All 18 existing tables
  matched the verified snapshot, including the published theme. The added
  `mock_handoffs` table was empty. All 31 sampled pages matched byte for byte.
  HTTPS checks covered all 34 photos, 11 tabs and six Fieldwork products.
  The running worker executable matched the native digest. Eight concurrent
  clients made 32 searches in eight worker calls. No live purchase was made.
- At 07:09 Bangkok time a new 48-hour test began on synthetic data with
  this exact host and worker. Completion requires a final pass in
  `target/rt-lab/handoff/long.log` for this build and test launcher with
  zero in `long.exit`. Earlier tests cover other releases.

## Standalone Classic, 2026-12-19

The [native store build](lisp-rattle/native-store.sh) ran on x86-64 Linux
with the pinned Rattle compiler and the SQLite amalgamation from the locked
Cargo dependency. The executable from `e18d7ee` has SHA-256
`286354df24ba6efd122c449f0530a14173653780a0c793597563763ec8b9fd8f`.
It serves Classic through Caddy and SQLite without the Cargo application
host. Its foreign-linked target has proofs disabled. The independent CLI
gate passed the engine, editor, storage, session and FastCGI suites. Its
CLI and verdict output both had digest
`373eaa4b464a628cbd05bdfdc7aff2a443a43b6991d7263903e73859c3ceb145`.
The portable suite passed 60 compiled tests and the external fixtures.

- The [store tests](lisp-rattle/store_test.py) ran natively on Linux, with
  the Linux binary under local emulation and with the macOS preview. They
  cover asset digests, owner exclusion, directory drift, catalog drift,
  expired visitors, a failed session update, a read lock blocking commit,
  and 12 concurrent submissions of one reviewed basket. One received a
  receipt, 11 received conflicts, and exactly one order survived restart.
- Four readers checked 480 cart pages during 40 live publications.
  A rollback created version 42. Versions 10 through 42 and the shopper's
  item persisted across forced restart. A separate exercise used the native
  CLI's `send` command to perform the same publications.
- On disposable stores, the previous Cargo host created a basket, Rattle
  placed the order and Cargo reopened the receipt. The home page, basket,
  search results, item and receipt matched byte for byte. Pending merchant
  work prevented a subsequent handoff. Standalone v1 migration kept a
  visitor basket and advanced the schema to v2.
- [The TLS drill](scripts/verify-native-classic.sh) used an isolated 4 MiB
  store volume. With the volume full, the previous candidate exited and
  returned 502. The corrected executable returned 503 without redirecting,
  served the intact cart and accepted the retry without a restart. After
  a forced stop, another submission returned 409 and the receipt remained
  available. Hostname verification, origin checks and secure cookies passed.
- Chrome through Caddy exercised 50 homepage links, 11 departments on
  desktop and mobile, 34 product photos, eight widths and mock checkout.
  The general CLI also passed the separate HTTPS editor, full-disk,
  publication, crash recovery and rollback drill.

The [review scope](SECURITY-REVIEW.md#standalone-classic-review-2026-12-19)
is private mock use. This executable has not replaced the live paired
Bazaar deployment. The existing 48-hour run covers the paired binaries,
not this standalone store.

## Native mock Bazaar buyers, 2026-12-19

The Linux x86-64 Rattle build of `07222f7` produced `classic_store`
with SHA-256
`4fb29c2c62d5b1873f2a8d8215043417a7156c77c3dc115e4f4c76441c39421f`.
The build ran on the AVX2 builder. The cross-host and browser tests used
that executable under Docker on the Mac with disposable databases.
See the [reproduction steps](lisp-rattle/README.md#native-mock-bazaar).

- The [cross-host suite](lisp-rattle/market_test.py) compared catalog,
  search, two product pages, promotion, cart review, CSS, images, checkout
  and receipts. A native-only failure originally showed a single option as
  68 characters. Explicit JSON conversion around the aggregate fixed the
  result on both SQLite builds.
- Twelve competing checkout POSTs produced one redirect and eleven 409
  responses with a link to the same open session. Twelve payment attempts
  produced one success and eleven 410 responses. An injected session
  insert failure left stock, order numbering and the ledger unchanged.
  An injected settlement failure left payment open for a successful retry.
- A different basket with the same total required a fresh review.
  Reducing and re-adding a quantity during checkout preserved the new unit
  after settlement. Draft products and another merchant's variants and
  receipt were inaccessible. Confirmed cancellation and expiry each
  returned stock once. A separate idle check observed the timer release a
  reservation without an HTTP request.
- The Cargo and native processes took exclusive turns on the same v3
  fixture. Each could finish a checkout started by the other, and the
  original receipt survived process termination. Foreign key and integrity
  checks passed. Invalid mock configuration, changed credentials,
  mismatched historical amounts, cross-merchant references and invalid
  reservation counts prevented startup.
- [Chrome with Caddy](scripts/verify-native-market.sh) passed at 1280 and
  390 pixels. It checked style sheets and image decoding, saved products,
  a two-unit purchase discounted to $25.50, decline, retry, receipt reload
  and secure cookies. The separate Classic TLS, full-volume, forced stop,
  replay and 40-publication tests also passed on this binary.
- The separate native CLI and its verdict executable both had SHA-256
  `4af9eb084bc9747f99e36c151c5dadbb9d5fa23bc431d446117b9da2884b325f`.
  Its 18 native engine tests, five external CLI tests, session, durability
  and FastCGI suites passed. This verdict does not cover the SQLite host.
- The portable preview passed 60 tests. The Cargo gate passed 42 minimal,
  103 debug and 103 release tests, the 16,000-request catalog workload,
  formatting, Clippy and dependency audit. These are separate workloads
  and do not measure native checkout throughput.

The [independent local review](SECURITY-REVIEW.md#native-mock-bazaar-buyer-review-2026-12-19)
covers private mock testing. A 48-hour isolated workload started on this
binary with the `de30b31` harness. A checkpoint is partial evidence. Require
the final report, successful Cargo reopening and zero exit status. The
existing paired-host endurance run has a different binary and workload.

The private Tailscale store remained on release 7 with the paired host
`e26ccb8`. Read-only verification matched 34 JPEGs and their product
pages, 11 active department tabs and six Fieldwork products. Uncached
queries advanced the native worker's render count from 179 to 214 with
the same PID and zero restarts. The 18 pre-existing database tables
matched the pre-activation snapshot. No standalone cutover occurred.

## Native merchant store, 2026-12-19

Release candidate `38ebbcc` compiled with Rattle on Linux x86-64. The
SQLite and Argon2 linked store SHA-256 was
`e9d29c1e310925edeabbf0ecb0098c23596785a987d39a9f7142c8501bbb2c22`.
The separate CLI and verdict matched at
`fcbe6565318617823ef79f953eccc6a70f6e2646f114bb33e40a0b61a4630b17`.
The CLI verification does not cover the server or its foreign code.

- [Initialization and handoff](lisp-rattle/market_test.py) compared the
  complete database schema across both hosts, checked private files,
  rejected repeat initialization and reopened a native store with Cargo.
  Both processes used the same synthetic v3 data in sequence.
- [Merchant checks](lisp-rattle/admin_test.py) covered sign-in with hashes
  and cookies from each host, expiry, logout, request and account limits,
  duplicate session and CSRF fields, isolation between merchants, and
  byte comparisons for admin, catalog, design, CSS and receipt responses.
  Eight concurrent publish requests produced one new version. Loading an
  old version stayed private until publish. Replaying a shipment left
  tracking unchanged. Eight refund submissions committed one refund.
  An injected failure between mock ledger insert and order update rolled
  both back. No live payment processor was contacted.
- [The HTTPS browser run](scripts/verify-native-market.sh) in
  `--merchant` mode created a clean store using only the native executable.
  Chrome created a merchant and six products, tested a private promotion,
  published and restored a live design, searched, saved, viewed mobile
  and desktop pages, retried declined payments, placed two orders,
  shipped, refunded and signed out. It captured 19 screenshots. The
  separate buyer, Classic, TLS and disk exhaustion checks passed.
- The Linux native engine passed 18 tests and five external CLI tests.
  The portable preview passed 60 tests. The Cargo gate passed minimal,
  debug and release suites, the 16,000-request catalog workload, lint,
  formatting and dependency audit. All nine Linux commerce tests passed.
- [The standalone workload](lisp-rattle/merchant_endurance.py) at
  `675feb2` ran the pinned store in an isolated Linux container on the
  Mac. The 30-second exercise completed 280 requests, 15 promotion
  changes during checkout, 15 purchases, seven refunds and three
  intermediate restarts. It checked prices on both sides of each change,
  stock, history, sessions, order states, database integrity and final
  reopening. This is a correctness run, not a throughput benchmark.

A separate 48-hour merchant run started on 2026-12-19 at 08:08:39 Bangkok
time under `lisp-native-merchant-675feb2`. Check `docker inspect` for the
container state and `docker logs` for its final report. A pass requires a
zero exit code and the final `pass` event with the store digest above.
The earlier paired-host and buyer-only runs cover different binaries.

The private Tailscale store stayed on paired release 7. A read-only check
matched all 34 Classic product images and pages, 11 active department
tabs, six Fieldwork products and the 18 original tables. Native renders
advanced from 214 to 249 without a worker restart. A merchant cutover
still requires the operational controls, backup and recovery rehearsal,
base release management and long-run results for the exact candidate.

## Native mock store operations, 2026-12-19

**Private rehearsal passed. Standalone cutover remains pending.** Linux
x86-64 Rattle built `classic_store` from `ded0beb` with SHA-256
`eb526f8c6432da7a4dfcef650a7a54586aa56dbef36184244211c46d2a273c18`.
This executable embeds the shared Lisp engine, SQLite and mock payment
processor. The store target has proofs disabled. The general CLI gate
and its proof settings are separate.

- [Operations tests](lisp-rattle/ops_test.py) ran on the Linux builder,
  on the portable preview and in an isolated local Linux container with
  a compatible Cargo executable. One of four publishers won. Older
  writers, incompatible catalogs and a forced database abort left the
  previous release intact. The test checked 32 retained releases,
  status, metrics, probe, a snapshot during cart writes, bad digests,
  wrong secrets, symlinks, history damage and destination reuse. The
  restored pending order settled exactly once. The receipt survived a
  forced restart and the database reopened under the Cargo host.
- The native merchant Chrome run over loopback HTTPS captured 19
  screenshots. Cross-host merchant, inventory, payment, refund,
  Classic TLS and disk exhaustion checks passed again. The portable
  preview passed 60 tests plus the external suites. The native CLI gate
  passed. The Cargo gate at `4c8654a` ran 249 successful test executions
  across configurations including the catalog soak, formatting, Clippy
  and dependency audit. The soak recorded 16,000 HTTP requests in 3.37 s
  on the Mac. This measures the Cargo editor workload.
- An intermittent Darwin Unix socket timeout affected the portable
  editor and durable tests. The socket had delivered every byte. After
  a timed-out read, a second read returned EOF. With the short recheck
  and absolute deadline in `ded0beb`, a local transport harness completed
  360,000 half-closed commands from 4 to 128,000 bytes without error.
  The editor and durable suites each passed three consecutive reruns.
- The live Tailscale service stayed on paired release 7 at port 9445.
  Read-only checks verified 34 product photos and pages, all 11 active
  tabs, six Fieldwork product pages, and unchanged contents of the 18
  tables from before the handoff migration. The native renderer counter
  advanced from 249 to 284 with the same worker and zero restarts.
- A local SQLite online copy went through an in-memory pipe into a
  network-disabled Linux container on the Mac. The original instance
  directory was never mounted. The native owner served the copied shop.
  All 19 current tables, including row IDs, matched both after initial
  restore and after a monitored export and second restore. The previous
  host reopened that recovered copy. The fixture used a read-only root,
  temporary storage and a 1 GiB memory limit. At 512 MiB a concurrent
  metrics client had exited on signal 9 during the earlier rehearsal.
  This test does not establish the cause of the signal or a production
  memory budget.
- The [extended workload](lisp-rattle/merchant_endurance.py) in
  `--operations` mode completed 280 requests, 15 purchases with both base
  and merchant release changes, seven refunds, three intermediate
  restarts and five verified exports over 30 seconds. The optional flag
  and export cleanup were corrected in `92fe832`. Both workload modes
  passed short reruns and the copied-store rehearsal passed again.

The 48-hour run for the digest above started at **08:26:00 Bangkok time
on December 19** in `lisp-native-ops-ded0beb`. It uses a pinned copy of
the binary and scripts at `ded0beb`, synthetic data, one CPU, 1 GiB,
no network and a read-only root. Its first checkpoint included one
purchase and one verified export. It uses the earlier two-copy scratch
layout. A short preliminary run on `d781397` was superseded after the
socket change. The other three long runs cover different executables.

```sh
docker inspect lisp-native-ops-ded0beb --format '{{json .State}}'
docker logs --tail 2 lisp-native-ops-ded0beb
```

Require a completed process with exit code zero, no OOM kill, a final
`pass` event after at least 172800 seconds and the exact SHA-256 above.
Keep the paired service running until the native deployment has also
passed supervision, final data synchronization and rollback checks.
A completed mock run cannot qualify a store for real payments.

## Native single-host recovery, 2026-12-19

Linux Rattle build `9e922e5` produced `classic_store` with SHA-256
`dde63585e3e9c86b67a58df80f45820dd4ce1a51e80d3599393e36f86b1970bf`.
SQLite had encoded the nested retry summary as text. The status
command now returns an object with a count, age and orders array.
Both empty and populated responses passed on Linux and in the Mac
preview. Cross-host commerce, Classic, TLS, exhausted-disk, native
Chrome merchant and recovery checks passed again. The private
networkless store-copy rehearsal matched all 19 tables including
row IDs before and after monitored backup and restoration.

[The supervised drill](scripts/verify-supervised-bazaar.py) exercised
the [deployment](ops/native-bazaar/README.md) on disposable local
Docker volumes, with `--previous target/release/lisp-rs --hangs`.
An initial internal-only Docker bridge passed container health while
missing the host port. The deployment now uses a dedicated bridge and
an explicit 127.0.0.1 port binding. The drill verifies it from the Mac.
The native writer had networking disabled. Caddy saw only the request
socket in the data volume. No actual Tailscale route was moved.

| Injected event | Time to successful loopback health response |
| --- | ---: |
| Killed writer during pending checkout | 0.82 s |
| Killed proxy before payment | 0.47 s |
| Frozen writer | 27.82 s |
| Frozen proxy | 20.28 s |

These are individual observations. The first frozen-writer trial took
60.9 s before the watchdog adjustments. The final drill also refused
a wrong digest, missing key and second writer. It detected invalid key
permissions while HTTP remained responsive. A buyer completed payment
once after both crashes. A full container teardown, removal of the
initial data volume and fresh restore retained the receipt and merchant
session. The previous host reopened release 3. Offline export refused
the active writer and, after shutdown, preserved release 4 published
by that host. The second migration back to native maintained the same
sessions, receipt and replay protection.

The supervised workload completed 263 requests, 14 purchases, seven
refunds, three restarts and five verified backups in 31.32 seconds.
The direct workload separately completed 280 requests, 15 purchases,
seven refunds and five verified backups. The default portable workload
also passed. Logs and 19 browser screenshots are under the ignored
`target/rt-lab/supervised` directory.

At 08:39:48 Bangkok time on December 19 the 48-hour supervisor run
started with the new digest and pinned harness `cbdf849`. Its first
checkpoint included a purchase, a base release and a verified backup.
The earlier `ded0beb` workload covers a different executable. Check
the new run from the repository root with

```sh
ops/native-bazaar/soak.sh check lisp-native-cbdf849-ryIq3JTG \
  dde63585e3e9c86b67a58df80f45820dd4ce1a51e80d3599393e36f86b1970bf
```

The gate returned 2 for running. An exit of zero requires final
success. The networkless workload covers the writer and supervisor.
Caddy was tested separately in the crash drill. The live service
stayed on paired release 7. Read-only TLS checks passed for the 34
Classic product pages and photos, all 11 tabs and six Fieldwork pages.
The existing worker advanced from 284 to 319 renders without a restart.
The original 18 tables matched the pre-handoff snapshot. Standalone
activation, a final fenced data transfer and live post-switch checks
remain outstanding. Single-host restart protection cannot provide
automatic failover during host loss.

## Two-way private handover, 2026-12-19

The [supervised drill](scripts/verify-supervised-bazaar.py) ran with
`--hangs`, the native digest above, the installed paired executable
`511a0a8f7dcdcf461d8c93d144f101fab0c0753e9b632b9849d5d43e599c1db9`
and its original `LISP_RATTLE_RENDERER` launcher. Disposable volumes,
a spare loopback port and synthetic orders kept writes away from the
private shop. No drill volumes remained. Observed recovery times were
1.09 s for a killed owner, 0.52 s for a killed proxy, 27.82 s for a
frozen owner and 20.20 s for a frozen proxy.

* After the scheduled backup the native host received a second payment
  and held the last item for a third buyer. The stopped writer exported
  all three orders. The paired host reopened release 3 with zero stock,
  published release 4, retained both paid receipts and settled the third
  order once. Replays returned 410. The new native volume reported three
  paid orders, zero pending and release 4. Merchant sessions survived.
* The drill interrupted retirement after moving the configuration and
  interrupted return after claiming a destination. Restarts of the retired
  writer failed. Recovery refused changed keys, database, receipt, staged
  files, a stray WAL, another destination and a stale backup. An unsettled
  processor event prevented retirement before the source changed.
* Only the volume that verified the forward transfer could restore it.
  Neither an incomplete transfer nor an ordinary older backup was accepted
  there. After a failed restore with a changed key, retry with the correct
  key succeeded. Ordinary offline export left the source configured.

A separate local compatibility check took a read-only SQLite backup of
live release 7 in memory. A networkless, read-only container received
the snapshot and mock credentials over stdin and restored to tmpfs.
The standalone binary passed its readiness probe and served all six
Fieldwork products, 34 Classic products and their exact images over
FastCGI. All 19 tables, including four mock orders, matched the input
in both directions before and after serving. The temporary container
was removed. This exercise did not switch the Tailscale upstream.

Live TLS checks still found the paired host on release 7. The native
renderer advanced from 319 to 354 renders with no restart. All 11
department tabs, 34 Classic items and images, six Fieldwork products
and 18 tables from the earlier snapshot passed. Local logs and the
one-off compatibility check are in ignored `target/rt-lab/handover`.

At the 1,200-second checkpoint, the pinned supervisor run reported
3,638 requests, five purchases, two refunds and one verified backup.
The gate still returned 2. That workload uses the pinned serving code.
The new one-off transfer commands were exercised separately. Live
cutover, final transfer and post-switch verification remain pending.

Repeated fault injection reproduced a host and guest discrepancy. After
a Mac edit to the pending receipt, the container accepted the original
214-byte marker yet promoted a 215-byte file with a different hash.
The retired volume still held the original marker. No live store was
involved. Both in-place edits and synced replacements were tested.
A smaller file visibility check missed the problem.

A fresh host fingerprint is now required before a container can resume
retirement or publish the return. It covers the exact receipt bytes,
snapshot, configuration, credentials and any claimed staging database.
The container compares it with the retired volume's data. The host also
checks the final archive digest, returned files and SQLite consistency.

The final stress run refused all 120 altered inputs, alternating a key,
the image and the pending receipt. At attempt 75 the guest's own checks
accepted the old view of the marker. The host fingerprint rejected it.
The unchanged transfer subsequently resumed successfully. The complete
crash, hang and two-way transfer drill also passed with fingerprinting.
See `proof-cycle.log` and `proof.log` in the local handover directory.

## Scheduled native recovery, 2026-12-19

The [supervised drill](scripts/verify-supervised-bazaar.py) passed with
`--launchd --hangs`, the previous paired executable and renderer, the
pinned standalone binary and the local Prometheus image from
`scripts/verify-ops.sh`. On a temporary Compose project, macOS loaded
both agents. The monitoring timestamp advanced after 31 seconds. The
hourly backup job ran on load. The Mac independently checked the receipt
and stored bytes before recording success. The original volume was removed.
The new volume restored the buyer receipt and merchant session. The
subsequent two-way migration with new orders also passed.

* Malformed configuration, another healthy store's port, a stopped proxy
  and a stopped owner produced readiness zero. The restored proxy returned
  readiness to one. Replacing the archive directory or stopping the owner
  prevented backup success and preserved the last verified timestamp.
* A separate local check ran three simultaneous backup and monitor pairs.
  All three produced distinct verified archives. Host checks rejected
  changed snapshot bytes, a rewritten receipt, unsafe archive names,
  permissive file modes and a symbolic link.
* Promtool accepted the exported samples and all five rules. Alert tests
  included a green probe missing its collection time. The original
  recovery suite passed its isolated restore and 12 interrupted edit and
  publication pairs.

The temporary jobs were unloaded and the rehearsal volumes removed.
No login agents were installed for the active store. A login restart,
an actual hour between scheduled backups, independent storage failure
and external alert delivery remain unverified. The local evidence is
under ignored `target/rt-lab/job-check`.

The live paired store remained on release 7. TLS checks matched all
34 product photos, their pages, 11 tabs and six Fieldwork products.
The native render count advanced from 354 to 389 without a restart.
All 18 earlier tables matched. The supervised workload passed its
1,800-second checkpoint with 5,450 requests, seven purchases, three
refunds and one backup. The 48-hour check still returned 2 for running.
Its pinned harness predates the host scheduler. The scheduler was
exercised separately against the same native executable.

## Native endurance evidence, 2026-12-19

The former checker accepted a synthetic final line reporting two orders,
zero requests and no preceding checkpoints. That experiment only tested
the validator. The original workload is still running. The replacement
[checker](ops/native-bazaar/soak_check.py) at `c5f9d99` validates the
mounted files against the launch commit, the native executable against
the trusted digest, the Docker configuration and the full timestamped
history. It requires the scheduled workload, a verified final reopen
and backup, and a successful container exit. See the
[acceptance thresholds](ops/native-bazaar/README.md#rehearse-before-switching).

Twelve [synthetic regression cases](ops/native-bazaar/test_soak_check.py)
passed on Python 3.9.6 and 3.14.7. Changes to disposable copies of the
binary, supervisor, workload and assets failed verification. An extra
importable module, altered isolation settings and a wrong digest also
failed. The separate local reviewer found issues with timestamp precision,
read counts and deadline handling. Source review of the fixes cleared
those issues. This is a workload consistency check on a trusted host.

Two shortened native trials exercised the timing checks against real
Docker logs at their own schedules. The 84-second trial passed 41
orders and three restarts. A 30-second trial using the updated driver
passed 15 orders and one restart. The production command rejected the
accelerated schedule as intended.

Two runs also exercised the full order count without idle periods, using
a separate networkless container for each. Both completed all 576
checkpoints, 288 refunds, 47 planned restarts, 50 verified backups and
7,011 requests, ending on release 577. The first completed in 76.37 s
and the committed `soak.sh burst` command in 76.61 s. The highest
observed cgroup memory peak during the first run was 691.4 MiB under
a 1 GiB limit. Peak sampled tmpfs use was 13.85 MiB of 96 MiB. These
figures describe a serial synthetic workload with frequent restarts.
They do not establish 48-hour reliability or concurrent throughput.

The live TLS check still found paired release 7. All 34 Classic product
pages and images, 11 tabs and six Fieldwork products passed. Native
render count advanced from 389 to 424 without a restart. The original
18 tables matched. The pinned `cbdf849` supervised run passed the
2,100-second checkpoint with 6,357 requests and eight orders. Its
result remains pending. Evidence is in ignored `target/rt-lab/gate`.

## Concurrent checkouts and retained CSS, 2026-12-19

The previous standalone host returned a new stylesheet for a page
loaded just before publication. In an isolated mock instance the same
versioned URL returned different bytes with status 200 after publication.
Commit `d56814f` archives both outgoing CSS files with each Bazaar
release. The change applies to both hosts on upgrade. History starts
at the first successful publish using the new code.

The Linux x86-64 builder produced these SHA-256 digests.

| Artifact | SHA-256 |
| --- | --- |
| Native Rattle store | `f40a0798a4cd941eb02a614e85d24862d9c2158124a72158a6478e655800e7a7` |
| Rattle CLI | `8712e1af17e14e25c1b275efda1fff7c74eff0848a05da0a9d2f9de56797173d` |

The CLI passed its compiler checks, 18 engine tests, five external
client tests, and the session, durability and FastCGI fixtures.
The SQLite-linked store uses `proved = False`. Its native tests passed
aborted transactions, pruning, invalid editor CSS rejection, snapshot
restore, mock settlement and restart. Portable preview tests passed
bidirectional handoffs with the rebuilt Cargo host, including retrieval
of the old CSS from a restored native snapshot. The independent local
source review raised the invalid editor encoding issue before the final
build. The native loader now rejects it during initialization.

`scripts/verify.sh` passed. The regular default and release Cargo runs
each passed 103 tests and skipped the separately run catalog workload.
That workload passed 4,000 HTTP requests and 200 publications. The
dependency audit completed with 202 locked dependencies.

The [native HTTP drill](ops/native-bazaar/README.md#rehearse-before-switching)
used 64 independent carts, 32 units and four background readers.
The drill exercised a publish, rollback and rejected malformed source.
32 shoppers paid once and 32 received a stock warning. The backup showed
zero remaining units, 32 distinct paid intents and no integrity errors.
All receipts survived restart.

| Local operation | Samples | Median | p95 | p99 |
| --- | ---: | ---: | ---: | ---: |
| Product page and linked CSS | 398 | 2.8 ms | 11.3 ms | 60.5 ms |
| Checkout including stock refusals | 64 | 67.1 ms | 74.9 ms | 76.5 ms |
| Mock payment | 32 | 42.3 ms | 72.6 ms | 74.3 ms |

These are one run on the Mac through loopback Caddy and Docker with no
TLS. A separate TLS browser run passed the 390 and 1280 pixel shopper
flows. Chrome reported ERR_NETWORK_CHANGED at the merchant orders page
during the first run. A fresh merchant run passed including design edits,
shipment, refund and logout.

The complete two-way drill passed with the installed paired host and
renderer. Killing the native owner and edge recovered in 1.08 s and
0.43 s respectively. Stopping their execution recovered in 27.85 s and
20.11 s. Temporary launchd monitoring and backup jobs passed. The
accelerated run passed 576 purchases, 288 refunds, 47 restarts, 50
backups and 7,011 requests in 88.77 s.

The [read-only comparison](ops/native-bazaar/README.md#compare-the-running-mock-store)
restored the private paired release 7 in a networkless container. All
19 source tables matched before and after serving 88 requests. The body
hashes matched the paired site over authenticated TLS, including 34
Classic product pages and photos, 11 departments, six Fieldwork products,
the two home pages and Fieldwork CSS. The live site still uses its
original Rust host and Rattle rendering process.

Three local tests in `scripts/test_compare_native_store.py` cover a
legacy configuration, read-only snapshot integrity, refusal of unsafe
keys or a wrong origin, and rejection of live redirects. The independent
AI source reviewer identified the legacy config and redirect cases.
The final comparison required HTTP 200 on both sides. It compared public
response bodies. TLS termination, headers and private account pages
were outside this comparison.

The pinned workload `lisp-native-d56814f-uVfuWupJ` started at
2026-12-19 02:28:53 UTC with networking disabled. The earliest 48-hour
decision is December 21 at 09:29 Bangkok time, after final verification
and a clean exit. Check the exact build with the following command.

```sh
ops/native-bazaar/soak.sh check lisp-native-d56814f-uVfuWupJ \
  f40a0798a4cd941eb02a614e85d24862d9c2158124a72158a6478e655800e7a7
```

The initial result was exit 2 (running). Older workloads use different
executables and cannot establish endurance for this build. The logs for
these rehearsals are under ignored `target/rt-lab/concurrent`. No live
cutover, public deployment, real payments or third-party audit occurred.

## Paired host parity and cutover rehearsal, 2026-12-19

A rehearsal from a read-only snapshot of the live store found that the
installed paired host and renderer still reported build `e26ccb8`, while
the candidate native executable was built from `d56814f`. The snapshot
exported and restored cleanly, but `/admin/settings` differed: the older
paired host omitted the current `revision` hidden field and stale-settings
protection. The two-way drill now compares `/admin/settings`,
`/admin/products` and `/admin/orders` byte for byte between the native host
and the paired host after the return.

The paired Cargo host was rebuilt from `c0f8fcb` (code identical to
`d56814f`) with its revision recorded in status. Its SHA-256 is
`428f817588f6e22f803247bed6ccf491a5a0c9fc749986a44e7c53b4ad0372cc`.
The new paired renderer bundle uses Rattle CLI
`8712e1af17e14e25c1b275efda1fff7c74eff0848a05da0a9d2f9de56797173d`
and launcher
`456c9b03cec21f021a27c29b426dfe3642bcde3a1945a028824fad04fbd25a33`.
The release Cargo suite passed 103 tests with one ignored. The renderer
and handoff suites passed. `check-bazaar-upgrade.py` passed migration,
checkout theme publish, rollback, snapshot, ledger import and reopening
the pre-upgrade copy with the old host. The updated two-way drill passed
with this paired host and renderer.

The live paired host was upgraded after taking verified snapshot
`4598c1275a6c345ab2b83c95ec42d995def7259b5d4115fc9958470f16732e81`.
After restart, all 94 public TLS response hashes and all 19 database
tables matched the pre-upgrade state. The old host binary and plist remain
in the private upgrade bundle for rollback. The live status now reports
build `c0f8fcb`, release 7, two paid orders, no pending or unresolved work
and renderer launcher `456c9b03cec2`.

The new [cutover rehearsal](ops/native-bazaar/README.md#rehearse-the-cutover-from-a-live-snapshot)
script also passed against the upgraded live snapshot. Using the pinned
native executable, it created a late paid order and merchant session on a
copy, retired and reserved its own disposable volume, restored the
candidate, and matched all 19 tables, 15 paired pages, six authenticated
admin pages and 94 live TLS responses before cleanup. The live writer and
Tailscale routes were not interrupted by the rehearsal.

The pinned `lisp-native-d56814f-uVfuWupJ` endurance run is still active
and returns exit 2. The final cutover remains pending its 48-hour gate,
the refreshed live post-migration comparison and the live upstream switch.
