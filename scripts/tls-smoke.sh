#!/bin/sh
# Run inside the network-disabled Linux test container only.
set -eu
cd /cache
export HOME=/cache
export STORE_HOST=store.test STORE_PORT=8443 STORE_CERT=/cache/test.crt STORE_KEY=/cache/test.key
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -keyout "$STORE_KEY" -out "$STORE_CERT" \
    -subj '/CN=store.test' -addext 'subjectAltName=DNS:store.test' 2>/dev/null
./caddy validate --config /src/ops/Caddyfile
build/release/lisp-rs app editor.lisp shop 8080 > app.url &
app=$!
./caddy run --config /src/ops/Caddyfile > proxy.log 2>&1 &
proxy=$!
trap 'kill "$proxy" "$app" 2>/dev/null || true' EXIT
request() {
    printf '%s %s HTTP/1.1\r\nHost: store.test:8443\r\nConnection: close\r\nContent-Length: 0\r\n\r\n' "$1" "$2" |
        openssl s_client -connect 127.0.0.1:8443 -quiet -verify_return_error \
            -verify_hostname "$STORE_HOST" -servername "$STORE_HOST" -CAfile "$STORE_CERT" 2>tls.log
}
i=0
until request GET /health > result && grep -q '"ok":true' result; do
    i=$((i+1))
    if [ "$i" -ge 50 ]; then cat proxy.log tls.log result; exit 1; fi
    sleep 0.1
done
request GET /edit > result
grep -q 'Store editor' result
request POST /edit > result
grep -q '^HTTP/1.1 401' result
body='{"expected":null,"next":{"sku":"m","title":"Mint","cents":305}}'
printf 'POST /edit HTTP/1.1\r\nHost: store.test:8443\r\nConnection: close\r\nAuthorization: Bearer %s\r\nContent-Type: application/json\r\nContent-Length: %s\r\n\r\n%s' \
    "$(cat shop/write.token)" "${#body}" "$body" |
    openssl s_client -connect 127.0.0.1:8443 -quiet -verify_return_error \
        -verify_hostname "$STORE_HOST" -servername "$STORE_HOST" -CAfile "$STORE_CERT" 2>tls.log > result
grep -q '^HTTP/1.1 200' result
request GET / > result
grep -q 'Mint' result
request PUT /products > result
grep -q '^HTTP/1.1 403' result
echo 'TLS smoke passed with hostname verification, editor, authenticated update, unauthorized edit and API write policy'
