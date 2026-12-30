#!/usr/bin/env bash
# Prints the floating release tags (latest, X.Y, and X from 1.0) that version $1 should move,
# based on the release tags in this checkout: a floating tag is written only when no higher
# release exists in its range, so re-running or repairing an older release never moves
# `latest`, `X.Y` or `X` back. Needs full history and tags (`fetch-depth: 0`).
set -euo pipefail

fail() {
  echo "release-tags: $1" >&2
  exit 1
}

(($# == 1)) || fail "usage: release-tags.sh X.Y.Z"
version=${1#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "version must be X.Y.Z, got $1"
if [[ $(git rev-parse --is-shallow-repository) == true ]]; then
  fail "needs the full history and tags (fetch-depth: 0)"
fi

major=${version%%.*}
minor=${version%.*}
highest() {
  git tag --list "$1" --sort=-v:refname |
    grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | head -n 1 || true
}
all=$(highest 'v*')
same_minor=$(highest "v${minor}.*")
same_major=$(highest "v${major}.*")

if [[ $all == "v$version" ]]; then
  echo latest
fi
if [[ $same_minor == "v$version" ]]; then
  echo "$minor"
fi
if [[ $version != 0.* && $same_major == "v$version" ]]; then
  echo "$major"
fi
