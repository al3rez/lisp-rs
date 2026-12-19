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
python3 -B scripts/verify-supervised-bazaar.py "$STORE_BINARY" "$STORE_DIGEST" --buyers 64
ops/native-bazaar/soak.sh start "$STORE_BINARY" "$STORE_DIGEST"
```

Set `paired_launcher` and `paired_executable` to the absolute paths of the
trusted renderer launcher and host used by the paired service. For a
development host without an external renderer, omit the environment
assignment and use `--previous target/release/lisp-rs`.

The separate `--buyers` drill accepts an even number from 2 to 64.
Each visitor reviews the same item before a release. Half as many units
are available. Four readers verify public stylesheet hashes throughout
the publish, rollback and rejected update. The drill requires one paid
order per unit, explicit stock refusals for everyone else, rejected
payment replays, a consistent backup and identical receipts after
restart. Latencies include the local HTTP proxy and exclude TLS.

Both hosts save the outgoing storefront and editor CSS in the publishing
transaction. The first publish creates the optional `release_styles`
table. Each subsequent publish retains both styles until the associated
release ages out of the 32-version history. Pre-upgrade history is not
backfilled. Missing fingerprints receive current CSS with caching disabled.
Editor styles require an authenticated session and stay private.

The drill creates and removes its own tagged volumes. Its HTTP client
only connects to 127.0.0.1 with a synthetic Host header. The soak command
pins tracked files from HEAD and a private binary copy outside the build
tree. It prints a container name and checkout path. The isolated test
uses tmpfs and exercises the supervisor, FastCGI, merchant updates and
backups. Check the exact name printed by the launch command from the
same repository. Keep its original Git commit and checkout available.

```sh
ops/native-bazaar/soak.sh check "$name" "$STORE_DIGEST"
```

Exit 2 means Docker still reports an active workload. Check the age of
its latest checkpoint. A warning after ten minutes warrants inspecting
the same container. Exit 1 means the evidence could not be verified.
Recheck Docker state and logs before deciding whether a run failed.
Only exit 0 permits using this run as endurance evidence.

The checker compares the mounted binary with the trusted SHA-256 and
the mounted files with the recorded Git commit. It checks the image,
command, resource limits, isolation and full timestamped log. The
five-minute schedule targets 576 purchases over 48 hours. Startup and
planned restarts can displace one purchase. The minimum background
traffic is 95% of the scheduled once-per-second three-page checks,
leaving time for checkouts, backups, restarts and scheduling delays.
A duplicate, missing or out-of-order checkpoint, a gap over ten minutes
or inconsistent release, refund, request, backup or restart totals
invalidate the result. A final reopen, verified backup and clean exit
are required. Save the complete timestamps and container metadata
before cleanup. This check assumes a trusted host and Docker engine.
It does not exercise the external Tailscale service.

For faster feedback on writes and recovery, the following foreground
command runs all 576 purchases without the background read intervals.
It uses a separate temporary container and removes it on exit. Keep the
output and final `pass` record. This run is ineligible for the time gate.

```sh
ops/native-bazaar/soak.sh burst "$STORE_BINARY" "$STORE_DIGEST"
python3 -B ops/native-bazaar/test_soak_check.py
```

## Start a disposable instance

Use a dedicated immutable release directory including `examples/amazon`,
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

## Scheduled checks and backups on macOS

Run the following after provisioning the external volume and starting
the native store. Use the same exported project and store settings as
above. Keep the release directory and Python and Docker paths stable.
Create a private archive directory on separately protected storage and
choose a new, private report path outside the archive tree. Keep the
recovery credentials from the export procedure separately. The backup
needs those credentials to restore.

```sh
mkdir -m 700 "$archives"
jobs="$PWD/ops/native-bazaar/jobs.py"
python3 -EB "$jobs" prepare "$reports" "$archives"
python3 -EB "$jobs" monitor "$reports"
python3 -EB "$jobs" backup "$reports"
```

Preparation saves the local Docker endpoint, project, service settings,
volume creation time and archive directory identity. Replacing a volume
or remounting a different backup disk requires inspection and a fresh
configuration. Check `lisp.prom`, `lisp_backup.prom` and the matching
`export-*.json` in the report directory. Each JSON record names an
absolute snapshot path. Its parent is the `$archive` used for restore.
Preserve these receipts independently. Each backup container sees only
a new empty archive directory. The Mac compares the receipt and hashes
the stored bytes before advancing the last-success timestamp. A failed
attempt can leave partial output. Never restore from an unverified batch.

For a logged-in Mac user, load the two prepared jobs once per project.
Use an account with access to the local Docker engine. Keep the job
files under the same operator. Stop on error and inspect existing jobs
before installing replacements.

```sh
set -eu
domain="gui/$(id -u)"
for task in monitor backup; do
  label="local.lisp-rattle.$COMPOSE_PROJECT_NAME.$task"
  agent="$HOME/Library/LaunchAgents/$label.plist"
  test ! -e "$agent"
  install -m 600 "$reports/$task.plist" "$agent"
  launchctl bootstrap "$domain" "$agent"
  launchctl print "$domain/$label"
done
```

Both run on load. The monitor repeats every 30 seconds and the backup
every hour. The monitor checks the private probe, expected project,
volume, loopback mapping and HTTP health. Inspect the two job logs
and the timestamps after restarts. GUI agents depend on a logged-in,
awake user session and a running engine. The schedule does not cover
host loss. Run a separate client check over the private TLS URL.

Use a private textfile collector under the same account for the two
`.prom` files. Configure [the rules](../alerts.yml) for one store per
target. A stale collector or overdue backup must alert even when the
last recorded probe succeeded. Connect alert delivery separately.
Monitor capacity and rotate logs and verified archives according to the
recovery policy. These jobs never delete old backups.

Before retirement or replacement, unload both jobs, check for a
backup still in progress and move their installed plists out of
`~/Library/LaunchAgents`. Preserve the original report directory.

```sh
for task in monitor backup; do
  label="local.lisp-rattle.$COMPOSE_PROJECT_NAME.$task"
  launchctl bootout "gui/$(id -u)/$label"
  mv "$HOME/Library/LaunchAgents/$label.plist" "$reports/$task.disabled.plist"
done
```

To rehearse, add `--launchd` to the supervised drill on macOS. It loads
temporary labels, waits for a second monitor sample and a backup,
then unloads both. It does not install jobs in the login directory.
The default drill invokes the same argument lists directly.

## Compare the running mock store

With Python 3.11+ including SQLite serialization, use the trusted local
Docker engine and the exact HTTPS Tailscale origin from the paired mock
configuration. Run from a trusted checkout. Wait for pending orders to
settle and avoid publishing or editing products during the comparison.

```sh
python3 -IB scripts/compare-native-store.py "$STORE_BINARY" "$STORE_DIGEST" \
  "$old_instance" "$STORE_ORIGIN"
```

The command opens SQLite read-only, takes an in-memory backup and
fetches anonymous public pages over TLS. It passes the snapshot, mock
credentials and expected body hashes over stdin to a disposable
networkless container. Only the comparison script, FastCGI client,
assets and candidate binary are mounted, all read-only. The candidate
restores into tmpfs and checks the existing rows before and after serving
the same GETs. Customer records and keys stay on the local machine.

The comparison covers Classic, each published store with active products,
its stylesheet and those product pages. It accepts up to 200 products and
a 32 MiB snapshot. A mismatch can indicate a concurrent change. Check the
release and rerun on a stable catalog. This rehearsal leaves the live
writer in place. It produces no retirement receipt or recovery backup.

## Rehearse the cutover from a live snapshot

Wait for pending mock payments to settle, then pass the candidate native
executable, the installed paired host and its renderer. This copies the
running store read-only, starts the paired host on a loopback copy, creates
one fresh merchant session and one late paid order, and runs the production
export, retirement, reservation and restore sequence on a disposable volume.
It compares all source tables, authenticated merchant pages, stored
receipts and live TLS responses before removing the temporary copy. The live
writer and Tailscale routes are untouched. Pass an HTTPS origin whose store
is stable during the rehearsal.

```sh
python3 -IB scripts/rehearse-cutover.py "$STORE_BINARY" "$STORE_DIGEST" \
  "$old_instance" "$STORE_ORIGIN" "$old_host" --renderer "$old_renderer"
```

## Final move from the paired host

Require a successful 48-hour report for the chosen native build,
a two-way drill with the exact previous binary and renderer, and a
successful live-snapshot cutover rehearsal with that build. Keep an
independent recovery backup. Keep both sides on one code revision: build
the paired host and renderer worker from the same source tree as the
candidate native executable, record their digests, and rehearse that
upgrade with [check-bazaar-upgrade.py](../../scripts/check-bazaar-upgrade.py)
before running the drill. A stale paired host can serve different private
pages, such as an older settings form without the current revision field,
and will fail rollback parity even when the database is intact. The drill
compares the settings, products and orders pages byte for byte after the
return.

Use the existing HTTPS origin, the same numeric uid/gid and a fresh
project and volume. Export the environment variables from the disposable
setup and run through `owner volume`. Leave the volume empty. Use
protected absolute paths under trusted parents. Keep backups and keys
separate and outside the shop.

Quiesce traffic and finish outstanding mock processor reconciliation.
Confirm the paired `status` reports no pending or unresolved work. Disable
the paired service manager's automatic restart and stop the writer. For
the live launchd service, unload the job and move its plist out of
`LaunchAgents`; keeping the plist loaded with `KeepAlive` would reopen the
writer. Keep the old plist and installed host binary for rollback if export
is refused before retirement.

```sh
domain="gui/$(id -u)"
"$old_host" status "$old_instance"
launchctl bootout "$domain/local.lisp-rs.bazaar"
mv "$HOME/Library/LaunchAgents/local.lisp-rs.bazaar.plist" \
  "$HOME/Library/LaunchAgents/local.lisp-rs.bazaar.plist.disabled"
```

With two new output paths, run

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
unchanged. Withhold customer traffic until validation succeeds. Install and
verify the scheduled monitor and backup jobs for the new project before
reopening traffic. Keep the updated paired host binary, plist and renderer
bundle available for the return path.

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

Point the paired service at **`$fallback/shop`** with the exact paired
executable and renderer exercised by the drill and the original HTTPS
origin. Restore the plist saved before the move if needed. Check readiness,
release, sessions, receipts and routing before reopening traffic. Leave
both retired writers disabled. Never reactivate a stale directory.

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
