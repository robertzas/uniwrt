#!/usr/bin/env bash
# Runs everything CI gates on, one line per step (`just check`). A failing step prints the start of
# its output; full logs stay in target/check/.
set -uo pipefail
cd "$(dirname "$0")/.." || exit

logs=target/check
mkdir -p "$logs"
failed=()

# step NAME DETAIL CMD...: runs CMD with its output captured. On success it prints the last match
# of the extended regex DETAIL in that output (such as a test count), if DETAIL is not empty.
step() {
  local name=$1 detail=$2 log=$logs/${1// /-}.log start=$SECONDS note lines
  shift 2
  if "$@" >"$log" 2>&1; then
    note=$([[ -n $detail ]] && grep -oE "$detail" "$log" | tail -n 1 | tr -s ' ')
    printf '✓ %s%s (%ss)\n' "$name" "${note:+: $note}" $((SECONDS - start))
    return 0
  fi
  lines=$(wc -l <"$log")
  printf '✗ %s (%ss)\n' "$name" $((SECONDS - start))
  head -n 150 "$log"
  if ((lines > 150)); then printf '… %s more lines in %s\n' $((lines - 150)) "$log"; fi
  failed+=("$name")
  return 1
}

skip() { printf -- '- %s (skipped: %s)\n' "$1" "$2"; }

# need STEP TOOL PROBE...: true if PROBE runs; otherwise STEP fails with an install hint.
need() {
  local name=$1 tool=$2
  shift 2
  if "$@" >/dev/null 2>&1; then return 0; fi
  printf '✗ %s (%s is missing: run "just setup")\n' "$name" "$tool"
  failed+=("$name")
  return 1
}

step rustfmt '' bash -c 'cargo fmt --all --check && rustfmt --check --edition 2024 fuzz/fuzz_targets/*.rs'
if ! step clippy '' bash -c 'cargo clippy --workspace --all-targets --locked -- -D warnings &&
  cargo clippy --locked -p uniwrt --features profiling -- -D warnings &&
  cargo clippy --locked -p uniwrt-node -p uniwrt-firmware --features uniwrt-node/fuzzing,uniwrt-firmware/fuzzing -- -D warnings'; then
  skip 'rust tests' 'clippy failed'
elif need 'rust tests' cargo-nextest cargo nextest --version; then
  # Also refreshes web/src/api/gen (ts-rs), so it runs before the web step.
  step 'rust tests' '[0-9]+ passed, [0-9]+ skipped' \
    cargo nextest run --workspace --locked --status-level fail --final-status-level fail
  # Each bench once (D-149): a panic or a broken fixture fails; the timings aren't checked.
  step benches '' cargo test --locked -p uniwrt-engine --bench ingest -p uniwrt-render --bench render \
    -p uniwrt-syslog --bench logs
  # Regression and demo tests refresh web/src/api/gen (ts-rs); a stale type file fails the check
  # as it does CI's rust job.
  step 'generated types' '' bash -c '
    if [[ -n $(git status --porcelain -- web/src/api/gen) ]]; then
      git status --short -- web/src/api/gen
      git diff -- web/src/api/gen
      echo "::error::web/src/api/gen is stale: run just gen and commit the result"
      exit 1
    fi'
fi
step 'code map' '' scripts/gen-map.sh --check
step 'arch check' '[0-9]+ crates, [0-9]+ web imports' scripts/arch-check.sh
if need cargo-deny cargo-deny cargo deny --version; then
  step cargo-deny '' cargo deny check
fi
step scripts '' bash -c 'scripts/next-version.test.sh && scripts/arch-check.test.sh && scripts/perf.test.sh && scripts/compat.test.sh && scripts/hw-acceptance.test.sh && scripts/package.test.sh && scripts/feed.test.sh && scripts/pins.test.sh && scripts/sbom.test.sh'
if need web bun bun --version; then
  # The last "N passed" is vitest's test count (after its file count).
  step web '[0-9]+ passed' \
    bash -c 'cd web && bun install --frozen-lockfile && bun run check'
fi
# The security scanners of CI's audit job (D-150); `just setup` installs the pinned tools.
if need zizmor zizmor zizmor --version; then
  step zizmor '' zizmor --quiet --format plain .github/
fi
if need osv-scanner osv-scanner osv-scanner --version; then
  step osv-scanner '' osv-scanner scan source --lockfile web/bun.lock
fi
if need shellcheck shellcheck shellcheck --version; then
  step shellcheck '' shellcheck scripts/*.sh scripts/compat/*.sh scripts/hw-acceptance/*.sh node-agent/speedtest.sh node-agent/txn/txn node-agent/txn/uniwrt-guard node-agent/ztp/first-boot.sh node-agent/ztp/uniwrt-hello node-agent/adoption/lend.sh packaging/openwrt/scripts/*
fi

if ((${#failed[@]})); then
  printf '\ncheck failed (%ss): %s\n' "$SECONDS" "$(printf '%s, ' "${failed[@]}" | sed 's/, $//')"
  exit 1
fi
printf '\ncheck passed (%ss)\n' "$SECONDS"
