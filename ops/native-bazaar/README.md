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
python3 -B scripts/verify-supervised-bazaar.py "$STORE_BINARY" "$STORE_DIGEST" \
  --previous target/release/lisp-rs --hangs
ops/native-bazaar/soak.sh start "$STORE_BINARY" "$STORE_DIGEST"
```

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

For a **final move from the existing v3 mock host**, first quiesce
traffic, disable that writer's automatic restart and stop it. Keep it
stopped until the cutover or rollback decision. Run the following with
two new output paths under trusted parents.

```sh
python3 -B ops/native-bazaar/export.py "$old_instance" "$archive" "$credentials"
```

Export refuses an active writer. Its lock ends when export finishes.
Keep the original instance and rollback binary intact. For either
restore, use the original canonical HTTPS origin, a fresh project and
volume, and the same numeric uid/gid. Follow the volume setup above
through `owner volume`. Substitute the following for `owner create`.

```sh
docker compose run --rm -T --no-deps -v "$credentials:/credentials:ro" \
  -v "$archive:/input:ro" owner restore "$trusted_sha256"
```

Start the restored shop on an isolated port and compare its release,
order states, receipts, stock and administrator sessions with the
source. Check TLS, forwarded Host, same-origin POSTs and private routing
after attaching the existing upstream. Keep other Tailscale routes
unchanged. Withhold writes until validation succeeds. If switching back
after accepting writes, fence incoming traffic and take a new verified
export of the latest state before stopping the native owner. Follow
[the previous host recovery procedure](../../examples/bazaar/README.md#restore-a-schema-3-snapshot)
in a fresh directory. Reconcile any writes or expiry work since the
snapshot. Never silently revert to an older copy.
