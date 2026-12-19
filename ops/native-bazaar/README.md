# Supervised native Bazaar

This is a single-host deployment for a **private mock shop**. The serving
process is a Linux x86-64 Rattle build of `classic_store`. Python supervises
the process and runs maintenance. Caddy forwards FastCGI. The Mac's
Tailscale Serve listener terminates TLS. Neither container needs the
Docker socket. Only the Caddy container has a network. Its read-only
volume subpath contains the request socket. The database, keys and
control socket stay in a sibling directory.

## Rehearse before switching

From the repository root, set `STORE_BINARY` to an absolute path to
the native executable and `STORE_DIGEST` to its SHA-256 recorded on the
trusted builder. Use a local Docker engine, a non-root account, and
locally cached images from [compose.yaml](compose.yaml). The tested
environment used Compose 5.5.1 with volume subpaths, container init,
a Linux amd64 runtime and a native ARM64 Caddy on the Mac.

```sh
LISP_RATTLE_RENDERER="$paired_launcher" python3 -B scripts/verify-supervised-bazaar.py \
  "$STORE_BINARY" "$STORE_DIGEST" --previous "$paired_executable" --hangs
ops/native-bazaar/soak.sh start "$STORE_BINARY" "$STORE_DIGEST"
```

Set `paired_launcher` and `paired_executable` to the absolute paths of the
trusted renderer launcher and host used by the paired service. For a
development host without an external renderer, omit the environment
assignment and use `--previous target/release/lisp-rs`.

The drill creates and removes its own tagged volumes. Its HTTP client
only connects to 127.0.0.1 with a synthetic Host header. The soak command
pins tracked files from HEAD and a private binary copy outside the build
tree. It prints a container name and checkout path. The isolated test
uses tmpfs and exercises the supervisor, FastCGI, merchant updates and
backups. Run `ops/native-bazaar/soak.sh check "$name" "$STORE_DIGEST"`.
Exit 2 means running. Exit 0 requires the expected digest and a successful
48-hour report. Preserve the logs before removing the container or
checkout. This workload does not exercise the external Tailscale service.

## Start a disposable instance

Use a dedicated immutable release directory including `examples/bazaar`,
`lisp-rattle/fastcgi_client.py`, `ops/maintain.py` and this directory.
Keep the release tree and binary readable by the configured service user.
The following commands create an empty demo on a spare loopback port.
They do not edit Tailscale routes. Choose unique project and volume names.

```sh
export COMPOSE_FILE="$PWD/ops/native-bazaar/compose.yaml"
export COMPOSE_PROJECT_NAME=bazaar-rehearsal
export STORE_USER="$(id -u):$(id -g)"
export STORE_VOLUME=bazaar-rehearsal-data
export STORE_HOST=bazaar.test STORE_ORIGIN=https://bazaar.test:9445
export STORE_PORT=29758
export STORE_BINARY STORE_DIGEST
docker compose config -q
docker volume create "$STORE_VOLUME"
docker compose run --rm -T --no-deps --user 0:0 --cap-add CHOWN owner volume
docker compose run --rm -T --no-deps owner create
docker compose up -d --wait --wait-timeout 60
curl --fail --max-time 5 -H "Host: $STORE_HOST" "http://127.0.0.1:$STORE_PORT/healthz"
docker compose exec -T owner /native probe /state/private/shop
docker compose exec -T owner /native status /state/private/shop
```

Only the one-time volume setup uses root with CHOWN. It refuses nonempty
volumes. Ordinary startup requires an initialized store. The service
checks the binary digest, credential binding, database and writer lock
before publishing a new socket. The Docker readiness check also runs
the private probe. A long export can delay this probe. The separate
watchdog uses the lightweight HTTP path. Three consecutive liveness
failures terminate the owner. A stalled Caddy is recycled after three
failures of a separate proxy-only loopback check. Docker restarts exited
containers unless intentionally stopped. After a restart, verify the
HTTP path from the host and check both health states. Docker health
alone cannot establish that the host port is reachable.

Use `docker compose down` to stop both services. The external volume
survives. Never start two independent writers from different copies of
the same store. Container restarts do not cover host or disk loss.

## Export and restore

Keep credentials, archives and trusted digests in separate protected
locations. Allocate fresh directories for credentials and a private
backup destination on a separate volume owned by the service user.

```sh
mkdir -m 700 "$credentials" "$archives"
docker compose run --rm -T --no-deps -v "$credentials:/credentials" owner credentials
docker compose run --rm -T --no-deps -v "$archives:/archives" owner backup
```

The printed archive path starts with the container mount `/archives`.
Use the corresponding subdirectory of `$archives` as `$archive`. Record
the returned digest independently. The export tests a restore before
issuing a receipt. A lost response may leave a private orphan snapshot.
See [native operations](../../lisp-rattle/README.md#operate-a-native-mock-store).

For a **backup restore**, provision a fresh volume through `owner volume`.
Use a completed archive with its original `receipt.json`, the original
HTTPS origin and the independently recorded snapshot digest. Establish
that the old writer cannot restart before accepting writes. A backup
can lag sales and expiry work. Reconcile that gap before routing traffic.

```sh
docker compose run --rm -T --no-deps -v "$credentials:/credentials:ro" \
  -v "$archive:/input:ro" owner restore "$trusted_sha256"
```

## Final move from the paired host

Require a successful 48-hour report for the chosen native build and
a two-way drill with the exact previous binary and renderer. Keep an
independent recovery backup. Use the existing HTTPS origin, the same
numeric uid/gid and a fresh project and volume. Export the environment
variables from the disposable setup and run through `owner volume`.
Leave the volume empty. Use protected absolute paths under trusted
parents. Keep backups and keys separate and outside the shop.

Quiesce traffic, finish outstanding mock processor reconciliation,
disable the paired service manager's automatic restart and stop the
writer. With two new output paths, run

```sh
python3 -B ops/native-bazaar/export.py "$old_instance" "$archive" "$credentials" \
  --retire-for "$STORE_ORIGIN"
```

Without `--retire-for`, this only copies a stopped schema 3 mock shop.
For a move, the command locks the source, validates a sealed copy through
the native restore code on the local Docker engine, and reserves the
target volume. It disables the old writer by renaming its configuration
and making the lock read-only. The final receipt follows both changes.
Record its snapshot SHA-256 as `trusted_sha256` independently of the
archive. Use the restore command above **on that reserved volume**.
A scheduled backup or a second volume cannot take its place.

Start the restored shop on an isolated loopback port with the checks
above. Compare its release, order states, receipts, stock and administrator
sessions. Verify TLS, forwarded Host, same-origin POSTs and private routing
after attaching the existing upstream. Keep unrelated Tailscale routes
unchanged. Withhold customer traffic until validation succeeds.

## Return to the paired host after native writes

Stop ingress first, disable automatic startup and retain the native
volume. Use new dedicated directories. The following commands stop the
proxy and owner, then lock and export the last committed state. They
disable the native writer before issuing a receipt.

```sh
docker compose stop edge
docker compose stop owner
mkdir -m 700 "$archives" "$keys" "$fallback"
docker compose run --rm -T --no-deps -v "$archives:/archives" \
  -v "$keys:/credentials" owner retire
```

Record the new digest as `final_sha256` independently. The final snapshot
and keys reside in separate `final` subdirectories. Check the archive
from the Mac as well as inside the container. Use a shell with
`set -euo pipefail` and stop on any mismatch. Keep these files immutable
during the transfer. Publish a verified copy to the empty fallback parent.

```sh
test "$(shasum -a 256 "$archives/final/image.sqlite3" | cut -d ' ' -f 1)" = "$final_sha256"
proof=$(python3 -B ops/native-bazaar/export.py --fingerprint \
  "$archives/final" "$keys/final" --fallback "$fallback")
docker compose run --rm -T --no-deps -v "$archives:/archives:ro" \
  -v "$keys:/credentials:ro" -v "$fallback:/fallback" owner return "$final_sha256" "$proof"
for file in bazaar.json mock-stripe.key mock-webhook.secret; do
  cmp -s "$keys/final/$file" "$fallback/shop/$file"
done
test "$(sqlite3 -readonly "$fallback/shop/bazaar.sqlite3" 'PRAGMA integrity_check; PRAGMA foreign_key_check;')" = ok
```

Point the paired service at **`$fallback/shop`** with its pinned renderer,
previous executable and original HTTPS origin. Check readiness, release,
sessions, receipts and routing before reopening traffic. Leave both
retired writers disabled. Never reactivate a stale directory.

## Interrupted transfers

* If the original `bazaar.json` remains, retirement did not take effect.
  Keep traffic paused and resolve the failure on the original instance.
  A new attempt needs fresh output paths and a fresh target if already
  reserved. Treat all partial output as sensitive.
* If the original configuration moved on the paired host, repeat the
  original `export.py --retire-for` command with the same paths. For an
  interrupted native retirement use the resume command below. Preserve
  the marker and original volume. Never promote a pending file by hand.
* A failed forward restore before publication can retry on the reserved
  volume after correcting the inputs or freeing space. Preserve hidden
  staging files for inspection after a crash. If the shop already exists,
  inspect its version and readiness before considering further action.
* A return records a durable claim before publishing `shop`. After that
  claim, recompute the fingerprint including `--fallback` using the same
  unmodified staging directory and parent. A different
  destination, changed contents or unexpected SQLite sidecars fail the
  retry. If `shop` exists, verify it instead of repeating the return.
  Before a claim, preserve any partial output privately and use a new
  empty parent. Never launch a hidden staging copy.

To resume native retirement after the configuration moved, take a fresh
fingerprint on the Mac. The owner compares it with the retired instance
before promoting the receipt. A pending and completed receipt have the
same contents. Keep all files unchanged between fingerprint and resume.

```sh
proof=$(python3 -B ops/native-bazaar/export.py --fingerprint "$archives/final" "$keys/final")
docker compose run --rm -T --no-deps -v "$archives:/archives" \
  -v "$keys:/credentials" owner resume "$proof"
```

These safeguards assume a trusted operator and intact private filesystems.
They cannot fence deliberate manual copies or recover a lost volume.
For storage loss use independently verified disaster recovery backups.
