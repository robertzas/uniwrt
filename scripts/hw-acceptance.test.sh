#!/usr/bin/env bash
# Tests of scripts/hw-acceptance.sh (TESTING.md, Hardware acceptance): its parsers and verdicts on
# captured text, and the run's gating, without nodes. `--lab` also runs its read-only checks
# against the running Wi-Fi lab's nodes a (25.12) and b (24.10) over `docker exec`
# (scripts/wifi-lab.sh test does).
set -euo pipefail
cd "$(dirname "$0")/.."
here=scripts
HW_WORK=$(mktemp -d)
trap 'rm -rf "$HW_WORK"' EXIT
for part in lib read wifi clients change controller gateway; do
  # shellcheck source=/dev/null # the parts, in scripts/hw-acceptance/
  source "$here/hw-acceptance/$part.sh"
done

failures=0
eq() {
  if [[ $2 != "$3" ]]; then
    printf 'FAIL %s\n  want: %q\n  got:  %q\n' "$1" "$3" "$2" >&2
    failures=$((failures + 1))
  fi
}

# Quoting for the node's shell.
eq sq "$(sq "it's \$x")" "'it'\\''s \$x'"

# The AKM suites a BSS must offer.
eq 'psk2' "$(akm_expected psk2 false)" 'PSK'
eq 'psk2 + FT' "$(akm_expected psk2 true)" 'PSK FT-PSK'
eq 'sae-mixed + FT' "$(akm_expected sae-mixed true)" 'PSK SAE FT-PSK FT-SAE'
eq 'owe ignores FT' "$(akm_expected owe true)" 'OWE'
eq 'open' "$(akm_expected none false)" ''
eq 'enterprise' "$(akm_expected wpa2 false)" '-'
eq 'hostapd names' "$(akm_from_hostapd 'WPA-PSK FT-PSK SAE WPA-PSK-SHA256')" 'PSK FT-PSK SAE PSK-SHA256'
eq 'iw names' "$(akm_from_iw 'PSK FT/PSK SAE FT/SAE 00-0f-ac:18 PSK/SHA-256')" 'PSK FT-PSK SAE FT-SAE OWE PSK-SHA256'
eq 'verdict ok' "$(akm_verdict 'PSK SAE' 'PSK SAE PSK-SHA256')" ''
eq 'verdict missing' "$(akm_verdict 'PSK SAE FT-PSK FT-SAE' 'PSK SAE')" 'no FT-PSK; no FT-SAE'
eq 'verdict FT off' "$(akm_verdict 'PSK' 'PSK FT-PSK')" 'FT offered though off'
eq 'verdict open' "$(akm_verdict '' 'PSK')" 'open BSS offers PSK'

# A scan, as iw prints it (shortened): an encrypted BSS, the open half of an OWE pair, its OWE half.
scan=$(printf '%s\n' \
  'BSS 02:00:00:00:01:00(on wlan0)' \
  $'\tfreq: 2412' \
  $'\tSSID: Home' \
  $'\tRSN:\t * Version: 1' \
  $'\t\t * Group cipher: CCMP' \
  $'\t\t * Authentication suites: PSK SAE FT/PSK FT/SAE' \
  'BSS 02:00:00:00:02:00(on wlan0)' \
  $'\tSSID: Cafe' \
  $'\tVendor specific: OUI 50:6f:9a, data: 1c 02 00 00 00 00 03' \
  'BSS 02:00:00:00:03:00(on wlan0) -- associated' \
  $'\tSSID: CafeOWE' \
  $'\tRSN:\t * Version: 1' \
  $'\t\t * Authentication suites: 00-0f-ac:18' | parse_scan)
eq 'parse_scan' "$scan" $'02:00:00:00:01:00|Home|PSK SAE FT/PSK FT/SAE|0\n02:00:00:00:02:00|Cafe||1\n02:00:00:00:03:00|CafeOWE|00-0f-ac:18|0'

# Channel switches: the primary moves within its block, the width and center stay.
eq '2g 1' "$(csa_target 2g 1 20)" '6 2437 0'
eq '2g 6' "$(csa_target 2g 6 20)" '1 2412 0'
eq '2g 40 MHz' "$(csa_target 2g 1 40 || echo none)" 'none'
eq '5g 36/20' "$(csa_target 5g 36 20)" '40 5200 0'
eq '5g 40/20' "$(csa_target 5g 40 20)" '36 5180 0'
eq '5g 165/20' "$(csa_target 5g 165 20)" '161 5805 0'
eq '5g 36/80' "$(csa_target 5g 36 80)" '40 5200 -1'
eq '5g 48/80' "$(csa_target 5g 48 80)" '44 5220 1'
eq '5g 149/80' "$(csa_target 5g 149 80)" '153 5765 -1'
eq '5g 44/40' "$(csa_target 5g 44 40)" '48 5240 -1'
eq '5g 157/40' "$(csa_target 5g 157 40)" '161 5805 -1'
eq '5g DFS' "$(csa_target 5g 100 80 || echo none)" 'none'
eq '5g 160' "$(csa_target 5g 36 160 || echo none)" 'none'
eq 'sec 36/40' "$(sec_offset 36 40)" '1'
eq 'sec 153/80' "$(sec_offset 153 80)" '-1'

# The partner's carrier log: lan1 dropped for 9 s, eth0 never.
eq 'carrier_drops' "$(printf '%s\n' '100 eth0=1 lan1=1' '101 eth0=1 lan1=0' '110 eth0=1 lan1=1' | carrier_drops)" 'lan1 9'
eq 'no drop' "$(printf '%s\n' '100 lan1=0' '101 lan1=1' | carrier_drops)" ''

# The controller's address, for the gateway it runs on.
eq 'url_host' "$(url_host https://192.168.1.1:8443/)" '192.168.1.1'
eq 'url_host name' "$(url_host https://gw.home.arpa)" 'gw.home.arpa'
eq 'url_host v6' "$(url_host 'https://[fd00::1]:8443')" 'fd00::1'
if ! is_loopback 127.0.0.1 || is_loopback 192.168.1.1; then eq 'is_loopback' no yes; fi

# The controller's own gateway: its dropbear servers, as procd lists them (shortened).
binds=$(dropbear_binds <<<'{"dropbear":{"instances":{
  "instance1":{"running":true,"command":["/usr/sbin/dropbear","-F","-P","/var/run/dropbear.1.pid","-p","22","-K","300","-T","3","-l","br-lan"]},
  "instance2":{"running":true,"command":["/usr/sbin/dropbear","-F","-p","22","-l","lo"]},
  "instance3":{"running":true,"command":["/usr/sbin/dropbear","-F","-p","2222"]}}}}' | paste -sd' ')
eq 'dropbear_binds' "$binds" 'br-lan lo *'
eq 'ssh ok' "$(local_ssh_verdict 'br-lan lo' 'SSH-2.0-')" ''
eq 'ssh no lo' "$(local_ssh_verdict 'br-lan' 'SSH-2.0-')" 'no server bound to lo'
eq 'ssh unbound' "$(local_ssh_verdict '* lo' '')" 'no server bound to the management network;loopback answers nothing, not SSH'

# The launcher under procd.
eq 'launcher' "$(launcher_verdict '812|/usr/bin/uniwrt|830|/opt/uniwrt/bin/uniwrt-1.0.1')" \
  'pass procd → launcher /usr/bin/uniwrt (812) → controller /opt/uniwrt/bin/uniwrt-1.0.1 (830)'
eq 'no launcher' "$(launcher_verdict '812|/usr/bin/uniwrt||')" 'fail no launcher: /usr/bin/uniwrt serves by itself (a development build?)'
eq 'no service' "$(launcher_verdict none)" 'fail procd runs no uniwrt instance'

# What sysupgrade keeps.
keep=$(printf '%s\n' 'dir /opt/uniwrt' 'have /opt/uniwrt/bin/state.json' 'have /opt/uniwrt/bin/uniwrt-1.0.1' \
  'keep 4 /etc/config/uniwrt' 'keep 9000 /opt/uniwrt/uniwrt.db' 'keep 1 /opt/uniwrt/master.key' 'keep 1 /etc/init.d/uniwrt' \
  'keep 40000 /usr/bin/uniwrt' 'keep 1 /opt/uniwrt/bin/state.json' 'keep 40000 /opt/uniwrt/bin/uniwrt-1.0.1' 'tmp 90000')
eq 'keep ok' "$(keep_verdict /opt/uniwrt <<<"$keep")" ''
eq 'keep missing' "$(grep -v 'uniwrt-1.0.1$' <<<"$keep" | sed '/^have/d; /state.json/d' | grep -v '^keep 1 /opt/uniwrt/master.key' |
  sed '$a have /opt/uniwrt/bin/state.json' | keep_verdict /opt/uniwrt)" 'not kept: /opt/uniwrt/bin/state.json /opt/uniwrt/master.key'
eq 'keep caches' "$(printf '%s\n' "$keep" 'keep 9 /opt/uniwrt/backups/b' | keep_verdict /opt/uniwrt)" 'caches kept: /opt/uniwrt/backups/b'
eq 'keep rollback' "$(printf '%s\n' "$keep" 'keep 9000 /opt/uniwrt/bin/rollback/uniwrt.db' | keep_verdict /opt/uniwrt)" ''

# Room and backup measurements.
eq 'room ubifs' "$(room_verdict $((40 << 20)) 60000 40000 ubifs)" \
  'pass ubifs: a 40 MB binary took 48% of its size in the free space df and statvfs show (the room check errs toward refusing)'
eq 'room short' "$(room_verdict $((40 << 20)) 60000 10000 jffs2 | cut -d' ' -f1-8)" 'fail jffs2: a 40 MB binary took 122%'
eq 'backup ok' "$(backup_verdict 90000 120000 30000 | cut -d' ' -f1-9)" 'pass the backup took 29 MB, the estimate 43'
eq 'backup over' "$(backup_verdict 90000 120000 50000 | cut -d' ' -f1)" 'fail'

# The images on offer for the gateway: ASU's only while it answers.
catalog='{"error":null,"uploads":[{"sha256":"ab12","name":"own.bin"}],"nodes":[{"node":1,"offers":[{"release":"25.12.1","profile":"x"},{"release":"26.1.0","profile":null}],"uploads":["ab12"]},{"node":2,"offers":[],"uploads":[]}]}'
eq 'upgrade_options' "$(upgrade_options 1 <<<"$catalog" | paste -sd,)" 'asu 25.12.1,official 25.12.1,upload ab12 own.bin'
eq 'upgrade_options no ASU' "$(jq -c '.error = "off"' <<<"$catalog" | upgrade_options 1 | paste -sd,)" 'official 25.12.1,upload ab12 own.bin'

# Node temp files run or written as root live in a private mktemp directory, never at a fixed
# world-writable /tmp path.
if grep -nE '/tmp/uniwrt-hw-[A-Za-z]' scripts/hw-acceptance/*.sh; then
  echo 'FAIL a hw-acceptance check writes a fixed /tmp path' >&2
  failures=$((failures + 1))
fi
grep -qF 'mktemp -d -p /tmp uniwrt-hw.XXXXXX' scripts/hw-acceptance/lib.sh || {
  echo 'FAIL hw-acceptance lacks the private temp directory helper' >&2
  failures=$((failures + 1))
}

# Waiting through the controller's own restart: requests fail while it is away, then the
# resumed job ends.
# shellcheck disable=SC2329 # the stand-ins are called by job_wait_away
if ! (
  api() {
    echo x >>"$HW_WORK/calls"
    (($(wc -l <"$HW_WORK/calls") > 2)) && echo '{"state":"succeeded"}'
  }
  sleep() { :; }
  hw_log() { :; }
  job_wait_away 7 60 >/dev/null
); then eq 'job_wait_away' failed succeeded; fi
eq 'job_wait_away polled through' "$(wc -l <"$HW_WORK/calls")" 3

# The run without a terminal: nodes it can't reach fail `reach`, the rest skip, nothing asks.
run_out=$(HW_SSH='false' scripts/hw-acceptance.sh --no-api --node gw=192.0.2.1:gateway --out "$HW_WORK/out" \
  </dev/null 2>&1) && status=0 || status=$?
eq 'unreachable exits 1' "$status" 1
report=$(cat "$HW_WORK"/out/*.md)
grep -q '| reach | gw | fail |' <<<"$report" || {
  echo "FAIL the report lacks reach's failure:" >&2
  echo "$report" >&2
  failures=$((failures + 1))
}
grep -q '^dsa-carrier site skip$' <<<"$report" || {
  echo "FAIL a changing check ran or wasn't reported without a terminal:" >&2
  echo "$run_out" >&2
  failures=$((failures + 1))
}
if grep -q '192.0.2.1' <<<"$(sed -n '/^## Summary/,$p' <<<"$report")"; then
  echo 'FAIL the summary names an address' >&2
  failures=$((failures + 1))
fi

if [[ ${1-} == --lab ]]; then
  # The lab's nodes, read-only: what the checks read must parse on both releases.
  lab_out=$HW_WORK/lab
  HW_SSH='docker exec -i' scripts/hw-acceptance.sh --no-api --read-only --out "$lab_out" \
    --node a=uniwrt-wifi-a:gateway --node b=uniwrt-wifi-b:ap </dev/null || true
  lab=$(cat "$lab_out"/*.md)
  printf '%s\n' "$lab" | sed -n '/^| Check/,/^$/p' >&2
  # Containers have no DSA ports and no DDNS, and their /sys and /proc/sys are read-only (so
  # brport-m2u and ipv6-off skip); these must pass there.
  for check in reach board-json ucode pkg-manager hostapd-v ubus-objects backhaul-mtu phy-path; do
    for node in a b; do
      if ! grep -q "^| $check | $node | pass |" <<<"$lab"; then
        echo "FAIL lab: $check on $node didn't pass" >&2
        failures=$((failures + 1))
      fi
    done
  done
fi

if ((failures)); then
  echo "hw-acceptance tests: $failures failure(s)" >&2
  exit 1
fi
echo 'hw-acceptance tests passed'
