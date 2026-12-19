#!/usr/bin/env bash
# Run the locked workspace in an offline Linux container. Dependencies are
# vendored into a temporary directory and the project mount is read-only.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
dir=$(mktemp -d /tmp/lisp-linux.XXXXXXXX)
trap 'rm -rf "$dir"' EXIT
cargo vendor --locked "$dir/vendor" > "$dir/config"
sed "s|$dir/vendor|/cache/vendor|" "$dir/config" > "$dir/vendor.toml"
python3 tests/fixtures/editor/pack.py > "$dir/editor.lisp"
docker run --rm --network none --platform linux/amd64 --entrypoint cat \
    caddy:2-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 /usr/bin/caddy > "$dir/caddy"
chmod +x "$dir/caddy"
docker run --rm --network none --platform linux/amd64 \
    --tmpfs /pressure:rw,nosuid,nodev,noexec,size=4m,mode=1777 \
    --user "$(id -u):$(id -g)" -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/build \
    -e LISP_SOAK_ROUNDS="${LISP_SOAK_ROUNDS:-1000}" \
    -e LISP_SOAK_BUNDLE=/cache/editor.lisp -e LISP_SOAK_PRELOAD="${LISP_SOAK_PRELOAD:-96}" \
    -v "$PWD:/src:ro" -v "$dir:/cache" -w /src \
    rust:1.94.1-slim-bookworm@sha256:cf9dd0ec73e75f827fe59123fff9dc65af1a1c8363c3c31ee8d7f8ad0b6a5fb2 sh -ec '
        cargo --config /cache/vendor.toml test --offline --locked --workspace --release
        sh scripts/tls-smoke.sh
        bash scripts/disk-full.sh
        cargo --config /cache/vendor.toml test --offline --locked --release --test application catalog_soak -- --ignored --nocapture
        cargo --config /cache/vendor.toml bench --offline --locked --bench image
    '
