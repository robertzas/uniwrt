#!/usr/bin/env bash
# Tests scripts/feed.sh without Docker: the release assets' names and their way back into a
# feed's input, opkg's index stanza, a usign key's fingerprint, and the build's refusals before
# it signs anything. scripts/test-package.sh installs from a signed feed on OpenWrt.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/feed.sh
source scripts/feed.sh

fails=0
expect() {
  if [[ $3 != "$2" ]]; then
    echo "FAIL $1: expected '$2', got '$3'"
    fails=1
  fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Release assets, named after their family, back by package.sh's names.
for family in aarch64 x86_64; do
  mkdir -p "$tmp/pkgs/$family"
  echo "apk $family" >"$tmp/pkgs/$family/uniwrt-1.2.3.apk"
  echo "ipk $family" >"$tmp/pkgs/$family/uniwrt_1.2.3_all.ipk"
done
assets "$tmp/pkgs" 1.2.3 "$tmp/assets"
expect "the assets" "uniwrt-1.2.3-openwrt-aarch64.apk uniwrt-1.2.3-openwrt-aarch64.ipk uniwrt-1.2.3-openwrt-x86_64.apk uniwrt-1.2.3-openwrt-x86_64.ipk" \
  "$(cd "$tmp/assets" && echo *)"
place "$tmp/assets" 1.2.3 "$tmp/in"
expect "placed back" "ipk x86_64" "$(cat "$tmp/in/x86_64/uniwrt_1.2.3_all.ipk")"
expect "placed back, apk" "apk aarch64" "$(cat "$tmp/in/aarch64/uniwrt-1.2.3.apk")"
[[ ! -e $tmp/in/armv7 ]] || expect "a family without packages" absent present
if (assets "$tmp/none" 1.2.3 "$tmp/x" 2>/dev/null); then expect "no packages" refused accepted; fi

# The newest releases with packages: downloaded (here from a stub of gh), checked, placed.
for tag in v1.2.3 v1.2.4; do
  mkdir -p "$tmp/rel/$tag"
  for family in aarch64 x86_64; do
    for ext in apk ipk; do echo "$tag $family" >"$tmp/rel/$tag/uniwrt-${tag#v}-openwrt-$family.$ext"; done
  done
  (cd "$tmp/rel/$tag" && sha256sum uniwrt-* >SHA256SUMS)
done
published=$tmp/rel # not $tmp, which releases() has a local of
gh() {
  case $1 in
  api) printf '%s\n' v1.2.4 v1.2.3 ;;
  release) cp "$published/$3/"* "$7/" ;; # release download TAG --repo REPO --dir DIR …
  esac
}
expect "the newest" v1.2.4 "$(releases "$tmp/r1" 1)"
expect "the newest, placed" "v1.2.4 x86_64" "$(cat "$tmp/r1/x86_64/uniwrt-1.2.4.apk")"
[[ ! -e $tmp/r1/x86_64/uniwrt-1.2.3.apk ]] || expect "only the newest" absent present
expect "up to three" "v1.2.4 v1.2.3" "$(releases "$tmp/r3" | xargs)"
expect "both versions" "uniwrt_1.2.3_all.ipk uniwrt_1.2.4_all.ipk" "$(cd "$tmp/r3/aarch64" && echo *.ipk)"
echo changed >"$tmp/rel/v1.2.3/uniwrt-1.2.3-openwrt-x86_64.apk"
if (releases "$tmp/bad" 2>/dev/null >&2); then expect "a changed package" refused accepted; fi
(cd "$tmp/rel/v1.2.3" && sha256sum uniwrt-*-x86_64.* >SHA256SUMS)
if (releases "$tmp/bad2" 2>/dev/null >&2); then expect "a package SHA256SUMS doesn't list" refused accepted; fi
unset -f gh

# opkg's stanza: the control file, then where the package is and its hash.
mkdir -p "$tmp/ipk/control"
printf 'Package: uniwrt\nVersion: 1.2.3\nArchitecture: all\n' >"$tmp/ipk/control/control"
tar -C "$tmp/ipk/control" -czf "$tmp/ipk/control.tar.gz" ./control
tar -C "$tmp/ipk" -czf "$tmp/uniwrt_1.2.3_all.ipk" ./control.tar.gz
size=$(stat -c %s "$tmp/uniwrt_1.2.3_all.ipk")
sum=$(sha256sum "$tmp/uniwrt_1.2.3_all.ipk" | cut -d' ' -f1)
expect "the stanza" "$(printf 'Package: uniwrt\nVersion: 1.2.3\nArchitecture: all\nFilename: uniwrt_1.2.3_all.ipk\nSize: %s\nSHA256sum: %s\n' "$size" "$sum")" \
  "$(ipk_stanza "$tmp/uniwrt_1.2.3_all.ipk")"

# A usign key's fingerprint (this one from OpenWrt 24.10's usign -G and -F).
printf 'untrusted comment: test key\nRWTSh//VTVihiVZN2THYZPGYvsOp5C3S5FhYRoboOtHTgxYKpLbSrJiw\n' >"$tmp/test.pub"
expect "the fingerprint" d287ffd54d58a189 "$(fingerprint "$tmp/test.pub")"

# The build refuses before signing: no secret keys, or an apk key that isn't the published one.
if (build "$tmp/in" "$tmp/out" 2>/dev/null); then expect "no keys" refused accepted; fi
openssl ecparam -name prime256v1 -genkey -noout -out "$tmp/apk.pem" 2>/dev/null
touch "$tmp/usign.sec"
err=$( (FEED_APK_KEY=$tmp/apk.pem FEED_USIGN_KEY=$tmp/usign.sec build "$tmp/in" "$tmp/out") 2>&1 || true)
expect "another apk key" "feed.sh: FEED_APK_KEY isn't the secret half of $ROOT/packaging/openwrt/keys/uniwrt.pem" "$err"
[[ ! -e $tmp/out ]] || expect "nothing written" absent present

if ((fails)); then exit 1; fi
echo "feed.test.sh: ok"
