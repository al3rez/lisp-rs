#!/usr/bin/env bash
# Disposable storefront. A real instance uses a persistent, private directory.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked --quiet
bin="${CARGO_TARGET_DIR:-target}/release/lisp-rs"
dir=$(mktemp -d /tmp/lisp-shop.XXXXXXXX)
stop_shop() {
    if [[ -n "${pid:-}" ]]; then
        kill -TERM "$pid" 2>/dev/null || true
        wait "$pid" || true
        pid=""
    fi
}
cleanup() { stop_shop; rm -rf "$dir"; }
trap cleanup EXIT
start_shop() {
    : > "$dir/url"
    "$bin" app "$1" "$dir" > "$dir/url" &
    pid=$!
    for ((i=0; i<100; i++)); do
        if [[ -s "$dir/url" ]]; then break; fi
        kill -0 "$pid"
        sleep 0.05
    done
    read -r url < "$dir/url"
    echo "Serving $url with PID $pid"
}
shop_page() {
    curl --noproxy '*' --max-time 5 -fsS "$url/"
}
start_shop examples/shop.lisp
# Feed the token on stdin to avoid putting it in the curl command line.
printf 'Authorization: Bearer %s\n' "$(cat "$dir/write.token")" |
    curl --noproxy '*' --max-time 5 -fsS -H @- -H 'Content-Type: application/json' \
         -X PUT --data '{"sku":"mint","title":"Mint & tea","cents":305}' "$url/products"
echo
before=$(shop_page)
[[ "$before" == *'Mint &amp; tea'* && "$before" != *'<mark>'* ]]
"$bin" snapshot "$dir" before
cat examples/shop.lisp examples/shop-feature.lisp | "$bin" publish "$dir" 1 -
updated=$(shop_page)
[[ "$updated" == *"<mark>\$3.05</mark>"* ]]
echo "Live price markup verified"
stop_shop
start_shop -
[[ "$(shop_page)" == "$updated" ]]
echo "Restart retained code and catalog"
"$bin" rollback "$dir" 2 1
[[ "$(shop_page)" == "$before" ]]
echo "Rollback retained catalog"
"$bin" status "$dir"
