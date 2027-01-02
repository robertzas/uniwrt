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
[[ $ALPINE_IMAGE =~ ^alpine:3\.25@ ]] || fail "ALPINE_IMAGE should be Alpine 3.25"

# Every pinned release has a kernel version in the manifest, and no extra kernels.
for release in "${OPENWRT_RELEASES[@]}"; do
  kernel=${OPENWRT_KERNELS[$release]:-}
  [[ -n $kernel ]] || fail "$release has no pinned kernel in OPENWRT_KERNELS"
  [[ $kernel =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "$release kernel isn't a version: $kernel"
done
for release in "${!OPENWRT_KERNELS[@]}"; do
  found=0
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "OPENWRT_KERNELS has $release, which isn't in OPENWRT_RELEASES"
done
grep -qF "OPENWRT_KERNELS[\$release]" scripts/wifi-lab.sh ||
  fail "scripts/wifi-lab.sh doesn't use the pinned kernel map"
if grep -q 'declare -A KERNEL=' scripts/wifi-lab.sh; then
  fail "scripts/wifi-lab.sh has its own KERNEL map instead of using scripts/pins.sh"
fi

# Derived helper images are pinned by the manifest; scripts must use them rather than naming a
# release directly.
helper_release=$(printf '%s\n' "${OPENWRT_RELEASES[@]}" | sort -V | tail -n 1)
expect "OPENWRT_HELPER_IMAGE" "$(openwrt_image "$helper_release")" "$OPENWRT_HELPER_IMAGE"
usign_release=''
for release in "${OPENWRT_RELEASES[@]}"; do
  if [[ $release == 24.10.* ]]; then
    usign_release=$release
    break
  fi
done
[[ -n $usign_release ]] || fail "OPENWRT_RELEASES has no 24.10 release for the usign image"
expect "OPENWRT_USIGN_IMAGE" "$(openwrt_image "$usign_release")" "$OPENWRT_USIGN_IMAGE"
grep -qF "HELPER_IMAGE=\$OPENWRT_HELPER_IMAGE" scripts/test-system.sh ||
  fail "scripts/test-system.sh doesn't derive HELPER_IMAGE from scripts/pins.sh"
grep -qF "HELPER_IMAGE=\$OPENWRT_HELPER_IMAGE" scripts/wifi-lab.sh ||
  fail "scripts/wifi-lab.sh doesn't derive HELPER_IMAGE from scripts/pins.sh"
grep -qF "OPENWRT=\$OPENWRT_USIGN_IMAGE" scripts/feed.sh ||
  fail "scripts/feed.sh doesn't derive its usign image from scripts/pins.sh"

# No other script or workflow may name a mutable OpenWrt rootfs tag.
mutable=$(grep -rn 'openwrt/rootfs' scripts .github/workflows packaging \
  --exclude=pins.sh --exclude=pins.test.sh | grep -v '@sha256:' || true)
[[ -z $mutable ]] || fail "mutable OpenWrt image references (pin them in scripts/pins.sh):
$mutable"
# Nor may a script name an OpenWrt release directly instead of deriving it from pins.sh.
literal_release=$(grep -rnE 'openwrt_image[[:space:]]+["'\'']?[0-9]' scripts/*.sh \
  --exclude=pins.sh --exclude=pins.test.sh || true)
[[ -z $literal_release ]] || fail "scripts name a release directly (derive it from scripts/pins.sh):
$literal_release"

# CI's system matrix covers the pinned releases.
matrix=$(sed -n 's/^[[:space:]]*release: \[\([^]]*\)\].*/\1/p' .github/workflows/ci.yml | head -n 1 | tr -d ' ')
want=$(IFS=,; echo "${OPENWRT_RELEASES[*]}")
expect "CI system matrix" "$want" "$matrix"

# wifi-lab's role releases are pinned releases.
roles=$(sed -n 's/^declare -A RELEASE=(.*/\0/p' scripts/wifi-lab.sh)
[[ -n $roles ]] || fail "scripts/wifi-lab.sh has no RELEASE matrix"
role_spec=${roles#declare -A RELEASE=(}
role_spec=${role_spec%)}
declare -A wifi_release=()
for pair in $role_spec; do
  [[ $pair =~ ^\[([a-z]+)\]=([0-9]+\.[0-9]+\.[0-9]+)$ ]] ||
    fail "scripts/wifi-lab.sh has a malformed RELEASE entry: $pair"
  role=${BASH_REMATCH[1]}
  release=${BASH_REMATCH[2]}
  wifi_release[$role]=$release
  found=0
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "wifi-lab uses unpinned release $release"
done

# Fixed fixture release names agree with the manifest: a pinned-release bump must update the
# captured hwsim files, the x86-64 fixtures and the uci fixture release directories (or fail
# loudly here until they are captured again).
collect=crates/node/fixtures/collect
events=crates/node/fixtures/events
for role in a b; do
  release=${wifi_release[$role]:-}
  [[ -n $release ]] || { fail "wifi-lab has no release for role $role"; continue; }
  [[ -f $collect/hwsim-$role-$release.json ]] ||
    fail "missing wifi-lab collect fixture $collect/hwsim-$role-$release.json"
done
[[ -f $collect/hwsim-a-${wifi_release[a]:-}-neighbors.json ]] ||
  fail "missing wifi-lab neighbors fixture for a (${wifi_release[a]:-})"
[[ -f $events/hwsim-a-${wifi_release[a]:-}.jsonl ]] ||
  fail "missing wifi-lab events fixture for a (${wifi_release[a]:-})"
scan_fixture_release() {
  local file=$1 release=$2 found=0 known
  for known in "${OPENWRT_RELEASES[@]}"; do [[ $known == "$release" ]] && found=1; done
  ((found)) || fail "fixture $file names stale release $release (pinned: ${OPENWRT_RELEASES[*]})"
}
while IFS= read -r f; do
  base=${f##*/}
  if [[ $base =~ ^hwsim-[a-z]-([0-9]+\.[0-9]+\.[0-9]+) ]]; then
    scan_fixture_release "$f" "${BASH_REMATCH[1]}"
  fi
done < <(find "$collect" "$events" -type f 2>/dev/null | sort)
for release in "${OPENWRT_RELEASES[@]}"; do
  [[ -f $collect/x86-64-$release.json ]] || fail "missing fixture $collect/x86-64-$release.json"
done
while IFS= read -r f; do
  base=${f##*/}
  if [[ $base =~ ^x86-64-([0-9]+\.[0-9]+\.[0-9]+)\.json$ ]]; then
    scan_fixture_release "$f" "${BASH_REMATCH[1]}"
  fi
done < <(find "$collect" -maxdepth 1 -type f -name 'x86-64-*.json' | sort)
for release in "${OPENWRT_RELEASES[@]}"; do
  major=${release%.*}
  [[ -d crates/uci/fixtures/openwrt/$major ]] ||
    fail "missing uci fixture release directory openwrt/$major for $release"
done
while IFS= read -r d; do
  major=${d##*/}
  [[ $major =~ ^[0-9]+\.[0-9]+$ ]] || continue
  found=0
  for release in "${OPENWRT_RELEASES[@]}"; do [[ ${release%.*} == "$major" ]] && found=1; done
  ((found)) || fail "stale uci fixture release directory $d (pinned: ${OPENWRT_RELEASES[*]})"
done < <(find crates/uci/fixtures/openwrt -mindepth 1 -maxdepth 1 -type d | sort)
# Rust code's fixed fixture and include_str! names agree with the manifest too.
while IFS= read -r name; do
  [[ -n $name ]] || continue
  case $name in
  hwsim-*) release=${name#hwsim-?-} ;;
  x86-64-*) release=${name#x86-64-} ;;
  esac
  scan_fixture_release "a crates/ fixture reference ($name)" "$release"
done < <(grep -rhoE '(hwsim-[ab]-|x86-64-)[0-9]+\.[0-9]+\.[0-9]+' crates --include='*.rs' | sort -u)
while IFS= read -r name; do
  [[ -n $name ]] || continue
  major=${name#openwrt/}
  major=${major%/}
  found=0
  for release in "${OPENWRT_RELEASES[@]}"; do [[ ${release%.*} == "$major" ]] && found=1; done
  ((found)) || fail "a crates/ fixture reference names stale release $name (pinned: ${OPENWRT_RELEASES[*]})"
done < <(grep -rhoE 'openwrt/[0-9]+\.[0-9]+/' crates --include='*.rs' | sort -u)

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
for tool in zizmor osv-scanner shellcheck syft; do
  pin=$(pinned_tool_version "$tool") || fail "scripts/pins.sh has no version for $tool"
  [[ -n $pin ]] || fail "scripts/pins.sh has an empty version for $tool"
  case $tool in
  zizmor) good="zizmor $pin"; bad="zizmor 0.0.0" ;;
  osv-scanner) good="osv-scanner version: $pin"; bad="osv-scanner version: 0.0.0" ;;
  shellcheck) good="version: $pin"; bad="version: 0.0.0" ;;
  syft) good=$'Application:   syft\nVersion:       '"$pin"; bad="Version: 0.0.0" ;;
  esac
  tool_version_matches "$tool" "$good" || fail "tool_version_matches $tool rejects its pinned output: $good"
  if tool_version_matches "$tool" "$bad"; then fail "tool_version_matches $tool accepts a stale version: $bad"; fi
  if tool_version_matches "$tool" "$good 0"; then fail "tool_version_matches $tool accepts a version suffix: $good 0"; fi
  grep -q "need_version .* $tool " scripts/check.sh ||
    fail "scripts/check.sh doesn't verify $tool's pinned version"
done
found=0
for wf in "${workflows[@]}"; do
  while read -r ver; do
    [[ -n $ver ]] || continue
    found=1
    expect "$wf osv-scanner" "$script_osv" "$ver"
  done < <(grep -oE 'osv-scanner@[0-9][0-9A-Za-z._-]*' "$wf" | cut -d@ -f2- || true)
done
((found)) || fail "no osv-scanner pin in the workflows"

# The release image build pins buildx, BuildKit and the SBOM scanner: every setup-buildx step
# passes the pinned buildx and digest-pinned BuildKit image, and the build-push SBOM attestation
# names the digest-pinned scanner instead of buildx's mutable defaults.
buildx_ver=$(sed -n 's/^  BUILDX_VERSION: "\([^"]*\)"/\1/p' .github/workflows/ci.yml)
[[ $buildx_ver =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "ci.yml doesn't pin BUILDX_VERSION: $buildx_ver"
[[ $(grep -c '^  BUILDX_VERSION:' .github/workflows/ci.yml) == 1 ]] ||
  fail "ci.yml defines BUILDX_VERSION more than once"
buildkit_image=$(sed -n 's/^  BUILDKIT_IMAGE: "\([^"]*\)"/\1/p' .github/workflows/ci.yml)
[[ $buildkit_image =~ ^moby/buildkit:v[0-9]+\.[0-9]+\.[0-9]+@sha256:[0-9a-f]{64}$ ]] ||
  fail "ci.yml doesn't digest-pin BUILDKIT_IMAGE: $buildkit_image"
sbom_generator=$(sed -n 's/^  SBOM_GENERATOR: "\([^"]*\)"/\1/p' .github/workflows/ci.yml)
[[ $sbom_generator =~ ^docker/buildkit-syft-scanner:[0-9]+\.[0-9]+\.[0-9]+@sha256:[0-9a-f]{64}$ ]] ||
  fail "ci.yml doesn't digest-pin SBOM_GENERATOR: $sbom_generator"
setup_count=$(grep -c 'uses: docker/setup-buildx-action@' .github/workflows/ci.yml)
expect "setup-buildx steps" "$setup_count" \
  "$(grep -cF "version: \${{ env.BUILDX_VERSION }}" .github/workflows/ci.yml)"
expect "setup-buildx steps" "$setup_count" \
  "$(grep -cF "driver-opts: image=\${{ env.BUILDKIT_IMAGE }}" .github/workflows/ci.yml)"
expect "setup-buildx cache disabled" "$setup_count" \
  "$(grep -cF 'cache-binary: false' .github/workflows/ci.yml)"
((setup_count > 0)) || fail "ci.yml has no setup-buildx step"
push_count=$(grep -c 'uses: docker/build-push-action@' .github/workflows/ci.yml)
expect "build-push steps" "$push_count" \
  "$(grep -cF "attests: type=sbom,generator=\${{ env.SBOM_GENERATOR }}" .github/workflows/ci.yml)"
if grep -qE '^[[:space:]]+sbom:[[:space:]]*true' .github/workflows/ci.yml; then
  fail "ci.yml uses sbom: true, which pulls the mutable buildkit-syft-scanner:stable-1"
fi
mutable=$(grep -rnE 'moby/buildkit|buildkit-syft-scanner' .github/workflows \
  --exclude=ci.yml --exclude=pins.test.sh | grep -v '@sha256:' || true)
[[ -z $mutable ]] || fail "mutable buildx/BuildKit image references:
$mutable"
literal_buildkit=$(grep -nE 'moby/buildkit|buildkit-syft-scanner' .github/workflows/ci.yml |
  grep -v '@sha256:' || true)
[[ -z $literal_buildkit ]] || fail "ci.yml names a mutable buildx/BuildKit image:
$literal_buildkit"

# The QEMU binfmt helper image is pinned by version and digest too, and every setup-qemu step
# passes it (the action's default is the mutable tonistiigi/binfmt:latest) with its cache off.
binfmt_image=$(sed -n 's/^  BINFMT_IMAGE: "\([^"]*\)"/\1/p' .github/workflows/ci.yml)
[[ $binfmt_image =~ ^tonistiigi/binfmt:[a-z0-9._-]+@sha256:[0-9a-f]{64}$ ]] ||
  fail "ci.yml doesn't digest-pin BINFMT_IMAGE: $binfmt_image"
[[ $binfmt_image != *:latest@* ]] || fail "BINFMT_IMAGE must name a version tag, not latest"
[[ $(grep -c '^  BINFMT_IMAGE:' .github/workflows/ci.yml) == 1 ]] ||
  fail "ci.yml defines BINFMT_IMAGE more than once"
qemu_count=$(grep -c 'uses: docker/setup-qemu-action@' .github/workflows/ci.yml)
expect "setup-qemu steps" "$qemu_count" \
  "$(grep -cF "image: \${{ env.BINFMT_IMAGE }}" .github/workflows/ci.yml)"
expect "setup-qemu cache disabled" "$qemu_count" \
  "$(grep -cF 'cache-image: false' .github/workflows/ci.yml)"
((qemu_count > 0)) || fail "ci.yml has no setup-qemu step"
mutable=$(grep -rn 'tonistiigi/binfmt' .github/workflows \
  --exclude=ci.yml --exclude=pins.test.sh | grep -v '@sha256:' || true)
[[ -z $mutable ]] || fail "mutable binfmt image references:
$mutable"
literal_binfmt=$(grep -n 'tonistiigi/binfmt' .github/workflows/ci.yml |
  grep -v '@sha256:' || true)
[[ -z $literal_binfmt ]] || fail "ci.yml names a mutable binfmt image:
$literal_binfmt"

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

# Every script test runs both locally (scripts/check.sh) and in CI.
for f in scripts/*.test.sh; do
  name=${f#scripts/}
  grep -qF "$name" scripts/check.sh || fail "scripts/check.sh doesn't run $f"
  grep -qF "$name" .github/workflows/ci.yml || fail "ci.yml doesn't run $f"
done

# The Dockerfile's EXPOSE matches the runtime contract's Ports row (BUILD.md; guide install.md).
contract_ports=$(sed -n 's/^| Ports | //p' docs/dev/BUILD.md |
  grep -oE '[0-9]+/(tcp|udp)(\+udp)?' | sed -E 's#([0-9]+)/tcp\+udp#\1/tcp \1/udp#' |
  tr ' ' '\n' | sort -u | tr '\n' ' ')
docker_ports=$(sed -n 's/^EXPOSE //p' Dockerfile | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' ')
expect "Dockerfile EXPOSE vs BUILD.md Ports" "$contract_ports" "$docker_ports"

# Every stage image in the Dockerfile is pinned by version tag and digest (scratch excepted).
while IFS= read -r from; do
  image=${from#* }
  image=${image%% *}
  [[ $image == scratch ]] && continue
  [[ $image =~ ^[^:@]+:[^:@]+@sha256:[0-9a-f]{64}$ ]] ||
    fail "Dockerfile FROM is not pinned by version tag and digest: $from"
  [[ $image == *:latest@* ]] && fail "Dockerfile uses :latest: $from"
done < <(sed -n 's/^FROM //p' Dockerfile)

if ((fails)); then exit 1; fi
echo "pins.test.sh: ok"
