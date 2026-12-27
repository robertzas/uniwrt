#!/usr/bin/env bash
# Tests scripts/uci-conformance.sh without Docker or uci: a clean fixture tree passes --check,
# a changed output fails, and an orphaned .out file (no matching fixture input) is detected.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

ws=$tmp/ws
fixtures=$ws/crates/uci/fixtures
mkdir -p "$ws/scripts" "$ws/crates/uci/src/tests" \
  "$fixtures/cases" "$fixtures/openwrt/24.10" "$fixtures/openwrt/25.12"
cp "$root/scripts/uci-conformance.sh" "$ws/scripts/"
cp "$root/scripts/pins.sh" "$ws/scripts/"
printf 'config interface lan\n' >"$fixtures/openwrt/24.10/network"
printf 'config interface lan\n' >"$fixtures/openwrt/25.12/network"
printf 'config system\n' >"$fixtures/cases/simple"
# The fake uci prints the input file, so these are the expected outputs.
for f in cases/simple openwrt/24.10/network openwrt/25.12/network; do
  cp "$fixtures/$f" "$fixtures/$f.out"
done
cat >"$ws/crates/uci/src/tests/conformance.rs" <<'EOF'
fixtures![
    "cases/simple",
    "openwrt/24.10/network",
    "openwrt/25.12/network",
];
EOF

# A stub uci prints a fixture's input; a stub docker runs the script's probe on the host with
# /f and /o rewritten to the bind-mount paths.
cat >"$tmp/uci" <<'EOF'
#!/usr/bin/env bash
# uci -c DIR export NAME
cat "$2/$4"
EOF
cat >"$tmp/docker" <<'EOF'
#!/usr/bin/env bash
dir_f='' dir_o='' probe=''
while (($#)); do
  case $1 in
  run) shift ;;
  --rm) shift ;;
  --network | --user) shift 2 ;;
  -v)
    case $2 in
    *:/f:ro) dir_f=${2%:/f:ro} ;;
    *:/o) dir_o=${2%:/o} ;;
    esac
    shift 2
    ;;
  sh)
    shift
    [[ ${1-} == -c ]] || exit 2
    probe=$2
    shift 2
    ;;
  *) shift ;;
  esac
done
probe=${probe//\/f\//$dir_f/}
probe=${probe//\/o\//$dir_o/}
sh -c "$probe"
EOF
chmod +x "$tmp/uci" "$tmp/docker"
run() { PATH="$tmp:$PATH" bash "$ws/scripts/uci-conformance.sh" --check; }

out=$(run 2>&1) || fail "a clean --check failed: $out"
[[ -z $out ]] || fail "a clean --check printed: $out"

# A stale output is refused.
printf 'changed\n' >"$fixtures/cases/simple.out"
status=0 out=$(run 2>&1) || status=$?
[[ $status != 0 ]] || fail "a changed .out passed"
[[ $out == *"cases/simple.out differs"* ]] || fail "changed output message: $out"
cp "$fixtures/cases/simple" "$fixtures/cases/simple.out"

# Orphaned .out files (their inputs were removed) are refused in both fixture groups.
printf 'old\n' >"$fixtures/cases/orphan.out"
printf 'old\n' >"$fixtures/openwrt/24.10/stale.out"
status=0 out=$(run 2>&1) || status=$?
[[ $status != 0 ]] || fail "orphaned .out files passed"
[[ $out == *"cases/orphan.out is orphaned"* ]] || fail "no cases orphan message: $out"
[[ $out == *"openwrt/24.10/stale.out is orphaned"* ]] || fail "no openwrt orphan message: $out"
rm "$fixtures/cases/orphan.out" "$fixtures/openwrt/24.10/stale.out"

# A missing .out is reported clearly too.
rm "$fixtures/cases/simple.out"
status=0 out=$(run 2>&1) || status=$?
[[ $status != 0 ]] || fail "a missing .out passed"
[[ $out == *"cases/simple.out is missing"* ]] || fail "missing output message: $out"

echo "uci-conformance.test.sh: ok"
