#!/usr/bin/env bash
# Native gate. Never substitute the Rust preview for a missing compiler.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"
if [[ $(uname -sm) != "Linux x86_64" ]] || ! grep -qw avx2 /proc/cpuinfo; then
    echo "Rattle requires x86-64 Linux with AVX2" >&2
    exit 1
fi
if [[ ! -x ../target/rt-lab/upstream/rattle/build/rattle ]]; then
    echo "Missing bootstrapped Rattle compiler. See lisp-rattle/README.md." >&2
    exit 1
fi
jobs=${RATTLE_JOBS:-3}
bazel --batch build --lockfile_mode=off --jobs="$jobs" //cli:lisp_rattle_cli
bazel --batch test --lockfile_mode=off --jobs="$jobs" --test_output=errors //:engine_test
./test.sh "$PWD/bazel-bin/cli/lisp_rattle_cli"
