# shellcheck shell=bash
# shellcheck disable=SC2016 # the single-quoted scripts run on the nodes, whose shell expands them
# The changing checks of the hardware acceptance run (TESTING.md, Hardware acceptance; D-161).
# Each one says what it will do and asks first, changes one thing, and puts it back (lib.sh's
# UNDO, also on an interrupt). Those through the controller need managed nodes.

needs_api() {
  [[ -n $HW_API ]] && return 0
  skip - 'needs the controller (not with --no-api)'
  return 1
}

# The partner's carrier, every second for 40 s, in the background (it outlives the session); its
# script and log live in the private $1 directory private_tmp_dir made on the node.
read -r -d '' CARRIER_LOGGER <<'EOF' || true
cat >"$1/carrier.sh" <<'LOGGER'
i=0
while [ $i -lt 40 ]; do
  line=$(date +%s)
  for n in /sys/class/net/*; do [ -e "$n/device" ] && line="$line ${n##*/}=$(cat "$n/carrier" 2>/dev/null)"; done
  echo "$line"
  i=$((i + 1))
  sleep 1
done
LOGGER
setsid sh "$1/carrier.sh" >"$1/carrier" 2>&1 </dev/null &
EOF

# The port's bounce: down for 8 s, then up again by itself, whatever happens to this session.
read -r -d '' PORT_BOUNCE <<'EOF' || true
setsid sh -c 'ip link set dev "$1" down; sleep 8; ip link set dev "$1" up' bounce "$1" </dev/null >/dev/null 2>&1 &
EOF

# carrier_drops: the logger's lines on stdin; `<ifname> <seconds>` of each interface whose carrier
# went 1, 0, 1.
carrier_drops() {
  awk '{ for (i = 2; i <= NF; i++) { split($i, kv, "="); k = kv[1]; v = kv[2]
           if (v == 1 && st[k] == "") st[k] = "up"
           else if (v == 0 && st[k] == "up") { st[k] = "down"; t0[k] = $1 }
           else if (v == 1 && st[k] == "down") { st[k] = "back"; d[k] = $1 - t0[k] } } }
       END { for (k in st) if (st[k] == "back") print k " " d[k] }'
}

# REFERENCE.md, netifd (D-081): `ip link set <port> down` on a DSA user port drops the link
# partner's carrier (the renumbering's port bounce relies on it).
check_dsa_carrier() {
  local gw ports port partner others=() n drops log
  gw=$(up_nodes gateway | head -n 1)
  if [[ -z $gw ]]; then
    skip - 'no gateway reached'
    return
  fi
  # shellcheck disable=SC2046 # the ports, one argument each
  mapfile -t ports < <(on "$gw" 'for p; do [ "$(cat "/sys/class/net/$p/carrier" 2>/dev/null)" = 1 ] && echo "$p"; done; true' \
    $(board_json "$gw" | jq -r '[.network[]? | .ports[]?] | unique[]'))
  if ((${#ports[@]} == 0)); then
    skip "$gw" 'no user port with a link (DSA ports from board.json)'
    return
  fi
  port=$(choose "Which of $gw's ports goes down for 8 s? Not the one this machine or the controller reaches it through, unless another path exists." "${ports[@]}") || {
    skip "$gw" 'no port chosen'
    return
  }
  for n in $(up_nodes); do [[ $n == "$gw" ]] || others+=("$n"); done
  partner=$(choose "What is at the other end of $port?" "${others[@]}" 'another device: I watch its link light') || {
    skip "$gw" 'no partner chosen'
    return
  }
  confirm "Take $gw's $port down for 8 s? It comes back up by itself." || {
    skip "$gw" 'declined'
    return
  }
  undo_push "on $(printf %q "$gw") 'ip link set dev \"\$1\" up' $(printf %q "$port")"
  if [[ $partner == 'another device'* ]]; then
    on "$gw" "$PORT_BOUNCE" "$port"
    if confirm "Did the device's link light go dark for a few seconds and come back?"; then
      pass "$gw" "$port: the partner's link dropped (seen by the owner)"
    else
      fail "$gw" "$port: the partner's link didn't drop (seen by the owner)"
    fi
    undo_run
    return
  fi
  local carrier_dir
  carrier_dir=$(private_tmp_dir "$partner") || {
    fail "$partner" 'could not create a private directory for the carrier logger'
    undo_run
    return
  }
  undo_push "on $(printf %q "$partner") 'rm -rf \"\$1\"' $(printf %q "$carrier_dir")"
  if ! on "$partner" "$CARRIER_LOGGER" "$carrier_dir"; then
    fail "$partner" 'could not start the carrier logger'
    undo_run
    return
  fi
  sleep 3
  on "$gw" "$PORT_BOUNCE" "$port"
  sleep 25
  log=''
  for _ in $(seq 12); do
    log=$(on "$partner" 'cat "$1/carrier"' "$carrier_dir" 2>/dev/null) && break
    sleep 5
  done
  undo_run
  drops=$(carrier_drops <<<"$log" | paste -sd, || true)
  if [[ -n $drops ]]; then
    pass "$gw" "$port down: $partner lost its carrier on $drops s"
  elif [[ -z $log ]]; then
    fail "$gw" "$port: $partner's log couldn't be read afterwards"
  else
    fail "$gw" "$port down: no interface of $partner lost its carrier"
  fi
}

# csa_target BAND CHANNEL WIDTH: the channel a switch moves to and back from, keeping the width
# and its center (the primary moves within its block; 2.4 GHz at 20 MHz between 1 and 6), as
# `channel freq sec_offset`; fails for DFS blocks and widths it doesn't try.
csa_target() {
  local band=$1 ch=$2 width=$3 to
  if [[ $band == 2g ]]; then
    [[ $width == 20 ]] || return 1
    to=6
    [[ $ch != 6 ]] || to=1
    printf '%s %s 0\n' "$to" $((2407 + 5 * to))
    return
  fi
  [[ $band == 5g ]] || return 1
  if ((ch >= 52 && ch <= 144)); then return 1; fi
  case $width in
  20)
    if (((ch < 149 ? ch / 4 : (ch - 1) / 4) % 2 == 1)); then to=$((ch + 4)); else to=$((ch - 4)); fi
    ((to != 169)) || to=161
    ;;
  40 | 80)
    local lo=$((ch < 149 ? 36 : 149))
    [[ $width == 40 ]] && lo=$((lo + (ch - lo) / 8 * 8))
    local span=$((width / 5 - 4))
    to=$((ch + 4))
    ((to <= lo + span)) || to=$((ch - 4))
    ;;
  *) return 1 ;;
  esac
  printf '%s %s %s\n' "$to" $((5000 + 5 * to)) "$(sec_offset "$to" "$width")"
}

# sec_offset CHANNEL WIDTH: a 5 GHz primary's secondary channel above (1) or below (-1); 0 at 20 MHz.
sec_offset() {
  if (($2 == 20)); then
    printf '0\n'
  elif ((($1 < 149 ? $1 / 4 : ($1 - 1) / 4) % 2 == 1)); then
    printf '1\n'
  else
    printf -- '-1\n'
  fi
}

# csa_body FREQ CENTER WIDTH SEC HTMODE: switch_chan's arguments (no EHT flag exists: REFERENCE.md).
csa_body() {
  jq -nc --argjson f "$1" --argjson c "$2" --argjson w "$3" --argjson s "$4" --arg m "$5" '{
    freq: $f, bcn_count: 10, center_freq1: $c, bandwidth: $w, sec_channel_offset: $s,
    ht: ($m | test("^(HT|VHT|HE|EHT)")), vht: ($m | test("^(VHT|HE|EHT)")) and $f > 5000,
    he: ($m | test("^(HE|EHT)"))}'
}

# switch_and_wait NODE IFNAME BODY CHANNEL: switch_chan, then waits until nl80211 shows CHANNEL
# (the countdown ended, AP-CSA-FINISHED); prints the seconds it took.
switch_and_wait() {
  local start=$SECONDS
  on "$1" 'ubus call "hostapd.$1" switch_chan "$2"' "$2" "$3" >/dev/null 2>&1 || return 2
  while ((SECONDS - start < 20)); do
    if on "$1" 'iw dev "$1" info' "$2" | grep -q "channel $4 "; then
      printf '%s\n' $((SECONDS - start))
      return 0
    fi
    sleep 1
  done
  return 1
}

# D-113, REFERENCE.md (hostapd's switch_chan): a channel switch completes on the owner's radios,
# clients follow, a Wi-Fi 7 BSS survives it without an EHT flag, and DFS without CAC is refused.
check_csa() {
  local node bss options=() pick radio ifname band htmode info ch width center target to freq sec
  for node in $(up_nodes); do
    while read -r bss; do options+=("$node $bss"); done < <(aps "$node" | jq -sr '
      map(select(.band == "2g" or .band == "5g")) | unique_by(.radio)[] | "\(.radio) \(.ifname) \(.band) \(.htmode)"')
  done
  pick=$(choose 'Which radio switches channel and back (its clients stay connected; no config changes)?' "${options[@]}") || {
    skip - 'no radio chosen'
    return
  }
  read -r node radio ifname band htmode <<<"$pick"
  info=$(on "$node" 'iw dev "$1" info' "$ifname")
  ch=$(sed -n 's/.*channel \([0-9]*\) .*/\1/p' <<<"$info" | head -n 1)
  width=$(sed -n 's/.*width: \([0-9]*\) MHz.*/\1/p' <<<"$info" | head -n 1)
  center=$(sed -n 's/.*center1: \([0-9]*\) MHz.*/\1/p' <<<"$info" | head -n 1)
  if ! target=$(csa_target "$band" "$ch" "$width"); then
    skip "$node" "$radio on channel $ch at $width MHz: no switch this run tries (DFS, 6 GHz, 160 MHz)"
    return
  fi
  read -r to freq sec <<<"$target"
  confirm "Switch $node's $radio ($ifname) from channel $ch to $to and back?" || {
    skip "$node" 'declined'
    return
  }
  local back_freq back_sec there back clients_before clients_after to_body back_body
  back_freq=$(on "$node" 'ubus call "hostapd.$1" get_status' "$ifname" | jq -r .freq)
  back_sec=0
  [[ $band != 5g ]] || back_sec=$(sec_offset "$ch" "$width")
  # At 20 MHz the center is the primary; wider, the primary moves within its block.
  if [[ $width == 20 ]]; then
    to_body=$(csa_body "$freq" "$freq" 20 0 "$htmode")
    back_body=$(csa_body "$back_freq" "$back_freq" 20 0 "$htmode")
  else
    to_body=$(csa_body "$freq" "$center" "$width" "$sec" "$htmode")
    back_body=$(csa_body "$back_freq" "$center" "$width" "$back_sec" "$htmode")
  fi
  undo_push "on $(printf %q "$node") 'ubus call \"hostapd.\$1\" switch_chan \"\$2\"' $(printf %q "$ifname") $(printf %q "$back_body") || on $(printf %q "$node") 'wifi reload'"
  clients_before=$(on "$node" 'ubus call "hostapd.$1" get_clients' "$ifname" | jq '.clients | length')
  if ! there=$(switch_and_wait "$node" "$ifname" "$to_body" "$to"); then
    fail "$node" "$radio: the switch to $to didn't finish within 20 s (or was refused)"
    undo_run
    return
  fi
  sleep 15
  clients_after=$(on "$node" 'ubus call "hostapd.$1" get_clients' "$ifname" | jq '.clients | length')
  if ! back=$(switch_and_wait "$node" "$ifname" "$back_body" "$ch"); then
    fail "$node" "$radio: the switch back to $ch didn't finish within 20 s"
    undo_run
    return
  fi
  # Both switches finished: nothing to undo.
  # shellcheck disable=SC2034 # lib.sh's
  UNDO=()
  local survived=''
  if [[ $htmode == EHT* ]]; then
    survived=", Wi-Fi 7 BSS $(on "$node" 'ubus call "hostapd.$1" get_status' "$ifname" | jq -r 'if .status == "ENABLED" then "survived" else "is " + .status end')"
  fi
  pass "$node" "$radio $ch→$to in ${there}s, back in ${back}s; clients $clients_before→$clients_after$survived"
  if [[ $band == 5g ]] && confirm "Also ask $radio to switch onto DFS channel 52 without CAC (the kernel should refuse)?"; then
    if on "$node" 'ubus call "hostapd.$1" switch_chan "$2"' "$ifname" "$(csa_body 5260 5260 20 0 "$htmode")" >/dev/null 2>&1; then
      on "$node" 'ubus call "hostapd.$1" switch_chan "$2"' "$ifname" "$back_body" >/dev/null 2>&1 ||
        on "$node" 'wifi reload'
      fail "$node" "$radio: switch_chan accepted DFS channel 52 without CAC (switched back)"
    else
      pass "$node" "$radio: DFS channel 52 without CAC refused"
    fi
  fi
}
