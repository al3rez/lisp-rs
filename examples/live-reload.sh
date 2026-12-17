#!/usr/bin/env bash
# Run a local image, submit two edits over its private socket, and clean up.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --locked --release --quiet
bin="${CARGO_TARGET_DIR:-target}/release/lisp-rs"
dir="$(mktemp -d /tmp/lisp-rs.XXXXXXXX)"
socket="$dir/control"
cleanup() {
    if [[ -n "${pid:-}" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -f "$socket" "$dir/addr" "$dir/error"
    rmdir "$dir"
}
trap cleanup EXIT
"$bin" serve examples/counter.lisp "$socket" > "$dir/addr" &
pid=$!
for ((i=0; i<100; i++)); do
    if [[ -s "$dir/addr" ]]; then break; fi
    kill -0 "$pid"
    sleep 0.05
done
read -r url < "$dir/addr"
echo "PID $pid at $url"

request() {
    local body
    body="$(curl --noproxy '*' --max-time 5 --fail --silent --show-error "$url/shop")"
    echo "$body"
    [[ "$body" == "$1" ]]
}
request 'v1 /shop #1'
"$bin" send "$socket" < examples/reload.lisp
request 'v2 /shop (visit 2)'
if echo '(set! visits 999) (defn render (path n) 0) (/ 1 0)' | "$bin" send "$socket" 2>"$dir/error"; then
    echo 'Expected the invalid batch to fail' >&2
    exit 1
fi
grep -q 'division by zero' "$dir/error"
echo 'Rejected edit and rolled back'
request 'v2 /shop (visit 3)'
kill -0 "$pid"
