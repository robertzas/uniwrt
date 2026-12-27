#!/usr/bin/env bash
# Checks the test environment's pin manifest against the scripts and CI: every OpenWrt image
# and Alpine image is digest-pinned, CI's system matrix and wifi-lab's releases are in
# scripts/pins.sh, and the tool versions in CI, justfile and the installer scripts agree.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/pins.sh
source scripts/pins.sh

fails=0
fail() {
  echo "FAIL $1"
  fails=1
}
expect() {
  if [[ $3 != "$2" ]]; then
    fail "$1: expected '$2', got '$3'"
  fi
}

# Every release has a digest-pinned image whose tag names its release, and every image is in the
# release matrix.
for release in "${OPENWRT_RELEASES[@]}"; do
  image=${OPENWRT_IMAGES[$release]:-}
  if [[ -z $image ]]; then
    fail "$release has no pinned image"
    continue
  fi
  [[ $image =~ ^openwrt/rootfs:x86-64-[0-9.]+@sha256:[0-9a-f]{64}$ ]] ||
    fail "$release image isn't digest-pinned: $image"
  case $image in
  *"-$release@"*) ;;
  *) fail "$release image names another release: $image" ;;
  esac
done
for release in "${!OPENWRT_IMAGES[@]}"; do
  found=0
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "OPENWRT_IMAGES has $release, which isn't in OPENWRT_RELEASES"
done
[[ $ALPINE_IMAGE =~ @sha256:[0-9a-f]{64}$ ]] || fail "ALPINE_IMAGE isn't digest-pinned"
[[ $ALPINE_IMAGE =~ ^alpine:3\.23@ ]] || fail "ALPINE_IMAGE should be Alpine 3.23"

# No other script or workflow may name a mutable OpenWrt rootfs tag.
mutable=$(grep -rn 'openwrt/rootfs' scripts .github/workflows packaging \
  --exclude=pins.sh --exclude=pins.test.sh | grep -v '@sha256:' || true)
[[ -z $mutable ]] || fail "mutable OpenWrt image references (pin them in scripts/pins.sh):
$mutable"

# CI's system matrix covers the pinned releases.
matrix=$(sed -n 's/^[[:space:]]*release: \[\([^]]*\)\].*/\1/p' .github/workflows/ci.yml | head -n 1 | tr -d ' ')
want=$(IFS=,; echo "${OPENWRT_RELEASES[*]}")
expect "CI system matrix" "$want" "$matrix"

# wifi-lab's role releases are pinned releases.
roles=$(sed -n 's/^declare -A RELEASE=(.*/\0/p' scripts/wifi-lab.sh)
[[ -n $roles ]] || fail "scripts/wifi-lab.sh has no RELEASE matrix"
while read -r release; do
  found=0
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "wifi-lab uses unpinned release $release"
done < <(grep -o '[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*' <<<"$roles")

# Releases named directly to openwrt_image are pinned releases too.
while read -r release; do
  found=0
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "scripts name unpinned release $release"
done < <(grep -rho 'openwrt_image [0-9][0-9.]*' scripts/*.sh | awk '{print $2}' | sort -u)

# Tool versions: CI and `just setup` agree, and the installer scripts carry the same versions.
ci_setup=$(sed -n 's/.*tool: cargo-nextest@\([0-9.]*\),cargo-deny@\([0-9.]*\).*/\1 \2/p' .github/workflows/ci.yml | head -n 1)
read -r ci_nextest ci_deny <<<"$ci_setup"
just_tools=$(grep -m1 'cargo install --locked' justfile)
for tool in cargo-nextest cargo-deny cargo-insta zizmor cargo-fuzz; do
  just_ver=$(sed -n "s/.*${tool}@\([0-9.]*\).*/\1/p" <<<"$just_tools")
  [[ -n $just_ver ]] || fail "justfile setup doesn't pin $tool"
  case $tool in
  cargo-nextest) expect "CI vs justfile cargo-nextest" "$ci_nextest" "$just_ver" ;;
  cargo-deny) expect "CI vs justfile cargo-deny" "$ci_deny" "$just_ver" ;;
  zizmor)
    ci=$(sed -n 's/.*zizmor@\([0-9.]*\).*/\1/p' .github/workflows/ci.yml | head -n 1)
    expect "CI vs justfile zizmor" "$ci" "$just_ver"
    ;;
  cargo-fuzz)
    ci=$(sed -n 's/.*cargo-fuzz@\([0-9.]*\).*/\1/p' .github/workflows/ci.yml | head -n 1)
    expect "CI vs justfile cargo-fuzz" "$ci" "$just_ver"
    ;;
  esac
done
ci_osv=$(sed -n 's/.*osv-scanner@\([0-9.]*\).*/\1/p' .github/workflows/ci.yml | head -n 1)
script_osv=$(sed -n 's/^version=\([0-9.]*\)$/\1/p' scripts/osv-scanner.sh | head -n 1)
expect "CI vs scripts/osv-scanner.sh" "$ci_osv" "$script_osv"
ci_zig=$(sed -n 's/^  ZIG_VERSION: "\([0-9.]*\)"/\1/p' .github/workflows/ci.yml | head -n 1)
script_zig=$(sed -n 's/^zig_version=\([0-9.]*\)$/\1/p' scripts/cross.sh | head -n 1)
expect "CI vs scripts/cross.sh zig" "$ci_zig" "$script_zig"
for script in shellcheck.sh osv-scanner.sh syft.sh; do
  grep -q '^version=' "scripts/$script" || fail "scripts/$script doesn't pin a version"
done
grep -q 'scripts/shellcheck.sh' justfile || fail "justfile setup doesn't call scripts/shellcheck.sh"
grep -q 'scripts/osv-scanner.sh' justfile || fail "justfile setup doesn't call scripts/osv-scanner.sh"

if ((fails)); then exit 1; fi
echo "pins.test.sh: ok"
