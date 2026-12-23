#!/usr/bin/env bash
set -euo pipefail
REPO=/mnt/c/Users/ZhenYi/Documents/Code/prepare/Action
RS_BIN=/home/act-verify/target-action/workspace/debug/act
BASELINE_BIN=$REPO/.oracle/act-go-linux-amd64
E2E=/mnt/c/Users/ZhenYi/Documents/Code/prepare/Action/docs/fixtures/s13
WORK=$(mktemp -d /tmp/s13-boundary-XXXXXX)
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

run_case() {
  local name=$1 bin=$2
  local root="$WORK/$name"
  mkdir -p "$root/work/.github/workflows" "$root/home"
  cp "$E2E/boundary-workflow.yml" "$root/work/.github/workflows/b.yml"
  set +e
  (cd "$root/work" && HOME="$root/home" USERPROFILE="$root/home" XDG_CACHE_HOME="$root/home/xdg" \
    "$bin" push -P ubuntu-latest=-self-hosted \
      --cache-server-path "" --cache-server-addr "" --cache-server-port 0) >"$root/out.log" 2>&1
  local code=$?
  set -e
  local url
  url=$(grep -o 'CACHE_URL=http://[^[:space:]]*' "$root/out.log" | tail -1 | cut -d= -f2-)
  local dir_ok=no
  [ -d "$root/home/.cache/actcache/cache" ] && dir_ok=yes
  echo "case=$name exit=$code dir_ok=$dir_ok url=$url"
}

run_case rust "$RS_BIN"
run_case baseline "$BASELINE_BIN"
