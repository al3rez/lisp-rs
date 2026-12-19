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
# Debian 13 amd64 libargon2-dev 0~20190702+dfsg-4+b2. Pin the archive
# before handing native code to the linker. No dependency downloads here.
argon=lisp-rattle/cli/libargon2.a
if [[ ! -e $argon && ! -L $argon ]]; then
    cp -n -- "${ARGON2_ARCHIVE:-/usr/lib/x86_64-linux-gnu/libargon2.a}" "$argon"
fi
if [[ ! -f $argon || -L $argon || $(sha256sum -- "$argon" | cut -d' ' -f1) != c4c49ab95ab747ee102233ebb89952fdd7be2eb2a558693d637a40d082c99c6b ]]; then
    echo "Expected the pinned libargon2.a from Debian 13 libargon2-dev. Check $argon." >&2
    exit 1
fi
(cd lisp-rattle && bazel --batch build --lockfile_mode=off --jobs="${RATTLE_JOBS:-3}" //cli:classic_store)
bin=lisp-rattle/bazel-bin/cli/classic_store
python3 -B lisp-rattle/store_test.py "$bin" ${LISP_RATTLE_HOST:+"$LISP_RATTLE_HOST"}
python3 -B lisp-rattle/ops_test.py "$bin" ${LISP_RATTLE_HOST:+"$LISP_RATTLE_HOST"}
if [[ -n ${LISP_RATTLE_HOST:-} ]]; then
    python3 -B lisp-rattle/market_test.py "$bin" "$LISP_RATTLE_HOST"
fi
sha256sum "$bin"
