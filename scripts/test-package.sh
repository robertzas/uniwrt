#!/usr/bin/env bash
# Installs the controller's OpenWrt packages on OpenWrt booted with procd (D-164, D-165; TESTING.md,
# Packages): the ipk on 24.10, the apk on 25.12, from a feed signed with throwaway keys
# (scripts/feed.sh). For each release: the install check refuses another CPU's package
# (aarch64's), which doesn't start (apk installs its files all the same); the feed is refused
# until its key is trusted, and a package that doesn't match its index is refused; an install
# from the feed starts the service, which answers its health check; a changed setting restarts it
# there; an upgrade from the feed runs the install check (apk's pre-upgrade hook), restarts the
# running controller on the new binary, keeps it enabled and the setting; a refused upgrade
# (another CPU's package) leaves the installed version, binary, running process and service
# as they were; turning management on writes its own keep list beside the package's without
# clobbering it, and turning it off keeps the package's; removal stops and
# disables it and keeps its data. With a release build (a development build serves without the
# launcher), the launcher under procd (M10.3c3): a staged release's trial is confirmed; the
# launcher killed outright takes its controller along and procd starts both again; a stop stops
# both; self-upgrade off keeps the staged release running; a trial without room to copy the
# database is rejected unstarted while the confirmed release runs on. A firmware upgrade with an
# image that lacks the package (D-166): sysupgrade keeps the controller's files and the
# launcher's rollback snapshot but not its caches, and the package goes back in from the feed
# over the files restored without it. /opt/uniwrt is a small tmpfs.
# Usage: scripts/test-package.sh BIN_DIR [image…]
#   (BIN_DIR holds uniwrt-amd64, uniwrt-arm64 and uniwrt-armv7)
set -euo pipefail
cd "$(dirname "$0")/.."
# The pinned OpenWrt images (scripts/pins.sh); a run is reproducible across the test matrix.
# shellcheck source=scripts/pins.sh
source scripts/pins.sh

(($# >= 1)) || {
  echo "usage: scripts/test-package.sh BIN_DIR [image…] (BIN_DIR holds uniwrt-amd64, uniwrt-arm64 and uniwrt-armv7)" >&2
  exit 2
}
bin_dir=$1
shift
images=("$@")
if ((${#images[@]} == 0)); then
  for release in "${OPENWRT_RELEASES[@]}"; do images+=("$(openwrt_image "$release")"); done
fi

container=''
pkgs=$(mktemp -d)
cleanup() {
  if [[ -n $container ]]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  rm -rf "$pkgs"
}
trap cleanup EXIT

# Two versions of the same binary, for the upgrade, and the feeds: the first version, a tampered
# copy (its packages swapped after signing for others of that name and version, from a changed
# binary), an apk-only tampered copy (so the container's signed-index APK check is exercised
# without the host IPK check tripping first), then both versions. A feed always holds all three
# families and both formats.
scripts/package.sh 0.0.0-dev.1 "$bin_dir" "$pkgs/1" x86_64 aarch64 armv7 >/dev/null
scripts/package.sh 0.0.0-dev.2 "$bin_dir" "$pkgs/2" x86_64 aarch64 >/dev/null
scripts/feed.sh keys "$pkgs/keys" >/dev/null
export FEED_KEYS=$pkgs/keys FEED_APK_KEY=$pkgs/keys/apk.pem FEED_USIGN_KEY=$pkgs/keys/usign.sec
for family in aarch64 armv7 x86_64; do
  mkdir -p "$pkgs/in1/$family" "$pkgs/in2/$family"
  cp "$pkgs/1/$family/"* "$pkgs/in1/$family/"
  cp "$pkgs/1/$family/"* "$pkgs/in2/$family/"
done
cp "$pkgs/2/x86_64/"* "$pkgs/in2/x86_64/"
scripts/feed.sh build "$pkgs/in1" "$pkgs/feed1" >/dev/null
scripts/feed.sh build "$pkgs/in2" "$pkgs/feed2" >/dev/null
cp -R "$pkgs/feed1" "$pkgs/tampered"
cp -R "$pkgs/feed1" "$pkgs/tampered-apk"
mkdir "$pkgs/evil-bin"
cp "$bin_dir/uniwrt-amd64" "$pkgs/evil-bin/" && printf x >>"$pkgs/evil-bin/uniwrt-amd64"
scripts/package.sh 0.0.0-dev.1 "$pkgs/evil-bin" "$pkgs/evil" x86_64 >/dev/null
cp "$pkgs/evil/x86_64/uniwrt-0.0.0_git1.apk" "$pkgs/tampered/apk/x86_64/"
cp "$pkgs/evil/x86_64/uniwrt_0.0.0_git1_all.ipk" "$pkgs/tampered/ipk/x86_64/"
cp "$pkgs/evil/x86_64/uniwrt-0.0.0_git1.apk" "$pkgs/tampered-apk/apk/x86_64/"

# The feed verifier accepts the signed feeds and refuses the tampered ones: the mixed tamper
# trips the host IPK check; the apk-only tamper passes every host check and reaches the
# container's signed-index APK verification (package size and content hash), which refuses it.
scripts/feed.sh verify "$pkgs/feed1" >/dev/null
scripts/feed.sh verify "$pkgs/feed2" >/dev/null
if scripts/feed.sh verify "$pkgs/tampered" >/dev/null 2>&1; then
  echo "FAIL: feed.sh verify accepted the tampered feed" >&2
  exit 1
fi
if err=$(scripts/feed.sh verify "$pkgs/tampered-apk" 2>&1 >/dev/null); then
  echo "FAIL: feed.sh verify accepted the apk-only tampered feed" >&2
  exit 1
fi
[[ $err == *"the apk index or its packages are invalid"* ]] || {
  echo "FAIL: the apk-only tamper didn't reach the container's APK verification: $err" >&2
  exit 1
}
echo "== verify-feed-install.sh on the signed feed"
scripts/verify-feed-install.sh "$pkgs/feed2"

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
# FEED: the command that points the package manager at that feed and reads its index.
# shellcheck disable=SC2059 # use_feed is the pattern
feed() { printf "$use_feed" "$1"; }
# The pid procd runs the service as, or nothing.
pid() { on "ubus call service list '{\"name\":\"uniwrt\"}' | jsonfilter -e '@.uniwrt.instances.instance1.pid'" 2>/dev/null || true; }
# PID: the first child of that process, or nothing.
child() { on "grep -l '^PPid:[[:space:]]*$1\$' /proc/[0-9]*/status 2>/dev/null | head -n 1 | cut -d/ -f3" || true; }
# PID: the binary that process runs.
exe() { on "readlink /proc/$1/exe" 2>/dev/null || true; }
# PID: waits until procd runs the service as another process.
until_restarted() {
  for _ in $(seq 120); do
    [[ -n $(pid) && $(pid) != "$1" ]] && return 0
    sleep 0.5
  done
  return 1
}

# The launcher under procd (D-123, M10.3c3), once the service listens on 8081. 99.0.0 and 99.0.1
# are copies of the package's binary, staged as the controller would stage newer releases.
launcher_checks() {
  local health='/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081' state=/opt/uniwrt/bin/state.json
  local launcher controller
  on "mkdir -p /opt/uniwrt/bin && cp /usr/bin/uniwrt /opt/uniwrt/bin/uniwrt-99.0.0 &&
    echo '{\"trial\": \"99.0.0\"}' >$state && /etc/init.d/uniwrt restart"
  until_on "grep -q '\"current\": \"99.0.0\"' $state" 480 || fail "the staged release's trial wasn't confirmed"
  until_on "$health" || fail "no health on the staged release"
  launcher=$(pid)
  controller=$(child "$launcher")
  [[ -n $controller && $(exe "$controller") == /opt/uniwrt/bin/uniwrt-99.0.0 ]] ||
    fail "the launcher doesn't run the staged release"

  # Killed outright: its controller follows it, and procd starts both again.
  on "kill -9 $launcher"
  until_on "[ ! -e /proc/$controller ] || grep -q '^State:[[:space:]]*Z' /proc/$controller/status" 20 ||
    fail "the controller outlived its launcher"
  until_restarted "$launcher" || fail "procd didn't start the launcher again"
  until_on "$health" || fail "no health after procd started the launcher again"

  # A stop stops both.
  on '/etc/init.d/uniwrt stop'
  until_on '! pidof uniwrt uniwrt-99.0.0' 40 || fail "a stop left a process"
  on '/etc/init.d/uniwrt start'
  until_on "$health" || fail "no health after a start"

  # Self-upgrade off: no more installs, but the release installed while it was on runs on.
  launcher=$(pid)
  on 'uci set uniwrt.main.self_upgrade=off && uci commit uniwrt && /etc/init.d/uniwrt reload'
  until_restarted "$launcher" || fail "turning self-upgrade off didn't restart it"
  until_on "$health" || fail "no health with self-upgrade off"
  [[ $(exe "$(child "$(pid)")") == /opt/uniwrt/bin/uniwrt-99.0.0 ]] ||
    fail "self-upgrade off didn't keep the installed release"
  on 'uci set uniwrt.main.self_upgrade=on && uci commit uniwrt && /etc/init.d/uniwrt reload'

  # A trial without room for the database's copy: rejected unstarted, 99.0.0 runs on.
  on "cp /usr/bin/uniwrt /opt/uniwrt/bin/uniwrt-99.0.1 &&
    sed -i 's/\"trial\": null/\"trial\": \"99.0.1\"/' $state &&
    free=\$(df -k /opt/uniwrt | awk 'NR == 2 { print \$4 }') &&
    dd if=/dev/zero of=/opt/uniwrt/filler bs=1024 count=\$((free - 8192)) 2>/dev/null &&
    /etc/init.d/uniwrt restart"
  until_on "grep -q 'be copied before its trial' $state" 60 || fail "a trial without room wasn't rejected"
  until_on "$health" || fail "no health after a trial without room"
  [[ $(exe "$(child "$(pid)")") == /opt/uniwrt/bin/uniwrt-99.0.0 ]] ||
    fail "the confirmed release didn't run on after a trial without room"
  on 'rm -f /opt/uniwrt/filler'
  echo "the launcher's checks passed"
}

for image in "${images[@]}"; do
  release=$(image_release "$image")
  echo "== $image"
  case $release in
  24.*)
    file=uniwrt_0.0.0_git1_all.ipk install='opkg install' remove='opkg remove uniwrt'
    # The guide's steps (guide/install.md), with a local feed in place of OpenWrt's own.
    no_distfeeds='rm /etc/opkg/distfeeds.conf'
    use_feed='echo "src/gz uniwrt file:///tmp/%s/ipk/x86_64" >/etc/opkg/customfeeds.conf && opkg update'
    trust='opkg-key add /tmp/feed1/keys/uniwrt.usign.pub'
    from_feed='opkg install uniwrt' upgrade='opkg upgrade uniwrt' installed='opkg list-installed uniwrt'
    reinstall='opkg install --force-overwrite uniwrt' feed_line=/etc/opkg/customfeeds.conf
    ;;
  *)
    file=uniwrt-0.0.0_git1.apk install='apk add --no-network --allow-untrusted' remove='apk del --no-network uniwrt'
    no_distfeeds=': >/etc/apk/repositories.d/distfeeds.list'
    use_feed='echo /tmp/%s/apk/x86_64/packages.adb >/etc/apk/repositories.d/customfeeds.list && apk update'
    trust='cp /tmp/feed1/keys/uniwrt.pem /etc/apk/keys/uniwrt.pem'
    from_feed='apk add uniwrt' upgrade='apk upgrade uniwrt' installed='apk list --installed uniwrt'
    reinstall='apk add uniwrt' feed_line=/etc/apk/repositories.d/customfeeds.list
    ;;
  esac
  container=$(docker run -d --rm --network bridge --cap-add NET_ADMIN \
    --tmpfs /opt/uniwrt:rw,exec,size=256m "$image" /sbin/init)
  until_on 'ubus call system board' 150 || fail "procd did not come up"
  docker cp "$pkgs/1/aarch64/$file" "$container:/tmp/aarch64-$file"
  file2=${file/git1/git2}
  docker cp "$pkgs/2/aarch64/$file2" "$container:/tmp/aarch64-$file2"
  docker cp node-agent/txn "$container:/tmp/footprint"
  for f in feed1 feed2 tampered; do docker cp "$pkgs/$f" "$container:/tmp/$f"; done

  # Another CPU's package: refused, not started, removed.
  if on "$install /tmp/aarch64-$file" >/dev/null 2>&1; then
    fail "installed the aarch64 package"
  fi
  sleep 1
  on '! pidof uniwrt && ! /etc/init.d/uniwrt enabled 2>/dev/null' || fail "a refused package was started"
  on "$remove" >/dev/null 2>&1 || true
  on 'test ! -e /usr/bin/uniwrt' || fail "the refused package's binary stayed"

  # The feed: refused until its key is trusted; a package that isn't the one its index names, refused.
  on "$no_distfeeds"
  on "$(feed tampered)" >/dev/null 2>&1 || true
  if on "$from_feed" >/dev/null 2>&1; then fail "installed from a feed whose key isn't trusted"; fi
  on "$trust" >/dev/null
  quiet_on "$(feed tampered)" || fail "the tampered feed's index was refused"
  if on "$from_feed" >/dev/null 2>&1; then fail "installed a tampered package"; fi
  on "$remove" >/dev/null 2>&1 || true
  on 'test ! -e /usr/bin/uniwrt' || fail "a tampered package's binary is there"

  # Installed from the feed: enabled, started, healthy, its data private, its log in logd.
  quiet_on "$(feed feed1)" || fail "the feed's index was refused"
  quiet_on "$from_feed" || fail "the install failed"
  until_on '/usr/bin/uniwrt healthcheck' || fail "no health after the install"
  on '/etc/init.d/uniwrt enabled' || fail "not enabled"
  [[ $(on 'ls -ld /opt/uniwrt | cut -c1-10') == drwx------ ]] || fail "the data directory isn't private"
  until_on 'logread -e uniwrt | grep -q .' 20 || fail "nothing in logd"

  # Management's footprint writes its own keep list (D-069): turning management on doesn't
  # clobber the package's list, and turning it off keeps the package's list too.
  quiet_on 'chmod 755 /tmp/footprint/txn /tmp/footprint/uniwrt-guard && echo test >/tmp/footprint/VERSION &&
    sh /tmp/footprint/txn install /tmp/footprint' || fail "the footprint didn't install"
  kept=$(on 'sysupgrade -l')
  for f in /usr/bin/uniwrt /etc/init.d/uniwrt /lib/upgrade/keep.d/uniwrt \
    /opt/uniwrt/uniwrt.db /opt/uniwrt/master.key /etc/uniwrt/txn \
    /etc/init.d/uniwrt-guard /etc/hotplug.d/iface/90-uniwrt /lib/upgrade/keep.d/uniwrt-txn "$feed_line"; do
    grep -qx "$f" <<<"$kept" || fail "sysupgrade doesn't keep $f with management on"
  done
  quiet_on 'sh /etc/uniwrt/txn uninstall' || fail "the footprint didn't uninstall"
  on 'test -f /lib/upgrade/keep.d/uniwrt && test ! -e /lib/upgrade/keep.d/uniwrt-txn' ||
    fail "uninstalling management changed the package's keep list"

  # A refused upgrade (another CPU's newer package): the install check stops apk before the
  # files change (opkg stops by itself), so the version, binary, running service and pid stay.
  before=$(pid)
  sum=$(on 'sha256sum /usr/bin/uniwrt')
  if on "$install /tmp/aarch64-$file2" >/dev/null 2>&1; then
    fail "upgraded to the aarch64 package"
  fi
  sleep 1
  grep -q 0.0.0_git1 <<<"$(on "$installed")" || fail "a refused upgrade changed the installed version"
  [[ $(on 'sha256sum /usr/bin/uniwrt') == "$sum" ]] || fail "a refused upgrade replaced the binary"
  [[ $(pid) == "$before" ]] || fail "a refused upgrade restarted the controller"
  on '/etc/init.d/uniwrt enabled' || fail "a refused upgrade disabled the service"
  until_on '/usr/bin/uniwrt healthcheck' || fail "no health after a refused upgrade"

  # A changed setting restarts it with that setting.
  before=$(pid)
  on 'uci set uniwrt.main.http_listen=0.0.0.0:8081 && uci commit uniwrt && /etc/init.d/uniwrt reload'
  until_on '/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081' || fail "no health on the new port"
  [[ $(pid) != "$before" ]] || fail "the reload didn't restart it"

  # Upgraded from the feed: still enabled and running, the changed setting kept, and the new
  # binary running now (a restarted process). A refusal marker left in place proves the upgrade
  # ran the install check (preinst; apk's pre-upgrade hook clears it), since postinst would
  # otherwise refuse and leave the old process running.
  on 'mkdir -p /var/run/uniwrt && touch /var/run/uniwrt/refused'
  before=$(pid)
  quiet_on "$(feed feed2)" || fail "the second feed's index was refused"
  quiet_on "$upgrade" || fail "the upgrade failed"
  grep -q 0.0.0_git2 <<<"$(on "$installed")" || fail "the upgrade didn't install the second version"
  on '/etc/init.d/uniwrt enabled' || fail "the upgrade disabled it"
  until_restarted "$before" || fail "the upgrade didn't restart the running controller"
  [[ $(exe "$(pid)") == /usr/bin/uniwrt ]] || fail "the restarted controller doesn't run the new binary"
  on 'test ! -e /var/run/uniwrt/refused' || fail "the upgrade didn't run the install check"
  until_on '/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081' || fail "no health after the upgrade"
  [[ $(on 'uci get uniwrt.main.http_listen') == 0.0.0.0:8081 ]] || fail "the upgrade lost the setting"

  if [[ $(on '/usr/bin/uniwrt version --json | jsonfilter -e @.version') =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    launcher_checks
  else
    echo "the launcher's checks skipped: a development build"
  fi

  # A firmware upgrade with an image that lacks the package (ASU's, OpenWrt's own; D-166):
  # sysupgrade keeps the controller's files, not its caches or backups. Restored without the
  # package, as the first boot after a flash restores sysupgrade's backup, they start the
  # controller, and the package goes back in over them from the feed, its data kept.
  health='/usr/bin/uniwrt healthcheck --http-listen 127.0.0.1:8081'
  key_sum=$(on 'sha256sum /opt/uniwrt/master.key')
  on 'mkdir -p /opt/uniwrt/backups /opt/uniwrt/catalog /opt/uniwrt/bin/rollback &&
    touch /opt/uniwrt/backups/b /opt/uniwrt/catalog/c &&
    echo snapshot >/opt/uniwrt/bin/rollback/uniwrt.db'
  kept=$(on 'sysupgrade -l')
  for f in /usr/bin/uniwrt /etc/init.d/uniwrt /etc/config/uniwrt /lib/upgrade/keep.d/uniwrt \
    /opt/uniwrt/uniwrt.db /opt/uniwrt/master.key /opt/uniwrt/bin/rollback/uniwrt.db "$feed_line"; do
    grep -qx "$f" <<<"$kept" || fail "sysupgrade doesn't keep $f"
  done
  if grep -qE '^/opt/uniwrt/(backups|catalog)/' <<<"$kept"; then fail "sysupgrade keeps the caches"; fi
  quiet_on '/etc/init.d/uniwrt stop && sysupgrade -b /tmp/kept.tar.gz' || fail "sysupgrade's backup failed"
  quiet_on "$remove" || fail "the removal before the flash's restore failed"
  # Docker bind-mounts these, so they can't be replaced.
  on 'mkdir /tmp/kept && tar -xzf /tmp/kept.tar.gz -C /tmp/kept &&
    rm -f /tmp/kept/etc/hosts /tmp/kept/etc/hostname /tmp/kept/etc/resolv.conf &&
    cp -a /tmp/kept/. / && /etc/init.d/uniwrt start'
  until_on "$health" || fail "the kept files don't start the controller"
  [[ $(on 'cat /opt/uniwrt/bin/rollback/uniwrt.db') == snapshot ]] ||
    fail "sysupgrade's backup didn't keep the launcher's rollback snapshot"
  quiet_on "$reinstall" || fail "the package didn't go back in over the kept files"
  grep -q 0.0.0_git2 <<<"$(on "$installed")" || fail "the reinstall didn't install the package"
  on '/etc/init.d/uniwrt enabled' || fail "not enabled after the reinstall"
  until_on "$health" || fail "no health after the reinstall"
  [[ $(on 'sha256sum /opt/uniwrt/master.key') == "$key_sum" ]] || fail "the reinstall changed the master key"

  # Removed: stopped, disabled, its files gone, its data kept.
  quiet_on "$remove" || fail "the removal failed"
  until_on '! pidof uniwrt uniwrt-99.0.0' 40 || fail "still running after the removal"
  on 'test ! -e /usr/bin/uniwrt && test ! -e /etc/init.d/uniwrt' || fail "files left after the removal"
  on '! ls /etc/rc.d | grep -q uniwrt' || fail "still enabled after the removal"
  on 'test -f /opt/uniwrt/master.key' || fail "the removal took the data"

  docker rm -f "$container" >/dev/null 2>&1 || true
  container=''
  echo "ok"
done
