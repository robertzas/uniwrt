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

# apk-tools 3.0.9 (Alpine 3.23), which builds the apk and signs the feed's apk index.
# shellcheck disable=SC2034 # used by the scripts that source this manifest
ALPINE_IMAGE='alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2'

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
