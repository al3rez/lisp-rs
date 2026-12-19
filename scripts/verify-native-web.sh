#!/usr/bin/env bash
# Run the native Linux editor with ephemeral credentials and no external network.
set -euo pipefail
cd "$(dirname "$0")/.."
bin=$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).resolve(strict=True))' "${1:?native Linux CLI}")
[[ ${2:?expected native SHA-256} =~ ^[[:xdigit:]]{64}$ ]]
echo "$2  $bin" | shasum -a 256 -c -
dir=$(mktemp -d /tmp/lisp-web.XXXXXXXX)
cid=
cleanup() {
    if [[ -n $cid ]]; then docker rm -f "$cid" >/dev/null || true; fi
    rm -rf "$dir"
}
trap cleanup EXIT
python3 tests/fixtures/editor/pack.py >"$dir/editor.lisp"
python3 tests/fixtures/editor/pack.py --feature | python3 -c 'import json, sys
print(json.dumps(["control", "LISP/1 PUBLISH 1\n" + sys.stdin.read()]))' >"$dir/publish.json"
docker run --rm --network none --platform linux/amd64 --entrypoint cat \
    caddy:2-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 /usr/bin/caddy >"$dir/caddy"
chmod 555 "$dir/caddy"
runtime=(--network none --read-only --platform linux/amd64
    --tmpfs /pressure:rw,nosuid,nodev,noexec,size=4m,mode=1777
    --tmpfs /tmp:rw,nosuid,nodev,noexec,size=64m,mode=1777 --user "$(id -u):$(id -g)"
    --cap-drop ALL --security-opt no-new-privileges --ulimit core=0 --memory=1024m --memory-swap=1024m
    -v "$bin:/worker:ro" -v "$dir/caddy:/caddy:ro" -v "$dir/editor.lisp:/editor.lisp:ro"
    -v "$dir/publish.json:/publish.json:ro" -v "$PWD/ops/Caddyfile.rattle:/config:ro"
    -v "$PWD/scripts/native-web-smoke.sh:/test:ro" --entrypoint /bin/sh
    rust:1.94.1-slim-bookworm@sha256:cf9dd0ec73e75f827fe59123fff9dc65af1a1c8363c3c31ee8d7f8ad0b6a5fb2 /test)
docker run --rm "${runtime[@]}"
if [[ ${3:-} == --browser ]]; then
    cid=$(docker run -d "${runtime[@]}" browser)
    for i in {1..50}; do
        if docker exec "$cid" test -e /tmp/ready; then break; fi
        sleep 0.2
    done
    docker exec "$cid" test -e /tmp/ready || { docker logs "$cid"; exit 1; }
    node scripts/browser-test.cjs --native "$cid"
fi
