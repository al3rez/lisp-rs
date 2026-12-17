#!/usr/bin/env bash
# Coverage-guided fuzzing of the reader, compiler, VM and JSON boundary.
# Requires: rustup toolchain install nightly && cargo install cargo-fuzz
# Usage: scripts/fuzz.sh [seconds per target, default 300] [workers, default 4]
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/../fuzz"
seconds="${1:-300}"
workers="${2:-4}"
for target in json eval reload; do
  mkdir -p "corpus/$target"
  extra=()
  case "$target" in
    eval) extra=(-dict=eval.dict) ;;
    reload) extra=(-max_len=240) ;;
  esac
  echo "== $target (${seconds}s, $workers workers)"
  cargo +nightly fuzz run "$target" -- ${extra[@]+"${extra[@]}"} -fork="$workers" \
    -max_total_time="$seconds" -timeout=10 -rss_limit_mb=4096
done
if compgen -G "artifacts/*/*" > /dev/null; then
  echo "Failing inputs written under fuzz/artifacts" >&2
  exit 1
fi
echo "No failures."
