#!/usr/bin/env bash
# Run only inside scripts/linux-amd64.sh on a disposable, size-limited tmpfs.
set -euo pipefail
[[ $(stat -f -c %T /pressure) == tmpfs ]]
[[ $(stat -f -c %b /pressure) -le 1024 ]]
cd /pressure
bin=/cache/build/release/lisp-rs
start_server() {
    "$bin" app "$1" db > /tmp/pressure.url &
    pid=$!
    for ((i=0; i<200; i++)); do
        if [[ -S db/control.sock && -s /tmp/pressure.url ]]; then
            port=$(cut -d: -f3 /tmp/pressure.url)
            return
        fi
        sleep 0.05
    done
    exit 1
}
edit() {
    local body='{"expected":null,"next":{"sku":"m","title":"Mint","cents":305}}'
    exec 3<>"/dev/tcp/127.0.0.1/$port"
    printf 'POST /edit HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer %s\r\nContent-Type: application/json\r\nContent-Length: %s\r\n\r\n%s' \
        "$(< db/write.token)" "${#body}" "$body" >&3
    cat <&3 > /tmp/edit.result
    exec 3>&-
    grep -q "^HTTP/1.1 $1" /tmp/edit.result
}
start_server /cache/editor.lisp
trap 'kill "$pid" 2>/dev/null || true' EXIT
"$bin" probe db
# Force an actual ENOSPC without touching host storage.
if dd if=/dev/zero of=padding bs=4096 count=1025 2>/tmp/dd.log; then exit 1; fi
grep -q 'No space left' /tmp/dd.log
edit 500
if "$bin" publish db 1 /cache/editor.lisp; then exit 1; fi
"$bin" metrics db | grep '^lisp_db_errors_total [2-9]'
"$bin" status db | grep '"version":1'
if "$bin" probe db 2>/tmp/probe.log; then exit 1; fi
grep -q 'volume is full' /tmp/probe.log
rm padding
"$bin" probe db
kill -KILL "$pid"
wait "$pid" 2>/dev/null || true
rm /tmp/pressure.url
start_server -
"$bin" status db | grep '"version":1'
edit 200
"$bin" publish db 1 /cache/editor.lisp
"$bin" probe db
kill -TERM "$pid"
wait "$pid"
trap - EXIT
echo 'Disk-full test passed with write and release rejection, forced restart and retry'
