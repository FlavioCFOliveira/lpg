#!/usr/bin/env bash
# The nightly profile (TS-30 Run profiles; rmp #112): the crate's tests,
# or those the nextest options given select, with `LPG_TEST_NIGHTLY=1`,
# which enables the `nightly` group and makes `rarely()` true 5 % of the
# time, and `LPG_TEST_MULTIPLIER=2`, as Lucene's `tests.nightly` doubles
# its default multiplier (Lucene @ 3d903e3, Apache-2.0,
# `lucene/test-framework/.../tests/util/LuceneTestCaseParent.java:263-269`).
#
#     .config/nightly.sh [nextest options]
#
# Without options, the tests that the feature `bolt` adds then run too.
#
# The run has one root seed, LPG_TEST_SEED if set, otherwise drawn from
# /dev/urandom; it is printed first and again at the end.
set -u
cd "$(dirname "$0")/.."
source .config/target-dir.sh
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED LPG_TEST_NIGHTLY=1 LPG_TEST_MULTIPLIER=${LPG_TEST_MULTIPLIER:-2}
echo "nightly: LPG_TEST_SEED=$LPG_TEST_SEED LPG_TEST_MULTIPLIER=$LPG_TEST_MULTIPLIER"
cargo nextest run -p lpg --no-fail-fast "$@"
rc=$?
# With nextest options, a run with the feature `bolt` is one more call.
if [[ $# -eq 0 ]]; then
    # What the feature adds (TS-22), its suite included.
    cargo nextest run -p lpg --no-fail-fast --features bolt -E "test(bolt)" || rc=$?
fi
echo "nightly: exit $rc, LPG_TEST_SEED=$LPG_TEST_SEED"
exit $rc
