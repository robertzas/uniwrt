# shellcheck shell=bash
# shellcheck disable=SC2016,SC2034 # node scripts are single-quoted; the globals serve the other parts
# Helpers of the hardware acceptance run (TESTING.md, Hardware acceptance; D-161), sourced by
# scripts/hw-acceptance.sh: commands on the nodes, the controller's API, questions for the owner,
# and the results.

hw_log() { printf '%s\n' "$*" >&2; }
hw_die() {
  printf 'hw-acceptance: %s\n' "$*" >&2
  exit 2
}

# The nodes, by name: address, SSH port, role, mode, controller id, release, model, adoption
# time (Unix seconds), whether it runs the basic wpad, and whether the controller runs on it
# (D-166: the controller reaches it over loopback, this run at --gateway-host). NODES keeps
# their order.
NODES=()
declare -A N_HOST=() N_PORT=() N_ROLE=() N_MODE=() N_ID=() N_VERSION=() N_MODEL=() N_ADOPTED=() N_BASIC_WPAD=() N_LOCAL=()

# add_node NAME HOST [ROLE] [PORT]
add_node() {
  NODES+=("$1")
  N_HOST[$1]=$2
  N_ROLE[$1]=${3:-ap}
  N_PORT[$1]=${4:-22}
  N_MODE[$1]=observe
  N_ID[$1]=''
  N_VERSION[$1]=''
  N_MODEL[$1]=''
  N_ADOPTED[$1]=''
  N_BASIC_WPAD[$1]=''
  N_LOCAL[$1]=''
}

# url_host URL: the host of an http(s) URL, without brackets or port.
url_host() {
  local host=${1#*://}
  host=${host%%/*}
  host=${host##*@}
  if [[ $host == \[* ]]; then
    host=${host#[}
    host=${host%%]*}
  else
    host=${host%:*}
  fi
  printf '%s\n' "$host"
}

# is_loopback HOST
is_loopback() { [[ $1 == localhost || $1 == ::1 || $1 =~ ^127\. ]]; }

# sq VALUE: VALUE single-quoted for a POSIX shell.
sq() { printf "'%s'" "${1//\'/\'\\\'\'}"; }

# How a node is reached: HW_SSH is a command that takes the node's address last and runs what it
# reads on stdin (the default logs in as root with your own SSH key; the lab's test passes
# "docker exec -i" and container names).
read -ra HW_SSH_CMD <<<"${HW_SSH:-ssh -o BatchMode=yes -o ConnectTimeout=10 -l root}"
HW_TIMEOUT=${HW_TIMEOUT:-90}

# on NODE SCRIPT [ARG…]: runs the POSIX sh SCRIPT on NODE, its ARGs as $1…; the script's stdout
# and exit status. The ARGs travel quoted in a `set --` line of the script itself, never on a
# command line, so ssh and docker exec read them alike.
on() {
  local node=$1 script=$2 args='' a
  shift 2
  for a in "$@"; do args+=" $(sq "$a")"; done
  local cmd=("${HW_SSH_CMD[@]}")
  if [[ -z ${HW_SSH-} && ${N_PORT[$node]} != 22 ]]; then cmd+=(-p "${N_PORT[$node]}"); fi
  printf 'set --%s\n%s\n' "$args" "$script" | timeout "$HW_TIMEOUT" "${cmd[@]}" "${N_HOST[$node]}" sh -s
}

# private_tmp_dir NODE: creates a root-owned private directory (mode 0700) under the node's
# world-writable /tmp with mktemp and prints its path; files a check writes and runs as root go
# inside it, never at a predictable /tmp path or through a possible pre-existing symlink.
# shellcheck disable=SC2016 # $d and the quotes are the node shell's
PRIVATE_TMP='umask 077; d=$(mktemp -d -p /tmp uniwrt-hw.XXXXXX) || exit 1; chmod 0700 "$d"; printf "%s\n" "$d"'
private_tmp_dir() {
  local node=$1 dir
  dir=$(on "$node" "$PRIVATE_TMP") || return 1
  [[ $dir =~ ^/tmp/uniwrt-hw\.[A-Za-z0-9]+$ ]] || return 1
  printf '%s\n' "$dir"
}

# cached NODE KEY SCRIPT [ARG…]: on NODE SCRIPT…, read once per run (facts the checks share).
cached() {
  local node=$1 key=$2 file
  shift 2
  file=$HW_WORK/cache-$node-$key
  [[ -e $file ]] || on "$node" "$@" >"$file" 2>/dev/null || true
  cat "$file"
}
wireless_status() { cached "$1" wireless 'ubus call network.wireless status 2>/dev/null || echo "{}"'; }
board_json() { cached "$1" board 'cat /etc/board.json 2>/dev/null || echo "{}"'; }
uci_show() { cached "$1" "uci-$2" 'uci -q show "$1" || true' "$2"; }

# aps NODE: the node's access points as JSON lines: radio, band, htmode, channel, section, ifname,
# ssid, encryption (without its cipher), ft, m2u (booleans), owe_pair (the other BSS's ifname or "").
aps() {
  wireless_status "$1" | jq -c '
    def on: . == true or . == 1 or . == "1";
    to_entries[] | .key as $radio | .value as $r | ($r.interfaces // [])[]
    | select((.config.mode // "ap") == "ap" and (.ifname // "") != "")
    | {radio: $radio, band: ($r.config.band // ""), htmode: ($r.config.htmode // ""),
       channel: ($r.config.channel // ""), section: .section, ifname: .ifname,
       ssid: (.config.ssid // ""), encryption: ((.config.encryption // "none") | split("+")[0]),
       ft: ((.config.ieee80211r // false) | on),
       m2u: ((.config.multicast_to_unicast // true) | . != false and . != 0 and . != "0"),
       owe_pair: (.config.owe_transition_ifname // "")}' 2>/dev/null
}

# --- the controller's API ----------------------------------------------------------------------

HW_API=''
HW_JAR=''
HW_CURL_TLS=(-k)

# api METHOD PATH [JSON]: the response body; fails on an error status, printing it.
api() {
  local method=$1 path=$2 body=${3-} out status
  out=$HW_WORK/api-body
  local args=(-sS "${HW_CURL_TLS[@]}" -o "$out" -w '%{http_code}' -b "$HW_JAR" -c "$HW_JAR"
    -X "$method" -H 'accept: application/json')
  [[ $method == GET ]] || args+=(-H 'x-uniwrt-csrf: 1')
  [[ -z $body ]] || args+=(-H 'content-type: application/json' --data-binary "$body")
  status=$(curl "${args[@]}" "$HW_API/api/v1$path") || return 1
  if ((status >= 400)); then
    hw_log "$method $path: HTTP $status: $(cat "$out")"
    return 1
  fi
  cat "$out"
}

# job_wait ID SECONDS: waits for a job to end and prints its final JSON; fails unless it
# succeeded within SECONDS.
job_wait() {
  local id=$1 deadline=$((SECONDS + $2)) job state
  while :; do
    job=$(api GET "/jobs/$id") || return 1
    state=$(jq -r .state <<<"$job")
    if [[ $state != running ]]; then
      printf '%s\n' "$job"
      [[ $state == succeeded ]]
      return
    fi
    if ((SECONDS >= deadline)); then
      printf '%s\n' "$job"
      return 1
    fi
    sleep 3
  done
}
# job_error JOB: why a job failed, for the report.
job_error() {
  jq -r '(.error.message // ("still " + .state))
    + ([.steps[]? | select(.state == "failed") | .name] | if length > 0 then " (" + join(", ") + ")" else "" end)' <<<"$1"
}

# --- questions -------------------------------------------------------------------------------

# Questions are read from the terminal; a run without one (CI, a pipe) asks nothing, so nothing
# that changes a node runs, and nothing that needs a person.
HW_TTY=''
if [[ -t 0 ]]; then HW_TTY=/dev/stdin; fi

# confirm QUESTION: yes only when the owner types y.
confirm() {
  [[ -n $HW_TTY ]] || return 1
  local answer
  read -r -p "$1 [y/N] " answer <"$HW_TTY" || return 1
  [[ $answer == [yY] || $answer == [yY][eE][sS] ]]
}

# choose QUESTION OPTION…: prints the option picked by its number; fails when none is.
choose() {
  [[ -n $HW_TTY ]] || return 1
  local question=$1 i=1 option answer
  shift
  (($#)) || return 1
  hw_log "$question"
  for option in "$@"; do
    hw_log "  $i) $option"
    i=$((i + 1))
  done
  read -r -p "number (empty to skip): " answer <"$HW_TTY" || return 1
  [[ $answer =~ ^[0-9]+$ ]] && ((answer >= 1 && answer <= $#)) || return 1
  printf '%s\n' "${!answer}"
}

# wait_enter PROMPT: fails when the owner types s (skip).
wait_enter() {
  [[ -n $HW_TTY ]] || return 1
  local answer
  read -r -p "$1 (Enter when done, s to skip) " answer <"$HW_TTY" || return 1
  [[ $answer != [sS] ]]
}

# --- results ---------------------------------------------------------------------------------

R_CHECK=() R_NODE=() R_RESULT=() R_DETAIL=()
CURRENT=''

# record pass|fail|skip NODE DETAIL: a result of the running check (CURRENT) on NODE ("-": the site).
record() {
  R_CHECK+=("$CURRENT")
  R_NODE+=("$2")
  R_RESULT+=("$1")
  R_DETAIL+=("$3")
  local mark
  case $1 in pass) mark='✓' ;; fail) mark='✗' ;; *) mark='-' ;; esac
  hw_log "  $mark $CURRENT [$2] $1${3:+: $3}"
}
pass() { record pass "$@"; }
fail() { record fail "$@"; }
skip() { record skip "$@"; }

# Undo steps of a changing check: run newest first when the check ends or the run is
# interrupted, so a node is never left changed.
UNDO=()
undo_push() { UNDO+=("$1"); }
undo_run() {
  local i
  for ((i = ${#UNDO[@]} - 1; i >= 0; i--)); do
    hw_log "  undo: ${UNDO[i]}"
    eval "${UNDO[i]}" || hw_log "  undo failed: ${UNDO[i]}"
  done
  UNDO=()
}
