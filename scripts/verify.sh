#!/usr/bin/env bash
# Local release gate. Override LISP_SOAK_ROUNDS for longer runs.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export LISP_SOAK_ROUNDS="${LISP_SOAK_ROUNDS:-1000}"
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-default-features
cargo test --workspace --locked
cargo test --workspace --locked --release
cargo bench --locked --bench image
./examples/live-reload.sh
./examples/storefront.sh
python3 scripts/recovery-test.py
python3 scripts/studio-test.py
dir=$(mktemp -d /tmp/lisp-test.XXXXXXXX)
trap 'rm -rf "$dir"' EXIT
python3 examples/editor/pack.py > "$dir/editor.lisp"
export LISP_SOAK_BUNDLE="$dir/editor.lisp" LISP_SOAK_PRELOAD="${LISP_SOAK_PRELOAD:-96}"
cargo test --locked --release --test application catalog_soak -- --ignored --nocapture
cargo audit -D warnings
