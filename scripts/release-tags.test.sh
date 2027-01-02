#!/usr/bin/env bash
# Tests scripts/release-tags.sh against throwaway git repositories; `just check` and CI run it.
set -euo pipefail

script=$(cd "$(dirname "$0")" && pwd)/release-tags.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

expect() {
  local want=$1 version=$2 msg=$3
  local got
  got=$("$script" "$version" | sort | tr '\n' ' ' | sed 's/ $//')
  if [[ $got == "$want" ]]; then
    printf 'ok    %s\n' "$msg"
  else
    printf 'FAIL  %s: expected "%s", got "%s"\n' "$msg" "$want" "$got"
    failures=$((failures + 1))
  fi
}

repo() {
  rm -rf "$tmp/repo"
  git init -q "$tmp/repo"
  cd "$tmp/repo"
  git config user.name test
  git config user.email test@example.invalid
  git config commit.gpgsign false
  git config tag.gpgsign false
  git commit -q --allow-empty -m "chore: start"
}

repo
git tag v0.1.0
expect "0.1 latest" 0.1.0 'the newest release owns every floating tag'
git tag v0.1.1
expect "" 0.1.0 'an older patch owns no tag once a newer patch of its minor exists'
expect "0.1 latest" 0.1.1 'the newest patch owns latest and X.Y'
git tag v0.2.0
expect "0.1" 0.1.1 'a release of the previous minor keeps only X.Y'
expect "0.2 latest" 0.2.0 '0.x has no X tag'
git tag v1.4.9
git tag v1.5.0
git tag v2.0.0
expect "2 2.0 latest" 2.0.0 'the newest release owns latest, X.Y and X'
expect "1 1.5" 1.5.0 'an older major keeps its own newest X.Y and X'
git tag v1.4.10
expect "1.4" 1.4.10 'an older minor of an older major keeps only X.Y'
expect "" 1.4.9 'a release that is not newest in any range owns no floating tag'

repo
git tag v0.5.0
expect "0.5 latest" 0.5.0 'the first release of a range owns its tags'

repo
git tag v1.0.0
expect "1 1.0 latest" 1.0.0 '1.0 owns X, X.Y and latest'
git tag v2.0.0-rc.1
expect "1 1.0 latest" 1.0.0 'pre-release tags are ignored'

if ((failures)); then
  echo "release-tags: $failures failed" >&2
  exit 1
fi
