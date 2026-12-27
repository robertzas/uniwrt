#!/usr/bin/env bash
# Tests the SBOM script and the pin manifest's invariants without Syft, Docker or the network.
# Run by `just check` and CI's rust job.
set -euo pipefail
cd "$(dirname "$0")/.."

fails=0
expect() {
  if [[ $3 != "$2" ]]; then
    echo "FAIL $1: expected '$2', got '$3'"
    fails=1
  fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# A stub Syft records its arguments and writes an empty SPDX document.
cat >"$tmp/syft" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$STUB_LOG"
out=''
for arg; do
  case $arg in spdx-json=*) out=${arg#spdx-json=} ;; esac
done
printf '{"spdxVersion":"SPDX-2.3"}\n' >"$out"
EOF
chmod +x "$tmp/syft"

mkdir -p "$tmp/dist/uniwrt-1.2.3-x86_64-unknown-linux-musl"
echo binary >"$tmp/dist/uniwrt-1.2.3-x86_64-unknown-linux-musl/uniwrt"
tar -czf "$tmp/dist/uniwrt-1.2.3-x86_64-unknown-linux-musl.tar.gz" \
  -C "$tmp/dist" uniwrt-1.2.3-x86_64-unknown-linux-musl
rm -rf "$tmp/dist/uniwrt-1.2.3-x86_64-unknown-linux-musl"

STUB_LOG=$tmp/ui.log SYFT="$tmp/syft" scripts/sbom.sh ui "$tmp/ui.spdx.json" 1.2.3 >/dev/null
[[ -s $tmp/ui.spdx.json ]] || expect "ui sbom written" present absent
grep -qx 'dir:web' "$tmp/ui.log" || expect "ui target" 'dir:web' "$(cat "$tmp/ui.log")"
grep -qx '1.2.3' "$tmp/ui.log" || expect "ui version" 1.2.3 "$(cat "$tmp/ui.log")"

STUB_LOG=$tmp/pkgs.log SYFT="$tmp/syft" scripts/sbom.sh packages "$tmp/dist" "$tmp/packages.spdx.json" 1.2.3 >/dev/null
[[ -s $tmp/packages.spdx.json ]] || expect "packages sbom written" present absent
grep -qx '1.2.3' "$tmp/pkgs.log" || expect "packages version" 1.2.3 "$(cat "$tmp/pkgs.log")"
stubdir=$(grep '^dir:' "$tmp/pkgs.log" | head -n 1)
[[ -n $stubdir ]] || expect "packages scan dir" 'dir:…' "$(cat "$tmp/pkgs.log")"

if (SYFT="$tmp/missing" scripts/sbom.sh ui "$tmp/none.json" 2>/dev/null); then
  expect "missing syft" refused accepted
fi

# The SBOM content check: a non-trivial SPDX document passes; an empty or malformed one fails.
pkgs=$(for i in $(seq 1 10); do
  printf '{"SPDXID":"SPDXRef-%s","name":"pkg%s"}' "$i" "$i"
  ((i == 10)) || printf ','
done)
printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","packages":[%s]}\n' "$pkgs" >"$tmp/good.spdx.json"
scripts/sbom.sh check "$tmp/good.spdx.json" >/dev/null || expect "a real SBOM" accepted refused
printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","packages":[]}\n' >"$tmp/empty.spdx.json"
if (scripts/sbom.sh check "$tmp/empty.spdx.json" 2>/dev/null); then expect "an empty SBOM" refused accepted; fi
if (scripts/sbom.sh check "$tmp/ui.spdx.json" 2>/dev/null); then expect "a header-only SBOM" refused accepted; fi
if (scripts/sbom.sh check "$tmp/missing.spdx.json" 2>/dev/null); then expect "a missing SBOM" refused accepted; fi

if ((fails)); then exit 1; fi
echo "sbom.test.sh: ok"
