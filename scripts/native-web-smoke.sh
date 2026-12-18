#!/bin/sh
# Disposable loopback HTTPS check in a network-disabled Linux container.
set -eu
umask 077
host=store.test
if [ "${1:-}" = browser ]; then host=localhost; fi
mkdir /tmp/web
cd /tmp/web
export HOME=$PWD STORE_HOST=$host STORE_PORT=8443 STORE_CERT=$PWD/test.crt STORE_KEY=$PWD/test.key
export STORE_SOCKET=/pressure/image/web.sock
mkdir /pressure/image
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$STORE_KEY" -out "$STORE_CERT" \
    -subj "/CN=$host" -addext "subjectAltName=DNS:$host" 2>/dev/null
/caddy validate --config /config --adapter caddyfile
/worker web /editor.lisp /pressure/image >service.log 2>&1 &
app=$!
/caddy run --config /config --adapter caddyfile >proxy.log 2>&1 &
proxy=$!
trap 'kill "$proxy" "$app" 2>/dev/null || true' EXIT
request() {
    payload=${3:-}
    {
        printf '%s %s HTTP/1.1\r\nHost: %s:8443\r\nConnection: close\r\nContent-Length: %s\r\n' "$1" "$2" "$host" "${#payload}"
        if [ "$1" != GET ]; then
            printf 'Content-Type: application/json\r\n'
        fi
        if [ -n "${4:-}" ]; then
            printf 'Authorization: Bearer %s\r\n' "$4"
        fi
        printf '\r\n%s' "$payload"
    } | timeout 10 openssl s_client -connect 127.0.0.1:8443 -quiet -verify_return_error \
        -verify_hostname "$STORE_HOST" -servername "$STORE_HOST" -CAfile "$STORE_CERT" 2>tls.log
}
ready() {
    i=0
    until request GET /health >result && grep -q '"ok":true' result; do
        i=$((i+1))
        if [ "$i" -ge 40 ]; then cat service.log proxy.log tls.log result; exit 1; fi
        sleep .1
    done
    echo 'LISP/1 PROBE' | /worker send /pressure/image/owner.sock | grep -E '^\["ready",[0-9]+\]$'
}
expect() {
    code=$1
    shift
    request "$@" >result
    grep -q "^HTTP/1.1 $code" result || { head -c 450 result; exit 1; }
}
ready
if [ "${1:-}" = browser ]; then
    touch /tmp/ready
    wait "$app"
    exit 1
fi
expect 200 GET /edit
grep -q 'Store editor' result
grep -qi "script-src 'self'" result
expect 200 GET /editor.js
expect 200 GET /store.css
expect 401 POST /edit '{}'
grep -qi '^WWW-Authenticate: Bearer' result
expect 403 PUT /products '{}'
expect 403 GET /owner.sock
body='{"expected":null,"next":{"sku":"m","title":"Mint","cents":305}}'
# Exhaust only the image mount. TLS, logs and the test client use /tmp.
test "$(stat -f -c %T /pressure)" = tmpfs
test "$(stat -f -c %b /pressure)" -le 1024
if dd if=/dev/zero of=/pressure/padding bs=4096 count=1025 2>pressure.log; then exit 1; fi
grep -q 'No space left on device' pressure.log
if echo 'LISP/1 PROBE' | /worker send /pressure/image/owner.sock >probe.log 2>&1; then exit 1; fi
grep -q 'No space left on device' probe.log
expect 500 POST /edit "$body" "$(cat /pressure/image/write.token)"
expect 200 GET /products
grep -Fq '{}' result
rm /pressure/padding
ready
expect 200 POST /edit "$body" "$(cat /pressure/image/write.token)"
expect 409 POST /edit "$body" "$(cat /pressure/image/write.token)"
expect 200 GET /
grep -q 'Mint' result
cat /publish.json | /worker send /pressure/image/owner.sock | grep -Fx '["reloaded",2]'
expect 200 GET /
grep -Fq '<mark>$3.05</mark>' result
kill -KILL "$app"
wait "$app" 2>/dev/null || true
/worker web - /pressure/image >service.log 2>&1 &
app=$!
ready
expect 200 GET /
grep -Fq '<mark>$3.05</mark>' result
echo '["control","LISP/1 ROLLBACK 2 1"]' | /worker send /pressure/image/owner.sock | grep -Fx '["reloaded",3]'
expect 200 GET /
grep -q Mint result
if grep -q '<mark>' result; then exit 1; fi
/worker metrics /pressure/image/owner.sock | grep -Fx 'lisp_release_version 3'
echo "Native TLS editor, write policy, disk exhaustion, conflict, publish, crash recovery and rollback passed"
