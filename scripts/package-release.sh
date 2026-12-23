#!/usr/bin/env bash
# Packages a release `act` binary for a Unix platform and verifies its surface.
#
# Usage:
#   bash scripts/package-release.sh --binary <path> --version 0.2.91 \
#     --os linux|macos --arch x86_64|aarch64 [--out-dir dist]
set -euo pipefail

BINARY=""
VERSION=""
OS=""
ARCH=""
OUT_DIR="dist"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) BINARY="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --os) OS="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    *)
      echo "unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [ -z "$BINARY" ] || [ -z "$VERSION" ] || [ -z "$OS" ] || [ -z "$ARCH" ]; then
  echo "usage: package-release.sh --binary <path> --version <version> --os <os> --arch <arch> [--out-dir <dir>]" >&2
  exit 2
fi
if [ ! -f "$BINARY" ]; then
  echo "FAIL: binary not found: $BINARY" >&2
  exit 1
fi
if [ "$OS" != "linux" ] && [ "$OS" != "macos" ]; then
  echo "FAIL: --os must be linux or macos" >&2
  exit 1
fi

version_out="$("$BINARY" --version)"
if [ "$version_out" != "act version $VERSION" ]; then
  echo "FAIL: --version output '$version_out' does not match 'act version $VERSION'" >&2
  exit 1
fi
"$BINARY" --help > /dev/null
"$BINARY" --list-options | grep -q '"name"'

mkdir -p "$OUT_DIR"
STAGE_ROOT="$(mktemp -d)"
trap 'rm -rf "$STAGE_ROOT"' EXIT
STAGE_DIR="$STAGE_ROOT/act-$VERSION-$OS-$ARCH"
mkdir -p "$STAGE_DIR"
cp "$BINARY" "$STAGE_DIR/act"
chmod +x "$STAGE_DIR/act"
ARCHIVE="act-$VERSION-$OS-$ARCH.tar.gz"
tar -C "$STAGE_ROOT" -czf "$OUT_DIR/$ARCHIVE" "act-$VERSION-$OS-$ARCH"

if command -v sha256sum > /dev/null 2>&1; then
  (cd "$OUT_DIR" && sha256sum "$ARCHIVE" > "$ARCHIVE.sha256")
else
  (cd "$OUT_DIR" && shasum -a 256 "$ARCHIVE" > "$ARCHIVE.sha256")
fi
cat "$OUT_DIR/$ARCHIVE.sha256"
echo "PASS package $ARCHIVE (version=$VERSION, binary=$version_out)"
