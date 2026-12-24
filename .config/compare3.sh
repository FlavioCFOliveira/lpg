#!/usr/bin/env bash
# The comparison with other databases (rmp #516; TS-30 Benchmark framework,
# Comparison with other databases): one workload on lpg, Neo4j and Memgraph.
#
#     .config/compare3.sh run --workload interactive|bi|micro \
#         --database lpg|lpg-inprocess|neo4j|memgraph|all [options]
#     .config/compare3.sh run --workload driver     the cost of the client
#     .config/compare3.sh report DIR...             of earlier runs, by directory
#     .config/compare3.sh test                      the tests of the Go client
#     .config/compare3.sh build                     the programs only
#
# `lpg-bench external` without arguments lists the options. Variables:
#   LPG_BENCH_WORK_DIR   (required by run) the databases, on persistent
#                        storage; the run deletes what it makes there
#   LPG_COMPARE_RUNNER   words before each heavy command of this machine
#   LPG_COMPARE_SLICE    the systemd slice of lpg's processes
#   LPG_COMPARE_NEO4J_IMAGE, LPG_COMPARE_MEMGRAPH_IMAGE; for bi, Neo4j's must
#                        hold the plugins APOC and Graph Data Science
#
# Needs docker with both images present (none is pulled), systemd with cgroup
# v2, taskset, and go. The databases run one at a time, in a container or
# scope named after this process and removed at the end, also after a failure.
set -u
cd "$(dirname "$0")/.."
read -ra runner <<<"${LPG_COMPARE_RUNNER:-}"
export LPG_COMPARE_NEO4J_IMAGE=${LPG_COMPARE_NEO4J_IMAGE:-neo4j:2026.09.0-community}
export LPG_COMPARE_MEMGRAPH_IMAGE=${LPG_COMPARE_MEMGRAPH_IMAGE:-memgraph/memgraph:3.15.0}
export LPG_COMPARE_NAME=lpg-compare3-$$

# The client needs no other version of go than the one here.
export GOTOOLCHAIN=local GOFLAGS=-mod=readonly
if [[ ${1:-} == test ]]; then
    cd tools/lpg-bench/compare3/driver || exit 1
    go vet ./... && exec go test ./...
    exit 1
fi

# The directory that cargo builds the workspace of manifest $1 in.
target_of() {
    cargo metadata --no-deps --format-version 1 --manifest-path "$1" |
        sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'
}
build() {
    "${runner[@]}" cargo build --profile lab --example bolt_host --features bolt || return
    # From its directory, for its own cargo configuration (frame pointers).
    (cd tools/lpg-bench &&
        "${runner[@]}" cargo build --profile lab --bin lpg-bench --example compare3_inprocess) ||
        return
    lpg=$(target_of Cargo.toml)/lab bench=$(target_of tools/lpg-bench/Cargo.toml)/lab
    export LPG_COMPARE_HOST=$lpg/examples/bolt_host
    export LPG_COMPARE_INPROCESS=$bench/examples/compare3_inprocess
    export LPG_COMPARE_DRIVER=$bench/compare3-driver
    (cd tools/lpg-bench/compare3/driver && go build -trimpath -o "$LPG_COMPARE_DRIVER" .)
}
build || { echo "compare3: the build failed" >&2; exit 1; }
[[ ${1:-} == build ]] && exit 0

# The harness removes its container itself; this is for the case that it is
# killed. The work directories of a killed run stay, named after the run.
cleanup() { docker rm -f -v "$LPG_COMPARE_NAME-server" >/dev/null 2>&1; }
trap cleanup EXIT
trap 'exit 130' INT TERM
"$bench/lpg-bench" external "$@"
