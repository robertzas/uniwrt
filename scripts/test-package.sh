#!/usr/bin/env bash
# Installs the controller's OpenWrt packages on OpenWrt booted with procd (D-164; TESTING.md,
# Packages): the ipk on 24.10, the apk on 25.12. For each release: the install check refuses
# another CPU's package (aarch64's), which doesn't start (apk installs its files all the same); an install starts the service, which answers its health
# check; a changed setting restarts it there; an upgrade keeps it running and enabled; removal
# stops and disables it and keeps its data.
# Usage: scripts/test-package.sh BIN_DIR [image…]   (BIN_DIR holds uniwrt-amd64 and uniwrt-arm64)
set -euo pipefail
cd "$(dirname "$0")/.."

(($# >= 1)) || { echo "usage: scripts/test-package.sh BIN_DIR [image…]" >&2 && exit 2; }
bin_dir=$1
shift
images=("$@")
if ((${#images[@]} == 0)); then
  images=(openwrt/rootfs:x86-64-24.10.8 openwrt/rootfs:x86-64-25.12.6)
fi

container=''
pkgs=$(mktemp -d)
cleanup() {
  if [[ -n $container ]]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  rm -rf "$pkgs"
}
trap cleanup EXIT

# Two versions of the same binary, for the upgrade.
scripts/package.sh 0.0.0-dev.1 "$bin_dir" "$pkgs/1" x86_64 aarch64 >/dev/null
scripts/package.sh 0.0.0-dev.2 "$bin_dir" "$pkgs/2" x86_64 >/dev/null

fail() {
  echo "FAIL ($image): $*" >&2
  on 'logread -e uniwrt | tail -n 30' >&2 || true
  exit 1
}
on() { docker exec "$container" /bin/sh -c "$1"; }
# A package manager's command, its output shown only when it fails.
quiet_on() {
  local out
  out=$(on "$1" 2>&1) || { echo "$out" >&2 && return 1; }
}
# CONDITION [TRIES]: polls a shell condition on the node every half second.
until_on() {
  local tries=${2:-120}
  for _ in $(seq "$tries"); do
    if on "$1" >/dev/null 2>&1; then return 0; fi
    sleep 0.5
  done
  return 1
}
# The pid procd runs the service as, or nothing.
pid() { on "ubus call service list '{\"name\":\"uniwrt\"}' | jsonfilter -e '@.uniwrt.instances.instance1.pid'" 2>/dev/null || true; }

for image in "${images[@]}"; do
  echo "== $image"
  case ${image##*-} in
  24.*) file=uniwrt_0.0.0_git%s_all.ipk install='opkg install' remove='opkg remove uniwrt' ;;
  *) file=uniwrt-0.0.0_git%s.apk install='apk add --no-network --allow-untrusted' remove='apk del --no-network uniwrt' ;;
  esac
  # shellcheck disable=SC2059 # the file name's pattern
  first=$(printf "$file" 1) && second=$(printf "$file" 2)
  container=$(docker run -d --rm --network bridge --cap-add NET_ADMIN "$image" /sbin/init)
  until_on 'ubus call system board' 150 || fail "procd did not come up"
  docker cp "$pkgs/1/x86_64/$first" "$container:/tmp/$first"
  docker cp "$pkgs/2/x86_64/$second" "$container:/tmp/$second"
  docker cp "$pkgs/1/aarch64/$first" "$container:/tmp/aarch64-$first"

  # Another CPU's package: refused, not started, removed.
  if on "$install /tmp/aarch64-$first" >/dev/null 2>&1; then
    fail "installed the aarch64 package"
  fi
  sleep 1
  on '! pidof uniwrt && ! /etc/init.d/uniwrt enabled 2>/dev/null' || fail "a refused package was started"
  on "$remove" >/dev/null 2>&1 || true
  on 'test ! -e /usr/bin/uniwrt' || fail "the refused package's binary stayed"

  # Installed: enabled, started, healthy, its data private, its log in logd.
  quiet_on "$install /tmp/$first" || fail "the install failed"
  until_on '/usr/bin/uniwrt healthcheck' || fail "no health after the install"
  on '/etc/init.d/uniwrt enabled' || fail "not enabled"
  [[ $(on 'ls -ld /opt/uniwrt | cut -c1-10') == drwx------ ]] || fail "the data directory isn't private"
  until_on 'logread -e uniwrt | grep -q .' 20 || fail "nothing in logd"

  # A changed setting restarts it with that setting.
  before=$(pid)
  on 'uci set uniwrt.main.http_listen=0.0.0.0:8081 && uci commit uniwrt && /etc/init.d/uniwrt reload'
  until_on '/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081' || fail "no health on the new port"
  [[ $(pid) != "$before" ]] || fail "the reload didn't restart it"

  # Upgraded: still enabled and running, the changed setting kept.
  quiet_on "$install /tmp/$second" || fail "the upgrade failed"
  on '/etc/init.d/uniwrt enabled' || fail "the upgrade disabled it"
  until_on '/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081' || fail "no health after the upgrade"
  [[ $(on 'uci get uniwrt.main.http_listen') == 0.0.0.0:8081 ]] || fail "the upgrade lost the setting"

  # Removed: stopped, disabled, its files gone, its data kept.
  quiet_on "$remove" || fail "the removal failed"
  until_on '! pidof uniwrt' 40 || fail "still running after the removal"
  on 'test ! -e /usr/bin/uniwrt && test ! -e /etc/init.d/uniwrt' || fail "files left after the removal"
  on '! ls /etc/rc.d | grep -q uniwrt' || fail "still enabled after the removal"
  on 'test -f /opt/uniwrt/master.key' || fail "the removal took the data"

  docker rm -f "$container" >/dev/null
  container=''
  echo "ok"
done
