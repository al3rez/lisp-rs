# Parallel execution and replicated images

## Choosing a mode

| Mode | State | Failure boundary |
| --- | --- | --- |
| `ImagePool` | Read-only calls to identical programs on 1–32 threads | One process |
| `app` | One durable image on local SQLite | One machine |
| `replica` | One small durable image shared through a dedicated etcd cluster | Separate worker processes and a quorum of storage members |
| `bazaar` | Merchant, catalog, order and payment tables on SQLite | One machine |

The replica mode supports the [app contract](OPERATIONS.md#application-contract).
Bazaar has a separate schema and payment reconciler. Running multiple Bazaar
writers against a shared database or copying SQLite files between live servers
is unsupported.

## CPU workers

Share a pool by reference or through an `Arc` between concurrent callers.
Each blocking call takes a JSON array and returns one JSON value. A full
queue rejects work. Keep blocking calls off async I/O threads.

```rust
use lisp_rs::ImagePool;
fn main() -> Result<(), String> {
    let mut images = ImagePool::new(4, "(defn price (n) (* n 2))")?;
    assert_eq!(images.call_json("user/price", "[21]")?, "42");
    images.reload("(defn price (n) (* n 3))")?;
    assert_eq!(images.call_json("user/price", "[21]")?, "63");
    Ok(())
}
```

Each worker compiles the source once, then evaluates calls with an empty
global write allowlist. Reload takes exclusive access and builds a complete
replacement before dropping the old pool. Budget for two pools during reload.
Use trusted programs. All threads share the process heap.

## Local failure drill

Put etcd, Caddy and OpenSSL on PATH. Tested with etcd 3.7.5 and Caddy 2.11.9
on macOS and with the pinned Caddy image in the Linux checks.

```sh
cargo build --locked --release
python3 scripts/replica-test.py
# On Linux only, in a disposable environment
scripts/memory-test.sh target/release/lisp-rs
```

The drill creates temporary certificates, three loopback etcd members, three
workers and one HTTPS proxy. It checks TLS rejection, authorization, concurrent
edits, live publication, rollback, invalid releases, paused and killed workers,
leader election, loss of quorum, recovery and the final data. The certificates
are disposable. The test reuses key material across roles only in this fixture.

## Operating a replica

1. Use a dedicated three-member etcd cluster with separate durable disks and
   failure domains. Enable peer and client certificate verification, the v3
   HTTP gateway and scheduled compaction. Keep the gateway private. All clients
   with accepted credentials must be trusted to replace the entire program.
   The [gateway](https://etcd.io/docs/v3.6/dev-guide/api_grpc_gateway/)
   does not provide per-user authorization from a certificate common name.
   Use different issuers for app clients, etcd peers and the front end.
2. Provision a separate mode 0700 directory for each worker, owned by its
   service account. Place an HTTPS origin such as `https://127.0.0.1:2379`
   in `etcd.url`, a single trusted CA certificate in `ca.pem`, and the
   worker certificate chain plus private key in `client.pem` (0600).
   The endpoint must match its certificate. Install one shared `write.token`
   (0600, 64 random hexadecimal digits, no newline) on every worker. Keep all
   credentials outside the repository. Each worker talks to its local member.
3. Bootstrap once from a trusted release. Use `-` for all subsequent starts.
   The first transaction requires an absent live key. A second initialization
   fails. For example, these commands run in separate shells after provisioning.

```sh
bin=target/release/lisp-rs
python3 tests/fixtures/editor/pack.py >target/shop.lisp
"$bin" replica target/shop.lisp /var/lib/lisp-rs-replica-8081 8081
# On the next worker
target/release/lisp-rs replica - /var/lib/lisp-rs-replica-8082 8082
```

4. For Linux supervision use [the systemd template](ops/systemd/lisp-rs-replica@.service)
   with the port as the instance number. Its network policy expects a loopback
   etcd endpoint. `MemoryMax` is 512 MiB. `LISP_MAX_AS_MIB=1024` also lowers
   the [Linux address-space limit](https://man7.org/linux/man-pages/man2/getrlimit.2.html).
   This opt-in CLI setting accepts 64–1048576 MiB, preserves lower inherited limits
   and fails on unsupported systems. An allocation failure can end a process.
   The supervisor must restart it. Limit each process separately.
5. The [Caddy configuration](ops/replica.Caddyfile) accepts HTTPS on loopback.
   Set `STORE_HOST`, `STORE_CERT`, `STORE_KEY`, optionally `STORE_PORT`, and
   `LISP_WORKERS` to a space-separated list of local addresses such as
   `127.0.0.1:8081 127.0.0.1:8082`. For remote workers, use authenticated
   tunnels terminating on loopback. Keep bearer tokens off plaintext networks.
   Use redundant ingress for host failure. A single proxy remains a failure point.

## Consistency and recovery

Each request first reads the live record from etcd with serializable-only
reads disabled. Each mutation compares its starting modification revision in
the same transaction that writes the candidate. A lost race returns HTTP 409.
Re-read state and resolve the conflict. An HTTP 503, timeout or broken
connection can leave the commit outcome unknown. Check state before retrying.
The worker does not replay mutations. Active health checks remove unavailable
workers after detection. Requests in flight can fail.

Use `probe`, `status`, `metrics`, `cancel`, `publish` and `rollback` with the
local worker directory. A release preserves state and the most recent 32 sources.
The fixed prefix `/lisp-rs/v1/` stores one application per cluster. The live
record includes the version, canonical JSON state and complete source, with
a combined limit of 512 KiB. Every update rewrites this record. Size the
cluster for that write rate and monitor disk use, quota and quorum.
A 200 from `/_ready` verifies a current read and a usable image. It cannot
prove that the next write will fit.

Use [etcd maintenance and snapshots](https://etcd.io/docs/v3.6/op-guide/maintenance/)
for this mode. The SQLite backup commands apply only to local images. On total
cluster loss, stop all writers and fence the old cluster before restoring the
latest verified snapshot to a fresh cluster. Restart all workers against the
restored cluster, check the version and application data, then restore traffic.
Test the procedure with the intended infrastructure before relying on it.
