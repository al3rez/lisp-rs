#!/usr/bin/env bash
# Exercise a new disposable mock shop over TLS in a real browser.
set -euo pipefail
cd "$(dirname "$0")/.."
bin=$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).resolve(strict=True))' "${1:?native Linux classic_store binary}")
[[ ${2:?expected native SHA-256} =~ ^[[:xdigit:]]{64}$ ]]
echo "$2  $bin" | shasum -a 256 -c -
dir=$(mktemp -d /tmp/native-market.XXXXXXXX)
id=""
cleanup() {
    if [[ -n "$id" ]]; then
        docker logs "$id" 2>&1 | tail -6 || true
        docker stop -t 1 "$id" >/dev/null || true
    fi
    rm -rf "$dir"
}
trap cleanup EXIT
umask 077
port=$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
origin="https://localhost:$port"
mode=${3:-buyer}
[[ $mode == buyer || $mode == --merchant ]]
if [[ $mode == buyer ]]; then
    PYTHONPATH=lisp-rattle python3 -B - "$dir" "$origin" "${LISP_RATTLE_HOST:-target/release/lisp-rs}" <<'PY'
import json, socket, sys
from pathlib import Path
from market_test import assets, running, seed

root = Path(sys.argv[1]) / "shop"
root.mkdir(mode=0o700)
(root / "bazaar.json").write_text(json.dumps(dict(public_url=sys.argv[2], payments="mock")))
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
with running([sys.argv[3], "bazaar", assets / "theme.lisp", root, str(port)], f"http://127.0.0.1:{port}"):
    pass
(root / "control.sock").unlink(missing_ok=True)
seed(root / "bazaar.sqlite3")
PY
fi
docker run --rm --network none --platform linux/amd64 --entrypoint cat \
    caddy:2-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 /usr/bin/caddy >"$dir/caddy"
chmod 555 "$dir/caddy"
# Docker publishes only to host loopback. Listen on the container interface.
sed '/bind 127.0.0.1/d' ops/Caddyfile.classic >"$dir/Caddyfile"
id=$(docker run --rm -d --platform linux/amd64 --read-only --cap-drop ALL \
    --security-opt no-new-privileges --memory=512m --memory-swap=512m --ulimit core=0 \
    --tmpfs /tmp:rw,nosuid,nodev,noexec,size=96m,mode=1777 --user "$(id -u):$(id -g)" \
    -p "127.0.0.1:$port:$port" -v "$bin:/native:ro" -v "$dir:/fixture:ro" \
    -v "$PWD/examples/amazon:/assets:ro" -e HOME=/tmp -e STORE_PORT="$port" -e ORIGIN="$origin" \
    --entrypoint /bin/sh rust:1.94.1-slim-bookworm@sha256:cf9dd0ec73e75f827fe59123fff9dc65af1a1c8363c3c31ee8d7f8ad0b6a5fb2 -ec '
    umask 077
    cd /tmp
    if test -d /fixture/shop; then
        cp -R /fixture/shop shop
    else
        /native init-bazaar /assets /tmp/shop "$ORIGIN"
    fi
    export STORE_HOST=localhost STORE_CERT=/tmp/test.crt STORE_KEY=/tmp/test.key STORE_SOCKET=/tmp/shop/classic.sock
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$STORE_KEY" -out "$STORE_CERT" \
        -subj "/CN=$STORE_HOST" -addext "subjectAltName=DNS:$STORE_HOST" 2>/dev/null
    /native bazaar /assets /tmp/shop "$ORIGIN" &
    exec /fixture/caddy run --config /fixture/Caddyfile')
for i in {1..60}; do
    curl -kfsS --max-time 2 "$origin/healthz" >/dev/null 2>&1 && break
    sleep .2
done
# Only trust this short-lived fixture key in the test browser.
export BAZAAR_TEST_SPKI
BAZAAR_TEST_SPKI=$(docker exec "$id" openssl x509 -in /tmp/test.crt -pubkey -noout |
    openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | openssl base64 -A)
[[ $BAZAAR_TEST_SPKI =~ ^[A-Za-z0-9+/]{43}=$ ]]
if [[ $mode == --merchant ]]; then
    BAZAAR_TEST_DESIGN=1 BAZAAR_EMAIL="merchant@example.test" BAZAAR_PASSWORD="$(openssl rand -hex 20)" \
        node scripts/bazaar-browser.cjs "$origin" "${4:-$dir/screenshots}"
else
    node scripts/native-market-browser.cjs "$origin"
fi
