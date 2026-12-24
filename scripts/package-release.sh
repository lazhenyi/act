#!/usr/bin/env bash
# Packages a release `act` binary for a Unix platform and verifies its surface.
#
# Usage:
#   bash scripts/package-release.sh --binary <path> --version 0.3.0 \
#     --os linux|macos --arch x86_64|aarch64 [--out-dir dist] \
#     [--extra-binary act-scheduler=<path>]... [--extra-binary act-worker=<path>]...
#
# On Linux this also builds .deb, .rpm, and .pkg.tar.zst packages; those need
# dpkg-deb, rpmbuild, zstd, and bsdtar installed.
set -euo pipefail

BINARY=""
VERSION=""
OS=""
ARCH=""
OUT_DIR="dist"
EXTRA_BINARIES=()

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) BINARY="$2"; shift 2 ;;
    --extra-binary) EXTRA_BINARIES+=("$2"); shift 2 ;;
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

for spec in "${EXTRA_BINARIES[@]}"; do
  name="${spec%%=*}"
  path="${spec#*=}"
  if [ -z "$name" ] || [ "$name" = "$spec" ] || [ -z "$path" ]; then
    echo "FAIL: --extra-binary expects NAME=PATH, got '$spec'" >&2
    exit 2
  fi
  case "$name" in
    */*|*\\*|..*|act|act.exe)
      echo "FAIL: invalid extra binary name '$name'" >&2
      exit 2
      ;;
  esac
  if [ ! -f "$path" ]; then
    echo "FAIL: extra binary not found: $path" >&2
    exit 1
  fi
done

version_out="$("$BINARY" --version)"
if [ "$version_out" != "act version $VERSION" ]; then
  echo "FAIL: --version output '$version_out' does not match 'act version $VERSION'" >&2
  exit 1
fi
"$BINARY" --help > /dev/null
"$BINARY" --list-options | grep -q '"name"'

for spec in "${EXTRA_BINARIES[@]}"; do
  name="${spec%%=*}"
  path="${spec#*=}"
  extra_version="$("$path" --version)"
  if [ "$extra_version" != "$name $VERSION" ]; then
    echo "FAIL: $name --version output '$extra_version' does not match '$name $VERSION'" >&2
    exit 1
  fi
  "$path" --help > /dev/null
done

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
LICENSE_FILE="$REPO_ROOT/LICENSE"
BINARY_ABS="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"
RESOLVED_EXTRA_BINARIES=()
for spec in "${EXTRA_BINARIES[@]}"; do
  name="${spec%%=*}"
  path="${spec#*=}"
  abs_path="$(cd "$(dirname "$path")" && pwd)/$(basename "$path")"
  RESOLVED_EXTRA_BINARIES+=("$name=$abs_path")
done
EXTRA_BINARIES=("${RESOLVED_EXTRA_BINARIES[@]}")
MAINTAINER="ZhenYi <434836402@qq.com>"
PACKAGE_URL="https://github.com/lazhenyi/act"

mkdir -p "$OUT_DIR"
OUT_DIR_ABS="$(cd "$OUT_DIR" && pwd)"
STAGE_ROOT="$(mktemp -d)"
trap 'rm -rf "$STAGE_ROOT"' EXIT

write_checksum() {
  local file="$1"
  if command -v sha256sum > /dev/null 2>&1; then
    (cd "$OUT_DIR_ABS" && sha256sum "$file" > "$file.sha256")
  else
    (cd "$OUT_DIR_ABS" && shasum -a 256 "$file" > "$file.sha256")
  fi
  cat "$OUT_DIR_ABS/$file.sha256"
}

STAGE_DIR="$STAGE_ROOT/act-$VERSION-$OS-$ARCH"
mkdir -p "$STAGE_DIR"
cp "$BINARY" "$STAGE_DIR/act"
chmod +x "$STAGE_DIR/act"
for spec in "${EXTRA_BINARIES[@]}"; do
  name="${spec%%=*}"
  path="${spec#*=}"
  cp "$path" "$STAGE_DIR/$name"
  chmod +x "$STAGE_DIR/$name"
done
ARCHIVE="act-$VERSION-$OS-$ARCH.tar.gz"
tar -C "$STAGE_ROOT" -czf "$OUT_DIR_ABS/$ARCHIVE" "act-$VERSION-$OS-$ARCH"
write_checksum "$ARCHIVE"

if [ "$OS" = "linux" ]; then
  case "$ARCH" in
    x86_64) DEB_ARCH=amd64; RPM_ARCH=x86_64 ;;
    aarch64) DEB_ARCH=arm64; RPM_ARCH=aarch64 ;;
    *)
      echo "FAIL: unsupported Linux architecture: $ARCH" >&2
      exit 1
      ;;
  esac
  for tool in dpkg-deb rpmbuild zstd bsdtar; do
    if ! command -v "$tool" > /dev/null 2>&1; then
      echo "FAIL: required packaging tool '$tool' is not installed" >&2
      exit 1
    fi
  done
  if [ ! -f "$LICENSE_FILE" ]; then
    echo "FAIL: license file not found: $LICENSE_FILE" >&2
    exit 1
  fi

  # Debian package
  DEB_ROOT="$STAGE_ROOT/deb"
  mkdir -p "$DEB_ROOT/DEBIAN" "$DEB_ROOT/usr/bin" "$DEB_ROOT/usr/share/doc/act"
  install -m 0755 "$BINARY_ABS" "$DEB_ROOT/usr/bin/act"
  for spec in "${EXTRA_BINARIES[@]}"; do
    name="${spec%%=*}"
    path="${spec#*=}"
    install -m 0755 "$path" "$DEB_ROOT/usr/bin/$name"
  done
  install -m 0644 "$LICENSE_FILE" "$DEB_ROOT/usr/share/doc/act/LICENSE"
  cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: act
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Maintainer: $MAINTAINER
Description: Local GitHub Actions runner
 Local GitHub Actions workflow runner implemented in Rust.
EOF
  DEB_NAME="act_${VERSION}_${DEB_ARCH}.deb"
  dpkg-deb --build --root-owner-group "$DEB_ROOT" "$OUT_DIR_ABS/$DEB_NAME" > /dev/null
  write_checksum "$DEB_NAME"

  # RPM package
  RPM_TOP="$STAGE_ROOT/rpm"
  mkdir -p "$RPM_TOP/BUILD" "$RPM_TOP/BUILDROOT" "$RPM_TOP/RPMS" "$RPM_TOP/SOURCES" "$RPM_TOP/SPECS" "$RPM_TOP/SRPMS"
  cat > "$RPM_TOP/SPECS/act.spec" <<EOF
Name: act
Version: $VERSION
Release: 1
Summary: Local GitHub Actions runner
License: MITNC-1.0
URL: $PACKAGE_URL
BuildArch: $RPM_ARCH
AutoReqProv: no

%description
Local GitHub Actions workflow runner implemented in Rust.

%prep

%build

%install
mkdir -p "%{buildroot}/usr/bin" "%{buildroot}/usr/share/licenses/act"
install -m 0755 "$BINARY_ABS" "%{buildroot}/usr/bin/act"
EOF
  for spec in "${EXTRA_BINARIES[@]}"; do
    name="${spec%%=*}"
    path="${spec#*=}"
    cat >> "$RPM_TOP/SPECS/act.spec" <<EOF
install -m 0755 "$path" "%{buildroot}/usr/bin/$name"
EOF
  done
  cat >> "$RPM_TOP/SPECS/act.spec" <<EOF
install -m 0644 "$LICENSE_FILE" "%{buildroot}/usr/share/licenses/act/LICENSE"

%files
/usr/bin/act
EOF
  for spec in "${EXTRA_BINARIES[@]}"; do
    name="${spec%%=*}"
    cat >> "$RPM_TOP/SPECS/act.spec" <<EOF
/usr/bin/$name
EOF
  done
  cat >> "$RPM_TOP/SPECS/act.spec" <<EOF
/usr/share/licenses/act/LICENSE
EOF
  rpmbuild -bb --define "_topdir $RPM_TOP" --define "__os_install_post %{nil}" "$RPM_TOP/SPECS/act.spec" > /dev/null
  RPM_NAME="act-$VERSION-1.$RPM_ARCH.rpm"
  cp "$RPM_TOP/RPMS/$RPM_ARCH/act-$VERSION-1.$RPM_ARCH.rpm" "$OUT_DIR_ABS/$RPM_NAME"
  write_checksum "$RPM_NAME"

  # Arch Linux package
  PKG_ROOT="$STAGE_ROOT/arch"
  mkdir -p "$PKG_ROOT/usr/bin" "$PKG_ROOT/usr/share/licenses/act"
  install -m 0755 "$BINARY_ABS" "$PKG_ROOT/usr/bin/act"
  for spec in "${EXTRA_BINARIES[@]}"; do
    name="${spec%%=*}"
    path="${spec#*=}"
    install -m 0755 "$path" "$PKG_ROOT/usr/bin/$name"
  done
  install -m 0644 "$LICENSE_FILE" "$PKG_ROOT/usr/share/licenses/act/LICENSE"
  PKG_SIZE="$(du -sb "$PKG_ROOT" | cut -f1)"
  PKG_DATE="${SOURCE_DATE_EPOCH:-$(date +%s)}"
  cat > "$PKG_ROOT/.PKGINFO" <<EOF
pkgname = act
pkgbase = act
pkgver = $VERSION-1
pkgdesc = Local GitHub Actions runner
url = $PACKAGE_URL
builddate = $PKG_DATE
packager = $MAINTAINER
size = $PKG_SIZE
arch = $ARCH
license = MITNC-1.0
EOF
  (cd "$PKG_ROOT" && bsdtar -czf .MTREE --format=mtree --options='!all,use-set,type,uid,gid,mode,time,size,md5,sha256,link' .PKGINFO usr)
  PKG_NAME="act-$VERSION-1-$ARCH.pkg.tar.zst"
  (cd "$PKG_ROOT" && bsdtar --uid 0 --gid 0 --uname root --gname root -cf - .PKGINFO .MTREE usr | zstd -q -T0 -o "$OUT_DIR_ABS/$PKG_NAME" -)
  write_checksum "$PKG_NAME"
fi

extra_summary=""
for spec in "${EXTRA_BINARIES[@]}"; do
  extra_summary="$extra_summary ${spec%%=*}"
done
echo "PASS package $ARCHIVE (version=$VERSION, binary=$version_out, extra=${extra_summary# })"
