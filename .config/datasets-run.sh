#!/usr/bin/env bash
# The dataset profile (TS-30 Run profiles and Datasets; rmp #112): fetches
# every dataset of `tests/datasets/catalogue.json` up to TIER with
# `.config/datasets.sh fetch`, then runs the dataset suites with the
# `datasets` group enabled.
#
#     .config/datasets-run.sh [quick|full|monster] [--dry-run] [nextest options]
#
# TIER `quick` (default) sets LPG_TEST_DATASETS=1; `full` sets it to
# `full`; `monster` also sets LPG_TEST_MONSTER=1 (sprint 9 DECISION 130).
# The `full` and `monster` tiers need LPG_LAB_EXT4 or LPG_LAB_XFS
# (persistent storage), which the run passes on. The suites are those of
# the filterset LPG_DATASETS_FILTER, by default every test of the
# `datasets` group: `test_support::datasets::*` and
# `algo::tests_graphalytics::*`. One root seed per run, printed.
# `--dry-run` prints the commands without running them. The suites build
# with the cargo profile `datasets` (`Cargo.toml`; rmp #165): optimised as
# `release`, with debug assertions, overflow checks and line tables; its
# cold build peaked at 6.1 GB, inside the 8 GiB scope of a cargo run.
# They run on the nextest profile `datasets` (`.config/nextest.toml`):
# slow tests are reported every 10 minutes and never terminated, since
# the suites run for hours (rmp #179).
set -u
cd "$(dirname "$0")/.."
source .config/target-dir.sh
tier=quick dry=0
case ${1:-} in quick|full|monster) tier=$1; shift ;; esac
[[ ${1:-} == --dry-run ]] && { dry=1; shift; }
case $tier in
    quick) group=(LPG_TEST_DATASETS=1) ;;
    full) group=(LPG_TEST_DATASETS=full) ;;
    monster) group=(LPG_TEST_DATASETS=full LPG_TEST_MONSTER=1) ;;
esac
filter=${LPG_DATASETS_FILTER:-'test(/^test_support::datasets::/) | test(/^algo::tests_graphalytics::/)'}
seed=${LPG_TEST_SEED:-$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")}
run() {
    printf '%q ' "$@"
    echo
    ((dry)) || "$@"
}
# Only the datasets that have a file up to the tier: `snb-bi` has none below
# `monster`, and a fetch without a file fails.
case $tier in
    quick) upto='["quick"]' ;;
    full) upto='["quick","full"]' ;;
    monster) upto='["quick","full","monster"]' ;;
esac
for d in $(jq -r --argjson t "$upto" '[.files[] | select(.tier as $x | $t | index($x)) | .dataset] | unique | .[]' tests/datasets/catalogue.json); do
    run .config/datasets.sh fetch "$d" "$tier" || exit 1
done
echo "datasets: tier $tier, LPG_TEST_SEED=$seed"
run env LPG_TEST_SEED="$seed" "${group[@]}" cargo nextest run -p lpg --profile datasets --cargo-profile datasets --no-fail-fast -E "$filter" "$@"
