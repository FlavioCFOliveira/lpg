#!/usr/bin/env bash
# The benchmark run profile (TS-30 Benchmark framework, Commands and Usage;
# rmp #129): builds tools/lpg-bench in the `lab` profile and runs one of its
# commands, or checks the prepared datasets the suites read.
#
#     .config/bench.sh run <file.alg> [lpg-bench run options]
#     .config/bench.sh compare <file.alg> [lpg-bench compare options]
#     .config/bench.sh history <alg> [lpg-bench history options]
#     .config/bench.sh datasets [dev|full]
#
# run      one run of an algorithm file (lpg-bench run).
# compare  a competition (lpg-bench compare); without --baseline, the
#          working tree is the baseline (--baseline <repository root>), so
#          that `compare <file.alg>` alone is an A/A run of the current
#          tree over the file's `iterations` (default 20).
# history  the text trend and HTML chart of an algorithm file's records
#          (lpg-bench history); no build of lpg happens when the binary is
#          up to date.
# datasets checks, for the data scale given (default dev, the property
#          graph.scale), that every benchmark manifest the suites read
#          exists in $LPG_DATASETS_DIR/prepared/bench/ and that every file
#          it names exists; prints the preparation command of each missing
#          one, and exits 1 if any is missing. It needs no build.
#
# Bolt (rmp #518): `run algs/micro/bolt.alg` measures the wire layer and
# `run algs/bolt/{reads,results,writes}.alg` the endpoints, over the
# transport of --set bolt.transport=inprocess|memory|tcp. The cost of the
# protocol is one build with two transports:
#     .config/bench.sh compare algs/bolt/reads.alg --baseline ../.. --candidate ../.. \
#         --baseline-set bolt.transport=inprocess --candidate-set bolt.transport=tcp
#
# Variables (TS-30 Variables): LPG_BENCH_WORK_DIR (required by run and
# compare: the database files; persistent storage for I/O figures),
# LPG_BENCH_RESULTS_DIR (default ~/.cache/lpg/bench), LPG_DATASETS_DIR
# (default ~/.cache/lpg/datasets), LPG_BENCH_SEED, LPG_BENCH_SCRATCH_DIR.
# The algorithm file path is taken relative to tools/lpg-bench (as in
# `algs/engine/commit.alg`) or as an absolute path. On this machine the
# script runs under .claude/bin/run-capped (CLAUDE.local.md, Heavy runs).
#
# No benchmark result is a pass or fail gate: the exit status is the
# command's, which fails only on a wrong or unstable result, a malformed
# file, a missing input or a failed build.
set -u
repo=$(cd "$(dirname "$0")/.." && pwd -P)
bench=$repo/tools/lpg-bench

die() {
    echo "bench.sh: $*" >&2
    exit 2
}

usage() {
    sed -n '6,9p' "$0" | sed 's/^#     //' >&2
    exit 2
}

# build: the lab-profile binary of lpg-bench, built from tools/lpg-bench
# (its .cargo/config.toml keeps frame pointers); prints the binary's path.
build() {
    local target
    target=$(cd "$bench" && cargo metadata --format-version 1 --no-deps |
        jq -r .target_directory) || die "cargo metadata failed"
    (cd "$bench" && cargo build --profile lab --bin lpg-bench >&2) ||
        die "the lab build of lpg-bench failed"
    echo "$target/lab/lpg-bench"
}

# datasets SCALE: the manifest check.
datasets() {
    local scale=${1:-dev} dir=${LPG_DATASETS_DIR:-$HOME/.cache/lpg/datasets}
    command -v jq >/dev/null || die "jq is required"
    local names=(graphalytics-wiki-Talk graphalytics-kgs graphalytics-dota-league)
    local g
    for g in example-directed example-undirected test-bfs-directed test-bfs-undirected \
        test-cdlp-directed test-cdlp-undirected test-lcc-directed test-lcc-undirected \
        test-pr-directed test-pr-undirected test-sssp-directed test-sssp-undirected \
        test-wcc-directed test-wcc-undirected; do
        names+=("graphalytics-$g")
    done
    case $scale in
        dev) names+=(portal-base-dev snb-quick) ;;
        full) names+=(portal-base-full snb-monster) ;;
        *) die "unknown data scale: $scale (dev or full)" ;;
    esac
    local missing=0 n m f base cmd
    for n in "${names[@]}"; do
        m=$dir/prepared/bench/$n.json
        case $n in
            portal-base-full) cmd="LPG_DATASETS_FILTER='test(/portal_base_full_tier/)' .config/datasets-run.sh full" ;;
            portal-base-dev) cmd="LPG_DATASETS_FILTER='test(/portal_base_dev_set/)' .config/datasets-run.sh full" ;;
            snb-monster) cmd="LPG_DATASETS_FILTER='test(/ldbc_snb_monster_tier/)' .config/datasets-run.sh monster" ;;
            snb-quick) cmd="LPG_DATASETS_FILTER='test(/ldbc_snb_quick_tier/)' .config/datasets-run.sh quick" ;;
            graphalytics-wiki-Talk | graphalytics-kgs | graphalytics-dota-league)
                cmd="LPG_DATASETS_FILTER='test(/graphalytics_full_tier/)' .config/datasets-run.sh full" ;;
            *) cmd="LPG_DATASETS_FILTER='test(/graphalytics_quick_tier/)' .config/datasets-run.sh quick" ;;
        esac
        if [[ ! -f $m ]]; then
            echo "missing  $n: no manifest $m; prepare it with: $cmd"
            missing=1
            continue
        fi
        base=$dir/$(jq -r .dir "$m")
        local absent=0
        while IFS= read -r f; do
            [[ -f $base/$f ]] || { echo "missing  $n: $base/$f; prepare it with: $cmd"; absent=1; }
        done < <(jq -r '.tables[].file' "$m")
        f=$(jq -r '.params // empty' "$m")
        if [[ -n $f && ! -f $dir/$f ]]; then
            echo "missing  $n: $dir/$f; prepare it with: $cmd"
            absent=1
        fi
        if ((absent)); then
            missing=1
        else
            echo "ok       $n: $(jq -r '"\(.nodes) nodes, \(.edges) edges"' "$m")"
        fi
    done
    echo "bench.sh datasets ($scale): $([[ $missing == 0 ]] && echo 'every manifest and file present' || echo 'some are missing')"
    return $missing
}

# alg PATH: PATH relative to tools/lpg-bench, or absolute.
alg() {
    case $1 in
        /*) echo "$1" ;;
        *) echo "$bench/$1" ;;
    esac
}

[[ $# -ge 1 ]] || usage
mode=$1
shift
case $mode in
    run | compare)
        [[ $# -ge 1 ]] || usage
        file=$(alg "$1")
        shift
        [[ -f $file ]] || die "no algorithm file $file"
        [[ -n ${LPG_BENCH_WORK_DIR:-} ]] ||
            die "LPG_BENCH_WORK_DIR is not set: it names the directory of the run's database files"
        bin=$(build) || exit 2
        cd "$bench" || exit 2
        if [[ $mode == compare ]]; then
            has_baseline=0
            for a in "$@"; do [[ $a == --baseline || $a == --baseline=* ]] && has_baseline=1; done
            if ((has_baseline)); then
                exec "$bin" compare "$file" "$@"
            fi
            exec "$bin" compare --baseline "$repo" "$file" "$@"
        fi
        exec "$bin" run "$file" "$@"
        ;;
    history)
        bin=$(build) || exit 2
        cd "$bench" || exit 2
        exec "$bin" history "$@"
        ;;
    datasets)
        datasets "$@"
        ;;
    *) usage ;;
esac
