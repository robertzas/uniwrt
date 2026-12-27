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

# Tool versions: every pin in CI (ci.yml and fuzz.yml) agrees with `just setup`, the installer
# scripts and scripts/cross.sh. All occurrences are checked, not just the first.
workflows=(.github/workflows/ci.yml .github/workflows/fuzz.yml)
just_tools=$(grep -m1 'cargo install --locked' justfile)
for tool in cargo-nextest cargo-deny cargo-insta zizmor cargo-fuzz; do
  just_ver=$(sed -n "s/.*${tool}@\([0-9.]*\).*/\1/p" <<<"$just_tools")
  [[ -n $just_ver ]] || fail "justfile setup doesn't pin $tool"
  if [[ $tool == cargo-insta ]]; then continue; fi
  found=0
  for wf in "${workflows[@]}"; do
    while read -r ver; do
      [[ -n $ver ]] || continue
      found=1
      expect "$wf $tool" "$just_ver" "$ver"
    done < <(grep -oE "${tool}@[0-9][0-9A-Za-z._-]*" "$wf" | cut -d@ -f2- || true)
  done
  ((found)) || fail "no $tool pin in the workflows"
done
script_osv=$(sed -n 's/^version=\([0-9.]*\)$/\1/p' scripts/osv-scanner.sh | head -n 1)
[[ -n $script_osv ]] || fail "scripts/osv-scanner.sh doesn't pin a version"
found=0
for wf in "${workflows[@]}"; do
  while read -r ver; do
    [[ -n $ver ]] || continue
    found=1
    expect "$wf osv-scanner" "$script_osv" "$ver"
  done < <(grep -oE 'osv-scanner@[0-9][0-9A-Za-z._-]*' "$wf" | cut -d@ -f2- || true)
done
((found)) || fail "no osv-scanner pin in the workflows"

# cross.sh's container pins match CI too: cargo-zigbuild by the image tag, cargo-auditable by the
# version it installs in the container.
zigbuild_version=$(sed -n 's/^zigbuild_version=\([0-9.]*\)$/\1/p' scripts/cross.sh | head -n 1)
cargo_auditable_version=$(sed -n 's/^cargo_auditable_version=\([0-9.]*\)$/\1/p' scripts/cross.sh | head -n 1)
[[ -n $zigbuild_version ]] || fail "scripts/cross.sh doesn't pin zigbuild_version"
[[ -n $cargo_auditable_version ]] || fail "scripts/cross.sh doesn't pin cargo_auditable_version"
grep -qF "cargo-zigbuild:\${zigbuild_version}@sha256:" scripts/cross.sh ||
  fail "scripts/cross.sh's image tag doesn't use cargo-zigbuild:\${zigbuild_version}@"
for pair in "cargo-zigbuild $zigbuild_version" "cargo-auditable $cargo_auditable_version"; do
  read -r tool expected_ver <<<"$pair"
  found=0
  for wf in "${workflows[@]}"; do
    while read -r ver; do
      [[ -n $ver ]] || continue
      found=1
      expect "$wf $tool vs scripts/cross.sh" "$expected_ver" "$ver"
    done < <(grep -oE "${tool}@[0-9][0-9A-Za-z._-]*" "$wf" | cut -d@ -f2- || true)
  done
  ((found)) || fail "no $tool pin in the workflows"
done

ci_zig=$(sed -n 's/^  ZIG_VERSION: "\([0-9.]*\)"/\1/p' .github/workflows/ci.yml | head -n 1)
script_zig=$(sed -n 's/^zig_version=\([0-9.]*\)$/\1/p' scripts/cross.sh | head -n 1)
expect "CI vs scripts/cross.sh zig" "$ci_zig" "$script_zig"
literal=$(grep -nE "^[[:space:]]+version:[[:space:]]*['\"]?[0-9]" .github/workflows/ci.yml || true)
[[ -z $literal ]] || fail "ci.yml has a literal version pin (use env.ZIG_VERSION): $literal"
# shellcheck disable=SC2016 # matching the workflow's expression literally
grep -qF 'version: ${{ env.ZIG_VERSION }}' .github/workflows/ci.yml ||
  fail "ci.yml's setup-zig doesn't use env.ZIG_VERSION"

# BUN_VERSION is pinned once in ci.yml's env and every setup-bun step uses it.
bun_ver=$(sed -n 's/^  BUN_VERSION: "\([0-9.]*\)"/\1/p' .github/workflows/ci.yml)
[[ -n $bun_ver ]] || fail "ci.yml doesn't pin BUN_VERSION"
[[ $(grep -c '^  BUN_VERSION:' .github/workflows/ci.yml) == 1 ]] ||
  fail "ci.yml defines BUN_VERSION more than once"
for wf in "${workflows[@]}"; do
  while IFS= read -r line; do
    line=${line#*bun-version:}
    line=${line%%#*}
    line=$(echo "$line" | tr -d ' ')
    # shellcheck disable=SC2016 # matching the workflow's expression literally
    [[ -z $line || $line == '${{env.BUN_VERSION}}' ]] ||
      fail "$wf has a literal bun-version pin: $line"
  done < <(grep -n 'bun-version:' "$wf" || true)
  if grep -q 'oven-sh/setup-bun@' "$wf"; then
    grep -q '^  BUN_VERSION:' "$wf" || fail "$wf uses setup-bun without env BUN_VERSION"
  fi
done
for script in shellcheck.sh osv-scanner.sh syft.sh; do
  grep -q '^version=' "scripts/$script" || fail "scripts/$script doesn't pin a version"
done
grep -q 'scripts/shellcheck.sh' justfile || fail "justfile setup doesn't call scripts/shellcheck.sh"
grep -q 'scripts/osv-scanner.sh' justfile || fail "justfile setup doesn't call scripts/osv-scanner.sh"
for f in scripts/cc-mold node-agent/txn/uniwrt-hotplug packaging/openwrt/files/etc/init.d/uniwrt; do
  grep -qF "$f" scripts/check.sh || fail "scripts/check.sh's shellcheck misses $f"
  grep -qF "$f" .github/workflows/ci.yml || fail "ci.yml's shellcheck misses $f"
done

if ((fails)); then exit 1; fi
echo "pins.test.sh: ok"
