#!/usr/bin/env bash
# Beasting (TS-30 Run profiles; rmp #112), as Lucene's `beast` task with
# `tests.dups` (Lucene @ 3d903e3, Apache-2.0, `help/tests.md`
# "Reiteration (beasting)" and `build-tools/build-infra/src/main/java/org/
# apache/lucene/gradle/plugins/java/TestsBeastingPlugin.java`): runs the
# tests that the nextest filterset FILTER selects N times, each run in new
# test processes.
#
#     .config/beast.sh '<filterset>' <n> [nextest options]
#
# Without LPG_TEST_SEED each run has its own root seed, drawn from
# /dev/urandom; with LPG_TEST_SEED (ROOT or ROOT:TEST) every run uses it,
# as Lucene's beast does when `tests.seed` is given. Each run prints its
# seed before it starts. The first failing run stops the beast, as each of
# Lucene's beast tasks fails fast; its seed and the test's REPRODUCE WITH
# line reproduce it. The test binary is built once, before the first run.
set -u
[[ $# -ge 2 && $2 =~ ^[1-9][0-9]*$ ]] || {
    echo "usage: .config/beast.sh '<nextest filterset>' <n> [nextest options]" >&2
    exit 2
}
cd "$(dirname "$0")/.."
filter=$1 n=$2
shift 2
cargo nextest run -p lpg --no-run || exit 1
fixed=${LPG_TEST_SEED:-}
for i in $(seq 1 "$n"); do
    if [[ -n $fixed ]]; then
        seed=$fixed
    else
        seed=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
    fi
    echo "beast: run $i of $n, LPG_TEST_SEED=$seed"
    if ! LPG_TEST_SEED=$seed cargo nextest run -p lpg -E "$filter" "$@"; then
        echo "beast: run $i of $n FAILED with LPG_TEST_SEED=$seed"
        exit 1
    fi
done
echo "beast: $n runs passed"
