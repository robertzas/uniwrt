#!/usr/bin/env bash
# Installs the pinned shellcheck release (checked against its SHA-256) into <dir>/shellcheck,
# unless it is there already. Usage: scripts/shellcheck.sh <dir>. CI and `just setup` use it.
set -euo pipefail

# The newest release; bump the version and both checksums together.
version=0.12.0
case $(uname -m) in
  x86_64) arch=x86_64 sha256=11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e ;;
  aarch64) arch=aarch64 sha256=67c620344c90f87fe229844d537bc45499c9e6bb93efeb136d0ccf05b6f51aed ;;
  *)
    echo "unsupported host: $(uname -m)" >&2
    exit 1
    ;;
esac

if (($# != 1)); then
  echo "usage: $0 <dir>" >&2
  exit 2
fi
dir=$1
if [[ -x $dir/shellcheck ]]; then
  out=$("$dir/shellcheck" --version 2>/dev/null || true)
  if grep -q "^version: $version\$" <<<"$out"; then exit 0; fi
fi

mkdir -p "$dir"
name=shellcheck-v$version
tarball=$(mktemp)
trap 'rm -f "$tarball"' EXIT
curl -fsSL -o "$tarball" \
  "https://github.com/koalaman/shellcheck/releases/download/v$version/$name.linux.$arch.tar.gz"
echo "$sha256  $tarball" | sha256sum -c --quiet
tar -xzf "$tarball" -C "$dir" --strip-components 1 "$name/shellcheck"
"$dir/shellcheck" --version | sed -n '1,2p'
