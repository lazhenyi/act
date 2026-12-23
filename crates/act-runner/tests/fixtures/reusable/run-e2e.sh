#!/bin/sh
# E2E differential runner for S12 reusable workflows, local repository cache,
# and log sanitization (WSL).
#
# Runs each scenario with both the Go oracle and the Rust binary, normalizes
# only ANSI-free durations and Go-only git warnings (keeping line order), and
# diffs the normalized logs. Usage:
#   sh crates/act-runner/tests/fixtures/reusable/run-e2e.sh [scenario...]
# Scenarios: local remote nested fail skip action-override bare local-container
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

cleanup() {
  rm -rf "$TMP"
  for vol in $(podman volume ls --format '{{.Name}}' 2>/dev/null | grep -E '^act-' | grep -v '^act-toolcache$' || true); do
    podman volume rm "$vol" >/dev/null 2>&1 || true
  done
}
trap cleanup EXIT

normalize() {
  sed -E -e 's/\x1b\[[0-9;]*m//g' \
    -e 's/\[[0-9][^]]*(ns|ms|s|m|h)[^]]*\]/[TIME]/g' \
    -e 's/\.cache-(go|rust)/.cache/g' "$1" \
    | grep -Ev '^time="|not located inside a git repository|unable to get git ref|unable to get git revision'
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

setup_bare_remote() {
  bare_root="$TMP/bare-server"
  work="$TMP/bare-source"
  caller="$TMP/bare-caller"
  mkdir -p "$bare_root/org" "$work/.github/workflows" "$caller/.github/workflows"
  cat > "$work/.github/workflows/called.yml" <<'EOF'
name: bare-called
defaults:
  run:
    shell: sh
on:
  workflow_call:
    inputs:
      who:
        required: true
        type: string
    outputs:
      result:
        value: ${{ jobs.job.outputs.value }}
jobs:
  job:
    runs-on: ubuntu-latest
    outputs:
      value: ${{ inputs.who }}-bare
    steps:
      - if: false
        run: echo skip
EOF
  (
    cd "$work" &&
      git init -q &&
      git config user.email test@example.com &&
      git config user.name Test &&
      git add . &&
      git commit -qm init &&
      git branch -M main &&
      git init -q --bare "$bare_root/org/repo" &&
      git remote add origin "$bare_root/org/repo" &&
      git push -q origin main
  ) || exit 1
  cat > "$caller/.github/workflows/caller.yml" <<'EOF'
name: bare-caller
on: push
defaults:
  run:
    shell: sh
jobs:
  call:
    uses: org/repo/.github/workflows/called.yml@main
    with:
      who: from-bare
  check:
    needs: call
    runs-on: ubuntu-latest
    steps:
      - run: echo "bare output=${{ needs.call.outputs.result }}"
EOF
  printf 'file://%s' "$bare_root"
}

SCENARIOS="${*:-local remote nested fail skip action-override bare}"
for scenario in $SCENARIOS; do
  case "$scenario" in
    local)
      run_pair reusable-local "$SCRIPT_DIR/scenario-local" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1
      ;;
    remote)
      run_pair reusable-remote "$SCRIPT_DIR/scenario-remote/caller" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller-remote.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1 \
        --local-repository "org/repo@main=$SCRIPT_DIR/scenario-remote/source"
      ;;
    nested)
      run_pair reusable-nested "$SCRIPT_DIR/scenario-nested" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller-nested.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1
      ;;
    fail)
      run_pair reusable-fail "$SCRIPT_DIR/scenario-fail" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller-fail.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1
      ;;
    skip)
      run_pair reusable-skip "$SCRIPT_DIR/scenario-skip" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller-skip.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1
      ;;
    action-override)
      run_pair local-repository-action "$SCRIPT_DIR/scenario-action-override" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/ci.yml --concurrent-jobs 1 \
        --local-repository "org/action-repo@main=$SCRIPT_DIR/scenario-action-override/action-source"
      ;;
    bare)
      server_url=$(setup_bare_remote)
      run_pair reusable-bare "$TMP/bare-caller" push \
        -P ubuntu-latest=-self-hosted \
        -W .github/workflows/caller.yml --concurrent-jobs 1 \
        --use-new-action-cache --env "GITHUB_SERVER_URL=$server_url"
      ;;
    local-container)
      run_pair reusable-local-container "$SCRIPT_DIR/scenario-local" push \
        -P "ubuntu-latest=$IMAGE" --pull=false --bind \
        -W .github/workflows/caller.yml \
        -s SOURCE_TOKEN=alpha123 --concurrent-jobs 1
      ;;
    *)
      echo "unknown scenario: $scenario" >&2
      exit 2
      ;;
  esac
done
