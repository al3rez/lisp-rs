# Release review

**Decision on 2026-12-19** — suitable for private evaluation with trusted
operators. Public deployment, untrusted general-purpose Lisp execution and
real-money commerce remain outside the verified scope. No independent
security opinion has been issued.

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
