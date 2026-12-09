# shellcheck shell=bash
# shellcheck disable=SC2016 # the single-quoted scripts run on the nodes, whose shell expands them
# The changing checks through the controller (TESTING.md, Hardware acceptance; D-161): its own
# jobs on the owner's managed nodes, each asked first and put back where it changed something.

managed_nodes() {
  local node
  for node in $(up_nodes); do [[ ${N_MODE[$node]} != managed ]] || printf '%s\n' "$node"; done
}

# start_job METHOD PATH [JSON]: the id of the job a request starts.
start_job() { api "$@" | jq -er .id; }

# apply_config CONFIG_JSON MESSAGE: saves the site's configuration as a revision and applies it.
apply_config() {
  local site body rev job
  site=$(api GET /site) || return 1
  body=$(jq -c --argjson config "$1" --arg m "$2" '{base: .revision.id, message: $m, config: $config}' <<<"$site")
  rev=$(api PUT /site "$body" | jq -er .revision.id) || return 1
  job=$(start_job POST /apply "$(jq -nc --argjson r "$rev" '{revision: $r}')") || return 1
  job_wait "$job" 900 >/dev/null
}
restore_site() { apply_config "$(cat "$1")" 'hw-acceptance: put back'; }

# observe_akm NODE IFNAME BAND: the AKM suites the BSS offers, from another node's scan (the
# beacon), else from hostapd_cli; fails when neither can tell.
observe_akm() {
  local bssid other seen
  bssid=$(on "$1" 'cat "/sys/class/net/$1/address"' "$2")
  for other in $(up_nodes); do
    [[ $other != "$1" ]] || continue
    seen=$(scan_from "$other" "$3" | grep -i "^$bssid|" | head -n 1 || true)
    if [[ -n $seen ]]; then
      akm_from_iw "$(cut -d'|' -f3 <<<"$seen")"
      return 0
    fi
  done
  on "$1" 'command -v hostapd_cli' >/dev/null || return 1
  akm_from_hostapd "$(on "$1" 'hostapd_cli -i "$1" get_config | sed -n "s/^key_mgmt=//p"' "$2")"
}

# FOLLOWUPS.md, Client actions (D-085): an apply that turns FT on for an existing WLAN takes
# effect on every BSS without a radio bounce.
check_ft_apply() {
  needs_api || return 0
  local site options=() pick id ssid node bss ifname band enc have deadline orig
  if [[ -z $(managed_nodes) ]]; then
    skip - 'no managed node: an apply would change nothing'
    return
  fi
  site=$(api GET /site) || {
    fail - 'the site could not be read'
    return
  }
  mapfile -t options < <(jq -r '.config.wlans[] | select(.enabled and .roaming.fast != true
    and (.security | test("^wpa"))) | "\(.id) \(.ssid)"' <<<"$site")
  pick=$(choose 'Which WLAN gets FT turned on, then off again (two applies; Wi-Fi reloads on the managed nodes)?' "${options[@]}") || {
    skip - 'no WLAN chosen'
    return
  }
  read -r id ssid <<<"$pick"
  confirm "Turn on FT for '$ssid', apply, check every BSS, then put it back and apply again?" || {
    skip - 'declined'
    return
  }
  orig=$HW_WORK/site-before-ft.json
  jq -c .config <<<"$site" >"$orig"
  undo_push "restore_site $(printf %q "$orig")"
  if ! apply_config "$(jq -c --arg id "$id" '.wlans |= map(if .id == $id then .roaming.fast = true else . end)' "$orig")" \
    "hw-acceptance: FT on for $id"; then
    fail - "the apply turning FT on for '$ssid' failed (see the controller's Changes page)"
    undo_run
    return
  fi
  rm -f "$HW_WORK"/cache-*-wireless
  for node in $(managed_nodes); do
    while read -r bss; do
      ifname=$(jq -r .ifname <<<"$bss") band=$(jq -r .band <<<"$bss") enc=$(jq -r .encryption <<<"$bss")
      deadline=$((SECONDS + 60)) have=''
      while ((SECONDS < deadline)); do
        have=$(observe_akm "$node" "$ifname" "$band") || {
          have='?'
          break
        }
        [[ " $have " != *" FT-"* ]] || break
        sleep 5
      done
      if [[ $have == '?' ]]; then
        skip "$node" "$ifname: nothing could read its beacon or hostapd (no neighbour on $band, no hostapd_cli)"
      elif [[ -n $(akm_verdict "$(akm_expected "$enc" true)" "$have") ]]; then
        fail "$node" "$ifname ($band): FT not offered 60 s after the apply: $have"
      else
        pass "$node" "$ifname ($band): $have"
      fi
    done < <(aps "$node" | jq -c --arg p "uw_${id}_" 'select(.section | startswith($p))')
  done
  undo_run
  rm -f "$HW_WORK"/cache-*-wireless
}

# D-089 (FOLLOWUPS.md, Client actions): the wpad swap on a meshed access point survives the cut
# of its mesh link while Wi-Fi restarts.
check_wpad_swap() {
  needs_api || return 0
  local options=() node job
  for node in $(managed_nodes); do [[ ${N_BASIC_WPAD[$node]} != true ]] || options+=("$node"); done
  if ((${#options[@]} == 0)); then
    skip - 'no managed node runs the basic wpad'
    return
  fi
  node=$(choose 'Which node swaps its basic wpad for the full one (best: an access point linked only by the mesh)?' "${options[@]}") || {
    skip - 'no node chosen'
    return
  }
  confirm "Swap $node's wpad? Its Wi-Fi restarts (a minute); the full wpad stays (it only adds features)." || {
    skip "$node" 'declined'
    return
  }
  job=$(start_job POST "/nodes/${N_ID[$node]}/wpad") || {
    fail "$node" 'the controller refused the swap'
    return
  }
  local result
  if ! result=$(job_wait "$job" 900); then
    fail "$node" "the swap failed: $(job_error "$result")"
    return
  fi
  local deadline=$((SECONDS + 180))
  while ((SECONDS < deadline)); do
    if [[ $(api GET /nodes | jq -r --argjson id "${N_ID[$node]}" '.[] | select(.id == $id) | .basic_wpad') == false ]]; then
      pass "$node" 'swapped; the node reports 802.11v'
      return
    fi
    sleep 10
  done
  fail "$node" 'the job succeeded, but the node still reports the basic wpad after 3 minutes'
}

# D-137 (FOLLOWUPS.md, Wake-on-LAN & restarts): the reboot job restarts a node and sees it back
# (not the gateway the controller runs on: local-reboot).
check_reboot() {
  needs_api || return 0
  local node job result start nodes=()
  for node in $(up_nodes); do [[ ${N_LOCAL[$node]-} == 1 ]] || nodes+=("$node"); done
  node=$(choose 'Which node restarts (best: an access point)?' "${nodes[@]}") || {
    skip - 'no node chosen'
    return
  }
  confirm "Restart $node? Its clients lose Wi-Fi for a minute or two." || {
    skip "$node" 'declined'
    return
  }
  start=$SECONDS
  job=$(start_job POST /reboots "$(jq -nc --argjson id "${N_ID[$node]}" '{nodes: [$id]}')") || {
    fail "$node" 'the controller refused the restart'
    return
  }
  if ! result=$(job_wait "$job" 600); then
    fail "$node" "the restart failed: $(job_error "$result")"
    return
  fi
  local deadline=$((SECONDS + 300))
  while ((SECONDS < deadline)); do
    if [[ $(api GET "/nodes/${N_ID[$node]}" | jq -r .status.state) == online ]]; then
      pass "$node" "restarted; online again after $((SECONDS - start)) s"
      return
    fi
    sleep 5
  done
  fail "$node" "the job succeeded, but the node wasn't online again within 5 minutes"
}

# D-154 (FOLLOWUPS.md, Re-trust): a device whose SSH host key changed is trusted again from its
# page, keeping the node as it was. The key changes as after a reflash that kept the settings:
# dropbear's host keys are removed and made anew.
check_retrust() {
  needs_api || return 0
  local node before after job result nodes
  mapfile -t nodes < <(up_nodes)
  node=$(choose 'Which node gets new SSH host keys and is re-trusted (best: an access point)?' "${nodes[@]}") || {
    skip - 'no node chosen'
    return
  }
  confirm "Make new SSH host keys on $node, then re-trust it through the controller? Afterwards, your own SSH needs: ssh-keygen -R ${N_HOST[$node]}" || {
    skip "$node" 'declined'
    return
  }
  local probe
  probe=$(jq -nc --arg h "${N_HOST[$node]}" --argjson p "${N_PORT[$node]}" '{host: $h, port: $p}')
  before=$(api POST /adopt/probe "$probe" | jq -r .host_key) || {
    fail "$node" 'the controller could not probe it'
    return
  }
  on "$node" 'setsid sh -c "sleep 1; rm -f /etc/dropbear/dropbear_*_host_key; /etc/init.d/dropbear restart" </dev/null >/dev/null 2>&1 &'
  local deadline=$((SECONDS + 60))
  after=$before
  while [[ $after == "$before" ]] && ((SECONDS < deadline)); do
    sleep 5
    after=$(api POST /adopt/probe "$probe" | jq -r .host_key) || after=$before
  done
  if [[ $after == "$before" ]]; then
    fail "$node" "the host key didn't change (does dropbear keep its keys elsewhere?)"
    return
  fi
  job=$(start_job POST "/nodes/${N_ID[$node]}/host-key" "$(jq -nc --arg k "$after" '{host_key: $k}')") || {
    fail "$node" 'the controller refused the re-trust'
    return
  }
  if ! result=$(job_wait "$job" 600); then
    fail "$node" "the re-trust failed: $(job_error "$result")"
    return
  fi
  deadline=$((SECONDS + 180))
  while ((SECONDS < deadline)); do
    if [[ $(api GET "/nodes/${N_ID[$node]}" | jq -r '"\(.status.state) \(.node.mode)"') == "online ${N_MODE[$node]}" ]]; then
      pass "$node" "re-trusted; online, still ${N_MODE[$node]}"
      return
    fi
    sleep 5
  done
  fail "$node" "the job succeeded, but the node wasn't online in its mode within 3 minutes"
}
