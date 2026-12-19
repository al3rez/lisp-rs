#!/usr/bin/env bash
# Run the native store and Caddy on one isolated loopback with a disposable certificate.
set -euo pipefail
cd "$(dirname "$0")/.."
bin=$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).resolve(strict=True))' "${1:?native Linux classic_store binary}")
[[ ${2:?expected native SHA-256} =~ ^[[:xdigit:]]{64}$ ]]
echo "$2  $bin" | shasum -a 256 -c -
dir=$(mktemp -d /tmp/native-classic.XXXXXXXX)
trap 'rm -rf "$dir"' EXIT
docker run --rm --network none --platform linux/amd64 --entrypoint cat \
    caddy:2-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 /usr/bin/caddy >"$dir/caddy"
chmod 555 "$dir/caddy"
docker run --rm -i --network none --platform linux/amd64 --read-only --cap-drop ALL \
    --security-opt no-new-privileges --memory=512m --memory-swap=512m --ulimit core=0 \
    --tmpfs /pressure:rw,nosuid,nodev,noexec,size=4m,mode=1777 \
    --tmpfs /tmp:rw,nosuid,nodev,noexec,size=64m,mode=1777 --user "$(id -u):$(id -g)" \
    -v "$bin:/store:ro" -v "$dir/caddy:/caddy:ro" -v "$PWD/examples/amazon/classic:/assets:ro" \
    -v "$PWD/ops/Caddyfile.classic:/config:ro" --entrypoint /bin/sh \
    rust:1.94.1-slim-bookworm@sha256:cf9dd0ec73e75f827fe59123fff9dc65af1a1c8363c3c31ee8d7f8ad0b6a5fb2 -es <<'SH'
umask 077
cd /tmp
export HOME=/tmp STORE_HOST=classic.test STORE_PORT=8443 STORE_CERT=/tmp/test.crt STORE_KEY=/tmp/test.key
export STORE_SOCKET=/pressure/shop/classic.sock
origin=https://classic.test:8443
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$STORE_KEY" -out "$STORE_CERT" \
    -subj "/CN=$STORE_HOST" -addext "subjectAltName=DNS:$STORE_HOST" 2>/dev/null
/caddy validate --config /config --adapter caddyfile
/store init /pressure/shop
/store serve /assets /pressure/shop "$origin" >service.log 2>&1 &
app=$!
/caddy run --config /config --adapter caddyfile >proxy.log 2>&1 &
proxy=$!
trap 'kill "$proxy" "$app" 2>/dev/null || true' EXIT
fetch() {
    payload=${3:-}
    {
        printf '%s %s HTTP/1.1\r\nHost: classic.test:8443\r\nConnection: close\r\nContent-Length: %s\r\n' "$1" "$2" "${#payload}"
        if [ "$1" = POST ]; then
            printf 'Content-Type: application/x-www-form-urlencoded\r\nOrigin: %s\r\n' "${4:-$origin}"
        fi
        if [ -n "${cookie:-}" ]; then printf 'Cookie: %s\r\n' "$cookie"; fi
        printf '\r\n%s' "$payload"
    } | timeout 10 openssl s_client -connect 127.0.0.1:8443 -quiet -verify_return_error \
        -verify_hostname "$STORE_HOST" -servername "$STORE_HOST" -CAfile "$STORE_CERT" >reply 2>tls.log
}
wait_ready() {
    i=0
    until fetch GET /classic && grep -q 'Shopping Cart' reply; do
        i=$((i+1))
        if [ "$i" -ge 40 ]; then cat service.log proxy.log tls.log; exit 1; fi
        sleep .1
    done
}
wait_ready
fetch GET /classic-control.sock
grep -q '^HTTP/1.1 404' reply
fetch POST /classic/add id=hearts null
grep -q '^HTTP/1.1 403' reply
fetch POST /classic/add id=hearts
grep -q '^HTTP/1.1 303' reply
grep -iq '^set-cookie: __Host-bz_classic=.*HttpOnly.*SameSite=Lax.*Secure' reply
cookie=$(sed -n 's/^Set-Cookie: \([^;]*\);.*/\1/p' reply)
test -n "$cookie"
fetch GET /classic/cart
grep -q 'Hearts in Atlantis' reply
# Fill only the isolated store volume. A full rollback journal must never
# produce a receipt redirect. Retry on the same process with the original cookie.
if dd if=/dev/zero of=/pressure/full bs=4096 count=1200 2>fill.log; then exit 1; fi
grep -q 'No space left' fill.log
fetch POST /classic/place revision=1
grep -q '^HTTP/1.1 503' reply
if grep -iq '^location:' reply; then exit 1; fi
kill -0 "$app"
fetch GET /classic/cart
grep -q 'Hearts in Atlantis' reply
rm /pressure/full
fetch GET /classic/cart
grep -q 'Hearts in Atlantis' reply
fetch POST /classic/place revision=1
grep -iq '^location: /classic/order/1002' reply
kill -9 "$app"
wait "$app" 2>/dev/null || true
/store serve /assets /pressure/shop "$origin" >service.log 2>&1 &
app=$!
wait_ready
fetch POST /classic/place revision=1
grep -q '^HTTP/1.1 409' reply
fetch GET /classic/order/1002
grep -q 'Hearts in Atlantis' reply
echo "Native TLS, origin rejection, secure visitor cookie, disk exhaustion, checkout, forced restart and replay passed"
SH
