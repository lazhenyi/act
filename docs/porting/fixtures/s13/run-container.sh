#!/usr/bin/env bash
set -euo pipefail
W=$(mktemp -d /tmp/s13-c-XXXXXX)
cleanup() { rm -rf "$W"; }
trap cleanup EXIT
mkdir -p "$W/.github/workflows" "$W/artifacts" "$W/cache"
cp /mnt/c/Users/ZhenYi/Documents/Code/prepare/Action/docs/porting/fixtures/s13/container-workflow.yml "$W/.github/workflows/c.yml"
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
cd "$W"
export HOME=/home/act-verify
export XDG_RUNTIME_DIR=/run/user/1001
export DOCKER_HOST=unix:///run/user/1001/podman/podman.sock
set +e
/home/act-verify/target-action/workspace/debug/act push \
  -P ubuntu-latest=alpine:3.20 --network host \
  --artifact-server-path "$W/artifacts" --artifact-server-addr 127.0.0.1 --artifact-server-port "$PORT" \
  --cache-server-path "$W/cache" --cache-server-addr 127.0.0.1 --cache-server-port 0 \
  >"$W/out.log" 2>&1
code=$?
set -e
echo "CONTAINER_EXIT=$code"
tail -30 "$W/out.log"
