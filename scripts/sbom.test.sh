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
refused() {
  local what=$1
  shift
  if "$@" >/dev/null 2>&1; then expect "$what" refused accepted; fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# A stub Syft records its arguments (and the scan directory's files when STUB_LIST is set) and
# writes a realistic SPDX document rooted at the requested source name/version with 12 records.
cat >"$tmp/syft" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$STUB_LOG"
out='' name='' version='' dir=''
while (($#)); do
  case $1 in
  --source-name) name=$2; shift 2 ;;
  --source-version) version=$2; shift 2 ;;
  --exclude) shift 2 ;;
  spdx-json=*) out=${1#spdx-json=}; shift ;;
  dir:*) dir=${1#dir:}; shift ;;
  *) shift ;;
  esac
done
if [[ -n ${STUB_LIST:-} ]]; then
  (cd "$dir" && find . -type f | sed 's|^\./||' | sort) >"$STUB_LIST"
fi
{
  printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"%s","packages":[' "$name"
  printf '{"name":"%s","versionInfo":"%s","SPDXID":"SPDXRef-DocumentRoot-Directory-%s"}' \
    "$name" "$version" "$name"
  if [[ -z ${STUB_EMPTY:-} ]]; then
    for i in $(seq 1 12); do
      printf ',{"name":"crate%s","versionInfo":"1.0.%s","SPDXID":"SPDXRef-Package-crate%s"}' \
        "$i" "$i" "$i"
    done
  fi
  printf ']}\n'
} >"$out"
EOF
chmod +x "$tmp/syft"

# Three OpenWrt-family tarballs plus an extra i686 one that packages() must ignore.
mkdir -p "$tmp/dist"
for target in aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf x86_64-unknown-linux-musl i686-unknown-linux-musl; do
  dir="$tmp/dist/uniwrt-1.2.3-$target"
  mkdir -p "$dir"
  echo "binary $target" >"$dir/uniwrt"
  tar -czf "$tmp/dist/uniwrt-1.2.3-$target.tar.gz" -C "$tmp/dist" "uniwrt-1.2.3-$target"
  rm -rf "$dir"
done

STUB_LOG=$tmp/ui.log SYFT="$tmp/syft" scripts/sbom.sh ui "$tmp/ui.spdx.json" 1.2.3 >/dev/null
[[ -s $tmp/ui.spdx.json ]] || expect "ui sbom written" present absent
grep -qx 'dir:web' "$tmp/ui.log" || expect "ui target" 'dir:web' "$(cat "$tmp/ui.log")"
grep -qx 'uniwrt-ui' "$tmp/ui.log" || expect "ui source name" uniwrt-ui "$(cat "$tmp/ui.log")"
grep -qx '1.2.3' "$tmp/ui.log" || expect "ui version" 1.2.3 "$(cat "$tmp/ui.log")"
if (STUB_LOG="$tmp/empty.log" STUB_EMPTY=1 SYFT="$tmp/syft" scripts/sbom.sh ui "$tmp/none.spdx.json" 1.2.3 2>/dev/null); then
  expect "an empty generated SBOM" refused accepted
fi

STUB_LOG=$tmp/pkgs.log STUB_LIST=$tmp/pkgs.files SYFT="$tmp/syft" \
  scripts/sbom.sh packages "$tmp/dist" "$tmp/packages.spdx.json" 1.2.3 >/dev/null
[[ -s $tmp/packages.spdx.json ]] || expect "packages sbom written" present absent
grep -qx 'uniwrt-openwrt-packages' "$tmp/pkgs.log" ||
  expect "packages source name" uniwrt-openwrt-packages "$(cat "$tmp/pkgs.log")"
grep -qx '1.2.3' "$tmp/pkgs.log" || expect "packages version" 1.2.3 "$(cat "$tmp/pkgs.log")"
expect "only the three OpenWrt family binaries are scanned" \
  "uniwrt-1.2.3-aarch64-unknown-linux-musl/uniwrt
uniwrt-1.2.3-armv7-unknown-linux-musleabihf/uniwrt
uniwrt-1.2.3-x86_64-unknown-linux-musl/uniwrt" "$(cat "$tmp/pkgs.files")"

if (SYFT="$tmp/missing" scripts/sbom.sh ui "$tmp/none.json" 2>/dev/null); then
  expect "missing syft" refused accepted
fi
# A missing family or a tarball with the wrong identity is refused.
mkdir -p "$tmp/short" "$tmp/wrong" "$tmp/member/uniwrt-1.2.3-other-target"
cp "$tmp/dist/uniwrt-1.2.3-aarch64-unknown-linux-musl.tar.gz" \
  "$tmp/dist/uniwrt-1.2.3-armv7-unknown-linux-musleabihf.tar.gz" "$tmp/short/"
refused "packages with a missing family" env STUB_LOG="$tmp/x.log" SYFT="$tmp/syft" \
  scripts/sbom.sh packages "$tmp/short" "$tmp/x.spdx.json" 1.2.3
echo binary >"$tmp/member/uniwrt-1.2.3-other-target/uniwrt"
tar -czf "$tmp/wrong/uniwrt-1.2.3-aarch64-unknown-linux-musl.tar.gz" -C "$tmp/member" \
  uniwrt-1.2.3-other-target
cp "$tmp/dist/uniwrt-1.2.3-armv7-unknown-linux-musleabihf.tar.gz" \
  "$tmp/dist/uniwrt-1.2.3-x86_64-unknown-linux-musl.tar.gz" "$tmp/wrong/"
refused "packages with a wrong tarball identity" env STUB_LOG="$tmp/x.log" SYFT="$tmp/syft" \
  scripts/sbom.sh packages "$tmp/wrong" "$tmp/x.spdx.json" 1.2.3

# The SBOM content check: deduplicates (name, version), validates the root identity/version and
# counts only unique tracked packages (never repeated entries from several binaries).
pkg_list() {
  local n=$1 i
  for i in $(seq 1 "$n"); do
    ((i == 1)) || printf ','
    printf '{"name":"pkg%s","versionInfo":"1.0.%s","SPDXID":"SPDXRef-Package-pkg%s"}' "$i" "$i" "$i"
  done
}
write_sbom() {
  local file=$1 name=$2 version=$3 body=$4
  printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"%s","packages":[{"name":"%s","versionInfo":"%s","SPDXID":"SPDXRef-DocumentRoot"},%s]}\n' \
    "$name" "$name" "$version" "$body" >"$file"
}
write_sbom "$tmp/good.spdx.json" uniwrt-ui 1.2.3 "$(pkg_list 10)"
scripts/sbom.sh check "$tmp/good.spdx.json" 10 uniwrt-ui 1.2.3 >/dev/null ||
  expect "a real SBOM" accepted refused
scripts/sbom.sh check "$tmp/good.spdx.json" 10 >/dev/null ||
  expect "a generic real SBOM" accepted refused

# Conventional asset filenames infer the root name, and VERSION from the environment.
cp "$tmp/good.spdx.json" "$tmp/SBOM-ui.spdx.json"
VERSION=1.2.3 scripts/sbom.sh check "$tmp/SBOM-ui.spdx.json" >/dev/null ||
  expect "an inferred SBOM root" accepted refused
if (VERSION=9.9.9 scripts/sbom.sh check "$tmp/SBOM-ui.spdx.json" 2>/dev/null); then
  expect "a wrong inferred SBOM version" refused accepted
fi

# Root identity and version must match what was asked for.
if (scripts/sbom.sh check "$tmp/good.spdx.json" 10 other-ui 1.2.3 2>/dev/null); then
  expect "a wrong SBOM root name" refused accepted
fi
if (scripts/sbom.sh check "$tmp/good.spdx.json" 10 uniwrt-ui 9.9.9 2>/dev/null); then
  expect "a wrong SBOM root version" refused accepted
fi

# The root package is not one of the tracked packages.
write_sbom "$tmp/nine.spdx.json" uniwrt-ui 1.2.3 "$(pkg_list 9)"
if (scripts/sbom.sh check "$tmp/nine.spdx.json" 10 uniwrt-ui 1.2.3 2>/dev/null); then
  expect "root excluded from tracked count" refused accepted
fi

# 3 crates x 4 tarballs (12 raw entries, 3 unique) must not pass as 10 packages.
dupes=''
for i in 1 2 3; do
  for _ in 1 2 3 4; do
    [[ -z $dupes ]] || dupes+=','
    dupes+="{\"name\":\"crate$i\",\"versionInfo\":\"1.0.$i\",\"SPDXID\":\"SPDXRef-Package-crate$i-$RANDOM\"}"
  done
done
write_sbom "$tmp/dupes.spdx.json" uniwrt-openwrt-packages 1.2.3 "$dupes"
if (scripts/sbom.sh check "$tmp/dupes.spdx.json" 10 uniwrt-openwrt-packages 1.2.3 2>/dev/null); then
  expect "the 3 crates x 4 tarballs trick" refused accepted
fi

# Empty, header-only and missing SBOMs are refused.
printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"uniwrt-ui","packages":[]}\n' \
  >"$tmp/empty.spdx.json"
if (scripts/sbom.sh check "$tmp/empty.spdx.json" 2>/dev/null); then expect "an empty SBOM" refused accepted; fi
printf '{"spdxVersion":"SPDX-2.3"}\n' >"$tmp/header.spdx.json"
if (scripts/sbom.sh check "$tmp/header.spdx.json" 2>/dev/null); then
  expect "a header-only SBOM" refused accepted
fi
if (scripts/sbom.sh check "$tmp/missing.spdx.json" 2>/dev/null); then
  expect "a missing SBOM" refused accepted
fi
# Malformed package entries are refused.
write_sbom "$tmp/badpkg.spdx.json" uniwrt-ui 1.2.3 '{"name":"","versionInfo":"1.0.0","SPDXID":"SPDXRef-Package-x"}'
if (scripts/sbom.sh check "$tmp/badpkg.spdx.json" 1 uniwrt-ui 1.2.3 2>/dev/null); then
  expect "an unnamed package" refused accepted
fi

if ((fails)); then exit 1; fi
echo "sbom.test.sh: ok"
