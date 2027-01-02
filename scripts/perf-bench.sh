#!/usr/bin/env bash
# The criterion timing gate (D-149, performance budgets 2.0). `run` measures the benches with a
# short criterion run and then checks their medians against scripts/perf/budgets.json (the
# `bench_*` keys, in ms); `check <dir>` checks an existing target/criterion tree. A breach exits
# 1, a missing measurement or malformed tree exits 2. `just perf-bench` runs it locally; CI's
# `rust` job runs each bench once without a timing gate.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/perf.sh
source "$here/perf.sh"

BENCHES=(-p uniwrt-engine --bench ingest -p uniwrt-render --bench render -p uniwrt-syslog --bench logs)

check() {
  local dir=${1:-target/criterion} filter=${2:-} status=0 checked=0 keys key rest group bench file value
  mapfile -t keys < <(jq -er 'keys[] | select(startswith("bench_"))' "$budgets")
  ((${#keys[@]} > 0)) || die "no bench_* budgets in $budgets"
  for key in "${keys[@]}"; do
    rest=${key#bench_}
    if [[ $rest == ingest_* ]]; then
      group=${rest%_*}
      bench=${rest##*_}
    else
      group=${rest%%_*}
      bench=${rest#*_}
    fi
    if [[ -n $filter && ! $group/$bench =~ $filter ]]; then continue; fi
    file="$dir/$group/$bench/new/estimates.json"
    [[ -f $file ]] || die "missing bench measurement $file"
    value=$(jq -er '((.median.point_estimate // .mean.point_estimate) / 1000000
      | . * 1000 | round / 1000)' "$file") ||
      die "$file has no median or mean estimate"
    report "Bench $group/$bench (median)" "$key" "$value" || status=1
    checked=$((checked + 1))
  done
  ((checked > 0)) || die "no bench matched the filter '$filter'"
  return "$status"
}

run() {
  cargo bench --locked "${BENCHES[@]}" -- \
    --warm-up-time "${UNIWRT_BENCH_WARMUP_S:-1}" \
    --measurement-time "${UNIWRT_BENCH_TIME_S:-2}" \
    --sample-size "${UNIWRT_BENCH_SAMPLES:-10}" "$@"
  check "${UNIWRT_BENCH_DIR:-target/criterion}" "$@"
}

case ${1:-} in
  run) shift; run "$@" ;;
  check) [[ $# -le 3 ]] || die "usage: $0 check [dir] [filter]"; check "${2:-target/criterion}" "${3:-}" ;;
  *) die "usage: $0 run [criterion filter…] | check [dir]" ;;
esac
