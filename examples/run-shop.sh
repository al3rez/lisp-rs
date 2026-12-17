#!/usr/bin/env bash
# First run seeds an instance. Later starts recover its last published release.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
target="${CARGO_TARGET_DIR:-target}"
dir="${1:-instance}"
port="${2:-8080}"
cargo build --release --locked --quiet
seed=-
if [[ ! -e "$dir/image.sqlite3" ]]; then
    seed="$target/shop.lisp"
    python3 examples/editor/pack.py > "$seed"
fi
echo "Open /edit on the printed URL. The private access key is in $dir/write.token." >&2
exec "$target/release/lisp-rs" app "$seed" "$dir" "$port"
