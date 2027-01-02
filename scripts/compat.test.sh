#!/usr/bin/env bash
# Tests `scripts/compat.sh versions` against throwaway git repositories; `just check` and CI run it.
set -euo pipefail

script=$(cd "$(dirname "$0")" && pwd)/compat.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

# Stub `gh release view` for version selection: a tag listed in GH_UNPUBLISHED has no release;
# one in GH_DRAFT has only a draft release; one in GH_ERROR makes GitHub fail with an API error;
# everything else has a published release.
mkdir -p "$tmp/ghbin"
cat >"$tmp/ghbin/gh" <<'EOF'
#!/usr/bin/env bash
if [[ ${1-} == release && ${2-} == view ]]; then
  tag=${3-}
  if [[ -n ${GH_ERROR:-} ]] && grep -qxF "$tag" "$GH_ERROR" 2>/dev/null; then
    echo "HTTP 403: API rate limit exceeded" >&2
    exit 1
  fi
  if [[ -n ${GH_UNPUBLISHED:-} ]] && grep -qxF "$tag" "$GH_UNPUBLISHED" 2>/dev/null; then
    echo "release not found" >&2
    exit 1
  fi
  if [[ -n ${GH_DRAFT:-} ]] && grep -qxF "$tag" "$GH_DRAFT" 2>/dev/null; then
    echo '{"isDraft":true}'
  else
    echo '{"isDraft":false}'
  fi
  exit 0
fi
exit 1
EOF
chmod +x "$tmp/ghbin/gh"
: >"$tmp/unpublished"
: >"$tmp/drafts"
: >"$tmp/api-errors"

repo() {
  rm -rf "$tmp/repo"
  git init -q "$tmp/repo"
  cd "$tmp/repo"
  git config user.name test
  git config user.email test@example.invalid
  git config commit.gpgsign false
  git config tag.gpgsign false
}
commit() { git commit -q --allow-empty -m "$1"; }
expect() {
  local got
  got=$(GH_UNPUBLISHED="$tmp/unpublished" GH_DRAFT="$tmp/drafts" GH_ERROR="$tmp/api-errors" \
    PATH="$tmp/ghbin:$PATH" "$script" versions | paste -sd ' ' -)
  if [[ $got == "$1" ]]; then
    printf 'ok    %s\n' "$2"
  else
    printf 'FAIL  %s: expected "%s", got "%s"\n' "$2" "$1" "$got"
    failures=$((failures + 1))
  fi
}

# expect_lookup_error MESSAGE: `versions` fails non-zero with MESSAGE rather than silently
# treating an API failure as an unpublished release (or selecting an older one).
expect_lookup_error() {
  local want=$1 out code=0
  out=$(GH_UNPUBLISHED="$tmp/unpublished" GH_DRAFT="$tmp/drafts" GH_ERROR="$tmp/api-errors" \
    PATH="$tmp/ghbin:$PATH" "$script" versions 2>&1) || code=$?
  if ((code != 0)) && [[ $out == *"$want"* ]]; then
    printf 'ok    %s\n' "$2"
  else
    printf 'FAIL  %s: code %d, output "%s"\n' "$2" "$code" "$out"
    failures=$((failures + 1))
  fi
}

repo
commit 'chore: start'
commit 'feat: one'
expect '' 'no release yet: nothing to check'
git tag v0.1.0 HEAD~
expect 'v0.1.0' 'the previous release'
git tag v0.2.0
expect 'v0.1.0' "HEAD's own tag isn't older (a rerun of a release)"
commit 'fix: two'
git tag v0.10.0-rc.1
git tag other
expect 'v0.2.0' 'versions sort numerically; other tags and pre-releases are ignored'
git tag v0.10.0
commit 'fix: three'
expect 'v0.10.0' 'v0.10.0 is newer than v0.2.0'
git tag v1.0.0
commit 'fix: four'
expect 'v1.0.0' "1.0.0 is the previous release: listed once"
git tag v1.0.1
commit 'feat: five'
git tag v1.1.0
commit 'fix: six'
expect 'v1.1.0 v1.0.0' "from 1.0, also the major's first release"
git tag v2.0.0
commit 'fix: seven'
git tag v2.0.1
commit 'fix: eight'
expect 'v2.0.1 v2.0.0' "the current major's first release, not 1.0.0"
git checkout -q -b side v1.0.1
commit 'fix: side'
expect 'v1.0.1 v1.0.0' 'only tags reachable from HEAD'

# Tags without a published release are skipped: dangling tags and draft releases must not be
# selected, and a dangling major-first tag isn't added either.
: >"$tmp/unpublished"
: >"$tmp/drafts"
repo
commit 'chore: start'
commit 'feat: one'
git tag v0.1.0 HEAD~
git tag v0.2.0 HEAD~
echo v0.2.0 >"$tmp/unpublished"
expect 'v0.1.0' 'a dangling tag without a published release is skipped'
: >"$tmp/unpublished"
echo v0.2.0 >"$tmp/drafts"
expect 'v0.1.0' 'a draft release is not a published release'
: >"$tmp/drafts"
commit 'feat: two'
git tag v1.0.0
git tag v1.1.0
commit 'fix: after'
echo v1.0.0 >"$tmp/unpublished"
expect 'v1.1.0' 'a dangling major-first tag is skipped'
{
  echo v1.1.0
  echo v0.2.0
  echo v0.1.0
} >>"$tmp/unpublished"
expect '' 'no published release means nothing to check'

# API/auth/network errors fail closed: they are not an unpublished release, and `run` fails
# instead of reporting "no older release to check against".
: >"$tmp/unpublished"
: >"$tmp/drafts"
repo
commit 'chore: start'
commit 'feat: one'
git tag v0.1.0 HEAD~
git tag v0.2.0 HEAD~
echo v0.2.0 >"$tmp/api-errors"
expect_lookup_error 'cannot look up release v0.2.0' 'an API error on the newest tag fails versions'
{
  echo v0.2.0
  echo v0.1.0
} >"$tmp/api-errors"
expect_lookup_error 'cannot look up release' 'API errors on every tag fail versions'
code=0
out=$(cd "$tmp/repo" && GH_UNPUBLISHED="$tmp/unpublished" GH_DRAFT="$tmp/drafts" \
  GH_ERROR="$tmp/api-errors" PATH="$tmp/ghbin:$PATH" \
  "$script" run /bin/true 2>&1) || code=$?
if ((code != 0)) && [[ $out == *"cannot look up release"* ]] &&
  [[ $out != *"no older release to check against"* ]]; then
  printf 'ok    %s\n' 'compat.sh run fails closed on GitHub API errors'
else
  printf 'FAIL  compat.sh run passed or looked empty on API errors: code %d, "%s"\n' "$code" "$out"
  failures=$((failures + 1))
fi
: >"$tmp/api-errors"
# With every release confirmed unpublished, `run` does report no older release and passes.
{
  echo v0.2.0
  echo v0.1.0
} >"$tmp/unpublished"
code=0
out=$(cd "$tmp/repo" && GH_UNPUBLISHED="$tmp/unpublished" GH_DRAFT="$tmp/drafts" \
  GH_ERROR="$tmp/api-errors" PATH="$tmp/ghbin:$PATH" \
  "$script" run /bin/true 2>&1) || code=$?
if ((code == 0)) && [[ $out == *"no older release to check against"* ]]; then
  printf 'ok    %s\n' 'compat.sh run skips only when no older release is confirmed'
else
  printf 'FAIL  compat.sh run failed or hid a confirmed no-release case: code %d, "%s"\n' "$code" "$out"
  failures=$((failures + 1))
fi
: >"$tmp/unpublished"

# compat.sh run checks release attestations before writing: the tarball's attestation is
# mandatory; an old release's unattested SHA256SUMS falls back to the tarball's attestation,
# while an invalid SHA256SUMS attestation and a tampered checksum are refused.

# A throwaway repository whose tag ships a stub scripts/compat/write.sh; the real check.sh runs
# after it, so a marker in the written directory proves the write started.
rm -rf "$tmp/runrepo"
git init -q "$tmp/runrepo"
(
  cd "$tmp/runrepo" || exit 1
  git config user.name test
  git config user.email test@example.invalid
  git config commit.gpgsign false
  mkdir -p scripts/compat
  cat >scripts/compat/write.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$3"
echo ran >"$3/marker"
EOF
  chmod +x scripts/compat/write.sh
  git add scripts/compat/write.sh
  git commit -q -m 'chore: compat write stub'
  git tag v1.0.0
)

mkdir -p "$tmp/bin" "$tmp/rel/v1.0.0" "$tmp/tar/uniwrt-1.0.0-x86_64-unknown-linux-musl"
printf '#!/bin/sh\n' >"$tmp/bin/dummy"
printf '#!/bin/sh\n' >"$tmp/tar/uniwrt-1.0.0-x86_64-unknown-linux-musl/uniwrt"
chmod +x "$tmp/bin/dummy" "$tmp/tar/uniwrt-1.0.0-x86_64-unknown-linux-musl/uniwrt"
tar -czf "$tmp/rel/v1.0.0/uniwrt-1.0.0-x86_64-unknown-linux-musl.tar.gz" \
  -C "$tmp/tar" uniwrt-1.0.0-x86_64-unknown-linux-musl
(cd "$tmp/rel/v1.0.0" && sha256sum uniwrt-1.0.0-x86_64-unknown-linux-musl.tar.gz >SHA256SUMS)
export published=$tmp/rel
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
case ${1-} in
release)
  dir=''
  while (($#)); do
    case $1 in --dir) dir=$2; shift 2 ;; *) shift ;; esac
  done
  cp "$published/v1.0.0/"* "$dir/" ;;
attestation)
  file=$3 name=${file##*/} mode=${ATTEST_MODE:-ok}
  case $mode:$name in
    old:SHA256SUMS|tarball-missing:*)
      echo "Error: HTTP 404: Not Found (https://api.github.com/repos/robertzas/uniwrt/attestations/sha256:0000)" >&2
      exit 1 ;;
    sums-invalid:SHA256SUMS)
      echo "Error: verification failed: certificate identity mismatch" >&2
      exit 1 ;;
    ok:*|old:*|sums-invalid:*) exit 0 ;;
    *) exit 1 ;;
  esac ;;
esac
EOF
chmod +x "$tmp/bin/gh"

run_case() {
  local mode=$1 out="$tmp/compat-$1"
  rm -rf "$out"
  (cd "$tmp/runrepo" && PATH="$tmp/bin:$PATH" ATTEST_MODE="$mode" COMPAT_OUT="$out" \
    "$script" run "$tmp/bin/dummy" v1.0.0) 2>&1
}
expect_written() {
  local mode=$1 msg=$2 out="$tmp/compat-$1" err
  err=$(run_case "$mode" || true)
  if [[ -e $out/v1.0.0/written/marker && $err != *"has no valid release provenance attestation"* ]]; then
    printf 'ok    %s\n' "$msg"
  else
    printf 'FAIL  %s: %s\n' "$msg" "$err"
    failures=$((failures + 1))
  fi
}
expect_refused() {
  local mode=$1 asset=$2 msg=$3 out="$tmp/compat-$1" err
  err=$(run_case "$mode" || true)
  if [[ ! -e $out/v1.0.0/written/marker &&
    $err == *"compat.sh: v1.0.0: $asset has no valid release provenance attestation"* ]]; then
    printf 'ok    %s\n' "$msg"
  else
    printf 'FAIL  %s: %s\n' "$msg" "$err"
    failures=$((failures + 1))
  fi
}

expect_written old 'an old release without a SHA256SUMS attestation falls back to the tarball attestation'
expect_written ok 'a release with tarball and SHA256SUMS attestations passes'
expect_refused tarball-missing uniwrt-1.0.0-x86_64-unknown-linux-musl.tar.gz \
  'a tarball without an attestation is refused before writing'
expect_refused sums-invalid SHA256SUMS \
  'an invalid SHA256SUMS attestation is refused before writing'

# A tarball that doesn't match SHA256SUMS is refused before writing even with attestations.
cp "$tmp/rel/v1.0.0/SHA256SUMS" "$tmp/SHA256SUMS.good"
printf '%064d  uniwrt-1.0.0-x86_64-unknown-linux-musl.tar.gz\n' 0 >"$tmp/rel/v1.0.0/SHA256SUMS"
err=$(run_case ok || true)
cp "$tmp/SHA256SUMS.good" "$tmp/rel/v1.0.0/SHA256SUMS"
if [[ ! -e $tmp/compat-ok/v1.0.0/written/marker && -n $err ]]; then
  printf 'ok    %s\n' 'a tarball that differs from SHA256SUMS is refused before writing'
else
  printf 'FAIL  a tampered tarball passed: %s\n' "$err"
  failures=$((failures + 1))
fi

if ((failures > 0)); then
  echo "$failures failed"
  exit 1
fi
