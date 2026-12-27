#!/usr/bin/env bash
# Generates SPDX JSON SBOMs with Syft (scripts/syft.sh installs the pinned one):
#   scripts/sbom.sh ui OUT [VERSION]          the web UI's packages from web/bun.lock and package.json
#   scripts/sbom.sh packages DIST OUT [VERSION] the packages in DIST's uniwrt-*.tar.gz (their
#                                               binaries' embedded dependency lists, cargo-auditable)
#   scripts/sbom.sh check FILE [MIN]          asserts FILE is a non-trivial SPDX JSON SBOM (MIN packages,
#                                               default 10)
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

ui() {
  local out=$1 version=${2:-0.0.0-dev}
  need_syft
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:web --exclude '**/node_modules/**' --source-name uniwrt-ui \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  echo "SBOM: $out (web UI)"
}

packages() {
  local dist=$1 out=$2 version=${3:-0.0.0-dev} work f
  local tarballs=("$dist"/uniwrt-*.tar.gz)
  need_syft
  [[ -f ${tarballs[0]} ]] || die "no uniwrt-*.tar.gz in $dist"
  work=$(mktemp -d)
  cleanup_dirs+=("$work")
  for f in "${tarballs[@]}"; do tar -xzf "$f" -C "$work"; done
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:"$work" --source-name uniwrt-openwrt-packages \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  rm -rf "$work"
  echo "SBOM: $out (OpenWrt packages)"
}

check() {
  local file=$1 min=${2:-10}
  [[ -f $file ]] || die "$file is missing"
  command -v jq >/dev/null || die "jq is missing (needed to check $file)"
  jq -e --argjson min "$min" '
    (.spdxVersion | type == "string" and startswith("SPDX-")) and
    (.SPDXID | type == "string" and length > 0) and
    (.packages | type == "array" and length >= $min) and
    all(.packages[]; (.name | type == "string" and length > 0)
      and (.SPDXID | type == "string" and length > 0))
  ' "$file" >/dev/null ||
    die "$file isn't a non-trivial SPDX SBOM (need SPDX-2.x with at least $min named packages)"
  echo "SBOM checked: $file"
}

(($# >= 2)) || die "usage: scripts/sbom.sh ui OUT [VERSION] | packages DIST OUT [VERSION] | check FILE [MIN]"
case $1 in
ui) ui "${2}" "${3:-}" ;;
packages) (($# >= 3)) || die "usage: scripts/sbom.sh packages DIST OUT [VERSION]" && packages "${2}" "${3}" "${4:-}" ;;
check) check "${2}" "${3:-}" ;;
*) die "unknown target: $1 (ui, packages, check)" ;;
esac
