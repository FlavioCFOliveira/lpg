#!/usr/bin/env bash
# The differential run (TS-30 "Statement oracles"; rmp #468): random graphs
# and statements on lpg, on the reference evaluator and on Neo4j, and the
# statements of the workload's graph model on Neo4j.
#
#     .config/differential.sh [nextest options]
#
# It starts Neo4j in a container of its own, with at most 2 500 MiB, on a
# port of 127.0.0.1 that Docker chooses, and removes the container and its
# volumes at the end, also after a failure. `LPG_ORACLE_NEO4J=host:port`
# uses a server that is already running instead: its graph is DELETED.
#
# LPG_TEST_MULTIPLIER sets the size: 1 (the default here) compares 10
# graphs of 50 statements, 20 compares 10 000 statements. LPG_ORACLE_KEEP
# is the number of differences after which the run stops (default 1).
# The run has one root seed, LPG_TEST_SEED if set; it is printed.
set -u
cd "$(dirname "$0")/.."
source .config/target-dir.sh
image=${LPG_ORACLE_IMAGE:-neo4j:2026.09.0}
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED LPG_TEST_NIGHTLY=1 LPG_TEST_MULTIPLIER=${LPG_TEST_MULTIPLIER:-1}
if [[ -z ${LPG_ORACLE_NEO4J:-} ]]; then
    name=lpg-diff-neo4j-$$
    trap 'docker rm -fv "$name" >/dev/null 2>&1' EXIT
    trap 'exit 130' INT TERM
    docker run -d --name "$name" --memory 2500m --memory-swap 2500m \
        -p 127.0.0.1::7474 -e NEO4J_AUTH=none \
        -e NEO4J_db_transaction_timeout=20s -e NEO4J_server_memory_heap_initial__size=1g \
        -e NEO4J_server_memory_heap_max__size=1g \
        -e NEO4J_server_memory_pagecache_size=256m \
        "$image" >/dev/null || exit 1
    LPG_ORACLE_NEO4J=$(docker port "$name" 7474/tcp | head -n1)
    for _ in $(seq 90); do
        curl -fsS -o /dev/null "http://$LPG_ORACLE_NEO4J/" 2>/dev/null && ready=1 && break
        sleep 1
    done
    [[ -n ${ready:-} ]] || { echo "differential: Neo4j did not start"; exit 1; }
fi
export LPG_ORACLE_NEO4J
echo "differential: LPG_TEST_SEED=$LPG_TEST_SEED LPG_TEST_MULTIPLIER=$LPG_TEST_MULTIPLIER $image at $LPG_ORACLE_NEO4J"
# One at a time: the tests share the server's graph.
cargo nextest run -p lpg --no-fail-fast --no-capture -j 1 \
    -E 'test(/test_support::oracle::differential::/)' "$@"
rc=$?
echo "differential: exit $rc, LPG_TEST_SEED=$LPG_TEST_SEED"
exit $rc
