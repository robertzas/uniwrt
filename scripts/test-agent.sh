#!/usr/bin/env bash
# Runs the agent tests against OpenWrt booted with procd (TESTING.md, Agent): for each OpenWrt
# rootfs image, boots a container with a random root password and runs crates/node/tests/agent.rs,
# crates/engine/tests/agent.rs and crates/jobs/tests/agent.rs against it one at a time (the tests
# share the node and some change config, the agent bundle and procd state), then
# crates/node/tests/txn.rs one test at a time (transactions change the node), the boot test
# last (it restarts the container), then crates/node/tests/ztp.rs (a zero-touch first boot).
# The engine's agent test measures the agent's memory, which scripts/perf.sh checks (D-149).
# Usage: scripts/test-agent.sh [image…]
set -euo pipefail
cd "$(dirname "$0")/.."
# The pinned OpenWrt images (scripts/pins.sh); a run is reproducible across the test matrix.
# shellcheck source=scripts/pins.sh
source scripts/pins.sh

# The releases in the test matrix (TESTING.md); pass images to override them.
images=("$@")
if ((${#images[@]} == 0)); then
  for release in "${OPENWRT_RELEASES[@]}"; do images+=("$(openwrt_image "$release")"); done
fi

container=''
perf=$(mktemp -d)
cleanup() {
  if [[ -n $container ]]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  rm -rf "$perf"
}
trap cleanup EXIT

# Runs as PID 1 before procd takes over: sets the root password ($0), and leaves a uci-defaults
# script that puts the container's address on lan once the first boot has generated the
# network config (netifd would otherwise move the container to 192.168.1.1). NET_ADMIN lets
# netifd configure the container's network, so `network.interface` reports real state.
# shellcheck disable=SC2016 # expanded by the container's shell
setup='
  printf "%s\n%s\n" "$0" "$0" | passwd root >/dev/null 2>&1
  address=$(ip -4 -o addr show dev eth0 | awk "{ print \$4 }")
  printf "uci set network.lan.ipaddr=%s\nuci -q delete network.lan.netmask\nuci commit network\n" \
    "$address" >/etc/uci-defaults/99-uniwrt-test
  exec /sbin/init'
# Ready: lan is up on that address and dropbear runs.
# shellcheck disable=SC2016
ready='ubus -S call network.interface.lan status 2>/dev/null | grep -q "\"up\":true" && pidof dropbear'

for image in "${images[@]}"; do
  release=$(image_release "$image")
  echo "== $image"
  password="uniwrt-$(od -An -N8 -tx8 /dev/urandom | tr -d ' ')"
  container=$(docker run -d --rm --network bridge --cap-add NET_ADMIN -p 127.0.0.1::22 "$image" \
    /bin/sh -c "$setup" "$password")
  port=$(docker port "$container" 22/tcp | head -n1 | sed 's/.*://')
  # Ready inside, and dropbear's banner arrives through the port mapping.
  banner() { timeout 1 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port && head -c 4 <&3" 2>/dev/null; }
  up=''
  for _ in $(seq 150); do
    if docker exec "$container" /bin/sh -c "$ready" >/dev/null 2>&1 && [[ $(banner) == SSH- ]]; then
      up=1 && break
    fi
    sleep 0.2
  done
  if [[ -z $up ]]; then
    echo "OpenWrt did not come up in $image" >&2
    docker logs "$container" >&2
    exit 1
  fi
  # dropbear drops a client's sixth concurrent unauthenticated connection (MAX_UNAUTH_PER_IP).
  # The packages share one container: run them separately and one test at a time, so a test
  # replacing the agent bundle or changing dhcp cannot race another test's node or adoption.
  UNIWRT_NODE="127.0.0.1:$port" UNIWRT_NODE_PASSWORD="$password" UNIWRT_NODE_RELEASE="$release" \
    cargo nextest run --locked -p uniwrt-node --test agent --run-ignored only --test-threads 1 \
    --status-level fail --hide-progress-bar
  UNIWRT_NODE="127.0.0.1:$port" UNIWRT_NODE_PASSWORD="$password" UNIWRT_NODE_RELEASE="$release" \
    UNIWRT_PERF_AGENT_RSS="$perf/$release" \
    cargo nextest run --locked -p uniwrt-engine --test agent --run-ignored only --test-threads 1 \
    --status-level fail --hide-progress-bar
  scripts/perf.sh agent-rss "$perf/$release"
  UNIWRT_NODE="127.0.0.1:$port" UNIWRT_NODE_PASSWORD="$password" UNIWRT_NODE_RELEASE="$release" \
    cargo nextest run --locked -p uniwrt-jobs --test agent --run-ignored only --test-threads 1 \
    --status-level fail --hide-progress-bar
  UNIWRT_NODE="127.0.0.1:$port" UNIWRT_NODE_PASSWORD="$password" \
    cargo nextest run --locked -p uniwrt-node --test leds --test tailscale --run-ignored only \
    --test-threads 1 --status-level fail --hide-progress-bar
  for tests in 'not test(/at_boot/)' 'test(/at_boot/)'; do
    UNIWRT_NODE="127.0.0.1:$port" UNIWRT_NODE_PASSWORD="$password" UNIWRT_NODE_CONTAINER="$container" \
      cargo nextest run --locked -p uniwrt-node --test txn --run-ignored only --test-threads 1 \
      -E "$tests" --status-level fail --hide-progress-bar
  done
  docker rm -f "$container" >/dev/null 2>&1 || true
  container=''
  # The zero-touch first boot (D-102): its own containers and networks, removed after.
  UNIWRT_ZTP_IMAGE="$image" cargo nextest run --locked -p uniwrt-node --test ztp --run-ignored only \
    --status-level fail --hide-progress-bar
done
