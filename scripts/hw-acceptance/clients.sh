# shellcheck shell=bash
# shellcheck disable=SC2016 # the single-quoted scripts run on the nodes, whose shell expands them
# The client checks of the hardware acceptance run (TESTING.md, Hardware acceptance; D-161): the
# owner joins or roams a phone or laptop when asked, and the run watches hostapd authorize it
# (the `sta-authorized` notification, with its `auth-alg`). Nothing on the nodes changes.

# watch_auth SECONDS FILTER NODE:IFNAME…: waits up to SECONDS for an authorization on one of the
# BSSes that the jq condition FILTER accepts (on {address, ifname, "auth-alg"}); prints the first
# as `node ifname auth-alg`, or fails.
watch_auth() {
  local seconds=$1 filter=$2 spec node dir found='' pids=()
  shift 2
  dir=$(mktemp -d -p "$HW_WORK")
  declare -A objects=()
  for spec in "$@"; do objects[${spec%%:*}]+=" hostapd.${spec#*:}"; done
  for node in "${!objects[@]}"; do
    HW_TIMEOUT=$((seconds + 20)) on "$node" 'ubus -t "$1" subscribe $2' "$seconds" "${objects[$node]}" \
      >"$dir/$node" 2>/dev/null &
    pids+=($!)
  done
  local deadline=$((SECONDS + seconds))
  while [[ -z $found ]] && ((SECONDS < deadline)); do
    sleep 2
    for node in "${!objects[@]}"; do
      found=$(jq -rn --arg node "$node" "first(inputs | to_entries[0] | select(.key == \"sta-authorized\") | .value
        | select($filter)) | \"\\(\$node) \\(.ifname // \"?\") \\(.[\"auth-alg\"] // \"?\")\"" \
        <"$dir/$node" 2>/dev/null || true)
      [[ -z $found ]] || break
    done
  done
  kill "${pids[@]}" 2>/dev/null || true
  wait "${pids[@]}" 2>/dev/null || true
  [[ -n $found ]] && printf '%s\n' "$found"
}

# bss_specs JQ_FILTER [SSID] [BAND] [ENCRYPTION]: `node:ifname` of every reached node's APs that
# JQ_FILTER selects; it reads the others as $ssid, $band and $enc.
bss_specs() {
  local node
  for node in $(up_nodes); do
    aps "$node" | jq -r --arg node "$node" --arg ssid "${2-}" --arg band "${3-}" --arg enc "${4-}" \
      "select($1) | \"\\(\$node):\\(.ifname)\""
  done
}
all_aps() {
  local node
  for node in $(up_nodes); do aps "$node"; done
}

# enc_label ENCRYPTION: the security mode as devices name it.
enc_label() {
  case $1 in
  psk2) printf 'WPA2 (only)\n' ;;
  sae) printf 'WPA3\n' ;;
  sae-mixed) printf 'WPA2 or WPA3\n' ;;
  owe) printf 'OWE\n' ;;
  *) printf '%s\n' "$1" ;;
  esac
}

# D-157 (FOLLOWUPS.md, Owner requests): with a WLAN's security set per band, a device that
# speaks only that band's mode joins it there.
check_band_join() {
  local ssid band enc result specs
  local pairs
  pairs=$(all_aps | jq -rs 'group_by(.ssid)[] | select(([.[].encryption] | unique | length) > 1)
    | unique_by([.band, .encryption])[] | [.ssid, .band, .encryption] | @tsv')
  if [[ -z $pairs ]]; then
    skip - 'no WLAN sets its security per band'
    return
  fi
  while IFS=$'\t' read -r ssid band enc; do
    mapfile -t specs < <(bss_specs '.ssid == $ssid and .band == $band' "$ssid" "$band")
    if ! wait_enter "Disconnect, then join '$ssid' on $band with a device that speaks $(enc_label "$enc") (up to 3 minutes)."; then
      skip - "$band $(enc_label "$enc"): skipped by the owner"
      continue
    fi
    local filter=true
    [[ $enc != sae ]] || filter='.["auth-alg"] == "sae"'
    if result=$(watch_auth 180 "$filter" "${specs[@]}"); then
      pass - "$band $(enc_label "$enc"): authorized on $result"
    else
      fail - "$band $(enc_label "$enc"): no client authorized within 3 minutes"
    fi
  done <<<"$pairs"
}

# D-083: an OWE transition pair takes an OWE client on its hidden BSS and an older one on the open BSS.
check_owe_join() {
  local ssid result
  ssid=$(all_aps | jq -r 'select(.encryption == "none" and .owe_pair != "") | .ssid' | sort -u | head -n 1)
  if [[ -z $ssid ]]; then
    skip - 'no OWE transition WLAN'
    return
  fi
  local kind enc prompt
  for kind in owe open; do
    if [[ $kind == owe ]]; then
      enc=owe prompt="Join '$ssid' with a device that speaks OWE (Android 10+, iOS 16+, Windows 11)."
    else
      enc=none prompt="Join '$ssid' with an older device without OWE."
    fi
    if ! wait_enter "$prompt"; then
      skip - "$kind: skipped by the owner"
      continue
    fi
    local specs
    # The pair's BSSes of this kind: the open one has the WLAN's SSID, the OWE one `<ssid>OWE`.
    mapfile -t specs < <(bss_specs '.owe_pair != "" and .encryption == $enc and (.ssid == $ssid or .ssid == $ssid + "OWE")' "$ssid" '' "$enc")
    if result=$(watch_auth 180 true "${specs[@]}"); then
      pass - "$kind client authorized on $result"
    else
      fail - "$kind: no client authorized on the $kind BSS within 3 minutes"
    fi
  done
}

# D-085, D-088: a client roams between nodes with 802.11r (`auth-alg` ft).
check_ft_roam() {
  local ssid result specs
  ssid=$(all_aps | jq -rs '[.[] | select(.ft)] | group_by(.ssid)[] | select(length > 1) | .[0].ssid' | head -n 1)
  if [[ -z $ssid ]]; then
    skip - 'no WLAN with FT on more than one access point'
    return
  fi
  if ! wait_enter "With a phone on '$ssid', walk from one access point to another (up to 4 minutes)."; then
    skip - 'skipped by the owner'
    return
  fi
  mapfile -t specs < <(bss_specs '.ssid == $ssid' "$ssid")
  if result=$(watch_auth 240 '.["auth-alg"] == "ft"' "${specs[@]}"); then
    pass - "fast transition onto $result"
  else
    fail - 'no FT authorization within 4 minutes (a roam without FT, or none)'
  fi
}
