#!/usr/bin/env bash
# Validates lpg's recorded algorithm results against programs that are not
# lpg (rmp #470): Neo4j GDS, Memgraph MAGE, NetworkX and direct definitions.
#
# Usage:
#   run.sh DUMP REPORT [PROCEDURE...]
#
# DUMP is a directory written by a test run with
#   LPG_ALGO_ORACLE_DUMP=DUMP cargo test -p lpg --lib algo::
# REPORT gets one JSON line per run that is not simply equal. PYTHON names a
# Python with NetworkX 3.7 and scikit-learn 1.10 (default python3). NAME
# prefixes the containers, which run one after the other and are removed at the
# end; KEEP=1 leaves the GDS container.
#
# Memory: at most 2500 MiB for the container in use, and MEMORY MiB (default
# 1200) of data for each of the PARTS (default 2) validating processes, set
# with `ulimit -d`. A check that needs more is reported as "not validated".
set -euo pipefail

GDS_IMAGE="neo4j:2026.09.0-community"
MAGE_IMAGE="memgraph/memgraph-mage:3.8.0"
[[ $# -ge 2 ]] || { sed -n '5,20p' "$0"; exit 2; }
here="$(dirname "$(realpath "$0")")"
dump="$(realpath "$1")" report="$2"
shift 2
name="${NAME:-lpg-golden}"
port="${PORT:-17475}"
mage_rows="$(mktemp)"

cleanup() {
    docker rm -f "$name-mage" > /dev/null 2>&1 || true
    [[ -n "${KEEP:-}" ]] || docker rm -f "$name-gds" > /dev/null 2>&1 || true
    rm -f "$mage_rows"
}
trap cleanup EXIT

# Only the modules in use are loaded: the whole image needs more memory.
docker run -d --name "$name-mage" --memory 2500m --memory-swap 2500m \
    --volume "$dump:/dump:ro" --volume "$here/mage_run.py:/mage_run.py:ro" \
    --entrypoint bash "$MAGE_IMAGE" -c '
        mkdir /tmp/modules && cd /usr/lib/memgraph/query_modules
        cp neighbors.so path.so algo.so katz_centrality.so cycles.so /tmp/modules
        exec /usr/lib/memgraph/memgraph --query-modules-directory=/tmp/modules \
            --memory-limit=1200 --query-execution-timeout-sec=20 \
            --telemetry-enabled=false' > /dev/null
docker exec "$name-mage" python3 /mage_run.py /dump /tmp/rows.jsonl
docker exec "$name-mage" cat /tmp/rows.jsonl > "$mage_rows"
echo "MAGE: $(wc -lc < "$mage_rows") answers, bytes"
docker rm -f "$name-mage" > /dev/null

# A fresh store: Neo4j gives freed node identifiers again, in another order.
docker rm -f "$name-gds" > /dev/null 2>&1 || true
docker run -d --name "$name-gds" --memory 2500m --memory-swap 2500m --cpus 4 \
    --publish "127.0.0.1:$port:7474" --env NEO4J_AUTH=none \
    --env 'NEO4J_PLUGINS=["graph-data-science"]' \
    --env NEO4J_dbms_usage__report_enabled=false \
    --env NEO4J_db_transaction_timeout=30s \
    --env NEO4J_server_memory_heap_max__size=1400m \
    --env NEO4J_server_memory_pagecache_size=200m \
    "$GDS_IMAGE" > /dev/null
for _ in $(seq 120); do
    curl -sf -o /dev/null "http://127.0.0.1:$port/" && break
    sleep 1
done
# Shares run at once: most of a run's time is Neo4j planning a statement.
parts="${PARTS:-2}" status=0
ulimit -d "$((${MEMORY:-1200} * 1024))"
# Threads of the numeric libraries would each reserve memory of their own.
export OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1
export MAGE_ROWS="$mage_rows" GDS_CONTAINER="$name-gds" GDS_LOCK="$mage_rows"
export GDS_URL="http://127.0.0.1:$port" PYTHONDONTWRITEBYTECODE=1
pids=()
for i in $(seq 0 $((parts - 1))); do
    PART="$i/$parts" "${PYTHON:-python3}" "$here/validate.py" "$dump" "$report.$i" "$@" \
        > "$report.$i.totals" &
    pids+=($!)
done
for pid in "${pids[@]}"; do wait "$pid" || status=1; done
for i in $(seq 0 $((parts - 1))); do cat "$report.$i"; done > "$report"
"${PYTHON:-python3}" "$here/totals.py" "$report".*.totals
rm -f "$report".[0-9]*
exit $status
