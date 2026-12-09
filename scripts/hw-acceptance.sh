#!/usr/bin/env bash
# The hardware acceptance run (`just hw-acceptance`; TESTING.md, Hardware acceptance; D-161): the
# checks that REFERENCE.md and FOLLOWUPS.md mark unverified on hardware, run against the owner's
# real nodes. Read-only checks come first; a scan of the air asks once; client checks ask the
# owner to join or roam a device; each changing check says what it does, asks, and puts it back.
# The report goes to data/hw-acceptance/ (gitignored: it names addresses and SSIDs) and ends
# with a summary that is safe to share. The M1.7b/M1.8b acceptance and the 1.0 tag follow it.
#
# usage: scripts/hw-acceptance.sh [option…]
#   --controller URL   the controller (default $HW_CONTROLLER, else https://127.0.0.1:8443), signed
#                      in as --user NAME (default $HW_USER, else admin) with $HW_PASSWORD or a prompt
#   --gateway-host H   where this machine reaches the gateway the controller runs on, when it
#                      runs on one (D-166; default: the host of --controller)
#   --cacert FILE      verify the controller's certificate against FILE (Settings → Certificate's
#                      local CA) instead of not checking it
#   --no-api           without the controller: only the nodes given by --node, no controller checks
#   --node NAME=HOST[:ROLE[:PORT]]  a node to check with --no-api (ROLE gateway, ap or bridge)
#   --read-only        only the read-only checks
#   --only ID[,ID…]    only these checks (reach always runs: it finds the nodes)
#   --expect N         the nodes the acceptance expects (default 4: a gateway and 3 access points)
#   --out DIR          where the report goes (default data/hw-acceptance)
#   --list             list the checks and exit
#
# The nodes are reached with `ssh root@<address>` and your own key (HW_SSH overrides the command;
# it takes the address last and runs what it reads on stdin). Needs bash, curl and jq.
# shellcheck disable=SC2034,SC2004 # the globals and associative arrays are lib.sh's, read by the parts
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
for part in lib read wifi clients change controller gateway; do
  # shellcheck source=/dev/null # the parts, in scripts/hw-acceptance/
  source "$here/hw-acceptance/$part.sh"
done

# id|kind|what it shows|where it is marked unverified. Kinds: read (nothing changes), scan (radios
# scan the air: asked once), client (the owner joins or roams a device), change (asks each time).
CATALOG=(
  "reach|read|every node answers over SSH on the release the controller shows|M1.7b"
  "adoption-clean|read|an observed node changed nothing since adoption but the controller's key|M1.7b/M1.8b acceptance"
  "board-json|read|board.json has the shape the facts read|REFERENCE board.json"
  "dsa-devtype|read|DSA user ports have DEVTYPE=dsa|REFERENCE sysfs"
  "ucode|read|ucode and its modules are there (uloop on Wi-Fi images)|REFERENCE Releases, ucode"
  "pkg-manager|read|apk from 25.12, opkg before|REFERENCE Package manager"
  "hostapd-v|read|hostapd -v<feature> matches the installed wpad|REFERENCE netifd"
  "ubus-objects|read|the ubus objects uniwrt calls exist|REFERENCE ubus objects"
  "ipv6-off|read|a device with ipv6 '0' has disable_ipv6 set|REFERENCE netifd"
  "backhaul-mtu|read|a wired backhaul and its port run at 1532|REFERENCE wired backhaul (D-094)"
  "swconfig-vid|read|netifd creates the <cpu>.<vid> devices a bridge names|REFERENCE netifd"
  "vlan-qos|read|a VLAN device's egress_qos_mapping reaches the kernel|REFERENCE UCI snippets"
  "dot|read|stubby resolves over TLS on the gateway|D-146"
  "ddns|read|a DDNS service updated its provider|D-132"
  "phy-path|read|radio paths name their phys (+1, +2 for later ones)|REFERENCE sysfs"
  "brport-m2u|read|bridged access points convert multicast to unicast|REFERENCE netifd"
  "bss-config|read|running BSSes offer their configured security and FT (hostapd_cli)|D-083, D-085, D-157"
  "beacons|scan|beacons heard by another node offer the configured security, FT and OWE pair|D-083, D-085, D-157"
  "band-join|client|a device that speaks only a band's security joins that band|D-157"
  "owe-join|client|OWE and older devices both join an OWE transition WLAN|D-083"
  "ft-roam|client|a phone roams between nodes with 802.11r|D-085, D-088"
  "dsa-carrier|change|a port taken down drops its link partner's carrier|D-081"
  "csa|change|a channel switch completes and clients follow; DFS without CAC is refused|D-113"
  "ft-apply|change|an apply turning FT on for a WLAN takes effect on every BSS|D-085"
  "wpad-swap|change|the wpad swap on a meshed access point|D-089"
  "reboot|change|the reboot job restarts a node and sees it back|D-137"
  "retrust|change|a node whose host key changed is re-trusted, keeping its mode|D-154"
  "local-ssh|read|on the controller's gateway, SSH bound to the LAN keeps a server on lo too|D-166 (c2)"
  "local-launcher|read|procd runs the package's launcher, which runs the controller|D-166 (c3)"
  "local-keep|read|sysupgrade -l keeps the controller's files, not its caches|D-166 (c4b)"
  "local-room|change|a copy of the binary measures the overlay against the room check|D-166 (c3)"
  "local-backup|change|sysupgrade's backup in /tmp against the upgrade's estimate|D-166 (c4b)"
  "local-kill|change|the launcher killed outright takes its controller along; procd starts both|D-166 (c3)"
  "local-reboot|change|restarting the controller's gateway: the job resumes when both are back|D-166 (c4a)"
  "local-upgrade|change|flashing the controller's gateway: the job resumes, the package is reinstalled|D-166 (c4b)"
)

controller=${HW_CONTROLLER:-https://127.0.0.1:8443}
user=${HW_USER:-admin}
out_dir=data/hw-acceptance
gateway_host=''
read_only='' only='' expect=4 no_api=''
nodes_given=()
while (($#)); do
  case $1 in
  --controller) controller=$2 && shift ;;
  --user) user=$2 && shift ;;
  --gateway-host) gateway_host=$2 && shift ;;
  --cacert) HW_CURL_TLS=(--cacert "$2") && shift ;;
  --no-api) no_api=1 ;;
  --node) nodes_given+=("$2") && shift ;;
  --read-only) read_only=1 ;;
  --only) only=",$2," && shift ;;
  --expect) expect=$2 && shift ;;
  --out) out_dir=$2 && shift ;;
  --list)
    printf '%s\n' "${CATALOG[@]}" | awk -F'|' '{ printf "%-15s %-7s %s (%s)\n", $1, $2, $3, $4 }'
    exit 0
    ;;
  *) hw_die "unknown option $1 (see the header of $0)" ;;
  esac
  shift
done
for tool in curl jq timeout; do command -v "$tool" >/dev/null || hw_die "$tool is missing"; done

HW_WORK=$(mktemp -d)
HW_JAR=$HW_WORK/cookies
started=$(date -u +%Y-%m-%dT%H%MZ)
version=''

# key NAME: a node's name as the run keys it (no spaces).
key() { tr -c 'A-Za-z0-9._\n-' '-' <<<"$1"; }

if [[ -n $no_api ]]; then
  ((${#nodes_given[@]})) || hw_die '--no-api needs at least one --node'
  for spec in "${nodes_given[@]}"; do
    [[ $spec == *=* ]] || hw_die "--node $spec: expected NAME=HOST[:ROLE[:PORT]]"
    IFS=: read -r host role port <<<"${spec#*=}"
    add_node "$(key "${spec%%=*}")" "$host" "${role:-ap}" "${port:-22}"
  done
else
  HW_API=${controller%/}
  password=${HW_PASSWORD-}
  if [[ -z $password ]]; then
    [[ -n $HW_TTY ]] || hw_die 'HW_PASSWORD is empty and there is no terminal to ask on'
    read -r -s -p "Password of $user at $HW_API: " password
    echo >&2
  fi
  api POST /auth/login "$(jq -nc --arg u "$user" --arg p "$password" '{username: $u, password: $p}')" >/dev/null ||
    hw_die "cannot sign in to $HW_API as $user"
  unset password
  version=$(api GET /health | jq -r '.version // empty' 2>/dev/null || true)
  while IFS=$'\t' read -r name host port role mode id ver model adopted basic local; do
    name=$(key "$name")
    if [[ $local == true ]]; then
      # The controller reaches its own gateway over loopback; this machine needs its LAN address.
      host=${gateway_host:-$(url_host "$HW_API")}
      ! is_loopback "$host" || hw_die "the controller runs on its gateway: give --gateway-host, its address on your network"
    fi
    add_node "$name" "$host" "$role" "$port"
    N_MODE[$name]=$mode N_ID[$name]=$id N_VERSION[$name]=$ver N_MODEL[$name]=$model
    N_ADOPTED[$name]=$adopted N_BASIC_WPAD[$name]=$basic
    [[ $local != true ]] || N_LOCAL[$name]=1
  done < <(api GET /nodes | jq -r '.[] | [.name, .host, 22, .role, .mode, .id, (.version // ""), (.model // ""), "", .basic_wpad, (.local // false)] | @tsv')
  # The port and the adoption time are in each node's record.
  for node in "${NODES[@]}"; do
    detail=$(api GET "/nodes/${N_ID[$node]}")
    N_PORT[$node]=$(jq -r .node.port <<<"$detail")
    N_ADOPTED[$node]=$(jq -r '.node.created_at / 1000 | floor' <<<"$detail")
  done
fi
((${#NODES[@]})) || hw_die 'no nodes to check'

# write_report: the report, from what ran (also after an interrupt).
write_report() {
  ((${#R_CHECK[@]})) || return 0
  mkdir -p "$out_dir"
  local file=$out_dir/$started.md i node n=0 role
  declare -A alias=()
  for node in "${NODES[@]}"; do
    role=${N_ROLE[$node]}
    if [[ $role == gateway ]]; then alias[$node]=gateway; else n=$((n + 1)) && alias[$node]=$role$n; fi
  done
  {
    printf '# Hardware acceptance, %s\n\n' "$started"
    printf 'uniwrt %s%s · %s node(s), %s expected\n\n' "${version:-?}" "${HW_API:+ at $HW_API}" "${#NODES[@]}" "$expect"
    printf '| Node | Alias | Address | Role | Mode | Model | OpenWrt |\n|---|---|---|---|---|---|---|\n'
    for node in "${NODES[@]}"; do
      printf '| %s | %s | %s | %s | %s | %s | %s |\n' "$node" "${alias[$node]}" "${N_HOST[$node]}" "${N_ROLE[$node]}" \
        "${N_MODE[$node]}" "${N_MODEL[$node]:-?}" "${N_RELEASE[$node]:-${N_VERSION[$node]:-?}}"
    done
    printf '\n| Check | Node | Result | Detail |\n|---|---|---|---|\n'
    for i in "${!R_CHECK[@]}"; do
      printf '| %s | %s | %s | %s |\n' "${R_CHECK[i]}" "${R_NODE[i]}" "${R_RESULT[i]}" "${R_DETAIL[i]//|/\\|}"
    done
    printf '\n## Summary (safe to share: no names, addresses, MACs or SSIDs)\n\n```text\n'
    printf 'uniwrt %s, %s node(s) of %s expected\n' "${version:-?}" "${#NODES[@]}" "$expect"
    for node in "${NODES[@]}"; do
      printf '%s: %s, OpenWrt %s, %s\n' "${alias[$node]}" "${N_MODEL[$node]:-?}" "${N_RELEASE[$node]:-${N_VERSION[$node]:-?}}" "${N_MODE[$node]}"
    done
    for i in "${!R_CHECK[@]}"; do
      node=${R_NODE[i]}
      printf '%s %s %s\n' "${R_CHECK[i]}" "${alias[$node]:-site}" "${R_RESULT[i]}"
    done
    printf '```\n'
  } >"$file"
  hw_log ''
  hw_log "report: $file"
  hw_log "$(printf '%s\n' "${R_RESULT[@]}" | sort | uniq -c | awk '{ printf "%s %s  ", $1, $2 }')"
}

finish() {
  local status=$?
  undo_run
  write_report
  rm -rf "$HW_WORK"
  exit "$status"
}
trap finish EXIT
trap 'exit 130' INT TERM

# run ID KIND: one check, unless --only leaves it out.
run() {
  [[ -z $only || $only == *",$1,"* || $1 == reach ]] || return 0
  CURRENT=$1
  hw_log "▸ $1"
  "check_${1//-/_}"
  undo_run
}

run reach
if [[ -z $no_api ]]; then
  if ((${#NODES[@]} == expect)); then pass - "$expect node(s), as expected"; else fail - "${#NODES[@]} node(s), $expect expected"; fi
fi
scan_ok=''
for entry in "${CATALOG[@]}"; do
  IFS='|' read -r id kind _ _ <<<"$entry"
  [[ $id != reach ]] || continue
  case $kind in
  read) run "$id" ;;
  scan | client | change)
    [[ -z $read_only ]] || continue
    if [[ -z $HW_TTY ]]; then
      [[ -z $only || $only == *",$id,"* ]] && CURRENT=$id && skip - 'needs a terminal to ask on'
      continue
    fi
    if [[ $kind == scan && -z $scan_ok ]]; then
      [[ -z $only || $only == *",$id,"* ]] || continue
      if confirm 'Scan the air from the access points (ap-force: their clients may notice a moment off channel)?'; then scan_ok=1; else
        CURRENT=$id && skip - 'declined'
        continue
      fi
    fi
    run "$id"
    ;;
  esac
done

for result in "${R_RESULT[@]}"; do [[ $result != fail ]] || exit 1; done
