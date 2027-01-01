#!/usr/bin/env bash
# Installs uniwrt from a published signed feed on the pinned OpenWrt containers (TESTING.md,
# Packages), checking that the feed's keys are the published keys (the committed ones unless
# FEED_KEYS names another directory) and the service answers its health check. Run by CI's
# post-release `verify` job after scripts/feed.sh verify, and by scripts/test-package.sh on PRs.
# Usage: scripts/verify-feed-install.sh FEED [--version VERSION] [release…]
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/pins.sh
source scripts/pins.sh

usage() {
  echo "usage: scripts/verify-feed-install.sh FEED [--version VERSION] [release…]" >&2
  exit 2
}
(($# >= 1)) || usage
feed=$(realpath "$1")
shift
version=""
releases=()
while (($#)); do
  case $1 in
  --version)
    (($# >= 2)) || usage
    version=$2
    shift 2
    ;;
  --version=*)
    version=${1#*=}
    shift
    ;;
  -*)
    echo "verify-feed-install.sh: unknown option: $1" >&2
    usage
    ;;
  *)
    releases+=("$1")
    shift
    ;;
  esac
done
if ((${#releases[@]} == 0)); then releases=("${OPENWRT_RELEASES[@]}"); fi
[[ -f $feed/keys/uniwrt.pem && -f $feed/keys/uniwrt.usign.pub ]] ||
  { echo "verify-feed-install.sh: $feed has no keys" >&2; exit 1; }
# The feed's keys must be the published ones (the committed keys unless FEED_KEYS names another
# directory, as the throwaway-key package tests do): never trust a feed's own keys for this check.
keys=${FEED_KEYS:-packaging/openwrt/keys}
[[ -d $keys ]] || { echo "verify-feed-install.sh: no public keys in $keys" >&2; exit 1; }
keys=$(realpath "$keys")
[[ -f $keys/uniwrt.pem && -f $keys/uniwrt.usign.pub ]] ||
  { echo "verify-feed-install.sh: no public keys in $keys" >&2; exit 1; }
cmp -s "$feed/keys/uniwrt.pem" "$keys/uniwrt.pem" ||
  { echo "verify-feed-install.sh: $feed/keys/uniwrt.pem isn't the published key" >&2; exit 1; }
cmp -s "$feed/keys/uniwrt.usign.pub" "$keys/uniwrt.usign.pub" ||
  { echo "verify-feed-install.sh: $feed/keys/uniwrt.usign.pub isn't the published key" >&2; exit 1; }

container=''
cleanup() {
  if [[ -n $container ]]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

on() { docker exec "$container" /bin/sh -c "$1"; }
until_on() {
  local tries=${2:-120} _
  for _ in $(seq "$tries"); do
    if on "$1" >/dev/null 2>&1; then return 0; fi
    sleep 0.5
  done
  return 1
}

for release in "${releases[@]}"; do
  image=$(openwrt_image "$release")
  echo "== $release ($image)"
  container=$(docker run -d --rm --network none --cap-add NET_ADMIN \
    --tmpfs /opt/uniwrt:rw,exec,size=256m -v "$feed:/feed:ro" "$image" /sbin/init)
  until_on 'ubus call system board' 150 || {
    echo "procd did not come up on $release" >&2
    docker logs "$container" >&2 || true
    exit 1
  }
  case $release in
  24.*)
    on 'rm -f /etc/opkg/distfeeds.conf
      echo "src/gz uniwrt file:///feed/ipk/x86_64" >/etc/opkg/customfeeds.conf
      cp /feed/keys/uniwrt.usign.pub /tmp/uniwrt.pub && opkg-key add /tmp/uniwrt.pub
      opkg update && opkg install uniwrt'
    ;;
  *)
    on ': >/etc/apk/repositories.d/distfeeds.list
      cp /feed/keys/uniwrt.pem /etc/apk/keys/uniwrt.pem
      echo /feed/apk/x86_64/packages.adb >/etc/apk/repositories.d/customfeeds.list
      apk update && apk add uniwrt'
    ;;
  esac
  until_on '/usr/bin/uniwrt healthcheck' 120 || {
    echo "no health after installing from $feed on $release" >&2
    docker logs "$container" >&2 || true
    exit 1
  }
  on '/etc/init.d/uniwrt enabled' || { echo "uniwrt isn't enabled on $release" >&2; exit 1; }
  if [[ -n $version ]]; then
    installed=$(on '/usr/bin/uniwrt version --json | jsonfilter -e @.version')
    if [[ $installed != "$version" ]]; then
      echo "installed $installed, expected $version on $release" >&2
      exit 1
    fi
  fi
  docker rm -f "$container" >/dev/null 2>&1 || true
  container=''
done
echo "published feed installed on ${releases[*]}"
