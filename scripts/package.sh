#!/usr/bin/env bash
# Builds the controller's OpenWrt packages (D-164; BUILD.md, OpenWrt packages). For each CPU
# family, an ipk for OpenWrt 24.10 (opkg) and an apk for 25.12 and later (apk-tools 3). The binary
# is static, so both are architecture-independent ("all", "noarch"): the feed's per-family
# directory picks the CPU, and the install check (packaging/openwrt/scripts/preinst) refuses
# another. apk-tools 3 in a pinned Alpine container makes the apk, since OpenWrt's apk can't.
# Usage: scripts/package.sh VERSION BIN_DIR OUT_DIR [family…]
#   VERSION: X.Y.Z, or a development version (0.0.0-dev.<run>+<sha>, which becomes 0.0.0_git<run>)
#   BIN_DIR: uniwrt-arm64, uniwrt-armv7 and uniwrt-amd64 (CI's bin-* artifacts, `just cross`'s dist/)
#   OUT_DIR/<family>/ receives uniwrt_<version>_all.ipk and uniwrt-<version>.apk
#   families: aarch64, armv7, x86_64 (all three by default)
set -euo pipefail
cd "$(dirname "$0")/.."
# The pinned Alpine image (apk-tools 3.0.12, Alpine 3.25) and the OpenWrt images.
# shellcheck source=scripts/pins.sh
source "$(dirname "${BASH_SOURCE[0]}")/pins.sh"
LICENSE='MIT OR Apache-2.0'
URL=https://github.com/robertzas/uniwrt
DESCRIPTION='uniwrt, a controller for OpenWrt mesh networks, running on the gateway'

die() {
  echo "package.sh: $*" >&2
  exit 1
}

# The package version: a release's own, a development build's as a _git suffix (apk's syntax).
pkg_version() {
  if [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "$1"
  elif [[ $1 =~ ^([0-9]+\.[0-9]+\.[0-9]+)-dev(\.([0-9]+))?([+].*)?$ ]]; then
    echo "${BASH_REMATCH[1]}_git${BASH_REMATCH[3]:-0}"
  else
    die "not a version: $1"
  fi
}

# The binary each family installs.
bin_name() {
  case $1 in
  aarch64) echo uniwrt-arm64 ;;
  armv7) echo uniwrt-armv7 ;;
  x86_64) echo uniwrt-amd64 ;;
  *) die "unknown family: $1 (aarch64, armv7, x86_64)" ;;
  esac
}

# A reproducible tar.gz of DIR's contents (or of the members named after it, in that order).
tgz() {
  local dir=$1
  shift
  local members=("$@")
  if ((${#members[@]} == 0)); then members=(.); fi
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$EPOCH" \
    -C "$dir" -cf - "${members[@]}" | gzip -9n
}

# FAMILY STAGE: the files both formats install, under STAGE/root.
stage_files() {
  local family=$1 stage=$2 src=packaging/openwrt
  local root=$stage/root
  install -D -m 0755 "$BIN_DIR/$(bin_name "$family")" "$root/usr/bin/uniwrt"
  install -D -m 0755 "$src/files/etc/init.d/uniwrt" "$root/etc/init.d/uniwrt"
  install -D -m 0644 "$src/files/etc/config/uniwrt" "$root/etc/config/uniwrt"
  install -D -m 0644 "$src/files/lib/upgrade/keep.d/uniwrt" "$root/lib/upgrade/keep.d/uniwrt"
  mkdir -p "$stage/scripts"
  sed "s/@FAMILY@/$family/" "$src/scripts/preinst" >"$stage/scripts/preinst"
  cp "$src/scripts/postinst" "$src/scripts/prerm" "$stage/scripts/"
  # apk's upgrade hooks: pre-upgrade runs the install check (which aborts apk on a refusal),
  # post-upgrade the postinst, told it is an upgrade (OpenWrt's own packages do the same).
  { echo '#!/bin/sh' && echo 'export PKG_UPGRADE=1' && tail -n +2 "$src/scripts/postinst"; } \
    >"$stage/scripts/post-upgrade"
  chmod 0755 "$stage/scripts/"*
  [[ $(grep -c @FAMILY@ "$stage/scripts/preinst") == 0 ]] || die "preinst kept its placeholder"
}

# FAMILY STAGE OUT: the ipk, as OpenWrt's ipkg-build makes it (a tar.gz of debian-binary,
# data.tar.gz and control.tar.gz).
build_ipk() {
  local family=$1 stage=$2 out=$3
  local ipk=$stage/ipk control=$stage/ipk/control
  mkdir -p "$control"
  local size
  size=$(du -sb "$stage/root" | cut -f1)
  cat >"$control/control" <<EOF
Package: uniwrt
Version: $VERSION
Source: $URL
SourceName: uniwrt
License: $LICENSE
Section: net
URL: $URL
Architecture: all
Installed-Size: $size
Description: $DESCRIPTION ($family).
EOF
  echo /etc/config/uniwrt >"$control/conffiles"
  cp "$stage/scripts/preinst" "$stage/scripts/postinst" "$stage/scripts/prerm" "$control/"
  printf '2.0\n' >"$ipk/debian-binary"
  tgz "$stage/root" >"$ipk/data.tar.gz"
  tgz "$control" >"$ipk/control.tar.gz"
  tgz "$ipk" ./debian-binary ./data.tar.gz ./control.tar.gz >"$out/uniwrt_${VERSION}_all.ipk"
}

# FAMILY STAGE OUT: the apk. OpenWrt's packages carry their file list and conffiles in
# /lib/apk/packages, which its sysupgrade and default_postinst/default_prerm read.
build_apk() {
  local family=$1 stage=$2 out=$3
  local root=$stage/apk-root
  cp -a "$stage/root" "$root"
  local meta=$root/lib/apk/packages
  mkdir -p "$meta"
  echo /etc/config/uniwrt >"$meta/uniwrt.conffiles"
  echo "/etc/config/uniwrt $(sha256sum "$root/etc/config/uniwrt" | cut -d' ' -f1)" \
    >"$meta/uniwrt.conffiles_static"
  touch "$meta/uniwrt.list"
  (cd "$root" && find . ! -type d | sed 's|^\.||' | sort) >"$meta/uniwrt.list"
  find "$root" -exec touch -h -d "@$EPOCH" {} +
  docker run --rm --network none -e VERSION="$VERSION" -e FAMILY="$family" \
    -e DESCRIPTION="$DESCRIPTION" -e LICENSE="$LICENSE" -e URL="$URL" -e OWNER="$(id -u):$(id -g)" \
    -v "$stage:/stage:ro" -v "$out:/out" "$ALPINE_IMAGE" /bin/sh -euc '
      cp -a /stage/apk-root /tmp/root
      chown -R 0:0 /tmp/root
      apk mkpkg \
        --info "name:uniwrt" --info "version:$VERSION" --info "arch:noarch" \
        --info "description:$DESCRIPTION ($FAMILY)." --info "license:$LICENSE" \
        --info "url:$URL" --info "origin:uniwrt" \
        --script "pre-install:/stage/scripts/preinst" \
        --script "pre-upgrade:/stage/scripts/preinst" \
        --script "post-install:/stage/scripts/postinst" \
        --script "post-upgrade:/stage/scripts/post-upgrade" \
        --script "pre-deinstall:/stage/scripts/prerm" \
        --files /tmp/root --output "/out/uniwrt-$VERSION.apk"
      chown "$OWNER" "/out/uniwrt-$VERSION.apk"'
}

# Sourced by scripts/package.test.sh for its functions.
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0

(($# >= 3)) || die "usage: scripts/package.sh VERSION BIN_DIR OUT_DIR [family…]"
VERSION=$(pkg_version "$1")
BIN_DIR=$(realpath "$2")
OUT_DIR=$3
shift 3
families=("$@")
if ((${#families[@]} == 0)); then families=(aarch64 armv7 x86_64); fi
EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for family in "${families[@]}"; do
  [[ -f $BIN_DIR/$(bin_name "$family") ]] || die "$BIN_DIR/$(bin_name "$family") is missing"
  out=$OUT_DIR/$family
  mkdir -p "$out"
  out=$(realpath "$out")
  stage=$work/$family
  stage_files "$family" "$stage"
  build_ipk "$family" "$stage" "$out"
  build_apk "$family" "$stage" "$out"
  echo "$family: $out/uniwrt_${VERSION}_all.ipk $out/uniwrt-$VERSION.apk"
done
