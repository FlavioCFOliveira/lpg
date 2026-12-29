#!/usr/bin/env bash
# The test gates of TS-30 in one command (docs/technical-spec/quality-and-testing.md,
# "Gate runner"). fmt and the dataset guard (`.config/datasets.sh guard`: no
# dataset file in the repository) run first, with the standards' files
# (`.config/standards.sh`), which tests read. Then the builds run one after
# another, each in its own directory under the build directory and
# with line tables only: clippy and clippy under `--cfg fuzzing`, both without
# and with the feature `bolt`, clippy with `bench` and `bolt` together, clippy
# of tools/lpg-bench, and the test binaries of nextest (the same as clippy),
# loom, shuttle and tools/lpg-bench. Two full-debuginfo test builds at
# once, with their output on tmpfs, exceeded an 18 GiB cap (rmp #396). The
# test runs of the crate then run at once. The tests that the feature `bolt`
# adds and the framework tests of tools/lpg-bench run after them, one after the
# other, because some of them measure time and memory, and the stress profile
# last, alone: its load of 16 copies per test is part of its design.
#
#     LPG_LAB_EXT4=/data/tmp/lpg-lab LPG_LAB_XFS=/mnt/lpg-xfs .config/gates.sh
#
# The build directory is LPG_GATE_TARGET, or CARGO_TARGET_DIR, or the one of
# `.config/target-dir.sh`: each worktree has its own. The lab variables, when
# set, reach nextest and the stress profile. Each
# gate's output goes to $LPG_GATE_LOGS (default: a new directory under
# /tmp), and one line per gate gives its exit status and wall time. The
# single-use target directories (cfgfuzz, loom, shuttle, bolt, bench) are deleted at the
# end; the main one and clippy's are kept for the next incremental build.
# The run has one root seed (TS-30 Run profiles): LPG_TEST_SEED if set,
# otherwise drawn from /dev/urandom; it is exported to every gate and
# printed first and in the last line, so that any failure of the run
# reproduces from it. Exits 0 only if every gate passed.
set -u
cd "$(dirname "$0")/.."
source .config/target-dir.sh
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED
export CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0
echo "LPG_TEST_SEED=$LPG_TEST_SEED"
t=${LPG_GATE_TARGET:-${CARGO_TARGET_DIR:-$(target_of Cargo.toml)}}
[[ -n $t ]] || { echo "gates: no build directory"; exit 2; }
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
# From its directory, where its own configuration of cargo and nextest is. No
# `--all`: it would also format the vendored crate.
bench() { env -C tools/lpg-bench "$@"; }
step bench-fmt bench cargo fmt -- --check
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
step clippy-bench cargo clippy --all-targets --features bench,bolt --target-dir "$t/clippy" -- -D warnings
# `--no-deps`: the crate has its own gates, and the vendored crate none.
step bench-clippy bench cargo clippy --all-targets --no-deps --target-dir "$t/clippy" -- -D warnings
step nextest-build cargo nextest run -p lpg --no-run
step nextest-bolt-build "${bolt[@]}" --no-run
step loom-build "${loom[@]}" --no-run
step shuttle-build "${shuttle[@]}" --no-run
framework=(bench cargo nextest run --target-dir "$t/bench")
step bench-build "${framework[@]}" --no-run
echo "builds: $((SECONDS - start)) s"

pids=() names=()
run() { gate "$@" & pids+=($!); names+=("$1"); }
run nextest cargo nextest run -p lpg --no-fail-fast
run loom "${loom[@]}" loom_
run shuttle "${shuttle[@]}" shuttle_
for i in "${!pids[@]}"; do wait "${pids[$i]}" || fail "${names[$i]}"; done
rm -rf "$t/loom" "$t/shuttle"
step nextest-bolt "${bolt[@]}" --no-fail-fast
rm -rf "$t/bolt"
step bench-tests "${framework[@]}" --no-fail-fast
rm -rf "$t/bench"
step stress cargo nextest run -p lpg --profile stress --no-fail-fast
echo "all gates: $((SECONDS - start)) s, $failed failed, LPG_TEST_SEED=$LPG_TEST_SEED"
exit $((failed > 0))
