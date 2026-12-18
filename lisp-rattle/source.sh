#!/usr/bin/env bash
# Fetch only the public compiler distribution. All build state stays in target/.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target/rt-lab
cd target/rt-lab
revision=3237c1496bb7566637d2bacf51c67d8c984d4e56
digest=4e5d430bc3da0ac290af65d97899923e08cb2941e95258d198666c8b752446f0
if [[ -d upstream ]]; then
    echo "Leaving existing target/rt-lab/upstream in place. Check revision $revision before use."
    exit 0
fi
stage=$(mktemp -d ./rattle.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
curl --fail --silent --show-error --location --retry 2 \
    "https://codeload.github.com/anthropics/rattle/tar.gz/$revision" -o "$stage/upstream.tgz"
if command -v sha256sum >/dev/null; then
    echo "$digest  $stage/upstream.tgz" | sha256sum -c -
else
    echo "$digest  $stage/upstream.tgz" | shasum -a 256 -c -
fi
mkdir "$stage/unpack"
tar -xzf "$stage/upstream.tgz" -C "$stage/unpack" --strip-components=1
mv "$stage/unpack" upstream
