#!/bin/sh
# E2E differential runner for S10 container jobs (WSL Podman).
#
# Runs scenario A (platform image -P), scenario B (container + service with
# network alias), scenario C (default workspace vs --bind) and scenario D
# (bridge network container job reaching a service over its network alias)
# with the configured binaries, normalizes only durations and git warnings
# (keeping line order), and diffs the normalized logs.
#
# Usage:
#   sh crates/act-runner/tests/fixtures/container/run-e2e.sh
#
# Environment:
#   Baseline binary path override (default: repo root)
#   ACT_RUST_BIN   path to Rust act binary (default:
#                  /home/act-verify/target-action/workspace/debug/act)
#   DOCKER_HOST    Podman socket URI (default: unix:///run/user/1001/podman/podman.sock)
#   ACT_IMAGE      cached Alpine image (default: docker.io/library/alpine:3.20)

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
SERVICE_IMAGE="localhost/act-s10-service:latest"
HTTPD_SERVICE_IMAGE="localhost/act-s10-httpd:latest"
TMP=$(mktemp -d)
WORK_CREATED="$SCRIPT_DIR/scenario-c/created.txt"

cleanup() {
  rm -f "$WORK_CREATED"
  podman rm -f act-s10-svcimg >/dev/null 2>&1 || true
  podman rmi -f "$SERVICE_IMAGE" >/dev/null 2>&1 || true
  podman rmi -f "$HTTPD_SERVICE_IMAGE" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

normalize() {
  grep -E '^\[|^Error:' "$1" \
    | sed -E -e 's/\[[0-9][^]]*(ns|ms|s|m|h)[^]]*\]/[TIME]/g' \
    | grep -Ev 'not located inside a git repository|unable to get git ref|unable to get git revision'
}

diff_logs() {
  label="$1"
  go_log="$2"
  rust_log="$3"
  go_exit="$4"
  rust_exit="$5"
  normalize "$go_log" > "$TMP/go.norm"
  normalize "$rust_log" > "$TMP/rust.norm"
  if [ "$go_exit" != "$rust_exit" ]; then
    echo "FAIL $label: exit code go=$go_exit rust=$rust_exit"
    exit 1
  fi
  if ! diff -u "$TMP/go.norm" "$TMP/rust.norm" > "$TMP/diff.txt"; then
    echo "FAIL $label: normalized log diff"
    cat "$TMP/diff.txt"
    exit 1
  fi
  echo "PASS $label (exit=$go_exit, $(wc -l < "$TMP/go.norm") normalized lines)"
}

run_pair() {
  label="$1"
  workdir="$2"
  shift 2
  go_log="$TMP/$label.go.log"
  rust_log="$TMP/$label.rust.log"
  (cd "$workdir" && "$GO_ORACLE" "$@") > "$go_log" 2>&1
  go_exit=$?
  (cd "$workdir" && "$RUST_BIN" "$@") > "$rust_log" 2>&1
  rust_exit=$?
  diff_logs "$label" "$go_log" "$rust_log" "$go_exit" "$rust_exit"
}

# --- Scenario A: -P platform image, env/outputs/if/continue-on-error/needs ---
run_pair scenario-a "$SCRIPT_DIR/scenario-a" push \
  -P "ubuntu-latest=$IMAGE" --pull=false \
  --secret MY_SECRET=supersecret-synthetic

# --- Scenario B: container job + service container network alias ---
podman create --name act-s10-svcimg "$IMAGE" sleep 120 >/dev/null
podman commit --change 'CMD ["sleep","120"]' act-s10-svcimg "$SERVICE_IMAGE" >/dev/null 2>&1
podman rm act-s10-svcimg >/dev/null
run_pair scenario-b "$SCRIPT_DIR/scenario-b" push \
  -P "ubuntu-latest=$IMAGE" --pull=false

# --- Scenario C: default named-volume workspace vs --bind ---
rm -f "$WORK_CREATED"
run_pair scenario-c-default "$SCRIPT_DIR/scenario-c" push \
  -P "ubuntu-latest=$IMAGE" --pull=false
if [ -e "$WORK_CREATED" ]; then
  echo "FAIL scenario-c-default: created.txt leaked to host without --bind"
  exit 1
fi

rm -f "$WORK_CREATED"
run_pair scenario-c-bind "$SCRIPT_DIR/scenario-c" push \
  -P "ubuntu-latest=$IMAGE" --pull=false --bind
if [ ! -f "$WORK_CREATED" ] || [ "$(cat "$WORK_CREATED")" != "copied" ]; then
  echo "FAIL scenario-c-bind: created.txt missing or wrong on host"
  exit 1
fi
rm -f "$WORK_CREATED"

# --- Scenario D: bridge network job reaches service container via alias ---
podman create --name act-s10-svcimg "$IMAGE" sleep 120 >/dev/null
podman commit --change 'CMD ["sh","-c","mkdir -p /srv && printf bridge-alive > /srv/index.html && exec busybox httpd -f -p 8080 -h /srv"]' act-s10-svcimg "$HTTPD_SERVICE_IMAGE" >/dev/null 2>&1
podman rm act-s10-svcimg >/dev/null
run_pair scenario-d "$SCRIPT_DIR/scenario-d" push \
  -P "ubuntu-latest=$IMAGE" --pull=false --network bridge

# --- Residual resource check ---
leftovers=""
for kind in ps network volume; do
  case "$kind" in
    ps) items=$(podman ps -a --format '{{.Names}}' | grep -E '^act-' || true) ;;
    network) items=$(podman network ls --format '{{.Name}}' | grep -E '^act-' || true) ;;
    volume) items=$(podman volume ls --format '{{.Name}}' | grep -E '^act-' | grep -v '^act-toolcache$' || true) ;;
  esac
  if [ -n "$items" ]; then
    leftovers="$leftovers
$kind: $items"
  fi
done
if [ -n "$leftovers" ]; then
  echo "FAIL residual resources:$leftovers"
  exit 1
fi
echo "PASS cleanup: no act-* containers/networks/unshared volumes left"
