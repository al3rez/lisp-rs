#!/usr/bin/env bash
# Disposable Linux processes only. Verify the actual kernel boundary and
# that a separate image still handles calls after an allocation failure.
set -euo pipefail
[[ $(uname -s) == Linux ]]
bin=$(realpath "${1:-target/release/lisp-rs}")
dir=$(mktemp -d)
ulimit -c 0
cleanup() {
    if [[ -n "${pid:-}" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" || true
    fi
    rm -rf "$dir"
}
trap cleanup EXIT
LISP_MAX_AS_MIB=512 "$bin" app tests/fixtures/shop.lisp "$dir" > "$dir/addr" &
pid=$!
for i in {1..100}; do
    [[ -s "$dir/addr" ]] && break
    sleep 0.05
done
"$bin" probe "$dir"
grep -Eq '^Max address space +536870912 +536870912 ' "/proc/$pid/limits"
# Bounded input, retained across submissions, deliberately over the 64 MiB cap.
set +e
{
    for i in {1..128}; do
        printf '(def text%s "' "$i"
        head -c 800000 /dev/zero | tr '\000' x
        printf '")\n'
    done
} | LISP_MAX_AS_MIB=64 "$bin" >/dev/null 2>"$dir/failure"
status=${PIPESTATUS[1]}
set -e
[[ $status == 134 ]]
grep -E 'memory allocation .* failed' "$dir/failure"
"$bin" probe "$dir"
echo 'PASS isolated allocation failure and survivor readiness'
