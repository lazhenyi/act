#!/bin/sh
# E2E differential runner for S11 action steps (WSL Podman).
#
# Runs scenarios with both the Go oracle and the Rust binary, normalizes only
# durations and Go-only git warnings (keeping line order), and diffs the
# normalized logs. Usage:
#   sh crates/act-runner/tests/fixtures/action/run-e2e.sh [scenario...]
set -u

if [ ! -d "${HOME:-}" ]; then
  export HOME=/home/act-verify
fi
export XDG_CACHE_HOME="${XDG_CACHE_HOME:-$HOME/.cache}"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/1001}"
export DOCKER_HOST="${DOCKER_HOST:-unix:///run/user/1001/podman/podman.sock}"
export ACT_DISABLE_VERSION_CHECK="${ACT_DISABLE_VERSION_CHECK:-1}"

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../../../../.." && pwd)
GO_ORACLE="${ACT_GO_ORACLE:-$REPO_ROOT/.oracle/act-go-linux-amd64}"
RUST_BIN="${ACT_RUST_BIN:-/home/act-verify/target-action/workspace/debug/act}"
IMAGE="${ACT_IMAGE:-docker.io/library/alpine:3.20}"
TMP=$(mktemp -d)

JS_IMAGE="${ACT_JS_IMAGE:-docker.io/library/node:20-alpine}"
cleanup() {
  rm -rf "$TMP"
  for vol in $(podman volume ls --format '{{.Name}}' 2>/dev/null | grep -E '^act-' | grep -v '^act-toolcache$' || true); do
    podman volume rm "$vol" >/dev/null 2>&1 || true
  done
  for img in $(podman images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | grep -E 'act-.*-dockeraction:latest$' || true); do
    podman rmi -f "$img" >/dev/null 2>&1 || true
  done
  if [ "$JS_IMAGE" != "$IMAGE" ]; then
    podman rmi -f "$JS_IMAGE" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

ensure_js_image() {
  if ! podman image exists "$JS_IMAGE" >/dev/null 2>&1; then
    podman pull "$JS_IMAGE" >/dev/null 2>&1 || {
      echo "FAIL: node image $JS_IMAGE is unavailable and could not be pulled" >&2
      exit 1
    }
  fi
}

normalize() {
  grep -E '^\[|^Error:' "$1" \
    | sed -E -e 's/\[[0-9][^]]*(ns|ms|s|m|h)[^]]*\]/[TIME]/g' \
      -e 's/\.cache-(go|rust)/.cache/g' \
    | grep -Ev 'not located inside a git repository|unable to get git ref|unable to get git revision'
}

run_pair() {
  label="$1"
  shift
  workdir="$1"
  shift
  go_log="$TMP/$label.go.log"
  rust_log="$TMP/$label.rust.log"
  cache_go="$TMP/$label.cache-go"
  cache_rust="$TMP/$label.cache-rust"
  mkdir -p "$cache_go" "$cache_rust"
  (cd "$workdir" && "$GO_ORACLE" "$@" --action-cache-path "$cache_go") > "$go_log" 2>&1
  go_exit=$?
  (cd "$workdir" && "$RUST_BIN" "$@" --action-cache-path "$cache_rust") > "$rust_log" 2>&1
  rust_exit=$?
  normalize "$go_log" > "$TMP/go.norm"
  normalize "$rust_log" > "$TMP/rust.norm"
  if [ "$go_exit" != "$rust_exit" ] || ! diff -u "$TMP/go.norm" "$TMP/rust.norm" > "$TMP/diff.txt"; then
    if [ -n "${ACT_E2E_DUMP:-}" ]; then
      mkdir -p "$ACT_E2E_DUMP"
      cp "$go_log" "$rust_log" "$TMP/go.norm" "$TMP/rust.norm" "$TMP/diff.txt" "$ACT_E2E_DUMP"/
    fi
    if [ "$go_exit" != "$rust_exit" ]; then
      echo "FAIL $label: exit code go=$go_exit rust=$rust_exit"
    else
      echo "FAIL $label: normalized log diff"
    fi
    cat "$TMP/diff.txt"
    exit 1
  fi
  echo "PASS $label (exit=$go_exit, $(wc -l < "$TMP/go.norm") normalized lines)"
}

SCENARIOS="${*:-scenario-a}"
for scenario in $SCENARIOS; do
  case "$scenario" in
    scenario-a)
      run_pair action-local-composite "$SCRIPT_DIR/scenario-a" push \
        -P "ubuntu-latest=$IMAGE" --pull=false --bind
      ;;
    scenario-docker)
      run_pair action-docker "$SCRIPT_DIR/scenario-docker" push \
        -P "ubuntu-latest=$IMAGE" --pull=false --bind
      ;;
    scenario-js)
      ensure_js_image
      run_pair action-js "$SCRIPT_DIR/scenario-js" push \
        -P "ubuntu-latest=$JS_IMAGE" --pull=false --bind
      ;;
    scenario-remote)
      ensure_js_image
      run_pair action-remote "$SCRIPT_DIR/scenario-remote" push \
        -P "ubuntu-latest=$JS_IMAGE" --pull=false --bind \
        --use-new-action-cache
      ;;
    *)
      echo "unknown scenario: $scenario" >&2
      exit 2
      ;;
  esac
done
