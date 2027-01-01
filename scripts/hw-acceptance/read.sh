# shellcheck shell=bash
# shellcheck disable=SC2016 # the single-quoted scripts run on the nodes, whose shell expands them
# The read-only checks of the hardware acceptance run (TESTING.md, Hardware acceptance; D-161):
# what OpenWrt does on the owner's hardware, read without changing anything. Each check_<id>
# records a result per node it applies to (lib.sh: pass, fail, skip).

declare -A N_UP=() N_RELEASE=()

# up_nodes [ROLE]: the nodes reached over SSH (of ROLE, when given).
up_nodes() {
  local node
  for node in "${NODES[@]}"; do
    [[ ${N_UP[$node]-} == 1 ]] || continue
    [[ -z ${1-} || ${N_ROLE[$node]} == "$1" ]] && printf '%s\n' "$node"
  done
}

# sys_read_only NODE MOUNT: MOUNT (/sys, /proc/sys) is read-only there, as in a container, so
# netifd's writes to it fail silently.
sys_read_only() {
  on "$1" 'awk -v m="$1" '"'"'$2 == m && $4 ~ /^ro(,|$)/ { found = 1 } END { exit !found }'"'"' /proc/mounts' "$2"
}

# release_major RELEASE: 24 of 24.10.4, 99 for a snapshot.
release_major() {
  if [[ $1 =~ ^([0-9]+)\. ]]; then printf '%s\n' "${BASH_REMATCH[1]}"; else printf '99\n'; fi
}

# M1.7b/M1.8b: every node answers, on the release the controller shows.
check_reach() {
  local node out version
  for node in "${NODES[@]}"; do
    if ! out=$(on "$node" '. /etc/os-release; echo "$VERSION_ID|$(uname -r)|$(cat /tmp/sysinfo/board_name 2>/dev/null)"'); then
      N_UP[$node]=0
      fail "$node" "not reachable over SSH (HW_SSH: ${HW_SSH_CMD[*]})"
      continue
    fi
    N_UP[$node]=1
    IFS='|' read -r version _ _ <<<"$out"
    N_RELEASE[$node]=$version
    if [[ -n ${N_VERSION[$node]} && ${N_VERSION[$node]} != "$version" ]]; then
      fail "$node" "OpenWrt $version, but the controller shows ${N_VERSION[$node]}"
    else
      pass "$node" "OpenWrt $version, kernel $(cut -d'|' -f2 <<<"$out"), $(cut -d'|' -f3 <<<"$out")"
    fi
  done
}

# The files adoption may change (features/adoption.md): the controller's key and the agent's journal.
ADOPTION_ALLOWED='^/etc/dropbear/authorized_keys$|^/etc/uniwrt/'

# M1.7b/M1.8b acceptance: an observed node's files changed since its adoption are only the
# controller's key (and the transaction journal, which a managed node gets).
check_adoption_clean() {
  local node out changed refdir
  for node in $(up_nodes); do
    if [[ -z ${N_ADOPTED[$node]} ]]; then
      skip "$node" 'not adopted by the controller (or run without it)'
      continue
    fi
    if [[ ${N_MODE[$node]} != observe ]]; then
      skip "$node" 'managed: the controller changes its configuration by design'
      continue
    fi
    refdir=$(private_tmp_dir "$node") || {
      fail "$node" 'could not create a private temp directory'
      continue
    }
    undo_push "on $(printf %q "$node") 'rm -rf \"\$1\"' $(printf %q "$refdir")"
    out=$(on "$node" '
      ref="$1/ref"
      touch -d "@$2" "$ref" 2>/dev/null || { echo "!touch"; exit 0; }
      root=/overlay/upper
      [ -d "$root/etc" ] || root=""
      find "$root/etc" \( -type f -o -type c \) -newer "$ref" 2>/dev/null | sed "s|^$root||"
      ' "$refdir" "${N_ADOPTED[$node]}") || {
      fail "$node" 'the overlay could not be listed'
      continue
    }
    if [[ $out == '!touch' ]]; then
      skip "$node" "busybox's touch takes no @epoch date"
      continue
    fi
    changed=$(grep -vE "$ADOPTION_ALLOWED" <<<"$out" | grep -v '^$' | paste -sd' ' || true)
    if [[ -z $changed ]]; then
      pass "$node" "only $(grep -cE "$ADOPTION_ALLOWED" <<<"$out" || true) allowed file(s) changed since adoption"
    else
      fail "$node" "changed since adoption (by uniwrt or by hand? review): $changed"
    fi
  done
}

# REFERENCE.md, board.json: the shape the facts read as `board.layout`.
check_board_json() {
  local node shape
  for node in $(up_nodes); do
    shape=$(board_json "$node" | jq -r '
      if (.network // {}) == {} then "no network"
      elif .switch then
        if [.switch[] | (.ports // [])[] | has("num")] | all
           and ([.switch[] | (.roles // [])[] | has("role") and has("ports") and has("device")] | all)
        then "swconfig: " + ([.switch | keys[]] | join(" ")) else "bad switch" end
      elif [.network[] | has("ports") or has("device")] | all then
        ([.network | to_entries[] | .key + "=" + ((.value.ports // [.value.device]) | join(","))] | join(" "))
      else "bad network" end' 2>/dev/null || echo unreadable)
    case $shape in
    'no network' | 'bad '* | unreadable) fail "$node" "board.json: $shape" ;;
    *) pass "$node" "$shape" ;;
    esac
  done
}

# REFERENCE.md: DSA user ports have DEVTYPE=dsa (told apart here by their conduit's dsa/tagging).
check_dsa_devtype() {
  local node ports out bad
  for node in $(up_nodes); do
    mapfile -t ports < <(board_json "$node" | jq -r '[.network[]? | .ports[]?] | unique[]' 2>/dev/null)
    if ((${#ports[@]} == 0)); then
      skip "$node" 'board.json lists no ports (swconfig or a single device)'
      continue
    fi
    out=$(on "$node" '
      for p; do
        d=/sys/class/net/$p
        [ -e "$d" ] || { echo "$p missing"; continue; }
        t=$(sed -n "s/^DEVTYPE=//p" "$d/uevent"); il=$(cat "$d/iflink"); c=""
        if [ "$il" != "$(cat "$d/ifindex")" ]; then
          for x in /sys/class/net/*; do [ "$(cat "$x/ifindex")" = "$il" ] && c=${x##*/}; done
        fi
        tag=""; [ -n "$c" ] && [ -e "/sys/class/net/$c/dsa/tagging" ] && tag=$(cat "/sys/class/net/$c/dsa/tagging")
        echo "$p ${t:--} ${c:--} ${tag:--}"
      done' "${ports[@]}") || {
      fail "$node" 'sysfs could not be read'
      continue
    }
    bad=$(awk '$2 == "missing" { print $1 " missing"; next }
      ($2 == "dsa") != ($4 != "-") { print $1 " DEVTYPE=" $2 " tagging=" $4 }' <<<"$out" | paste -sd, || true)
    if [[ -n $bad ]]; then
      fail "$node" "$bad"
    else
      pass "$node" "$(awk '{ print $1 ":" ($2 == "dsa" ? "dsa via " $3 " (" $4 ")" : "plain") }' <<<"$out" | paste -sd' ')"
    fi
  done
}

# REFERENCE.md: the ucode modules the agent needs (uloop on Wi-Fi images through hostapd).
check_ucode() {
  local node out want missing m
  for node in $(up_nodes); do
    out=$(on "$node" 'command -v ucode >/dev/null && echo ucode
      for m in fs ubus uci uloop rtnl; do [ -e "/usr/lib/ucode/$m.so" ] && echo "$m"; done') || out=''
    want=(ucode fs ubus uci)
    if uci_show "$node" wireless | grep -q '=wifi-device$'; then want+=(uloop); fi
    missing=''
    for m in "${want[@]}"; do grep -qx "$m" <<<"$out" || missing+=" $m"; done
    if [[ -n $missing ]]; then fail "$node" "missing:$missing"; else pass "$node" "$(paste -sd' ' <<<"$out")"; fi
  done
}

# REFERENCE.md, Package manager: apk from 25.12, opkg before.
check_pkg_manager() {
  local node out want
  for node in $(up_nodes); do
    out=$(on "$node" '[ -x /usr/bin/apk ] && echo apk; [ -x /bin/opkg ] && echo opkg; true' | paste -sd' ')
    if (($(release_major "${N_RELEASE[$node]}") >= 25)); then want=apk; else want=opkg; fi
    if [[ $out == "$want" ]]; then pass "$node" "$want on ${N_RELEASE[$node]}"; else fail "$node" "found '$out' on ${N_RELEASE[$node]}, expected $want"; fi
  done
}

# REFERENCE.md: `hostapd -v<feature>` exits 0 when built in (the agent's capabilities read it so);
# checked against the installed wpad: the full one has EAP and WNM (802.11v), the basic one neither.
check_hostapd_v() {
  local node out variant eap wnm bogus
  for node in $(up_nodes); do
    out=$(on "$node" '
      [ -x /usr/sbin/hostapd ] || exit 0
      for f in eap 11r acs sae owe wps nosuchfeature; do hostapd -v$f >/dev/null 2>&1; echo "$f $?"; done
      if grep -qF wnm_sleep_mode /usr/sbin/hostapd; then echo "wnm 0"; else echo "wnm 1"; fi
      { apk list --installed 2>/dev/null || opkg list-installed 2>/dev/null; } | grep -o "^wpad[a-z-]*" | head -n 1') || out=''
    if [[ -z $out ]]; then
      skip "$node" 'no hostapd'
      continue
    fi
    variant=$(grep '^wpad' <<<"$out" | sed 's/-$//' || true)
    eap=$(awk '$1 == "eap" { print $2 }' <<<"$out")
    wnm=$(awk '$1 == "wnm" { print $2 }' <<<"$out")
    bogus=$(awk '$1 == "nosuchfeature" { print $2 }' <<<"$out")
    local built
    built=$(awk 'NF == 2 && $2 == 0 && $1 != "wnm" { printf "%s ", $1 }' <<<"$out")
    if [[ $bogus == 0 ]]; then
      fail "$node" 'an unknown feature reports built in: -v proves nothing'
    elif [[ $variant == *basic* || $variant == *mini* ]] && [[ $eap == 0 || $wnm == 0 ]]; then
      fail "$node" "$variant, yet EAP or WNM is built in: $built"
    elif [[ $variant == wpad-* && $variant != *basic* && $variant != *mini* ]] && [[ $eap != 0 || $wnm != 0 ]]; then
      fail "$node" "$variant, yet EAP or WNM is missing: $built"
    else
      [[ $wnm != 0 ]] || built+='11v'
      pass "$node" "${variant:-hostapd}: $built"
    fi
  done
}

# REFERENCE.md, ubus objects: the ones the agent and the controller call.
check_ubus_objects() {
  local node list want missing o
  for node in $(up_nodes); do
    list=$(on "$node" 'ubus list') || {
      fail "$node" 'ubus list failed'
      continue
    }
    want=(system network.interface network.device service uci log)
    [[ ${N_ROLE[$node]} != gateway ]] || want+=(dnsmasq)
    if uci_show "$node" wireless | grep -q '=wifi-device$'; then
      want+=(network.wireless)
      while read -r o; do want+=("hostapd.$o"); done < <(aps "$node" | jq -r .ifname)
    fi
    missing=''
    for o in "${want[@]}"; do grep -qx "$o" <<<"$list" || missing+=" $o"; done
    local extra=''
    for o in iwinfo luci-rpc dhcp hostapd usteer; do grep -qx "$o" <<<"$list" && extra+=" $o"; done
    if [[ -n $missing ]]; then fail "$node" "missing:$missing"; else pass "$node" "${#want[@]} needed objects; also:${extra:- none}"; fi
  done
}

# uci_sections NODE CONFIG TYPE OPTION VALUE: the named sections of TYPE whose OPTION is VALUE.
uci_sections() {
  uci_show "$1" "$2" | awk -F"[.=]" -v type="$3" -v opt="$4" -v val="'$5'" '
    NF == 3 && $3 == type { t[$2] = 1 }
    NF >= 4 && $3 == opt { v = substr($0, index($0, "=") + 1); if (v == val) o[$2] = 1 }
    END { for (s in t) if (s in o) print s }'
}
# uci_get NODE CONFIG SECTION OPTION: an option's value, unquoted.
uci_get() {
  uci_show "$1" "$2" | sed -n "s/^$2\.$3\.$4='\(.*\)'$/\1/p" | head -n 1
}

# REFERENCE.md, netifd: a device with `ipv6 '0'` has disable_ipv6 set.
check_ipv6_off() {
  local node s names out
  for node in $(up_nodes); do
    names=()
    for s in $(uci_sections "$node" network device ipv6 0); do names+=("$(uci_get "$node" network "$s" name)"); done
    if ((${#names[@]} == 0)); then
      skip "$node" "no device with ipv6 '0'"
      continue
    fi
    if sys_read_only "$node" /proc/sys; then
      skip "$node" '/proc/sys is read-only (a container): netifd cannot write it'
      continue
    fi
    out=$(on "$node" 'for d; do echo "$d $(cat /proc/sys/net/ipv6/conf/$d/disable_ipv6 2>/dev/null || echo -)"; done' "${names[@]}")
    if awk '$2 != 1 { bad = 1 } END { exit !bad }' <<<"$out"; then fail "$node" "$(paste -sd, <<<"$out")"; else pass "$node" "$(paste -sd, <<<"$out")"; fi
  done
}

# REFERENCE.md, wired backhaul: batman-adv's port (`<port>.4094`) and its lower device at 1532.
check_backhaul_mtu() {
  local node s d devs out
  for node in $(up_nodes); do
    devs=()
    # A mesh over Wi-Fi names no device: wireless attaches it.
    for s in $(uci_sections "$node" network interface proto batadv_hardif); do
      d=$(uci_get "$node" network "$s" device)
      [[ -z $d ]] || devs+=("$d")
    done
    if ((${#devs[@]} == 0)); then
      skip "$node" 'no wired backhaul (batadv_hardif on a device)'
      continue
    fi
    out=$(on "$node" '
      for d; do
        [ -e "/sys/class/net/$d" ] || { echo "$d missing"; continue; }
        il=$(cat "/sys/class/net/$d/iflink"); low=$d
        for x in /sys/class/net/*; do [ "$(cat "$x/ifindex")" = "$il" ] && low=${x##*/}; done
        echo "$d $(cat "/sys/class/net/$d/mtu") $low $(cat "/sys/class/net/$low/mtu")"
      done' "${devs[@]}")
    if awk '$2 == "missing" || $2 < 1532 || $4 < 1532 { bad = 1 } END { exit !bad }' <<<"$out"; then
      fail "$node" "below 1532 (batman-adv fragments): $(paste -sd, <<<"$out")"
    else
      pass "$node" "$(paste -sd, <<<"$out")"
    fi
  done
}

# REFERENCE.md: netifd creates the `<cpu>.<vid>` devices a bridge names on a swconfig board.
check_swconfig_vid() {
  local node vids out
  for node in $(up_nodes); do
    if [[ $(board_json "$node" | jq -r 'has("switch")') != true ]]; then
      skip "$node" 'not a swconfig board'
      continue
    fi
    mapfile -t vids < <(uci_show "$node" network | sed -n "s/^network\.[^.]*\.ports='\(.*\)'$/\1/p" | tr ' ' '\n' |
      grep -E '^[a-z0-9]+\.[0-9]+$' | sort -u)
    if ((${#vids[@]} == 0)); then
      skip "$node" 'no bridge names a <cpu>.<vid> device'
      continue
    fi
    out=$(on "$node" 'for d; do [ -e "/sys/class/net/$d" ] || echo "$d"; done' "${vids[@]}" | paste -sd' ')
    if [[ -n $out ]]; then fail "$node" "missing: $out"; else pass "$node" "${vids[*]}"; fi
  done
}

# REFERENCE.md, UCI snippets: 802.1p through a VLAN device's egress_qos_mapping.
check_vlan_qos() {
  local node s names=() out
  for node in $(up_nodes); do
    names=()
    for s in $(uci_sections "$node" network device type 8021q); do
      uci_show "$node" network | grep -q "^network\.$s\.egress_qos_mapping=" && names+=("$(uci_get "$node" network "$s" name)")
    done
    if ((${#names[@]} == 0)); then
      skip "$node" 'no VLAN device with egress_qos_mapping'
      continue
    fi
    out=$(on "$node" 'for d; do echo "$d: $(sed -n "s/^EGRESS priority mappings: *//p" /proc/net/vlan/$d 2>/dev/null)"; done' "${names[@]}")
    if grep -qE ': *$' <<<"$out"; then fail "$node" "no egress map: $(paste -sd, <<<"$out")"; else pass "$node" "$(paste -sd, <<<"$out")"; fi
  done
}

# FOLLOWUPS.md, Encrypted DNS (D-146): stubby answers over TLS on the gateway (its own port, so
# no plain fallback layer can answer instead); pinned SPKIs are counted.
check_dot() {
  local node out
  for node in $(up_nodes gateway); do
    out=$(on "$node" '
      pidof stubby >/dev/null || { echo "!stopped"; exit 0; }
      listen=$(uci -q get stubby.global.listen_address | tr " " "\n" | grep "^127\.0\.0\.1@" | head -n 1)
      port=${listen#*@}; [ -n "$port" ] || port=5453
      echo "port $port"
      echo "pins $(uci -q show stubby | grep -c spki)"
      if nslookup -port="$port" openwrt.org 127.0.0.1 >/dev/null 2>&1; then echo resolved
      elif nslookup -port=1 openwrt.org 127.0.0.1 2>&1 | grep -qi "invalid\|unrecognized\|usage"; then echo "!noport"
      else echo failed; fi') || out=''
    case $out in
    '' | '!stopped') skip "$node" 'stubby is not running (no DNS over TLS layer)' ;;
    *'!noport'*) skip "$node" "busybox's nslookup takes no -port: stubby can't be asked alone" ;;
    *resolved*) pass "$node" "stubby resolved openwrt.org on $(awk '$1 == "port" { print $2 }' <<<"$out"), $(awk '$1 == "pins" { print $2 }' <<<"$out") pinned SPKI(s)" ;;
    *) fail "$node" "stubby didn't resolve openwrt.org: $(paste -sd' ' <<<"$out")" ;;
    esac
  done
}

# REFERENCE.md, services (D-132): a DDNS service updated its provider (ddns-scripts' log).
check_ddns() {
  local node services s log
  for node in $(up_nodes gateway); do
    mapfile -t services < <(uci_sections "$node" ddns service enabled 1)
    if ((${#services[@]} == 0)); then
      skip "$node" 'no DDNS service enabled'
      continue
    fi
    for s in "${services[@]}"; do
      log=$(on "$node" 'tail -n 60 "/var/log/ddns/$1.log" 2>/dev/null' "$s") || log=''
      if grep -qE "Update successful|Forced update successful|Registered IP .* detected" <<<"$log" &&
        ! tail -n 5 <<<"$log" | grep -q ERROR; then
        pass "$node" "$s: $(grep -E 'successful|detected' <<<"$log" | tail -n 1 | sed 's/.*: //' | cut -c1-80)"
      else
        fail "$node" "$s: no successful update in its log; last: $(tail -n 1 <<<"$log" | cut -c1-120)"
      fi
    done
  done
}
