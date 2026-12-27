#!/usr/bin/env bash
# Tests scripts/package.sh's version mapping and the packages' install check
# (packaging/openwrt/scripts/preinst) on a fake router, without Docker. scripts/test-package.sh
# installs the packages on OpenWrt.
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

if ((fails)); then exit 1; fi
echo "package: ok"
