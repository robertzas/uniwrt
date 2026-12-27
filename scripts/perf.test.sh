#!/usr/bin/env bash
# Tests for scripts/perf.sh (D-149): each check passes under its budget and fails over it.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

budgets() {
  printf '{"initial_js_gzip":{"max":%s,"unit":"bytes"},"binary":{"max":%s,"unit":"bytes"},"cold_start":{"max":1000,"unit":"ms"}}' "$1" "$2" >"$tmp/budgets.json"
}
perf() { UNIWRT_PERF_BUDGETS=$tmp/budgets.json GITHUB_STEP_SUMMARY='' "$here/perf.sh" "$@"; }

# A page with an entry script, a preload, a stylesheet (not counted) and a lazy chunk (not named).
mkdir -p "$tmp/dist/assets"
head -c 20000 /dev/urandom >"$tmp/dist/assets/index-a.js" # random bytes barely compress
head -c 10000 /dev/urandom >"$tmp/dist/assets/vendor-b.js"
head -c 50000 /dev/urandom >"$tmp/dist/assets/lazy-c.js"
head -c 50000 /dev/urandom >"$tmp/dist/assets/index-d.css"
cat >"$tmp/dist/index.html" <<'EOF'
<script type="module" crossorigin src="/assets/index-a.js"></script>
<link rel="modulepreload" crossorigin href="/assets/vendor-b.js">
<link rel="stylesheet" crossorigin href="/assets/index-d.css">
EOF

budgets 40000 1000
out=$(perf js "$tmp/dist") || fail "js under budget failed: $out"
[[ $out == "Initial JS (gzip): 30."*" kB (budget 40.0 kB), ok" ]] || fail "js line: $out"

budgets 25000 1000
if out=$(perf js "$tmp/dist"); then fail "js over budget passed: $out"; fi
[[ $out == *"OVER BUDGET" ]] || fail "js over-budget line: $out"

echo '<script src="/assets/missing.js"></script>' >"$tmp/dist/index.html"
set +e; perf js "$tmp/dist" >/dev/null 2>&1; status=$?; set -e
((status == 2)) || fail "a missing script should exit 2, got $status"

truncate -s 1500000 "$tmp/bin"
budgets 1 2000000
out=$(perf binary "$tmp/bin") || fail "binary under budget failed: $out"
[[ $out == "Binary (bin): 1.50 MB (budget 2.00 MB), ok" ]] || fail "binary line: $out"
budgets 1 1000000
if perf binary "$tmp/bin" >/dev/null; then fail "binary over budget passed"; fi

# The summary gets the same line.
UNIWRT_PERF_BUDGETS=$tmp/budgets.json GITHUB_STEP_SUMMARY=$tmp/summary "$here/perf.sh" binary "$tmp/bin" >/dev/null || true
grep -qx -- '- Binary (bin): 1.50 MB (budget 1.00 MB), OVER BUDGET' "$tmp/summary" || fail "summary: $(cat "$tmp/summary")"

# The agent's RSS comes from a file named for its release.
printf '{"agent_rss":{"max":%s,"unit":"bytes"}}' 4000000 >"$tmp/budgets.json"
echo 2100000 >"$tmp/25.12.6"
out=$(perf agent-rss "$tmp/25.12.6") || fail "agent-rss under budget failed: $out"
[[ $out == "Agent RSS (25.12.6): 2.10 MB (budget 4.00 MB), ok" ]] || fail "agent-rss line: $out"
echo 'peak 23 MB' >"$tmp/24.10.8"
set +e; perf agent-rss "$tmp/24.10.8" >/dev/null 2>&1; status=$?; set -e
((status == 2)) || fail "a file without a byte count should exit 2, got $status"

# Budgets and values may have decimals (a CPU share in percent).
printf '{"agent_rss":{"max":0.5,"unit":"percent"}}' >"$tmp/budgets.json"
echo 1 >"$tmp/cpu"
if out=$(perf agent-rss "$tmp/cpu"); then fail "a value over a decimal budget passed: $out"; fi
[[ $out == "Agent RSS (cpu): 1.00 % (budget 0.50 %), OVER BUDGET" ]] || fail "percent line: $out"

# The pure helpers of perf.sh (also sourced by perf-bench.sh).
mkdir -p "$tmp/data"
truncate -s 1200 "$tmp/data/uniwrt.db"
truncate -s 300 "$tmp/data/uniwrt.db-wal"
out=$(bash -c 'source "$1"; db_bytes "$2"' _ "$here/perf.sh" "$tmp/data")
[[ $out == 1500 ]] || fail "db_bytes: $out"
out=$(bash -c 'source "$1"; p99_ms "$2"' _ "$here/perf.sh" <(printf '200 0.001\n200 0.002\n200 0.050\n'))
[[ $out == 50.0 ]] || fail "p99_ms: $out"
# Nearest rank ceil(0.99 N) in integer arithmetic: N=100 is the 99th sample, N=101 the 100th.
out=$(bash -c 'source "$1"; p99_ms "$2"' _ "$here/perf.sh" <(seq 1 100 | awk '{ print 200, $1 / 1000 }'))
[[ $out == 99.0 ]] || fail "p99_ms for N=100 should be 99.0: $out"
out=$(bash -c 'source "$1"; p99_ms "$2"' _ "$here/perf.sh" <(seq 1 101 | awk '{ print 200, $1 / 1000 }'))
[[ $out == 100.0 ]] || fail "p99_ms for N=101 should be 100.0: $out"
out=$(bash -c 'source "$1"; p99_ms "$2"' _ "$here/perf.sh" <(printf '200 0.007\n'))
[[ $out == 7.0 ]] || fail "p99_ms for N=1: $out"
out=$(bash -c 'source "$1"; cpu_percent 5 100 250000000' _ "$here/perf.sh")
[[ $out == 20.0 ]] || fail "cpu_percent: $out"

# Storage growth of a fake demo: serve creates the database and grows its WAL.
mkdir -p "$tmp/bin-dir"
cat >"$tmp/bin-dir/fake" <<'EOS'
#!/usr/bin/env bash
[[ ${1:-} == healthcheck ]] && exit 0
data=
while (($#)); do
  case $1 in
    --data-dir) data=$2; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$data"
truncate -s 1000 "$data/uniwrt.db"
(
  trap 'exit 0' TERM
  while :; do
    truncate -s +200 "$data/uniwrt.db-wal"
    sleep 0.05
  done
) &
writer=$!
trap 'kill "$writer" 2>/dev/null; exit 0' TERM INT
while :; do sleep 1; done
EOS
chmod +x "$tmp/bin-dir/fake"
printf '{"db_size":{"max":100000,"unit":"bytes"},"db_growth":{"max":100000,"unit":"bytes"}}' >"$tmp/storage.json"
out=$(UNIWRT_PERF_BUDGETS=$tmp/storage.json UNIWRT_PERF_SETTLE_S=0 UNIWRT_PERF_STORAGE_S=1 GITHUB_STEP_SUMMARY='' \
  "$here/perf.sh" storage "$tmp/bin-dir/fake") || fail "storage under budget failed: $out"
[[ $out == *"DB size (50 nodes, 1,000 clients): "*" kB (budget 100.0 kB), ok"* ]] || fail "storage size line: $out"
[[ $out == *"DB growth (50 nodes, 1,000 clients, 1 s): "*" (budget 100.0 kB), ok"* ]] || fail "storage growth line: $out"
printf '{"db_size":{"max":100000,"unit":"bytes"},"db_growth":{"max":1,"unit":"bytes"}}' >"$tmp/storage.json"
if out=$(UNIWRT_PERF_BUDGETS=$tmp/storage.json UNIWRT_PERF_SETTLE_S=0 UNIWRT_PERF_STORAGE_S=1 GITHUB_STEP_SUMMARY='' \
  "$here/perf.sh" storage "$tmp/bin-dir/fake"); then fail "storage over budget passed: $out"; fi
[[ $out == *"OVER BUDGET"* ]] || fail "storage over-budget line: $out"

# The criterion timing gate: under budget, over budget, and a missing measurement.
mkdir -p "$tmp/criterion/ingest_10x200/parse/new" "$tmp/criterion/logs/parse/new"
printf '{"median":{"point_estimate":1200000}}' >"$tmp/criterion/ingest_10x200/parse/new/estimates.json"
printf '{"median":{"point_estimate":20000}}' >"$tmp/criterion/logs/parse/new/estimates.json"
printf '{"bench_ingest_10x200_parse":{"max":5,"unit":"ms"},"bench_logs_parse":{"max":0.1,"unit":"ms"}}' >"$tmp/bench-budgets.json"
out=$(UNIWRT_PERF_BUDGETS=$tmp/bench-budgets.json GITHUB_STEP_SUMMARY='' "$here/perf-bench.sh" check "$tmp/criterion") ||
  fail "bench under budget failed: $out"
[[ $out == *"Bench ingest_10x200/parse (median): 1.2 ms (budget 5 ms), ok"* ]] || fail "bench line: $out"
[[ $out == *"Bench logs/parse (median): 0.02 ms (budget 0.1 ms), ok"* ]] || fail "bench logs line: $out"
out=$(UNIWRT_PERF_BUDGETS=$tmp/bench-budgets.json GITHUB_STEP_SUMMARY='' "$here/perf-bench.sh" check "$tmp/criterion" 'logs/') ||
  fail "bench check with a filter failed: $out"
[[ $out == *"Bench logs/parse"* && $out != *"ingest_10x200"* ]] || fail "bench filter line: $out"
set +e; UNIWRT_PERF_BUDGETS=$tmp/bench-budgets.json "$here/perf-bench.sh" check "$tmp/criterion" 'nomatch' >/dev/null 2>&1; status=$?; set -e
((status == 2)) || fail "a filter matching no bench should exit 2, got $status"
printf '{"bench_ingest_10x200_parse":{"max":1,"unit":"ms"},"bench_logs_parse":{"max":0.1,"unit":"ms"}}' >"$tmp/bench-budgets.json"
if out=$(UNIWRT_PERF_BUDGETS=$tmp/bench-budgets.json GITHUB_STEP_SUMMARY='' "$here/perf-bench.sh" check "$tmp/criterion"); then
  fail "bench over budget passed: $out"
fi
[[ $out == *"OVER BUDGET"* ]] || fail "bench over-budget line: $out"
printf '{"bench_missing_one":{"max":1,"unit":"ms"}}' >"$tmp/bench-budgets.json"
set +e; UNIWRT_PERF_BUDGETS=$tmp/bench-budgets.json "$here/perf-bench.sh" check "$tmp/criterion" >/dev/null 2>&1; status=$?; set -e
((status == 2)) || fail "a missing bench measurement should exit 2, got $status"

echo "perf.sh: all tests passed"
