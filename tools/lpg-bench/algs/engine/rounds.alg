# engine/rounds.alg - what extra synchronous rounds cost (rmp #22; TS-30 Suites).
#
# Purpose: whether the rounds that lpg's k-core (ALG-093) needs beyond the
# phases of GDS cost time. Unverified point 9 of TS-30.
# The k-core of a path removes its two ends in each round, so a graph made of
# paths of L nodes takes about L / 2 rounds, whatever the number of paths.
# The three graphs share the same 65 536 nodes and differ by their paths:
# P8 (8 nodes), P64 (64) and P512 (512). Their edge counts differ by at most
# 14 % (n - n / L), so a much larger difference of time comes from the rounds.
#
# Rounds 1-2: concurrency 1 and 4. The difference between two path lengths
# divided by the difference of their rounds is the cost of one round; at
# concurrency 4 it includes the fork and join of the workers. The round
# counts of lpg and GDS on the reference graphs are in
# docs/evidence/lab-sprint-5/report.md. The result holds for rounds that
# remove few nodes; ALG-176 has a different round and needs its own run
# (algs/algorithms/cliques-colouring.alg).
#
# Metrics to read: elapsedSec and CPU per run of each name and round.
#
# Checks: every GqlWrite creates n - n / L edges (expected=); the algorithm's
# result checksums, equal at both concurrencies.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/rounds.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
synthetic.nodes=65536
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=1000
memory.cap=1G
concurrency=conc:1:4
warm.skip=3
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
{ "set-P8" GqlWrite(expected=57344, gql=MATCH (a:N) WHERE a.id - a.id / 8 * 8 < 7 MATCH (b:N {id: a.id + 1}) INSERT (a)-[:P8]->(b)) }
{ "set-P64" GqlWrite(expected=64512, gql=MATCH (a:N) WHERE a.id - a.id / 64 * 64 < 63 MATCH (b:N {id: a.id + 1}) INSERT (a)-[:P64]->(b)) }
{ "set-P512" GqlWrite(expected=65408, gql=MATCH (a:N) WHERE a.id - a.id / 512 * 512 < 511 MATCH (b:N {id: a.id + 1}) INSERT (a)-[:P512]->(b)) }
OpenSession

{ "ConcRounds"
    { "kcore-P8" Algorithm(093, nodeLabels=N, relationshipTypes=P8, orientation=UNDIRECTED) } : 13
    { "kcore-P64" Algorithm(093, nodeLabels=N, relationshipTypes=P64, orientation=UNDIRECTED) } : 13
    { "kcore-P512" Algorithm(093, nodeLabels=N, relationshipTypes=P512, orientation=UNDIRECTED) } : 13
    NewRound
} : 2

CloseSession
CloseDatabase

RepSumByNameRound
RepSumByName
