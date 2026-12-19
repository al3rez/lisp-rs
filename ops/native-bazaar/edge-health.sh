#!/bin/sh
# Restart a frozen proxy independently. An unavailable upstream alone
# makes the edge unhealthy, but must never trigger a proxy restart loop.
set -eu
if wget -q -O- -T 2 http://127.0.0.1:8081/ | grep -qx ready; then
    rm -f /tmp/stalled
else
    failures=$(cat /tmp/stalled 2>/dev/null || echo 0)
    failures=$((failures + 1))
    echo "$failures" >/tmp/stalled
    if [ "$failures" -ge 3 ]; then
        kill -KILL "$(pidof caddy)"
    fi
    exit 1
fi
wget -q -O- -T 4 --header "Host: $STORE_HOST" http://127.0.0.1:8080/healthz | grep -qx ok
