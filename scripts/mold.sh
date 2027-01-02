#!/usr/bin/env bash
# Installs the pinned mold linker (D-134), its release build checked against its SHA-256, into
# <dir>/mold with <dir>/ld.mold beside it (what `cc -fuse-ld=mold` runs), unless it is there
# already. Usage: scripts/mold.sh <dir>. CI, scripts/cross.sh and `just setup` use it.
set -euo pipefail

# The newest release; bump the version and both checksums together.
version=3.1.0
case $(uname -m) in
  x86_64) arch=x86_64 sha256=9254744b9abdc64614d3a1fdd9b651344f5e41d2519e1a17dc41ff65a37bd76d ;;
  aarch64) arch=aarch64 sha256=0d909d590c4e4bdba49722cf7a6c5afabc1475823d27e5af677eb58bb8f4118e ;;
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
if [[ -x $dir/mold && -L $dir/ld.mold ]] && [[ $("$dir/mold" --version) == "mold $version "* ]]; then
  exit 0
fi

mkdir -p "$dir"
name=mold-$version-$arch-linux
tarball=$(mktemp)
trap 'rm -f "$tarball"' EXIT
curl -fsSL -o "$tarball" "https://github.com/rui314/mold/releases/download/v$version/$name.tar.gz"
echo "$sha256  $tarball" | sha256sum -c --quiet
tar -xzf "$tarball" -C "$dir" --strip-components 2 "$name/bin/mold"
ln -sf mold "$dir/ld.mold"
"$dir/mold" --version
