#!/usr/bin/env bash
# Additional native gate for the SQLite-linked store. Keep its FFI out of
# the verified CLI target and use the same amalgamation as the Cargo host.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
if [[ $(uname -sm) != "Linux x86_64" ]] || ! grep -qw avx2 /proc/cpuinfo; then
    echo "Native Rattle needs Linux x86-64 with AVX2" >&2
    exit 1
fi
if [[ ! -x target/rt-lab/upstream/rattle/build/rattle ]]; then
    echo "Bootstrap Rattle first. See lisp-rattle/README.md." >&2
    exit 1
fi
target=lisp-rattle/cli/sqlite3.c
digest=d16663a4682aed21b2e595c68d94758b94c1efba655636093cf18f12b4c1df5a
check_source() {
    [[ -f $1 && ! -L $1 && $(sha256sum -- "$1" | cut -d' ' -f1) == "$digest" ]]
}
if [[ ! -e $target && ! -L $target ]]; then
    for file in "${SQLITE_AMALGAMATION:-}" "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/libsqlite3-sys-0.41.0/sqlite3/sqlite3.c; do
        if check_source "$file"; then
            cp -n -- "$file" "$target"
            break
        fi
    done
fi
if ! check_source "$target"; then
    echo "Expected the SQLite source from libsqlite3-sys 0.41.0 ($digest). Run cargo fetch --locked or set SQLITE_AMALGAMATION. Check $target for a conflicting file." >&2
    exit 1
fi
(cd lisp-rattle && bazel --batch build --lockfile_mode=off --jobs="${RATTLE_JOBS:-3}" //cli:classic_store)
bin=lisp-rattle/bazel-bin/cli/classic_store
python3 -B lisp-rattle/store_test.py "$bin" ${LISP_RATTLE_HOST:+"$LISP_RATTLE_HOST"}
if [[ -n ${LISP_RATTLE_HOST:-} ]]; then
    python3 -B lisp-rattle/market_test.py "$bin" "$LISP_RATTLE_HOST"
fi
sha256sum "$bin"
