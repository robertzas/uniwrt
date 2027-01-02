#!/usr/bin/env bash
# Tests scripts/release-digest.sh: the container image digest is extracted from or checked
# against a release body, refusals are loud, and CI's release/promote/verify wiring uses it.
# shellcheck disable=SC2016 # backticks and workflow expressions are literal
set -euo pipefail
cd "$(dirname "$0")/.."

script=scripts/release-digest.sh
failures=0
fail() {
  echo "FAIL $1" >&2
  failures=$((failures + 1))
}
digest="sha256:$(printf '%064d' 0)"
other="sha256:$(printf '%064d' 1)"

body() {
  printf '## What changed\n\n- something\n\nContainer image: `ghcr.io/robertzas/uniwrt@%s` (tags promoted after this release). Take a controller backup before upgrading.\n' "$1"
}

got=$("$script" extract <<<"$(body "$digest")")
[[ $got == "$digest" ]] || fail "extract: expected $digest, got $got"

if ! "$script" check "$digest" <<<"$(body "$digest")"; then
  fail "check accepts the recorded digest"
fi

out=$("$script" check "$other" <<<"$(body "$digest")" 2>&1) && status=0 || status=$?
[[ $status != 0 && $out == *"the release notes record $digest, not $other"* ]] ||
  fail "check refuses a mismatch: $out"

for label in missing malformed duplicate; do
  case $label in
  missing)
    text='Generated notes only, no digest marker.'
    ;;
  malformed)
    text='Container image: `ghcr.io/robertzas/uniwrt@sha256:abc` (bad)'
    ;;
  duplicate)
    text=$(printf '%s\n%s' "$(body "$digest")" "$(body "$digest")")
    ;;
  esac
  if out=$("$script" extract <<<"$text" 2>&1); then
    fail "extract accepts $label notes: $out"
  fi
done
if out=$("$script" check "not-a-digest" <<<"$(body "$digest")" 2>&1); then
  fail "check accepts a malformed expected digest: $out"
fi

# The release job exports the effective digest (the notes' digest on a published release), and
# promote and verify both use it; verify checks the notes record it.
grep -qF 'digest: ${{ steps.publish.outputs.digest }}' .github/workflows/ci.yml ||
  fail "ci.yml's release job doesn't export the publish step's digest"
grep -qF 'scripts/release-digest.sh extract' .github/workflows/ci.yml ||
  fail "ci.yml's release job doesn't read a published release's recorded digest"
grep -qF 'scripts/release-digest.sh check "$DIGEST"' .github/workflows/ci.yml ||
  fail "ci.yml's verify job doesn't check the release notes' digest"
count=$(grep -cF 'DIGEST: ${{ needs.release.outputs.digest }}' .github/workflows/ci.yml || true)
[[ $count == 2 ]] || fail "promote and verify should both use the release job's digest, found $count"

if ((failures)); then
  echo "release-digest: $failures failed" >&2
  exit 1
fi
echo 'release-digest tests passed'
