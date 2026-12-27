#!/usr/bin/env bash
# Generates SPDX JSON SBOMs with Syft (scripts/syft.sh installs the pinned one):
#   scripts/sbom.sh ui OUT [VERSION]          the web UI's packages from web/bun.lock and package.json
#   scripts/sbom.sh packages DIST OUT [VERSION] the packages in the three OpenWrt families' tarballs
#                                               (aarch64, armv7, x86_64; their binaries' embedded
#                                               dependency lists, cargo-auditable)
#   scripts/sbom.sh check FILE [MIN [NAME [VERSION]]]
#                                               asserts FILE is a non-trivial SPDX JSON SBOM (at least
#                                               MIN unique tracked packages, default 10; optionally
#                                               with the expected root NAME and VERSION)
# Usage in the release workflow and locally; strings without `node_modules` are scanned from
# the lockfiles, so no install is needed.
set -euo pipefail
cd "$(dirname "$0")/.."

syft=${SYFT:-syft}
die() {
  echo "sbom.sh: $*" >&2
  exit 1
}
need_syft() {
  if ! command -v "$syft" >/dev/null && [[ ! -x $syft ]]; then
    die "syft is missing: run scripts/syft.sh ~/.local/bin or set SYFT"
  fi
}

cleanup_dirs=()
cleanup() {
  local dir
  for dir in "${cleanup_dirs[@]}"; do rm -rf "$dir"; done
  cleanup_dirs=()
}
trap cleanup EXIT

# validate_sbom FILE MIN [NAME [VERSION]]: rejects an SPDX document with malformed package
# entries or an unexpected root identity, or with fewer than MIN unique (name, version) dependency
# packages. The root package carrying NAME (and VERSION, when given) is not counted as a dependency.
validate_sbom() {
  local file=$1 min=${2:-10} name=${3:-} version=${4:-}
  [[ -f $file ]] || die "$file is missing"
  command -v jq >/dev/null || die "jq is missing (needed to check $file)"
  jq -e '
    (.spdxVersion | type == "string" and startswith("SPDX-")) and
    (.SPDXID | type == "string" and length > 0) and
    (.packages | type == "array" and length > 0) and
    all(.packages[]; (.name | type == "string" and length > 0)
      and (.SPDXID | type == "string" and length > 0))
  ' "$file" >/dev/null ||
    die "$file isn't an SPDX SBOM with named packages"
  if [[ -n $name ]]; then
    jq -e --arg name "$name" --arg version "$version" '
      (.name == $name) and
      any(.packages[]; .name == $name
        and ($version == "" or ((.versionInfo // "") == $version)))
    ' "$file" >/dev/null ||
      die "$file isn't rooted at $name${version:+ $version}"
  fi
  jq -e --argjson min "$min" --arg name "$name" '
    ([.packages[]
      | select(($name == "") or (.name != $name))
      | select((.versionInfo // "") | type == "string" and length > 0)
      | [.name, .versionInfo]
    ] | unique | length) >= $min
  ' "$file" >/dev/null ||
    die "$file has fewer than $min unique tracked (name, version) packages"
}

ui() {
  local out=$1 version=${2:-0.0.0-dev}
  need_syft
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:web --exclude '**/node_modules/**' --source-name uniwrt-ui \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  validate_sbom "$out" 10 uniwrt-ui "$version"
  echo "SBOM: $out (web UI)"
}

packages() {
  local dist=$1 out=$2 version=${3:-0.0.0-dev} work f target member
  local targets=(aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf x86_64-unknown-linux-musl)
  need_syft
  work=$(mktemp -d)
  cleanup_dirs+=("$work")
  # The OpenWrt packages ship exactly these three CPU families' binaries. Scan only those
  # tarballs, verifying each one names and contains the expected package version and target
  # (never every uniwrt-*.tar.gz in DIST, which would let an extra target duplicate the crates).
  for target in "${targets[@]}"; do
    f="$dist/uniwrt-$version-$target.tar.gz"
    [[ -f $f ]] || die "missing package tarball $f (need aarch64, armv7 and x86_64)"
    member="uniwrt-$version-$target/uniwrt"
    tar -tzf "$f" | grep -Fx "$member" >/dev/null || die "$f doesn't contain $member"
    tar -xzf "$f" -C "$work" "$member"
    [[ -s $work/$member ]] || die "$f's binary is empty"
  done
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:"$work" --source-name uniwrt-openwrt-packages \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  validate_sbom "$out" 10 uniwrt-openwrt-packages "$version"
  echo "SBOM: $out (OpenWrt packages)"
}

check() {
  local file=$1 min=${2:-10} name=${3:-} version=${4:-}
  if [[ -z $name ]]; then
    case ${file##*/} in
    SBOM-ui.spdx.json) name=uniwrt-ui ;;
    SBOM-openwrt-packages.spdx.json) name=uniwrt-openwrt-packages ;;
    esac
  fi
  if [[ -n $name && -z $version && -n ${VERSION:-} ]]; then version=$VERSION; fi
  validate_sbom "$file" "$min" "$name" "$version"
  echo "SBOM checked: $file"
}

(($# >= 2)) || die "usage: scripts/sbom.sh ui OUT [VERSION] | packages DIST OUT [VERSION] | check FILE [MIN [NAME [VERSION]]]"
case $1 in
ui) ui "${2}" "${3:-}" ;;
packages)
  (($# >= 3)) || die "usage: scripts/sbom.sh packages DIST OUT [VERSION]"
  packages "${2}" "${3}" "${4:-}"
  ;;
check) check "${2}" "${3:-}" "${4:-}" "${5:-}" ;;
*) die "unknown target: $1 (ui, packages, check)" ;;
esac
