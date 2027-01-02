# shellcheck shell=bash
# shellcheck disable=SC2016,SC2004 # node scripts are single-quoted; N_RELEASE is read.sh's array
# The checks of the controller on its own gateway (M10.3c4c, D-166; TESTING.md, Hardware
# acceptance): the package's procd service and launcher, its SSH over loopback, what sysupgrade
# keeps and the room it all takes, then the gateway's restart and firmware upgrade through the
# controller, which goes down with it and resumes the job. The node is the one the controller
# marks local; this run reaches it at --gateway-host (lib.sh, N_LOCAL).

# local_gateway: the node the controller runs on, if it was reached.
local_gateway() {
  local node
  for node in $(up_nodes); do
    if [[ ${N_LOCAL[$node]-} == 1 ]]; then
      printf '%s\n' "$node"
      return
    fi
  done
}

# needs_local: sets LOCAL to that node, or records a skip and fails.
LOCAL=''
needs_local() {
  needs_api || return 1
  LOCAL=$(local_gateway)
  [[ -n $LOCAL ]] && return 0
  skip - 'the controller runs on none of the nodes reached (D-166: the package on the gateway)'
  return 1
}

# The data directory, as /etc/config/uniwrt sets it.
DATA_DIR='d=$(uci -q get uniwrt.main.data_dir || echo /opt/uniwrt)'

# The service as procd runs it: "launcher pid|its binary|its first child|that child's binary",
# or "none".
read -r -d '' SERVICE_PROCS <<'EOF' || true
pid=$(ubus call service list '{"name":"uniwrt"}' | jsonfilter -e '@.uniwrt.instances.instance1.pid' 2>/dev/null)
[ -n "$pid" ] || { echo none; exit 0; }
child=$(grep -l "^PPid:[[:space:]]*$pid\$" /proc/[0-9]*/status 2>/dev/null | head -n 1 | cut -d/ -f3)
echo "$pid|$(readlink "/proc/$pid/exe")|$child|$([ -n "$child" ] && readlink "/proc/$child/exe")"
EOF

# dropbear_binds: procd's dropbear service (JSON) on stdin; the device each server is bound to
# (-l), or * for one that answers on every address, one per line.
dropbear_binds() {
  jq -r '(.dropbear.instances // {})[] | (.command // []) as $c
    | [range(0; $c | length) | select($c[.] == "-l") | $c[. + 1]] | first // "*"' 2>/dev/null
}

# local_ssh_verdict BINDS BANNER: what is wrong with the gateway's SSH servers (BINDS: the
# devices, space-separated; BANNER: what loopback answered), or nothing.
local_ssh_verdict() {
  local why=() devs dev other=''
  read -ra devs <<<"$1"
  for dev in "${devs[@]}"; do [[ $dev == lo || $dev == '*' ]] || other=$dev; done
  [[ " $1 " == *' lo '* ]] || why+=('no server bound to lo')
  [[ -n $other ]] || why+=('no server bound to the management network')
  [[ $2 == SSH-2.0-* ]] || why+=("loopback answers ${2:-nothing}, not SSH")
  local IFS=';'
  printf '%s\n' "${why[*]}"
}

# D-166 (FOLLOWUPS.md, Gateway package): SSH bound to the management network keeps a second server
# on lo for the controller; both run, loopback answers, and this run came in over the LAN.
check_local_ssh() {
  needs_local || return 0
  local node=$LOCAL port binds banner verdict
  port=$(on "$node" 'uci -q get dropbear.uniwrt_loopback.Port || { uci -q get dropbear.uniwrt_loopback >/dev/null && echo 22; }' || true)
  if [[ -z $port ]]; then
    skip "$node" "no loopback server: SSH isn't bound to the management network (the SSH card's management-only), so one server answers everywhere"
    return
  fi
  binds=$(on "$node" 'ubus call service list "{\"name\":\"dropbear\"}"' | dropbear_binds | sort | paste -sd' ' || true)
  if ! on "$node" 'command -v nc' >/dev/null; then
    banner='SSH-2.0- (unchecked: no nc)'
  else
    # BusyBox's nc has no timeout: a second of input keeps it reading.
    banner=$(on "$node" '(sleep 1) | nc 127.0.0.1 "$1" 2>/dev/null | head -c 8' "$port" || true)
  fi
  verdict=$(local_ssh_verdict "$binds" "$banner")
  if [[ -z $verdict ]]; then
    pass "$node" "servers bound to: $binds; loopback answers on $port; this run came in over ${N_HOST[$node]}"
  else
    fail "$node" "$verdict (servers bound to: ${binds:-none})"
  fi
}

# launcher_verdict LINE: SERVICE_PROCS's line; prints "pass DETAIL" or "fail DETAIL".
launcher_verdict() {
  local pid exe child cexe
  if [[ $1 == none || -z $1 ]]; then
    printf 'fail procd runs no uniwrt instance\n'
    return
  fi
  IFS='|' read -r pid exe child cexe <<<"$1"
  if [[ $exe != /usr/bin/uniwrt* ]]; then
    printf 'fail procd runs %s, not the package'"'"'s /usr/bin/uniwrt\n' "${exe:-?}"
  elif [[ -z $child ]]; then
    printf 'fail no launcher: /usr/bin/uniwrt serves by itself (a development build?)\n'
  elif [[ $cexe != */uniwrt* ]]; then
    printf 'fail the launcher'"'"'s child runs %s\n' "${cexe:-?}"
  else
    printf 'pass procd → launcher %s (%s) → controller %s (%s)\n' "$exe" "$pid" "$cexe" "$child"
  fi
}

# D-123, M10.3c3 (FOLLOWUPS.md, Gateway package): procd runs the package's binary as the
# launcher, and the launcher runs the controller (the package's binary or a staged release).
check_local_launcher() {
  needs_local || return 0
  local verdict
  verdict=$(launcher_verdict "$(on "$LOCAL" "$SERVICE_PROCS" || true)")
  record "${verdict%% *}" "$LOCAL" "${verdict#* }"
}

# keep_verdict DIR: "keep KB FILE" lines (sysupgrade -l with sizes) and "have FILE" lines (the
# data directory's state and staged binaries) on stdin; prints what sysupgrade would lose or
# needlessly carry, or nothing.
keep_verdict() {
  awk -v d="$1" '
    $1 == "keep" { kept[$3] = 1; if (index($3, d "/") == 1) mine[$3] = 1; next }
    $1 == "have" { want[$2] = 1 }
    END {
      want[d "/uniwrt.db"] = want[d "/master.key"] = 1
      want["/usr/bin/uniwrt"] = want["/etc/init.d/uniwrt"] = want["/etc/config/uniwrt"] = 1
      for (f in want) if (!(f in kept)) miss = miss " " f
      for (f in mine) {
        rest = substr(f, length(d) + 2)
        if (rest !~ /^(uniwrt\.db(-wal|-shm)?|master\.key|bin\/state\.json|bin\/uniwrt-.*|bin\/rollback(\/.*)?)$/) extra = extra " " f
      }
      out = ""
      if (miss != "") out = "not kept:" miss
      if (extra != "") out = out (out == "" ? "" : "; ") "caches kept:" extra
      print out
    }'
}

# D-166 (FOLLOWUPS.md, Gateway package): sysupgrade keeps the controller's files, not its caches,
# and its backup fits /tmp (taken as half of what it keeps, as the upgrade's check does).
check_local_keep() {
  needs_local || return 0
  local out dir verdict kept tmp
  out=$(on "$LOCAL" "$DATA_DIR"'
    echo "dir $d"
    for f in "$d/bin/state.json" "$d"/bin/uniwrt-*; do [ -e "$f" ] && echo "have $f"; done
    sysupgrade -l 2>/dev/null | while IFS= read -r f; do echo "keep $(du -k "$f" 2>/dev/null | cut -f1) $f"; done
    echo "tmp $(df -k /tmp | awk "NR == 2 { print \$4 }")"') || {
    fail "$LOCAL" 'sysupgrade -l could not be read'
    return
  }
  dir=$(sed -n 's/^dir //p' <<<"$out")
  verdict=$(keep_verdict "$dir" <<<"$out")
  kept=$(awk '$1 == "keep" { s += $2 } END { print int(s / 1024) }' <<<"$out")
  tmp=$(awk '$1 == "tmp" { print int($2 / 1024) }' <<<"$out")
  if [[ -n $verdict ]]; then
    fail "$LOCAL" "$verdict"
  else
    pass "$LOCAL" "keeps the database, key and binaries of $dir: $kept MB (backup taken as $((kept / 2)) MB; /tmp has $tmp MB free)"
  fi
}

# room_verdict SIZE BEFORE AFTER FS: a binary of SIZE bytes copied where df showed BEFORE KB free,
# then AFTER; prints "pass DETAIL" or "fail DETAIL".
room_verdict() {
  local used=$((($2 - $3) * 1024)) pct
  pct=$((used * 100 / $1))
  if ((used <= $1 * 105 / 100)); then
    printf 'pass %s: a %s MB binary took %s%% of its size in the free space df and statvfs show (the room check errs toward refusing)\n' "$4" $(($1 >> 20)) "$pct"
  else
    printf 'fail %s: a %s MB binary took %s%% of its size: the room check, which counts its size, is short\n' "$4" $(($1 >> 20)) "$pct"
  fi
}

# M10.3c3 (FOLLOWUPS.md, Gateway package): the room check reads statvfs, approximate on a
# compressing overlay; a copy of the binary measures what a staged release really takes.
check_local_room() {
  needs_local || return 0
  local node=$LOCAL out size before fs dir after
  out=$(on "$node" "$DATA_DIR"'
    mp=$(df "$d" | awk "NR == 2 { print \$6 }")
    fs=$(awk -v m="$mp" "\$2 == m { t = \$3 } END { print t }" /proc/mounts)
    [ "$fs" = overlay ] && fs=$(awk "\$2 == \"/overlay\" { t = \$3 } END { print t }" /proc/mounts)
    echo "$(wc -c </usr/bin/uniwrt) $(df -k "$d" | awk "NR == 2 { print \$4 }") ${fs:-?} $d"') || {
    fail "$node" 'the data directory could not be read'
    return
  }
  read -r size before fs dir <<<"$out"
  if ((before * 1024 < size + (16 << 20))); then
    skip "$node" "$fs: $((before >> 10)) MB free in $dir, too little to copy a $((size >> 20)) MB binary safely"
    return
  fi
  confirm "Copy the controller's binary ($((size >> 20)) MB) into $dir to measure how its file system ($fs) stores it, then delete it?" || {
    skip "$node" 'declined'
    return
  }
  undo_push "on $(printf %q "$node") 'rm -f \"\$1/.hw-room\"' $(printf %q "$dir")"
  after=$(on "$node" 'sync; cp /usr/bin/uniwrt "$1/.hw-room" && sync && sleep 3 && df -k "$1" | awk "NR == 2 { print \$4 }"' "$dir") || {
    fail "$node" "the copy into $dir failed"
    undo_run
    return
  }
  undo_run
  local verdict
  verdict=$(room_verdict "$size" "$before" "$after" "$fs")
  record "${verdict%% *}" "$node" "${verdict#* }"
}

# backup_verdict KEPT_KB TMP_KB BACKUP_KB: prints "pass DETAIL" or "fail DETAIL".
backup_verdict() {
  if (($3 <= $1 / 2)); then
    printf 'pass the backup took %s MB, the estimate %s MB (half of %s MB kept); /tmp had %s MB free\n' $(($3 >> 10)) $(($1 >> 11)) $(($1 >> 10)) $(($2 >> 10))
  else
    printf 'fail the backup took %s MB, more than the estimate of %s MB (half of %s MB kept): the upgrade'"'"'s check under-reserves /tmp\n' $(($3 >> 10)) $(($1 >> 11)) $(($1 >> 10))
  fi
}

# D-166 (FOLLOWUPS.md, Gateway package, c4b): the upgrade's check takes sysupgrade's backup as half
# of what it keeps; a real backup in /tmp measures it.
check_local_backup() {
  needs_local || return 0
  local node=$LOCAL out kept tmp size dir
  out=$(on "$node" 'sysupgrade -l | while IFS= read -r f; do du -k "$f" 2>/dev/null || printf "0\t%s\n" "$f"; done |
    awk "{ s += \$1 } END { print s + 0 }"; df -k /tmp | awk "NR == 2 { print \$4 }"' | paste -sd' ') || {
    fail "$node" 'sysupgrade -l could not be read'
    return
  }
  read -r kept tmp <<<"$out"
  if ((tmp < kept + (16 << 10))); then
    skip "$node" "/tmp has $((tmp >> 10)) MB free, too little for a backup of up to $((kept >> 10)) MB"
    return
  fi
  confirm "Take sysupgrade's backup into a private directory in $node's /tmp (up to $((kept >> 10)) MB of RAM for a moment) to compare it with the controller's estimate, then delete it?" || {
    skip "$node" 'declined'
    return
  }
  dir=$(private_tmp_dir "$node") || {
    fail "$node" 'could not create a private backup directory'
    return
  }
  undo_push "on $(printf %q "$node") 'rm -rf \"\$1\"' $(printf %q "$dir")"
  size=$(on "$node" 'sysupgrade -b "$1/backup.tar.gz" >/dev/null 2>&1 && du -k "$1/backup.tar.gz" | cut -f1' "$dir") || {
    fail "$node" 'sysupgrade -b failed'
    undo_run
    return
  }
  undo_run
  local verdict
  verdict=$(backup_verdict "$kept" "$tmp" "$size")
  record "${verdict%% *}" "$node" "${verdict#* }"
}

# health_wait SECONDS: waits until the controller answers again; fails after SECONDS.
health_wait() {
  local deadline=$((SECONDS + $1))
  until api GET /health >/dev/null 2>&1; do
    ((SECONDS < deadline)) || return 1
    sleep 3
  done
}

# M10.3c3 (FOLLOWUPS.md, Gateway package): the launcher killed outright (the OOM killer, procd's
# kill after its stop timeout) takes its controller along, and procd starts both again.
check_local_kill() {
  needs_local || return 0
  local node=$LOCAL procs pid child start out new=''
  procs=$(on "$node" "$SERVICE_PROCS" || true)
  if [[ $(launcher_verdict "$procs") != pass* ]]; then
    skip "$node" 'no launcher running (see local-launcher)'
    return
  fi
  IFS='|' read -r pid _ child _ <<<"$procs"
  confirm "Kill $node's launcher outright (kill -9, as the OOM killer would)? The controller should follow it and procd start both again; its pages reconnect in a few seconds." || {
    skip "$node" 'declined'
    return
  }
  undo_push "on $(printf %q "$node") '/etc/init.d/uniwrt start'"
  start=$SECONDS
  on "$node" 'kill -9 "$1"' "$pid"
  local deadline=$((SECONDS + 30)) gone=''
  while ((SECONDS < deadline)); do
    out=$(on "$node" '[ -e "/proc/$1" ] && echo alive; ubus call service list "{\"name\":\"uniwrt\"}" | jsonfilter -e "@.uniwrt.instances.instance1.pid"' "$child" 2>/dev/null || true)
    [[ $out == *alive* ]] || gone=1
    new=$(grep -v alive <<<"$out" || true)
    [[ -z $gone || -z $new || $new == "$pid" ]] || break
    sleep 1
  done
  if [[ -z $gone ]]; then
    fail "$node" "the controller ($child) outlived its launcher for 30 s"
  elif [[ -z $new || $new == "$pid" ]]; then
    fail "$node" "procd didn't start the launcher again within 30 s"
  elif ! health_wait 120; then
    fail "$node" "procd started it again ($new), but the controller didn't answer within 2 minutes"
  else
    pass "$node" "the controller followed its launcher; procd started both again, answering after $((SECONDS - start)) s"
    # shellcheck disable=SC2034 # lib.sh's
    UNDO=()
    return
  fi
  undo_run
}

# job_wait_away ID SECONDS: job_wait through the controller's own restart: unanswered requests
# mean it is away; AWAY holds for how long. Fails unless the job succeeded within SECONDS.
AWAY=0
job_wait_away() {
  local id=$1 deadline=$((SECONDS + $2)) job='' state gone=''
  AWAY=0
  while ((SECONDS < deadline)); do
    if job=$(api GET "/jobs/$id" 2>/dev/null); then
      if [[ -n $gone ]]; then
        AWAY=$((AWAY + SECONDS - gone)) gone=''
        hw_log '  the controller is back'
      fi
      state=$(jq -r .state <<<"$job")
      if [[ $state != running ]]; then
        printf '%s\n' "$job"
        [[ $state == succeeded ]]
        return
      fi
    elif [[ -z $gone ]]; then
      gone=$SECONDS
      hw_log '  the controller went away with its gateway (expected): waiting for it'
    fi
    sleep 5
  done
  if [[ -n $gone ]]; then
    printf '{"state":"away","error":{"message":"the controller did not come back within %s s"}}\n' "$2"
  else
    printf '%s\n' "${job:-"{}"}"
  fi
  return 1
}

# D-166 (c4a): restarting the gateway the controller runs on; the job resumes once both are back.
check_local_reboot() {
  needs_local || return 0
  local node=$LOCAL job result start
  confirm "Restart $node, the gateway the controller runs on? The network and the controller go down for a few minutes; the controller finishes the job when both are back." || {
    skip "$node" 'declined'
    return
  }
  start=$SECONDS
  job=$(start_job POST /reboots "$(jq -nc --argjson id "${N_ID[$node]}" '{nodes: [$id]}')") || {
    fail "$node" 'the controller refused the restart'
    return
  }
  if ! result=$(job_wait_away "$job" 1200); then
    fail "$node" "the restart failed: $(job_error "$result")"
    return
  fi
  pass "$node" "restarted; the controller was away $AWAY s and resumed the job, done after $((SECONDS - start)) s"
}

# upgrade_options NODE_ID: the catalog (JSON) on stdin; the images the gateway can be flashed
# with, one per line: "asu RELEASE", "official RELEASE", "upload SHA256 NAME".
upgrade_options() {
  jq -r --argjson id "$1" '. as $c | (.nodes[] | select(.node == $id)) as $n
    | ($n.offers[] | select(.profile != null) | (if $c.error == null then "asu \(.release)" else empty end), "official \(.release)"),
      ($n.uploads[] as $s | $c.uploads[] | select(.sha256 == $s) | "upload \(.sha256) \(.name)")'
}

# asu_build ID RELEASE: ASU's finished build of RELEASE for the node, by its hash.
asu_build() {
  local hash build state deadline=$((SECONDS + 900))
  hash=$(api POST "/firmware/nodes/$1/builds" "$(jq -nc --arg r "$2" '{release: $r}')" | jq -er .build.hash) || return 1
  hw_log "  ASU builds the image ($hash)"
  while ((SECONDS < deadline)); do
    build=$(api GET "/firmware/builds/$hash") || return 1
    state=$(jq -r .state <<<"$build")
    case $state in
    done) printf '%s\n' "$hash" && return 0 ;;
    failed) hw_log "  ASU: $(jq -r '.error // "failed"' <<<"$build")" && return 1 ;;
    esac
    sleep 10
  done
  return 1
}

# D-166 (c4b): a firmware upgrade of the gateway the controller runs on: the controller stops
# for the flash, resumes after it, and puts its package back from the feed (no image carries it).
check_local_upgrade() {
  needs_local || return 0
  local node=$LOCAL id=${N_ID[$LOCAL]} options=() pick source release body job result start pkg now
  if [[ ${N_MODE[$node]} != managed ]]; then
    skip "$node" 'in observe mode: upgrades need management'
    return
  fi
  mapfile -t options < <(api GET /firmware | upgrade_options "$id")
  if ((${#options[@]} == 0)); then
    skip "$node" 'nothing on offer (the latest release of its branch?): upload an image on the Updates page to flash one'
    return
  fi
  pick=$(choose "Which image flashes $node, the gateway the controller runs on? This can't be undone: it keeps the new firmware." "${options[@]}") || {
    skip "$node" 'no image chosen'
    return
  }
  confirm "Flash $node with $pick? The network and the controller go down for several minutes; the controller resumes the job and puts its package back from the feed (the gateway needs internet)." || {
    skip "$node" 'declined'
    return
  }
  read -r source release _ <<<"$pick"
  case $source in
  asu)
    local hash
    hash=$(asu_build "$id" "$release") || {
      fail "$node" "ASU didn't build $release"
      return
    }
    body=$(jq -nc --arg r "$release" --arg b "$hash" '{source: "asu", release: $r, build: $b}')
    ;;
  official) body=$(jq -nc --arg r "$release" '{source: "official", release: $r}') ;;
  upload) body=$(jq -nc --arg s "$release" '{source: "upload", sha256: $s}') ;;
  esac
  start=$SECONDS
  job=$(start_job POST "/firmware/nodes/$id/install" "$body") || {
    fail "$node" 'the controller refused the upgrade'
    return
  }
  if ! result=$(job_wait_away "$job" 3600); then
    fail "$node" "the upgrade failed: $(job_error "$result")"
    return
  fi
  now=$(on "$node" '. /etc/os-release; echo "$VERSION_ID"' || echo '?')
  pkg=$(on "$node" '{ apk info -e uniwrt || opkg status uniwrt | grep -q "install ok installed"; } >/dev/null 2>&1 && echo yes' || true)
  if [[ $pkg != yes ]]; then
    fail "$node" "flashed to OpenWrt $now, but the uniwrt package isn't installed again"
  elif [[ $source != upload && $now != "$release" ]]; then
    fail "$node" "the job succeeded, but the gateway runs OpenWrt $now, not $release"
  else
    pass "$node" "OpenWrt ${N_RELEASE[$node]:-?} → $now ($source); the controller was away $AWAY s, resumed and reinstalled its package; done after $((SECONDS - start)) s"
    N_RELEASE[$node]=$now
  fi
}
