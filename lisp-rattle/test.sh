#!/usr/bin/env bash
# Exercise either the native binary or the explicitly named portable preview.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
bin=${1:?pass the path to the Rattle binary or the portable preview}
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# The original external client tests know nothing about the implementation.
env "CARGO_BIN_EXE_lisp-rs=$bin" rustc --edition 2024 --test crates/lisp/tests/cli.rs -o "$tmp/client"
(cd crates/lisp && "$tmp/client")
"$bin" - <<'EOF' | grep -Fx '42'
(defmacro twice (x) `(+ ,x ,x))
(defn test (n) (if (= n 0) (twice 21) (test (- n 1))))
(test 100000)
EOF
"$bin" examples/bazaar/theme.lisp >/dev/null
python3 lisp-rattle/session_test.py "$bin"
python3 lisp-rattle/durable_test.py "$bin"
python3 -B lisp-rattle/web_test.py "$bin"
if [[ -n ${LISP_RATTLE_HOST:-} ]]; then
    python3 lisp-rattle/handoff_test.py "$LISP_RATTLE_HOST" "$bin"
    python3 lisp-rattle/renderer_test.py "$LISP_RATTLE_HOST" "$bin"
fi
