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

# Temporary directories are cleaned at exit; chain feed.sh's cleanup with our own trap.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"; cleanup' EXIT

# Release assets, named after their family, back by package.sh's names. All three families and
# both formats are required.
for family in aarch64 armv7 x86_64; do
  mkdir -p "$tmp/pkgs/$family"
  echo "apk $family" >"$tmp/pkgs/$family/uniwrt-1.2.3.apk"
  echo "ipk $family" >"$tmp/pkgs/$family/uniwrt_1.2.3_all.ipk"
done
assets "$tmp/pkgs" 1.2.3 "$tmp/assets"
expect "the assets" "uniwrt-1.2.3-openwrt-aarch64.apk uniwrt-1.2.3-openwrt-aarch64.ipk uniwrt-1.2.3-openwrt-armv7.apk uniwrt-1.2.3-openwrt-armv7.ipk uniwrt-1.2.3-openwrt-x86_64.apk uniwrt-1.2.3-openwrt-x86_64.ipk" \
  "$(cd "$tmp/assets" && echo *)"
place "$tmp/assets" 1.2.3 "$tmp/in"
expect "placed back" "ipk x86_64" "$(cat "$tmp/in/x86_64/uniwrt_1.2.3_all.ipk")"
expect "placed back, apk" "apk aarch64" "$(cat "$tmp/in/aarch64/uniwrt-1.2.3.apk")"
expect "placed back, armv7" "ipk armv7" "$(cat "$tmp/in/armv7/uniwrt_1.2.3_all.ipk")"
if (assets "$tmp/none" 1.2.3 "$tmp/x" 2>/dev/null); then expect "no packages" refused accepted; fi
rm -rf "$tmp/pkgs/armv7"
if (assets "$tmp/pkgs" 1.2.3 "$tmp/x" 2>/dev/null); then expect "a missing family" refused accepted; fi
rm "$tmp/pkgs/aarch64/uniwrt-1.2.3.apk"
if (assets "$tmp/pkgs" 1.2.3 "$tmp/x" 2>/dev/null); then expect "a missing format" refused accepted; fi

# The newest releases with packages: downloaded (here from a stub of gh), checked, placed.
for tag in v1.2.3 v1.2.4; do
  mkdir -p "$tmp/rel/$tag"
  for family in aarch64 armv7 x86_64; do
    for ext in apk ipk; do echo "$tag $family" >"$tmp/rel/$tag/uniwrt-${tag#v}-openwrt-$family.$ext"; done
  done
  (cd "$tmp/rel/$tag" && sha256sum uniwrt-* >SHA256SUMS)
done
published=$tmp/rel # not $tmp, which releases() has a local of
attest_fail=0
gh() {
  case $1 in
  api) printf '%s\n' v1.2.4 v1.2.3 ;;
  release) cp "$published/$3/"* "$7/" ;; # release download TAG --repo REPO --dir DIR …
  attestation) return "$attest_fail" ;;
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
# Restore the release, then check that a missing family and a missing attestation are refused.
(cd "$tmp/rel/v1.2.3" && sha256sum uniwrt-* >SHA256SUMS)
rm "$tmp/rel/v1.2.3/uniwrt-1.2.3-openwrt-armv7.apk"
(cd "$tmp/rel/v1.2.3" && sha256sum uniwrt-* >SHA256SUMS)
if (releases "$tmp/bad3" 2>/dev/null >&2); then expect "a release missing a family" refused accepted; fi
echo "v1.2.3 armv7" >"$tmp/rel/v1.2.3/uniwrt-1.2.3-openwrt-armv7.apk"
(cd "$tmp/rel/v1.2.3" && sha256sum uniwrt-* >SHA256SUMS)
attest_fail=1
if (releases "$tmp/bad4" 2>/dev/null >&2); then expect "a package without an attestation" refused accepted; fi
attest_fail=0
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

# The feed verification refuses a feed missing a family's index before touching Docker.
mkdir -p "$tmp/badfeed/keys" "$tmp/badfeed/apk" "$tmp/badfeed/ipk"
cp packaging/openwrt/keys/uniwrt.pem packaging/openwrt/keys/uniwrt.usign.pub "$tmp/badfeed/keys/"
if (verify "$tmp/badfeed" 2>/dev/null); then expect "an incomplete feed" refused accepted; fi
err=$( (verify "$tmp/badfeed") 2>&1 || true)
expect "an incomplete feed's message" "feed.sh: $tmp/badfeed lacks the aarch64 apk index" "$err"

# A feed whose apk key isn't the published key is refused before Docker too.
mkdir -p "$tmp/keyfeed/keys" "$tmp/keyfeed/apk" "$tmp/keyfeed/ipk"
printf 'not the published key\n' >"$tmp/keyfeed/keys/uniwrt.pem"
cp packaging/openwrt/keys/uniwrt.usign.pub "$tmp/keyfeed/keys/uniwrt.usign.pub"
err=$( (verify "$tmp/keyfeed") 2>&1 || true)
expect "a feed with another key" "feed.sh: $tmp/keyfeed/keys/uniwrt.pem isn't the published key" "$err"

# verify-feed-install.sh refuses feed-provided keys that aren't the committed ones before Docker.
mkdir -p "$tmp/wrongkeys/keys"
printf 'not the published key\n' >"$tmp/wrongkeys/keys/uniwrt.pem"
cp packaging/openwrt/keys/uniwrt.usign.pub "$tmp/wrongkeys/keys/uniwrt.usign.pub"
err=$( (scripts/verify-feed-install.sh "$tmp/wrongkeys") 2>&1 || true)
expect "verify-feed-install's key check" \
  "verify-feed-install.sh: $tmp/wrongkeys/keys/uniwrt.pem isn't the published key" "$err"

# FEED_KEYS explicitly names another key directory (what the package tests use); a release is
# never guessed from a version prefix, and a future release is still a release.
mkdir -p "$tmp/customkeys"
cp "$tmp/wrongkeys/keys/"* "$tmp/customkeys/"
err=$( (FEED_KEYS=$tmp/customkeys scripts/verify-feed-install.sh "$tmp/wrongkeys" 24.99.99) 2>&1 || true)
[[ $err == *"no pinned OpenWrt image for 24.99.99"* ]] ||
  expect "verify-feed-install's FEED_KEYS override" "no pinned image error" "$err"
err=$( (FEED_KEYS=$tmp/customkeys scripts/verify-feed-install.sh "$tmp/wrongkeys" --version 24.10.0 24.99.99) 2>&1 || true)
[[ $err == *"no pinned OpenWrt image for 24.99.99"* ]] ||
  expect "verify-feed-install's --version with a 24.* version" "no pinned image error" "$err"
err=$( (FEED_KEYS=$tmp/customkeys scripts/verify-feed-install.sh "$tmp/wrongkeys" 26.04.0) 2>&1 || true)
[[ $err == *"no pinned OpenWrt image for 26.04.0"* ]] ||
  expect "verify-feed-install's future release" "no pinned image error" "$err"

if ((fails)); then exit 1; fi
echo "feed.test.sh: ok"
