#!/usr/bin/env bash
# Tests scripts/package.sh's version mapping and the packages' install check
# (packaging/openwrt/scripts/preinst), postinst restart policy and prerm on a fake router,
# without Docker.
# scripts/test-package.sh installs the packages on OpenWrt.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/package.sh
source scripts/package.sh

fails=0
expect() {
  if [[ $3 != "$2" ]]; then
    echo "FAIL $1: expected '$2', got '$3'"
    fails=1
  fi
}

expect release "0.187.6" "$(pkg_version 0.187.6)"
expect "CI's development build" "0.0.0_git123" "$(pkg_version 0.0.0-dev.123+abc1234)"
expect "a local build" "0.0.0_git0" "$(pkg_version 0.0.0-dev)"
if (pkg_version 1.2 2>/dev/null); then expect "not a version" refused accepted; fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/proc" "$tmp/root/tmp" "$tmp/root/usr/bin"
# FAMILY MACHINE MEM_KB FREE_KB CPU_FEATURES: runs the install check on that router; its status.
router() {
  printf 'MemTotal:       %s kB\nMemFree:          1000 kB\n' "$3" >"$tmp/proc/meminfo"
  printf 'processor\t: 0\nFeatures\t: %s\n' "$5" >"$tmp/proc/cpuinfo"
  sed "s/@FAMILY@/$1/" packaging/openwrt/scripts/preinst >"$tmp/preinst"
  local status=0
  UNIWRT_TEST_PROC=$tmp/proc UNIWRT_TEST_ROOT=$tmp/root UNIWRT_TEST_MACHINE=$2 \
    UNIWRT_TEST_FREE_KB=$4 sh "$tmp/preinst" 2>"$tmp/err" || status=$?
  echo "$status"
}
# NAME STATUS [MESSAGE]: the last check's status, its message, and the marker postinst reads.
outcome() {
  local status=$2
  expect "$1" "$2" "$status_got"
  if [[ $status == 0 ]]; then
    [[ ! -e $tmp/root/var/run/uniwrt/refused ]] || expect "$1: the marker" absent present
  else
    [[ -e $tmp/root/var/run/uniwrt/refused ]] || expect "$1: the marker" present absent
    grep -q "$3" "$tmp/err" || expect "$1: the message" "$3" "$(cat "$tmp/err")"
  fi
}
big=524288 room=1048576

status_got=$(router x86_64 x86_64 $big $room '')
outcome "an x86_64 router" 0
status_got=$(router aarch64 aarch64 $big $room 'fp asimd')
outcome "an aarch64 router" 0
status_got=$(router aarch64 x86_64 $big $room '')
outcome "another CPU" 1 "for aarch64 CPUs, and this router's is x86_64"
status_got=$(router armv7 armv7l $big $room 'half thumb fastmult vfp edsp neon vfpv3 tls vfpv4')
outcome "an armv7 router with VFPv4" 0
status_got=$(router armv7 armv8l $big $room 'half thumb vfp vfpv3d16')
outcome "a 64-bit CPU running 32-bit OpenWrt" 0
status_got=$(router armv7 armv7l $big $room 'half thumb fastmult edsp')
outcome "an armv7 router without a VFP" 1 "no VFPv3"
status_got=$(router x86_64 x86_64 131072 $room '')
outcome "128 MB of RAM" 1 "at least 256 MB of RAM, and this one has 128 MB"
status_got=$(router x86_64 x86_64 245000 $room '')
outcome "a 256 MB router" 0
status_got=$(router x86_64 x86_64 $big 51200 '')
outcome "50 MB free" 1 "about 100 MB free"
touch "$tmp/root/usr/bin/uniwrt"
status_got=$(router x86_64 x86_64 $big 51200 '')
outcome "an upgrade, 50 MB free" 0
rm "$tmp/root/usr/bin/uniwrt"
mkdir -p "$tmp/root/var/run/uniwrt"
touch "$tmp/root/var/run/uniwrt/force"
status_got=$(router aarch64 mips $big 0 '')
outcome "forced" 0
rm "$tmp/root/var/run/uniwrt/force"
status_got=$(IPKG_INSTROOT=/build router aarch64 mips 0 0 '')
outcome "an image build" 0

# apk-tools 3 ignores a failed hook's status: the refusal must stop the apk process (the
# hook's parent) itself before it can unpack the files.
status_got=0
UNIWRT_TEST_PROC=$tmp/proc UNIWRT_TEST_ROOT=$tmp/root UNIWRT_TEST_MACHINE=x86_64 \
  UNIWRT_TEST_FREE_KB=$room sh -c 'APK_PACKAGE=uniwrt APK_SCRIPT=pre-install sh "$1"; :' \
  sh "$tmp/preinst" 2>/dev/null || status_got=$?
expect "an apk refusal terminates its parent" 143 "$status_got"
rm -f "$tmp/root/var/run/uniwrt/refused"

# postinst: a service that was running before the package's postinst is restarted after
# default_postinst; a fresh install is only started (not immediately restarted); a refusal
# marker leaves it off and is removed.
pkgroot=$tmp/pkgroot
mkdir -p "$pkgroot/lib" "$pkgroot/etc/init.d" "$pkgroot/var/run/uniwrt"
cat >"$pkgroot/etc/init.d/uniwrt" <<'EOF'
#!/bin/sh
case $1 in
running) [ -e "$UNIWRT_TEST_ROOT/running" ] ;;
start)
  echo start >>"$UNIWRT_TEST_ROOT/init.log"
  : >"$UNIWRT_TEST_ROOT/running"
  ;;
restart)
  echo restart >>"$UNIWRT_TEST_ROOT/init.log"
  : >"$UNIWRT_TEST_ROOT/running"
  ;;
*) exit 1 ;;
esac
EOF
chmod +x "$pkgroot/etc/init.d/uniwrt"
cat >"$pkgroot/lib/functions.sh" <<'EOF'
default_postinst() {
  echo default_postinst >>"$root/calls"
  "$root/etc/init.d/uniwrt" start
}
EOF
run_postinst() {
  : >"$pkgroot/calls"
  : >"$pkgroot/init.log"
  local postinst_status=0
  IPKG_INSTROOT='' UNIWRT_TEST_ROOT=$pkgroot sh packaging/openwrt/scripts/postinst \
    2>"$tmp/posterr" || postinst_status=$?
  echo "$postinst_status"
}
rm -f "$pkgroot/running"
status_got=$(run_postinst)
expect "a fresh install's postinst" 0 "$status_got"
expect "a fresh install's init calls" "start" "$(tr '\n' ' ' <"$pkgroot/init.log" | sed 's/ $//')"
grep -qx default_postinst "$pkgroot/calls" || expect "default_postinst ran" present missing
: >"$pkgroot/running"
status_got=$(run_postinst)
expect "an upgrade's postinst" 0 "$status_got"
expect "an upgrade's init calls" "start restart" "$(tr '\n' ' ' <"$pkgroot/init.log" | sed 's/ $//')"
touch "$pkgroot/var/run/uniwrt/refused"
status_got=$(run_postinst)
expect "a refused postinst" 1 "$status_got"
[[ ! -e $pkgroot/var/run/uniwrt/refused ]] || expect "a refused postinst's marker" absent present
expect "a refused postinst's init calls" "" "$(tr '\n' ' ' <"$pkgroot/init.log" | sed 's/ $//')"
grep -q "failed the install check" "$tmp/posterr" ||
  expect "a refused postinst's message" "failed the install check" "$(cat "$tmp/posterr")"
touch "$pkgroot/var/run/uniwrt/refused"
: >"$pkgroot/init.log"
status_got=0
IPKG_INSTROOT='' UNIWRT_TEST_ROOT=$pkgroot PKG_UPGRADE=1 sh packaging/openwrt/scripts/postinst \
  2>"$tmp/posterr" || status_got=$?
expect "a refused upgrade's postinst" 1 "$status_got"
grep -q "upgrade was refused" "$tmp/posterr" ||
  expect "a refused upgrade's message" "upgrade was refused" "$(cat "$tmp/posterr")"
if grep -q "apk del" "$tmp/posterr"; then
  expect "a refused upgrade's message doesn't remove the package" absent present
fi
expect "a refused upgrade's init calls" "" "$(tr '\n' ' ' <"$pkgroot/init.log" | sed 's/ $//')"

# prerm: an upgrade leaves the service running for the new postinst (and a refused upgrade),
# while a removal runs OpenWrt's default_prerm.
preroot=$tmp/preroot
mkdir -p "$preroot/lib"
cat >"$preroot/lib/functions.sh" <<'EOF'
default_prerm() { echo default_prerm >>"$root/calls"; }
EOF
run_prerm() {
  : >"$preroot/calls"
  local status=0
  IPKG_INSTROOT=$preroot sh packaging/openwrt/scripts/prerm "$@" 2>"$tmp/prermerr" || status=$?
  echo "$status"
}
status_got=$(run_prerm upgrade 2.0)
expect "an upgrade's prerm" 0 "$status_got"
[[ ! -s $preroot/calls ]] || expect "an upgrade's prerm" "" "$(cat "$preroot/calls")"
status_got=$(run_prerm remove)
expect "a removal's prerm" 0 "$status_got"
grep -qx default_prerm "$preroot/calls" || expect "a removal's default_prerm" present missing

# The staged scripts and the apk hooks: the install check runs on install and upgrade, and the
# post-upgrade script is the postinst with PKG_UPGRADE=1.
mkdir -p "$tmp/bin" "$tmp/out"
touch "$tmp/bin/uniwrt-amd64"
BIN_DIR=$tmp/bin
EPOCH=0
VERSION=1.0.0
stage=$tmp/stage
stage_files x86_64 "$stage"
grep -qx 'export PKG_UPGRADE=1' "$stage/scripts/post-upgrade" || expect "post-upgrade" "PKG_UPGRADE=1" absent
docker() { printf '%s\n' "$@" >"$tmp/docker.args"; }
build_apk x86_64 "$stage" "$tmp/out"
grep -qF 'pre-install:/stage/scripts/preinst' "$tmp/docker.args" ||
  expect "apk pre-install hook" "preinst" missing
grep -qF 'pre-upgrade:/stage/scripts/preinst' "$tmp/docker.args" ||
  expect "apk pre-upgrade hook" "preinst" missing
grep -qF 'post-upgrade:/stage/scripts/post-upgrade' "$tmp/docker.args" ||
  expect "apk post-upgrade hook" "post-upgrade" missing

if ((fails)); then exit 1; fi
echo "package: ok"
