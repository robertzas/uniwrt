#!/usr/bin/env bash
# The pinned images and release matrix of the test environment (TESTING.md; BUILD.md, Hygiene).
# Bump them deliberately and together; scripts/pins.test.sh checks the digests, CI's system
# matrix and the tool versions against this file.

# The OpenWrt rootfs images of the test matrix, by release. scripts/test-system.sh and CI's
# `system` job use the releases; the other test scripts use the images.
OPENWRT_RELEASES=(24.10.8 25.12.6)
declare -A OPENWRT_IMAGES=(
  [24.10.8]='openwrt/rootfs:x86-64-24.10.8@sha256:9972a4b4747cd136abd597475d7b88c51a49fd849d0d53f069a2f4bf446061b9'
  [25.12.6]='openwrt/rootfs:x86-64-25.12.6@sha256:14401c04218c2e0da0448f099710ada2460636a92395f353351cc616cf3f67af'
)

# The kernel each pinned release ships, for sanitizing captures (scripts/wifi-lab.sh).
# shellcheck disable=SC2034 # used by the scripts that source this manifest
declare -A OPENWRT_KERNELS=(
  [24.10.8]=6.6.110
  [25.12.6]=6.12.58
)

# apk-tools 3.0.12 (Alpine 3.25), which builds the apk and signs the feed's apk index.
# shellcheck disable=SC2034 # used by the scripts that source this manifest
ALPINE_IMAGE='alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e'

# openwrt_image RELEASE: the digest-pinned x86-64 rootfs image for an OpenWrt release.
openwrt_image() {
  local release=$1 image=${OPENWRT_IMAGES[$1]:-}
  if [[ -z $image ]]; then
    echo "pins.sh: no pinned OpenWrt image for $release (known: ${OPENWRT_RELEASES[*]})" >&2
    return 1
  fi
  printf '%s\n' "$image"
}

# image_tag REF: an image reference without its digest, as `repo:tag`.
image_tag() {
  local ref=${1%@*}
  printf '%s\n' "${ref##*:}"
}

# image_release IMAGE: the OpenWrt release in a rootfs image reference (24.10.8 or 25.12.6),
# without a digest.
image_release() {
  local tag
  tag=$(image_tag "$1")
  printf '%s\n' "${tag##*-}"
}

# The newest pinned release's image, for privileged host helper containers (test-system.sh and
# wifi-lab.sh). Derive it from the release matrix so bumping a release updates it everywhere.
# shellcheck disable=SC2034 # used by the scripts that source this manifest
OPENWRT_HELPER_IMAGE=$(openwrt_image "$(printf '%s\n' "${OPENWRT_RELEASES[@]}" | sort -V | tail -n 1)")

# The 24.10 release's image, carrying the usign that signs the ipk feed (feed.sh).
openwrt_usign_image() {
  local release
  for release in "${OPENWRT_RELEASES[@]}"; do
    if [[ $release == 24.10.* ]]; then
      openwrt_image "$release"
      return 0
    fi
  done
  echo "pins.sh: no 24.10 release in OPENWRT_RELEASES (${OPENWRT_RELEASES[*]})" >&2
  return 1
}
# shellcheck disable=SC2034 # used by the scripts that source this manifest
OPENWRT_USIGN_IMAGE=$(openwrt_usign_image)

# The pinned version of a tool installed locally (BUILD.md, Hygiene): zizmor from `just setup`'s
# cargo install, the others from their installer scripts. Empty with an error for another tool.
_pins_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

# pinned_tool_version TOOL: the pinned version of zizmor, osv-scanner, shellcheck or syft.
pinned_tool_version() {
  case $1 in
  zizmor)
    sed -n 's/.*zizmor@\([0-9][0-9A-Za-z._-]*\).*/\1/p' "$_pins_root/justfile" | head -n 1
    ;;
  osv-scanner | shellcheck | syft)
    sed -n 's/^version=\([0-9][0-9A-Za-z._-]*\)$/\1/p' "$_pins_root/scripts/$1.sh" | head -n 1
    ;;
  *)
    echo "pins.sh: no pinned version for $1" >&2
    return 1
    ;;
  esac
}

# tool_version_matches TOOL OUTPUT: whether a tool's --version/version text names the pinned
# version (shellcheck's `version:`, osv-scanner's `osv-scanner version:`, syft's padded
# `Version:`, and zizmor's `zizmor`).
tool_version_matches() {
  local tool=$1 out=$2 want re
  want=$(pinned_tool_version "$tool") || return 1
  [[ -n $want ]] || return 1
  want=${want//./[.]}
  case $tool in
  zizmor) re="^zizmor v?$want\$" ;;
  osv-scanner) re="^osv-scanner version: v?$want\$" ;;
  syft) re="^Version:[[:space:]]+$want\$" ;;
  shellcheck) re="^version: $want\$" ;;
  *) return 1 ;;
  esac
  grep -qE "$re" <<<"$out"
}
