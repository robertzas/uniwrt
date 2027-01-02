#!/usr/bin/env bash
# Tests scripts/gen-map.sh: docs/MAP.md is fresh and maps the node agent's shell scripts (not
# only its ucode) and the OpenWrt package's scripts, init script, configuration and keep list.
set -euo pipefail
cd "$(dirname "$0")/.."
fail() { echo "FAIL: $*" >&2; exit 1; }

scripts/gen-map.sh --check || fail "docs/MAP.md is stale (run just map)"
map=$(cat docs/MAP.md)
while IFS= read -r f; do
  [[ $f == *.uc ]] && continue
  grep -qF -- "- \`${f#node-agent/}\`:" <<<"$map" || fail "docs/MAP.md omits $f"
done < <(git ls-files node-agent)
while IFS= read -r f; do
  grep -qF -- "- \`$f\`:" <<<"$map" || fail "docs/MAP.md omits $f"
done < <(git ls-files packaging/openwrt)
for entry in 'txn/txn' 'speedtest.sh' 'adoption/lend.sh' 'ztp/first-boot.sh' 'ztp/uniwrt-hello' \
  'packaging/openwrt/scripts/postinst' 'packaging/openwrt/files/etc/init.d/uniwrt'; do
  grep -qF -- "- \`$entry\`:" <<<"$map" || fail "docs/MAP.md omits $entry"
done
if grep -qE 'shellcheck (source|shell|disable)=' <<<"$map"; then
  fail "docs/MAP.md leaks a shellcheck directive into a summary"
fi

echo "gen-map.test.sh: ok"
