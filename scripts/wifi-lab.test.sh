#!/usr/bin/env bash
# Tests scripts/wifi-lab.sh without Docker or hwsim: a READY timeout in boot() returns 1 so
# up()'s retry loop runs all four starts instead of exiting on the first one.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/wifi-lab.sh
source scripts/wifi-lab.sh

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# Stub the host-facing commands and boot's helpers so only the retry control flow runs.
modules() { :; }
images() { :; }
hooks=$tmp/hooks
down_containers() { echo x >>"$hooks"; }
radios_home() { :; }
diagnose() { echo "diagnose"; }
host_root() { :; }
hwsim_phy() { echo "$tmp/phy"; }
seq() { echo 1; }
sleep() { :; }
docker() {
  case ${1-} in
  inspect) echo 1234 ;;
  port) echo '127.0.0.1:12345' ;;
  exec) return 1 ;; # READY never succeeds
  *) return 0 ;;
  esac
}

set +e
out=$( (up) 2>&1 )
status=$?
set -e
[[ $status == 1 ]] || fail "up exited $status, expected 1: $out"
attempts=$(wc -l <"$hooks")
[[ $attempts == 4 ]] || fail "boot was attempted $attempts times, expected 4 retries: $out"
grep -q 'starting the lab again (1 of 3)' <<<"$out" || fail "no first retry message: $out"
grep -q 'starting the lab again (3 of 3)' <<<"$out" || fail "no last retry message: $out"
grep -q "the lab did not come up" <<<"$out" || fail "no final failure message: $out"
[[ $(grep -c '^diagnose$' <<<"$out") == 5 ]] ||
  fail "expected 4 boot diagnoses plus the final one after retries: $out"

# The env file holds the root password: it is private even when replacing a world-readable file.
ENV_FILE=$tmp/wifi-lab.env
printf 'old\n' >"$ENV_FILE"
chmod 0644 "$ENV_FILE"
write_env 127.0.0.1:1001 127.0.0.1:1002 secret
[[ $(stat -c %a "$ENV_FILE") == 600 ]] || fail "ENV_FILE mode is $(stat -c %a "$ENV_FILE"), expected 600"
grep -qx 'UNIWRT_LAB_PASSWORD=secret' "$ENV_FILE" || fail "ENV_FILE lacks the password"
[[ ! -e $ENV_FILE.tmp ]] || fail "write_env left its temporary file"

echo "wifi-lab.test.sh: ok"
