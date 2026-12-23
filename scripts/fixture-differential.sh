#!/usr/bin/env bash
# Runs the S15 Go runner fixture differential in WSL/Linux.
#
# Usage:
#   bash scripts/fixture-differential.sh [--filter name1,name2] [--jobs N]
#
# Environment:
#   ACT_GO_ORACLE  path to .oracle/act-go-linux-amd64 (default: repo root)
#   ACT_RUST_BIN   path to the Rust act binary (default:
#                  /home/act-verify/target-action/workspace/debug/act)
#   ACT_FIXTURE_DOCKER_HOST  Podman socket (default:
#                  unix:///run/user/1001/podman/podman.sock)
set -euo pipefail
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
export ACT_GO_ORACLE="${ACT_GO_ORACLE:-$REPO_ROOT/.oracle/act-go-linux-amd64}"
export ACT_RUST_BIN="${ACT_RUST_BIN:-/home/act-verify/target-action/workspace/debug/act}"
exec python3 "$SCRIPT_DIR/fixture_differential.py" \
  --go-oracle "$ACT_GO_ORACLE" \
  --rust-bin "$ACT_RUST_BIN" \
  "$@"
