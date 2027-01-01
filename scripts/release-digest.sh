#!/usr/bin/env bash
# Reads a GitHub release body on stdin and extracts or checks the container image digest recorded
# in its `Container image:` line (CI's release/promote/verify pipeline; scripts/release-digest.test.sh).
set -euo pipefail

fail() {
  echo "release-digest: $1" >&2
  exit 1
}

(($# >= 1)) || fail "usage: release-digest.sh extract | check SHA256_DIGEST"
cmd=$1
shift
body=$(cat)
case $body in *'Container image: `'*) ;; *) fail "the release notes have no 'Container image:' line" ;; esac
count=$(grep -c '^Container image: `' <<<"$body" || true)
((count == 1)) || fail "the release notes have $count 'Container image:' lines, expected 1"
line=$(grep -m1 '^Container image: `' <<<"$body")
# shellcheck disable=SC2016 # the backticks are sed's, not shell expansion
digest=$(sed -nE 's/^Container image: `[^`]*@(sha256:[0-9a-f]{64})`.*/\1/p' <<<"$line")
[[ -n $digest ]] || fail "the release notes' image line has no sha256 digest"

case $cmd in
extract)
  (($# == 0)) || fail "usage: release-digest.sh extract"
  printf '%s\n' "$digest"
  ;;
check)
  (($# == 1)) || fail "usage: release-digest.sh check SHA256_DIGEST"
  want=$1
  [[ $want =~ ^sha256:[0-9a-f]{64}$ ]] || fail "expected digest must be sha256:<64 hex>, got $want"
  [[ $digest == "$want" ]] || fail "the release notes record $digest, not $want"
  ;;
*) fail "unknown command $cmd" ;;
esac
