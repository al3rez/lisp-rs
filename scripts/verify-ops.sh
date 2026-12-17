#!/usr/bin/env bash
# Check the service definitions and exercise the alert expressions locally.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --locked --release
bin="$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd)/lisp-rs"
prom=prom/prometheus@sha256:a6f2ddb4d32d78318cb4b13444db5bc15121785be19b74599ae1067a9a20761c
systemd_image=${LISP_SYSTEMD_IMAGE:-}
if [[ -z "$systemd_image" ]]; then
    systemd_image=$(docker build --platform linux/amd64 -q - <<'BUILD'
FROM rust:1.94.1-slim-bookworm@sha256:cf9dd0ec73e75f827fe59123fff9dc65af1a1c8363c3c31ee8d7f8ad0b6a5fb2
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends systemd && rm -rf /var/lib/apt/lists/*
BUILD
)
fi
container=(docker run --rm --network none --platform linux/amd64)
"${container[@]}" -v "$PWD/ops/systemd:/etc/systemd/system:ro" \
    -v "$bin:/usr/local/bin/lisp-rs:ro" \
    -v "$PWD/ops/maintain.py:/usr/local/libexec/lisp-maintain:ro" \
    "$systemd_image" sh -ec 'systemd-analyze verify /etc/systemd/system/lisp-rs*'
promtool=("${container[@]}" -v "$PWD/ops:/ops:ro" -w /ops --entrypoint /bin/promtool "$prom")
"${promtool[@]}" check rules alerts.yml
"${promtool[@]}" test rules alerts.test.yml
LISP_CHECK_PROMETHEUS="$prom" python3 scripts/recovery-test.py
