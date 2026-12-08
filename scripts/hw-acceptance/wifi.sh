# shellcheck shell=bash
# shellcheck disable=SC2016 # the single-quoted scripts run on the nodes, whose shell expands them
# The Wi-Fi checks of the hardware acceptance run (TESTING.md, Hardware acceptance; D-161): what
# the radios and hostapd do on the owner's hardware. The parsers (akm_*, parse_scan) are pure, so
# scripts/hw-acceptance.test.sh checks them on captured text.

# akm_expected ENCRYPTION FT: the AKM suites a BSS must offer, in the names akm_from_* give;
# "-" for one this run doesn't judge (enterprise).
akm_expected() {
  local base
  case $1 in
  psk2 | psk | psk-mixed) base='PSK' ;;
  sae) base='SAE' ;;
  sae-mixed) base='PSK SAE' ;;
  owe) base='OWE' ;;
  none) base='' ;;
  *)
    printf -- '-\n'
    return
    ;;
  esac
  if [[ $2 == true && -n $base && $base != OWE ]]; then
    local s ft=''
    for s in $base; do ft+=" FT-$s"; done
    base+=$ft
  fi
  printf '%s\n' "$base"
}

# akm_from_hostapd KEY_MGMT: hostapd's key_mgmt (`WPA-PSK FT-PSK SAE`) in akm_expected's names.
akm_from_hostapd() {
  local s out=()
  for s in $1; do
    case $s in
    WPA-PSK) out+=(PSK) ;;
    WPA-PSK-SHA256) out+=(PSK-SHA256) ;;
    *) out+=("$s") ;;
    esac
  done
  printf '%s\n' "${out[*]}"
}

# akm_from_iw SUITES: iw's `Authentication suites:` (`PSK FT/PSK 00-0f-ac:18`) in those names.
akm_from_iw() {
  local s out=()
  for s in $1; do
    case $s in
    FT/PSK) out+=(FT-PSK) ;;
    FT/SAE) out+=(FT-SAE) ;;
    PSK/SHA-256) out+=(PSK-SHA256) ;;
    00-0f-ac:18) out+=(OWE) ;;
    00-0f-ac:24) out+=(SAE-EXT-KEY) ;;
    00-0f-ac:25) out+=(FT-SAE-EXT-KEY) ;;
    *) out+=("$s") ;;
    esac
  done
  printf '%s\n' "${out[*]}"
}

# akm_verdict EXPECTED ACTUAL: empty when ACTUAL offers every EXPECTED suite and FT only when
# EXPECTED has it; otherwise why not.
akm_verdict() {
  local s why=''
  for s in $1; do [[ " $2 " == *" $s "* ]] || why+="no $s; "; done
  if [[ " $1 " != *" FT-"* && " $2 " == *" FT-"* ]]; then why+='FT offered though off; '; fi
  if [[ -z $1 && -n $2 ]]; then why+="open BSS offers $2; "; fi
  printf '%s' "${why%; }"
}

# parse_scan: `iw dev … scan` on stdin as lines `bssid|ssid|suites|owe-ie` (owe-ie 1 when the BSS
# carries the OWE transition element, WFA 50:6f:9a type 0x1c).
parse_scan() {
  awk '
    function out() { if (b != "") print b "|" s "|" a "|" o }
    /^BSS [0-9a-f:]{17}/ { out(); b = substr($2, 1, 17); s = ""; a = ""; o = 0; next }
    /^\tSSID: / { s = substr($0, 8); next }
    /Authentication suites:/ { sub(/.*Authentication suites: */, ""); a = $0; next }
    /50:6f:9a, data: 1c/ { o = 1 }
    END { out() }'
}

# REFERENCE.md, sysfs: OpenWrt's radio `path` is the phy's device path, `+1`, `+2` for later
# phys of one device.
check_phy_path() {
  local node phys paths p base n
  for node in $(up_nodes); do
    mapfile -t paths < <(uci_show "$node" wireless | sed -n "s/^wireless\.[^.]*\.path='\(.*\)'$/\1/p")
    if ((${#paths[@]} == 0)); then
      skip "$node" 'no radio with a path'
      continue
    fi
    phys=$(on "$node" 'for p in /sys/class/ieee80211/*; do [ -e "$p" ] && readlink -f "$p/device"; done' |
      sed 's|^/sys/devices/||')
    local bad=''
    for p in "${paths[@]}"; do
      base=${p%+*} n=0
      [[ $p != *+* ]] || n=${p##*+}
      (($(grep -cxF "$base" <<<"$phys" || true) > n)) || bad+=" $p"
    done
    if [[ -n $bad ]]; then fail "$node" "no phy at:$bad (phys: $(paste -sd' ' <<<"$phys"))"; else pass "$node" "${paths[*]}"; fi
  done
}

# REFERENCE.md, netifd: a bridged AP's port converts multicast to unicast unless the WLAN says 0
# (the port's hairpin_mode is shown too: the BSS isolates its clients so their traffic hairpins
# through the bridge, which converts it).
check_brport_m2u() {
  local node lines out bad
  for node in $(up_nodes); do
    lines=$(aps "$node" | jq -r '"\(.ifname) \(if .m2u then 1 else 0 end)"')
    if [[ -z $lines ]]; then
      skip "$node" 'no access point'
      continue
    fi
    if sys_read_only "$node" /sys; then
      skip "$node" '/sys is read-only (a container): netifd cannot set the port'
      continue
    fi
    # shellcheck disable=SC2046 # the interface names, one argument each
    out=$(on "$node" 'for i; do b=/sys/class/net/$i/brport; echo "$i $(cat $b/multicast_to_unicast 2>/dev/null || echo -) $(cat $b/hairpin_mode 2>/dev/null || echo -)"; done' $(awk '{ print $1 }' <<<"$lines"))
    bad=$(join <(sort <<<"$lines") <(sort <<<"$out") | awk '$3 != "-" && $2 != $3 { print $1 " wants " $2 ", has " $3 }' | paste -sd, || true)
    if [[ -n $bad ]]; then
      fail "$node" "$bad"
    elif ! awk '$2 != "-" { found = 1 } END { exit !found }' <<<"$out"; then
      skip "$node" 'no access point in a bridge'
    else
      pass "$node" "$(awk '$2 != "-" { print $1 " m2u " $2 " hairpin " $3 }' <<<"$out" | paste -sd, -)"
    fi
  done
}

# D-083, D-085, D-157: each running BSS offers what its configuration asks (the security per band,
# FT, the OWE pair), read from hostapd itself (hostapd_cli, from hostapd-utils, when installed).
check_bss_config() {
  local node bss ifname enc ft want have why n bad
  for node in $(up_nodes); do
    if [[ -z $(aps "$node") ]]; then
      skip "$node" 'no access point'
      continue
    fi
    if ! on "$node" 'command -v hostapd_cli' >/dev/null; then
      skip "$node" 'no hostapd_cli (hostapd-utils): the beacons check reads the air instead'
      continue
    fi
    n=0 bad=0
    while read -r bss; do
      ifname=$(jq -r .ifname <<<"$bss") enc=$(jq -r .encryption <<<"$bss") ft=$(jq -r .ft <<<"$bss")
      want=$(akm_expected "$enc" "$ft")
      [[ $want != - ]] || continue
      have=$(akm_from_hostapd "$(on "$node" 'hostapd_cli -i "$1" get_config | sed -n "s/^key_mgmt=//p"' "$ifname")")
      why=$(akm_verdict "$want" "$have")
      if [[ -n $why ]]; then
        fail "$node" "$ifname ($enc, FT $ft): $why"
        bad=1
      else
        n=$((n + 1))
      fi
    done < <(aps "$node")
    ((bad)) || pass "$node" "$n BSS(s) as configured"
  done
}

# scan_from NODE BAND: a scan of BAND from one of NODE's access points (`ap-force`: the AP stays
# up; its clients may notice a moment off channel); empty when none can.
scan_from() {
  local ifname
  ifname=$(aps "$1" | jq -r --arg band "$2" 'select(.band == $band) | .ifname' | head -n 1)
  [[ -n $ifname ]] || return 0
  on "$1" 'iw dev "$1" scan ap-force 2>/dev/null || true' "$ifname" | parse_scan
}

# The same, from the air: each BSS's beacon as another node hears it. Used where hostapd_cli is
# missing, and for the OWE transition element, which hostapd_cli doesn't show.
check_beacons() {
  local node other bss band ifname bssid enc ft want seen have why
  declare -A heard=()
  for node in $(up_nodes); do
    while read -r bss; do
      band=$(jq -r .band <<<"$bss") ifname=$(jq -r .ifname <<<"$bss")
      enc=$(jq -r .encryption <<<"$bss") ft=$(jq -r .ft <<<"$bss")
      want=$(akm_expected "$enc" "$ft")
      [[ $want != - ]] || continue
      bssid=$(on "$node" 'cat "/sys/class/net/$1/address"' "$ifname")
      seen=''
      for other in $(up_nodes); do
        [[ $other != "$node" ]] || continue
        [[ -n ${heard[$other$band]+x} ]] || heard[$other$band]=$(scan_from "$other" "$band")
        seen=$(grep -i "^$bssid|" <<<"${heard[$other$band]}" | head -n 1 || true)
        [[ -z $seen ]] || break
      done
      if [[ -z $seen ]]; then
        skip "$node" "$ifname: no other node heard $band"
        continue
      fi
      have=$(akm_from_iw "$(cut -d'|' -f3 <<<"$seen")")
      why=$(akm_verdict "$want" "$have")
      if [[ $enc == none && -n $(jq -r '.owe_pair | select(. != "")' <<<"$bss") && $(cut -d'|' -f4 <<<"$seen") != 1 ]]; then
        why+="${why:+; }no OWE transition element"
      fi
      if [[ -n $why ]]; then fail "$node" "$ifname ($enc, FT $ft, heard by $other): $why"; else pass "$node" "$ifname ($band, $enc, FT $ft) heard by $other: ${have:-open}"; fi
    done < <(aps "$node")
  done
}
