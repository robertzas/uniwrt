#!/usr/bin/env bash
# The compatibility job (D-152; docs/features/lifecycle.md, Compatibility): older releases' binaries write
# a data directory, a controller backup and a site file through their API (scripts/compat/
# write.sh, from each release's own tag once it has one), and this build's binary must upgrade,
# restore and import them (scripts/compat/check.sh). CI's `compat` job and `just compat` run it.
#
#   scripts/compat.sh versions          the releases to check against, one tag per line
#   scripts/compat.sh run BIN [TAG...]  checks x86_64 binary BIN against them (default: versions)
#
# The releases: the newest `vX.Y.Z` tag before HEAD that has a published GitHub release and, from
# 1.0, the first release of its major (`vX.0.0`): every X.y.z upgrades in place from both. Tags
# without a published release (for example one left behind when a release run failed) are skipped,
# so they cannot poison the selection. The older binaries come from the GitHub releases
# (`gh release download`, checked against their SHA256SUMS). COMPAT_OUT keeps each release's
# output and logs (default: a temporary directory, removed unless a check fails).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=robertzas/uniwrt

# TAG: returns 0 when the tag has a published (not draft) GitHub release, 1 when the tag has
# no release (or only a draft), and 2 when GitHub could not be queried (auth, rate limit,
# network, API or malformed answer). Callers must fail closed on 2, not treat it as unpublished.
release_published() {
  local tag=$1 output status=0 draft
  output=$(gh release view "$tag" --repo "$repo" --json isDraft 2>&1) || status=$?
  if ((status != 0)); then
    local lower=${output,,}
    if [[ $lower == *"release not found"* ]]; then
      return 1
    fi
    echo "compat.sh: cannot look up release $tag: $output" >&2
    return 2
  fi
  if ! draft=$(jq -r '.isDraft' 2>/dev/null <<<"$output") ||
    [[ $draft != true && $draft != false ]]; then
    echo "compat.sh: cannot look up release $tag: unexpected answer from gh" >&2
    return 2
  fi
  [[ $draft == false ]] && return 0
  return 1
}

# FILE: checks the release asset's provenance attestation from this repository's CI on main.
# Returns 0 when verified, 2 when no attestation exists for the file (a historical release before
# SHA256SUMS was attested), and 1 for any other failure.
attestation_status() {
  local output
  if output=$(gh attestation verify "$1" --repo "$repo" \
    --signer-workflow "$repo/.github/workflows/ci.yml" --source-ref refs/heads/main 2>&1); then
    return 0
  fi
  if [[ $output == *"HTTP 404"* || $output == *"no attestations"* ]]; then
    return 2
  fi
  return 1
}

# FILE TAG: requires the release asset's provenance attestation; refuses on any failure.
verify_attestation() {
  local status=0
  attestation_status "$1" || status=$?
  if ((status != 0)); then
    echo "compat.sh: $2: ${1##*/} has no valid release provenance attestation" >&2
    return 1
  fi
}

versions() {
  local previous='' major tag rc
  while IFS= read -r tag; do
    [[ -n $tag ]] || continue
    rc=0
    release_published "$tag" || rc=$?
    case $rc in
    0) previous=$tag
      break
      ;;
    1) continue ;;
    *) return 2 ;;
    esac
  done < <(git tag --merged HEAD~ --list 'v*' 2>/dev/null | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' |
    sort -Vr)
  [[ -n $previous ]] || return 0
  echo "$previous"
  major=${previous#v}
  major=${major%%.*}
  if ((major >= 1)) && [[ $previous != "v$major.0.0" ]] &&
    git rev-parse -q --verify "refs/tags/v$major.0.0" >/dev/null; then
    rc=0
    release_published "v$major.0.0" || rc=$?
    case $rc in
    0) echo "v$major.0.0" ;;
    1) ;;
    *) return 2 ;;
    esac
  fi
  return 0
}

# `check BIN TAG OUT`
check() {
  local bin=$1 tag=$2 out=$3 version=${2#v} target=x86_64-unknown-linux-musl scripts
  mkdir -p "$out/release"
  echo "== $tag"
  gh release download "$tag" --dir "$out/release" --clobber \
    --pattern "uniwrt-$version-$target.tar.gz" --pattern SHA256SUMS
  (cd "$out/release" && sha256sum --quiet --check --ignore-missing SHA256SUMS)
  # Every release asset must be listed: --ignore-missing would pass a tarball absent from it.
  if ! grep -q " uniwrt-$version-$target.tar.gz\$" "$out/release/SHA256SUMS"; then
    echo "compat.sh: $tag: uniwrt-$version-$target.tar.gz isn't in SHA256SUMS" >&2
    return 1
  fi
  verify_attestation "$out/release/uniwrt-$version-$target.tar.gz" "$tag"
  # Historical releases (before SHA256SUMS was attested) have no attestation for SHA256SUMS;
  # the tarball's own attestation above still proves the artifact, and SHA256SUMS was checked
  # against it. Any attestation that exists for SHA256SUMS must verify.
  local sums_status=0
  attestation_status "$out/release/SHA256SUMS" || sums_status=$?
  if ((sums_status == 1)); then
    echo "compat.sh: $tag: SHA256SUMS has no valid release provenance attestation" >&2
    return 1
  fi
  tar -xzf "$out/release/uniwrt-$version-$target.tar.gz" -C "$out/release"
  if git cat-file -e "$tag:scripts/compat/write.sh" 2>/dev/null; then
    mkdir -p "$out/scripts"
    git archive "$tag" scripts/compat | tar -x -C "$out/scripts"
    scripts=$out/scripts/scripts/compat
  else
    echo "$tag has no scripts/compat/write.sh: writing with this one (its API must still match)"
    scripts=$here/compat
  fi
  bash "$scripts/write.sh" "$out/release/uniwrt-$version-$target/uniwrt" "$out/data" "$out/written"
  bash "$here/compat/check.sh" "$bin" "$out/data" "$out/written"
}

case ${1-} in
versions) versions ;;
run)
  (($# >= 2)) || { echo "usage: compat.sh run BIN [TAG...]" >&2; exit 2; }
  bin=$(realpath "$2")
  shift 2
  tags=("$@")
  if ((${#tags[@]} == 0)); then
    # Capture versions' status: a failed lookup must fail the gate, not look like no release.
    if ! discovered=$(versions); then
      exit 1
    fi
    tags=()
    while IFS= read -r tag; do
      [[ -n $tag ]] && tags+=("$tag")
    done <<<"$discovered"
  fi
  if ((${#tags[@]} == 0)); then
    echo "no older release to check against"
    exit 0
  fi
  out=${COMPAT_OUT:-$(mktemp -d)}
  keep=${COMPAT_OUT:+yes}
  # Not `if ! check`: errexit doesn't apply inside a function called as a condition.
  current=""
  trap '[[ -z $current ]] || echo "compat: $current failed; its output and logs are in $out/$current" >&2' EXIT
  for tag in "${tags[@]}"; do
    current=$tag
    check "$bin" "$tag" "$out/$tag"
  done
  current=""
  [[ -n $keep ]] || rm -rf "$out"
  ;;
*)
  echo "usage: compat.sh versions | run BIN [TAG...]" >&2
  exit 2
  ;;
esac
