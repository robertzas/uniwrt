#!/usr/bin/env bash
# Installs the pinned osv-scanner release (checked against its SHA-256) into <dir>/osv-scanner,
# unless it is there already. Usage: scripts/osv-scanner.sh <dir>. CI and `just setup` use it.
set -euo pipefail

# Keep in line with CI's audit job and `just setup`; bump the version and both checksums together.
version=2.8.1
case $(uname -m) in
  x86_64) arch=amd64 sha256=57f5f728d1d2e5fe74c38e9e900d3ce707316b206360cfc3a798eb997d183b1f ;;
  aarch64) arch=arm64 sha256=883a9bd165b837e92a745ec87d7a307d663420009f553d1a78415a399a7d63fc ;;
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
if [[ -x $dir/osv-scanner ]]; then
  out=$("$dir/osv-scanner" --version 2>/dev/null || true)
  if grep -q "version: v\?$version\b" <<<"$out"; then exit 0; fi
fi

mkdir -p "$dir"
binary=$(mktemp)
trap 'rm -f "$binary"' EXIT
curl -fsSL -o "$binary" \
  "https://github.com/google/osv-scanner/releases/download/v$version/osv-scanner_linux_$arch"
echo "$sha256  $binary" | sha256sum -c --quiet
install -m 0755 "$binary" "$dir/osv-scanner"
"$dir/osv-scanner" --version | head -n 1
