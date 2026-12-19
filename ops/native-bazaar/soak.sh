#!/usr/bin/env bash
# Run an isolated, pinned 48-hour native workload outside the build tree.
set -euo pipefail
cd "$(dirname "$0")/../.."
umask 077
endpoint=$(docker context inspect --format '{{.Endpoints.docker.Host}}')
[[ $endpoint == unix:///* && -S ${endpoint#unix://} ]] || { echo "Local Docker socket required" >&2; exit 1; }
engine=(docker --host "$endpoint")
case ${1:-} in
start|burst)
    bin=${2:?path to classic_store}
    digest=${3:?trusted SHA-256 from the builder}
    [[ $digest =~ ^[a-f0-9]{64}$ && -f $bin && $(id -u) != 0 ]]
    revision=$(git rev-parse HEAD)
    base="${XDG_STATE_HOME:-$HOME/.local/state}/lisp-rattle"
    mkdir -p "$base"
    root=$(mktemp -d "$base/soak.XXXXXXXX")
    name="lisp-native-${revision:0:7}-${root##*.}"
    lifecycle=(-d)
    limit=(--seconds 172800 --interval 300)
    if [[ $1 == burst ]]; then
        name="lisp-burst-${revision:0:7}-${root##*.}"
        lifecycle=(--rm)
        limit=(--orders 576)
    fi
    cp "$bin" "$root/native"
    chmod 500 "$root/native"
    echo "$digest  $root/native" | shasum -a 256 -c -
    git archive "$revision" lisp-rattle examples/amazon ops/native-bazaar ops/maintain.py | tar xf - -C "$root"
    echo "Pinned checkout $revision in $root"
    echo "Container $name"
    "${engine[@]}" run "${lifecycle[@]}" --name "$name" --init --pull never --platform linux/amd64 \
        --network none --read-only --label "lisp.revision=$revision" --label "lisp.sha256=$digest" \
        --tmpfs "/state:rw,nosuid,nodev,noexec,size=96m,mode=0700,uid=$(id -u),gid=$(id -g)" \
        --tmpfs /tmp:rw,nosuid,nodev,noexec,size=64m,mode=1777 --user "$(id -u):$(id -g)" \
        --memory 1g --memory-swap 1g --pids-limit 96 --cpus 2 --cap-drop ALL \
        --security-opt no-new-privileges --ulimit core=0 \
        -v "$root/native:/native:ro" -v "$root/examples/amazon:/assets:ro" \
        -v "$root:/src:ro" -w /src \
        python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016 \
        python3 -B lisp-rattle/merchant_endurance.py /native --supervised \
        "${limit[@]}" --restart-every 12
    ;;
check)
    name=${2:?container name}
    digest=${3:?expected native SHA-256}
    [[ $name == lisp-native-* && $digest =~ ^[a-f0-9]{64}$ ]]
    exec python3 -EB ops/native-bazaar/soak_check.py "$endpoint" "$name" "$digest"
    ;;
*) echo "Usage: $0 start BINARY SHA256 | burst BINARY SHA256 | check CONTAINER SHA256" >&2; exit 1;;
esac
