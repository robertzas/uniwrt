#!/usr/bin/env bash
# Rebuilds the controller's OpenWrt packages twice from BIN_DIR with the same
# SOURCE_DATE_EPOCH and compares every output file's SHA-256, so a non-reproducible package build
# fails loudly. Usage: scripts/repro.sh [BIN_DIR]   (BIN_DIR defaults to dist; `just cross` or
# CI's bin-* artifacts fill it).
set -euo pipefail
cd "$(dirname "$0")/.."

bin=${1:-dist}
[[ -d $bin ]] || { echo "repro.sh: $bin isn't a directory (run 'just cross' first)" >&2; exit 2; }
bin=$(realpath "$bin")
version=0.0.0-dev
epoch=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for run in 1 2; do
  SOURCE_DATE_EPOCH=$epoch scripts/package.sh "$version" "$bin" "$work/$run" >/dev/null
  (cd "$work/$run" && find . -type f -print0 | sort -z | xargs -0 sha256sum) >"$work/$run.sha256"
done
if diff -u "$work/1.sha256" "$work/2.sha256"; then
  echo "reproducible: $(wc -l <"$work/1.sha256") OpenWrt package files (SOURCE_DATE_EPOCH=$epoch)"
else
  echo "repro.sh: the OpenWrt packages differ between two builds" >&2
  exit 1
fi
