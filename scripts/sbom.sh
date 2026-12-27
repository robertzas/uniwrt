#!/usr/bin/env bash
# Generates SPDX JSON SBOMs with Syft (scripts/syft.sh installs the pinned one):
#   scripts/sbom.sh ui OUT [VERSION]          the web UI's packages from web/bun.lock and package.json
#   scripts/sbom.sh packages DIST OUT [VERSION] the packages in DIST's uniwrt-*.tar.gz (their
#                                               binaries' embedded dependency lists, cargo-auditable)
# Usage in the release workflow and locally; strings without `node_modules` are scanned from
# the lockfiles, so no install is needed.
set -euo pipefail
cd "$(dirname "$0")/.."

syft=${SYFT:-syft}
die() {
  echo "sbom.sh: $*" >&2
  exit 1
}
if ! command -v "$syft" >/dev/null && [[ ! -x $syft ]]; then
  die "syft is missing: run scripts/syft.sh ~/.local/bin or set SYFT"
fi

ui() {
  local out=$1 version=${2:-0.0.0-dev}
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:web --exclude '**/node_modules/**' --source-name uniwrt-ui \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  echo "SBOM: $out (web UI)"
}

packages() {
  local dist=$1 out=$2 version=${3:-0.0.0-dev} work f
  local tarballs=("$dist"/uniwrt-*.tar.gz)
  [[ -f ${tarballs[0]} ]] || die "no uniwrt-*.tar.gz in $dist"
  work=$(mktemp -d)
  # shellcheck disable=SC2064 # expanded now, on purpose
  trap "rm -rf '$work'" RETURN
  for f in "${tarballs[@]}"; do tar -xzf "$f" -C "$work"; done
  mkdir -p "$(dirname "$out")"
  "$syft" scan dir:"$work" --source-name uniwrt-openwrt-packages \
    --source-version "$version" -o "spdx-json=$out" >/dev/null
  echo "SBOM: $out (OpenWrt packages)"
}

(($# >= 2)) || die "usage: scripts/sbom.sh ui OUT [VERSION] | packages DIST OUT [VERSION]"
case $1 in
ui) ui "${2}" "${3:-}" ;;
packages) (($# >= 3)) || die "usage: scripts/sbom.sh packages DIST OUT [VERSION]" && packages "${2}" "${3}" "${4:-}" ;;
*) die "unknown target: $1 (ui, packages)" ;;
esac
