#!/usr/bin/env bash
# Installs the pinned Syft release (checked against its SHA-256) into <dir>/syft, unless it is
# there already. Usage: scripts/syft.sh <dir>. CI's release job and `just setup` use it.
set -euo pipefail

# Keep in line with scripts/sbom.sh and the release workflow; bump the version and both checksums
# together.
version=1.58.0
case $(uname -m) in
  x86_64) arch=amd64 sha256=8bf6b1b9f1cd0b9eaca595f8f4b45f5d2815850a5b0f78d31fac0023772d24e8 ;;
  aarch64) arch=arm64 sha256=3d9c44f7ce58599d3bd81461dfec1db79d0df5590485376831b079896448b1e2 ;;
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
if [[ -x $dir/syft ]]; then
  out=$("$dir/syft" version 2>/dev/null || true)
  if grep -q "^Version: *$version\$" <<<"$out"; then exit 0; fi
fi

mkdir -p "$dir"
tarball=$(mktemp)
trap 'rm -f "$tarball"' EXIT
curl -fsSL -o "$tarball" \
  "https://github.com/anchore/syft/releases/download/v$version/syft_${version}_linux_${arch}.tar.gz"
echo "$sha256  $tarball" | sha256sum -c --quiet
tar -xzf "$tarball" -C "$dir" syft
"$dir/syft" version | sed -n '1,2p'
