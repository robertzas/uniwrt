#!/usr/bin/env bash
# Tests the OpenWrt init script's environment forwarding without a router: every documented
# UNIWRT_* runtime variable that is set in /etc/default/uniwrt reaches procd, unset variables are
# omitted so the binary's defaults apply, unknown names aren't forwarded, and UCI options win.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The init script's procd/config helpers, stubbed; start_service() is all that runs.
# shellcheck source=packaging/openwrt/files/etc/init.d/uniwrt
source packaging/openwrt/files/etc/init.d/uniwrt
DEFAULT_ENV_FILE=$tmp/no-such-file

declare -A uci_opts=()
config_load() { :; }
config_get() {
  local var=$1 section=$2 option=$3 default=${4-}
  printf -v "$var" '%s' "${uci_opts[$section.$option]-$default}"
}
config_get_bool() {
  local var=$1 section=$2 option=$3 default=${4-0} value
  value=${uci_opts[$section.$option]-$default}
  case $value in
  1 | on | true | yes | enabled) printf -v "$var" '%s' 1 ;;
  *) printf -v "$var" '%s' 0 ;;
  esac
}
config_list_foreach() {
  local section=$1 option=$2 fn=$3 value item
  value=${uci_opts[$section.$option]-}
  [ -n "$value" ] || return 0
  IFS=','
  for item in $value; do "$fn" "$item"; done
  unset IFS
}

cmd=()
env_args=()
procd_open_instance() { cmd=(); env_args=(); }
procd_set_param() {
  case $1 in
  command) shift; cmd=("$@") ;;
  env) shift; env_args=("$@") ;;
  esac
}
procd_append_param() {
  case $1 in
  command) shift; cmd+=("$@") ;;
  esac
}
procd_close_instance() { :; }
procd_add_reload_trigger() { :; }

fail() { echo "FAIL: $*" >&2; exit 1; }

# has_env NAME[=VALUE]: whether procd's env list has that variable (with that value).
has_env() {
  local want=$1 item
  for item in "${env_args[@]}"; do
    if [[ $want == *=* ]]; then
      [[ $item == "$want" ]] && return 0
    else
      [[ $item == "$want="* ]] && return 0
    fi
  done
  return 1
}
env_name() { local name=$1 item; for item in "${env_args[@]}"; do [[ $item == "$name="* ]] && return 0; done; return 1; }
cmd_arg() {
  local opt=$1 i
  for ((i = 0; i < ${#cmd[@]}; i++)); do
    if [[ ${cmd[i]} == "$opt" ]]; then printf '%s\n' "${cmd[i + 1]}"; return 0; fi
  done
  return 1
}
run_service() {
  uci_opts[main.data_dir]=$tmp/data
  start_service
}

# 1. A file with supported, unsupported and unset variables: only supported set ones are passed.
cat >"$tmp/default" <<'EOF'
UNIWRT_ASU_URL=off
UNIWRT_MASTER_KEY_FILE=/run/secrets/master.key
UNIWRT_MASTER_KEY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
UNIWRT_TRUSTED_PROXIES=127.0.0.1/32,10.0.0.0/8
UNIWRT_DB_CHECK=full
UNIWRT_DEMO=1
UNIWRT_DEMO_SEED=42
UNIWRT_UNKNOWN=ignored
OTHER=ignored
EOF
DEFAULT_ENV_FILE=$tmp/default
run_service
has_env UNIWRT_ASU_URL=off || fail "UNIWRT_ASU_URL wasn't forwarded"
has_env UNIWRT_MASTER_KEY_FILE=/run/secrets/master.key || fail "UNIWRT_MASTER_KEY_FILE wasn't forwarded"
has_env "UNIWRT_MASTER_KEY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef" ||
  fail "UNIWRT_MASTER_KEY wasn't forwarded"
has_env UNIWRT_TRUSTED_PROXIES=127.0.0.1/32,10.0.0.0/8 || fail "UNIWRT_TRUSTED_PROXIES wasn't forwarded"
has_env UNIWRT_DB_CHECK=full || fail "UNIWRT_DB_CHECK wasn't forwarded"
has_env UNIWRT_DEMO=1 || fail "UNIWRT_DEMO wasn't forwarded"
has_env UNIWRT_DEMO_SEED=42 || fail "UNIWRT_DEMO_SEED wasn't forwarded"
! env_name UNIWRT_UNKNOWN || fail "UNIWRT_UNKNOWN (not in the allowlist) was forwarded"
! env_name OTHER || fail "a non-UNIWRT_* variable was forwarded"
# Unset variables are omitted, so the binary's defaults apply (no hardcoded retention defaults).
for name in UNIWRT_LOG_RETENTION_DAYS UNIWRT_LOG_MAX_BYTES UNIWRT_EVENT_RETENTION_DAYS \
  UNIWRT_EVENT_MAX_EVENTS UNIWRT_METRICS_RAW_HOURS UNIWRT_METRICS_MINUTE_DAYS \
  UNIWRT_METRICS_HOUR_DAYS UNIWRT_CLIENT_RETENTION_DAYS UNIWRT_BACKUP_DIR \
  UNIWRT_FEEDS_BUDGET_BYTES; do
  ! env_name "$name" || fail "unset $name was injected into procd's environment"
done

# 2. Every documented runtime variable is on the allowlist and forwarded.
declare -A all_vars=(
  [UNIWRT_HTTP_LISTEN]=127.0.0.1:8082
  [UNIWRT_HTTPS_LISTEN]=127.0.0.1:8444
  [UNIWRT_TLS_NAMES]=gw.home.arpa
  [UNIWRT_TRUSTED_PROXIES]=127.0.0.1/32
  [UNIWRT_SYSLOG_LISTEN]=off
  [UNIWRT_IPERF3_LISTEN]=off
  [UNIWRT_ASU_URL]=off
  [UNIWRT_DATA_DIR]=/srv/uniwrt
  [UNIWRT_BACKUP_DIR]=/mnt/backups
  [UNIWRT_MASTER_KEY_FILE]=/run/secrets/master.key
  [UNIWRT_MASTER_KEY]=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
  [UNIWRT_SELF_UPGRADE]=on
  [UNIWRT_LOG]=warn
  [UNIWRT_LOG_RETENTION_DAYS]=9
  [UNIWRT_LOG_MAX_BYTES]=64MiB
  [UNIWRT_EVENT_RETENTION_DAYS]=9
  [UNIWRT_EVENT_MAX_EVENTS]=9000
  [UNIWRT_METRICS_RAW_HOURS]=9
  [UNIWRT_METRICS_MINUTE_DAYS]=9
  [UNIWRT_METRICS_HOUR_DAYS]=90
  [UNIWRT_CLIENT_RETENTION_DAYS]=9
  [UNIWRT_FEEDS_BUDGET_BYTES]=512MiB
  [UNIWRT_DB_CHECK]=full
  [UNIWRT_DEMO]=1
  [UNIWRT_DEMO_SEED]=42
  [UNIWRT_DEMO_ACCESS_POINTS]=2
  [UNIWRT_DEMO_CLIENTS]=12
  [UNIWRT_DEMO_FACTORY]=1
)
: >"$tmp/all-default"
for name in "${!all_vars[@]}"; do printf '%s=%s\n' "$name" "${all_vars[$name]}" >>"$tmp/all-default"; done
DEFAULT_ENV_FILE=$tmp/all-default
uci_opts=()
run_service
for name in "${!all_vars[@]}"; do
  has_env "$name=${all_vars[$name]}" || fail "$name wasn't forwarded from /etc/default/uniwrt"
done

# 3. UCI options override the file (and the env file still fills variables UCI doesn't set).
cat >"$tmp/default" <<'EOF'
UNIWRT_LOG_RETENTION_DAYS=3
UNIWRT_LOG_MAX_BYTES=256MiB
UNIWRT_BACKUP_DIR=/from/default
UNIWRT_FEEDS_BUDGET_BYTES=1GiB
UNIWRT_SELF_UPGRADE=off
UNIWRT_HTTP_LISTEN=127.0.0.1:9001
UNIWRT_ASU_URL=off
EOF
DEFAULT_ENV_FILE=$tmp/default
uci_opts[main.log_retention_days]=7
uci_opts[main.backup_dir]=/from/uci
uci_opts[main.feeds_budget_bytes]=512MiB
uci_opts[main.self_upgrade]=on
uci_opts[main.http_listen]=127.0.0.1:9000
uci_opts[main.data_dir]=$tmp/data2
start_service
has_env UNIWRT_LOG_RETENTION_DAYS=7 || fail "a UCI retention option didn't override the file"
has_env UNIWRT_LOG_MAX_BYTES=256MiB || fail "the file's un-shadowed retention setting was lost"
has_env UNIWRT_BACKUP_DIR=/from/uci || fail "a UCI backup_dir didn't override the file"
has_env UNIWRT_FEEDS_BUDGET_BYTES=512MiB || fail "a UCI feeds_budget_bytes didn't override the file"
has_env UNIWRT_SELF_UPGRADE=on || fail "a UCI self_upgrade didn't override the file"
has_env UNIWRT_ASU_URL=off || fail "an environment-only setting wasn't kept"
[[ $(cmd_arg --http-listen) == 127.0.0.1:9000 ]] || fail "a UCI http_listen didn't win over the file"
[[ $(cmd_arg --data-dir) == "$tmp/data2" ]] || fail "the UCI data_dir wasn't passed"
[[ $(grep -c '^UNIWRT_LOG_RETENTION_DAYS=' < <(printf '%s\n' "${env_args[@]}")) == 1 ]] ||
  fail "UNIWRT_LOG_RETENTION_DAYS was passed more than once"

# 3b. Without UCI options, the env file's CLI-backed settings take effect: they are forwarded,
# no overriding flag is passed, and the env data directory is prepared.
cat >"$tmp/env-only" <<EOF
UNIWRT_HTTP_LISTEN=127.0.0.1:9100
UNIWRT_HTTPS_LISTEN=127.0.0.1:9443
UNIWRT_SYSLOG_LISTEN=off
UNIWRT_LOG=debug
UNIWRT_DATA_DIR=$tmp/envdata
UNIWRT_SELF_UPGRADE=off
EOF
DEFAULT_ENV_FILE=$tmp/env-only
uci_opts=()
start_service
for name in UNIWRT_HTTP_LISTEN=127.0.0.1:9100 UNIWRT_HTTPS_LISTEN=127.0.0.1:9443 \
  UNIWRT_SYSLOG_LISTEN=off UNIWRT_LOG=debug "UNIWRT_DATA_DIR=$tmp/envdata" \
  UNIWRT_SELF_UPGRADE=off; do
  has_env "$name" || fail "$name wasn't forwarded from /etc/default/uniwrt"
done
for opt in --data-dir --http-listen --https-listen --syslog-listen --log; do
  ! cmd_arg "$opt" || fail "$opt was passed without a UCI option, overriding the env file"
done
[[ -d $tmp/envdata ]] || fail "the env file's data directory wasn't prepared"

# 3c. UCI options for the CLI-backed settings are passed as flags, so they still win.
uci_opts=()
uci_opts[main.data_dir]=$tmp/data3
uci_opts[main.http_listen]=127.0.0.1:9200
uci_opts[main.https_listen]=127.0.0.1:9543
uci_opts[main.syslog_listen]=0.0.0.0:5515
uci_opts[main.log]=warn
uci_opts[main.self_upgrade]=on
start_service
for pair in \
  "--data-dir=$tmp/data3" \
  "--http-listen=127.0.0.1:9200" \
  "--https-listen=127.0.0.1:9543" \
  "--syslog-listen=0.0.0.0:5515" \
  "--log=warn"; do
  opt=${pair%%=*}
  want=${pair#*=}
  [[ $(cmd_arg "$opt") == "$want" ]] || fail "UCI $opt didn't override the env file"
done
has_env UNIWRT_SELF_UPGRADE=on || fail "UCI self_upgrade didn't override the env file"

# 3d. Empty assignments in the env file are ignored, not forwarded as empty clap values.
cat >"$tmp/empty" <<'EOF'
UNIWRT_HTTP_LISTEN=
UNIWRT_HTTPS_LISTEN=
UNIWRT_SYSLOG_LISTEN=
UNIWRT_LOG=
UNIWRT_SELF_UPGRADE=
UNIWRT_DATA_DIR=
UNIWRT_LOG_RETENTION_DAYS=
UNIWRT_LOG_MAX_BYTES=
UNIWRT_EVENT_RETENTION_DAYS=
UNIWRT_EVENT_MAX_EVENTS=
UNIWRT_METRICS_RAW_HOURS=
UNIWRT_METRICS_MINUTE_DAYS=
UNIWRT_METRICS_HOUR_DAYS=
UNIWRT_CLIENT_RETENTION_DAYS=
UNIWRT_MASTER_KEY_FILE=
UNIWRT_MASTER_KEY=
UNIWRT_ASU_URL=
UNIWRT_BACKUP_DIR=
UNIWRT_FEEDS_BUDGET_BYTES=
EOF
DEFAULT_ENV_FILE=$tmp/empty
uci_opts=()
uci_opts[main.data_dir]=$tmp/data4
start_service
for name in UNIWRT_HTTP_LISTEN UNIWRT_HTTPS_LISTEN UNIWRT_SYSLOG_LISTEN \
  UNIWRT_LOG UNIWRT_SELF_UPGRADE UNIWRT_DATA_DIR UNIWRT_LOG_RETENTION_DAYS \
  UNIWRT_LOG_MAX_BYTES UNIWRT_EVENT_RETENTION_DAYS UNIWRT_EVENT_MAX_EVENTS \
  UNIWRT_METRICS_RAW_HOURS UNIWRT_METRICS_MINUTE_DAYS UNIWRT_METRICS_HOUR_DAYS \
  UNIWRT_CLIENT_RETENTION_DAYS UNIWRT_MASTER_KEY_FILE UNIWRT_MASTER_KEY UNIWRT_ASU_URL \
  UNIWRT_BACKUP_DIR UNIWRT_FEEDS_BUDGET_BYTES; do
  ! env_name "$name" || fail "empty $name was forwarded to procd"
done
for opt in --http-listen --https-listen --syslog-listen --log; do
  ! cmd_arg "$opt" || fail "empty $opt was passed on the command line"
done
for item in "${env_args[@]}"; do
  [[ $item == *= && -n ${item#*=} ]] || fail "an empty env assignment was forwarded: $item"
done

# 4. No file and no UCI overrides: CLI-backed options and retention variables stay unset (the
# binary's defaults apply; the package's /etc/config sets its own defaults).
DEFAULT_ENV_FILE=$tmp/missing
uci_opts=()
run_service
for name in UNIWRT_LOG_RETENTION_DAYS UNIWRT_LOG_MAX_BYTES UNIWRT_EVENT_RETENTION_DAYS \
  UNIWRT_EVENT_MAX_EVENTS UNIWRT_METRICS_RAW_HOURS UNIWRT_METRICS_MINUTE_DAYS \
  UNIWRT_METRICS_HOUR_DAYS UNIWRT_CLIENT_RETENTION_DAYS UNIWRT_BACKUP_DIR \
  UNIWRT_FEEDS_BUDGET_BYTES UNIWRT_ASU_URL UNIWRT_MASTER_KEY UNIWRT_SELF_UPGRADE \
  UNIWRT_HTTP_LISTEN UNIWRT_HTTPS_LISTEN UNIWRT_SYSLOG_LISTEN UNIWRT_LOG; do
  ! env_name "$name" || fail "$name was injected without being set"
done
for opt in --http-listen --https-listen --syslog-listen --log; do
  ! cmd_arg "$opt" || fail "$opt was passed without a UCI option or env value"
done

# 5. Inheritance from the caller's environment doesn't bypass /etc/default/uniwrt and UCI.
UNIWRT_ASU_URL=off UNIWRT_LOG=debug run_service
! env_name UNIWRT_ASU_URL || fail "the caller's UNIWRT_ASU_URL leaked into procd"
! env_name UNIWRT_LOG || fail "the caller's UNIWRT_LOG leaked into procd"
! cmd_arg --log || fail "the caller's UNIWRT_LOG overrode the log setting"

# 6. Disabled service: no instance.
uci_opts[main.enabled]=0
cmd=()
env_args=()
start_service
((${#cmd[@]} == 0 && ${#env_args[@]} == 0)) || fail "a disabled service started an instance"

# 7. Loads UCI list tls_name and passes it as --tls-names.
uci_opts=()
uci_opts[main.tls_name]='gw.home.arpa,192.168.1.10'
run_service
[[ $(cmd_arg --tls-names) == gw.home.arpa,192.168.1.10 ]] || fail "UCI tls_name wasn't passed"

echo "init-script.test.sh: ok"
