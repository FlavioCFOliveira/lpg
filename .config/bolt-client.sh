#!/usr/bin/env bash
# The Bolt client against Neo4j, on every version from 5.0 to 6.1 (TS-22,
# NFR-VER-005; rmp #513).
#
#     .config/bolt-client.sh [nextest options]
#
# It starts Neo4j in a container of its own, with at most 2 500 MiB, on a
# port of 127.0.0.1 that Docker chooses, and removes the container and its
# volumes at the end, also after a failure. `LPG_BOLT_NEO4J=host:port` uses
# a server that is already running instead: its graph is DELETED.
#
# LPG_TEST_SEED reproduces a run and LPG_TEST_MULTIPLIER scales it; the seed
# is printed.
set -u
cd "$(dirname "$0")/.."
source .config/target-dir.sh
image=${LPG_ORACLE_IMAGE:-neo4j:2026.09.0}
if [[ -z ${LPG_TEST_SEED:-} ]]; then
    LPG_TEST_SEED=$(printf '%X' "0x$(od -An -N8 -tx8 /dev/urandom | tr -d ' \n')")
fi
export LPG_TEST_SEED
if [[ -z ${LPG_BOLT_NEO4J:-} ]]; then
    name=lpg-bolt-client-neo4j-$$
    trap 'docker rm -fv "$name" >/dev/null 2>&1' EXIT
    trap 'exit 130' INT TERM
    docker run -d --name "$name" --memory 2500m --memory-swap 2500m \
        -p 127.0.0.1::7687 -p 127.0.0.1::7474 -e NEO4J_AUTH=neo4j/lpg-bolt-client \
        -e NEO4J_server_memory_heap_initial__size=1g \
        -e NEO4J_server_memory_heap_max__size=1g \
        -e NEO4J_server_memory_pagecache_size=256m \
        "$image" >/dev/null || exit 1
    LPG_BOLT_NEO4J=$(docker port "$name" 7687/tcp | head -n1)
    # The HTTP connector starts after the Bolt connector.
    http=$(docker port "$name" 7474/tcp | head -n1)
    for _ in $(seq 90); do
        curl -fsS -o /dev/null "http://$http/" 2>/dev/null && ready=1 && break
        sleep 1
    done
    [[ -n ${ready:-} ]] || { echo "bolt client: Neo4j did not start"; exit 1; }
fi
export LPG_BOLT_NEO4J
echo "bolt client: LPG_TEST_SEED=$LPG_TEST_SEED $image at $LPG_BOLT_NEO4J"
# One at a time: the tests share the server's graph.
cargo nextest run -p lpg --features bolt --no-fail-fast --no-capture -j 1 \
    -E 'test(/^bolt::client::neo4j::/)' "$@"
rc=$?
echo "bolt client: exit $rc, LPG_TEST_SEED=$LPG_TEST_SEED"
exit $rc
