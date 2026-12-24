#!/usr/bin/env bash
# The test gates of TS-30 in one command (docs/technical-spec/quality-and-testing.md,
# "Gate runner"). fmt and the dataset guard (`.config/datasets.sh guard`: no
# dataset file in the repository) run first, with the standards' files
# (`.config/standards.sh`), which tests read. Then the builds run one after
# another, each in its own target directory under /dev/shm/lpg-target and
# with line tables only: clippy and clippy under `--cfg fuzzing`, both without
# and with the feature `bolt`, and the test binaries of nextest (the same),
# loom and shuttle. Two full-debuginfo test builds at
# once, with their output on tmpfs, exceeded an 18 GiB cap (rmp #396). The
# test runs then run at once. The stress profile runs last, alone: its
# load of 16 copies per test is part of its design.
#
#     LPG_LAB_EXT4=/data/tmp/lpg-lab LPG_LAB_XFS=/mnt/lpg-xfs .config/gates.sh
#
# LPG_GATE_TARGET names another directory for the builds; the main build goes
# where cargo is configured to put it. The lab variables, when set, reach nextest and the stress profile. Each
# gate's output goes to $LPG_GATE_LOGS (default: a new directory under
# /tmp), and one line per gate gives its exit status and wall time. The
# single-use target directories (cfgfuzz, loom, shuttle, bolt) are deleted at the
# end; the main one and clippy's are kept for the next incremental build.
# The run has one root seed (TS-30 Run profiles): LPG_TEST_SEED if set,
# otherwise drawn from /dev/urandom; it is exported to every gate and
# printed first and in the last line, so that any failure of the run
# reproduces from it. Exits 0 only if every gate passed.
set -u
cd "$(dirname "$0")/.."
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED
export CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0
echo "LPG_TEST_SEED=$LPG_TEST_SEED"
t=${LPG_GATE_TARGET:-/dev/shm/lpg-target}
logs=${LPG_GATE_LOGS:-$(mktemp -d /tmp/lpg-gates.XXXXXX)}
mkdir -p "$logs"
echo "gate logs: $logs"

# gate NAME COMMAND...: runs COMMAND with its output in $logs/NAME.log and
# prints its exit status and wall time.
gate() {
    local name=$1 start=$SECONDS
    shift
    "$@" >"$logs/$name.log" 2>&1
    local rc=$?
    echo "$name: exit $rc, $((SECONDS - start)) s"
    return $rc
}

start=$SECONDS
failed=0
fail() { failed=$((failed + 1)); echo "FAILED: $1 ($logs/$1.log)"; }
step() { gate "$@" || fail "$1"; }
step fmt cargo fmt --all -- --check
step datasets .config/datasets.sh guard
step standards .config/standards.sh

loom=(env RUSTFLAGS="--cfg loom" cargo test -p lpg --lib --release --target-dir "$t/loom")
shuttle=(env RUSTFLAGS="--cfg shuttle" cargo test -p lpg --lib --target-dir "$t/shuttle")
# The feature `bolt` (TS-22) only adds `src/bolt/`: the default build runs the
# whole suite, and the build with the feature the tests that it adds.
bolt=(cargo nextest run -p lpg --features bolt --target-dir "$t/bolt" -E "test(bolt)")
step clippy cargo clippy --all-targets --target-dir "$t/clippy" -- -D warnings
step clippy-bolt cargo clippy --all-targets --features bolt --target-dir "$t/clippy" -- -D warnings
step cfgfuzz env RUSTFLAGS="--cfg fuzzing" cargo clippy --lib --target-dir "$t/cfgfuzz" -- -D warnings
step cfgfuzz-bolt env RUSTFLAGS="--cfg fuzzing" cargo clippy --lib --features bolt --target-dir "$t/cfgfuzz" -- -D warnings
rm -rf "$t/cfgfuzz"
step nextest-build cargo nextest run -p lpg --no-run
step nextest-bolt-build "${bolt[@]}" --no-run
step loom-build "${loom[@]}" --no-run
step shuttle-build "${shuttle[@]}" --no-run
echo "builds: $((SECONDS - start)) s"

pids=() names=()
run() { gate "$@" & pids+=($!); names+=("$1"); }
run nextest cargo nextest run -p lpg --no-fail-fast
run nextest-bolt "${bolt[@]}" --no-fail-fast
run loom "${loom[@]}" loom_
run shuttle "${shuttle[@]}" shuttle_
for i in "${!pids[@]}"; do wait "${pids[$i]}" || fail "${names[$i]}"; done
rm -rf "$t/loom" "$t/shuttle" "$t/bolt"
step stress cargo nextest run -p lpg --profile stress --no-fail-fast
echo "all gates: $((SECONDS - start)) s, $failed failed, LPG_TEST_SEED=$LPG_TEST_SEED"
exit $((failed > 0))
