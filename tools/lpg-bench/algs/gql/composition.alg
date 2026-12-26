# gql/composition.alg - composed statements (rmp #598; TS-30 Suites).
#
# Purpose: what NEXT, OPTIONAL MATCH, subqueries, FOR, the set
# operators and inline procedures cost, each beside its flat equivalent, which
# is its result check.
# Pattern: luceneutil's fixed task files and its selection of tasks
# (tasks/*.tasks, LocalTaskSource @ 0617f58) and the search rounds of Lucene
# conf/standard.alg @ 3d903e3, both Apache-2.0.
#
# Data: the synthetic graph with typed properties (synthetic.props=true),
# drawn from the static seed: no dataset is needed.
# Passes: "Measured" runs each query task.repeat.count times, shuffled
# before each repetition; "Profiled" and "Explained" do the same under
# PROFILE and EXPLAIN.
#
# Metrics to read: per category (labels), the median of each task and
# the mean of the category; rows and rec/s; Profile's counters (rows,
# batches, entries read, peak memory) against the Explain time (phase split);
# heap per row.
#
# GE02_SpilledTable is made to spill at memory.cap=256M: its store.spill_bytes
# must not be 0. A cap above it lets the table stay in memory.
#
# Checks: every category of composition.tasks has its expected result there: the
# rows of a second GQL statement of the same meaning, or rows computed in
# Rust from the generated graph (src/workloads/gql.rs); a difference fails
# the run.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/gql/composition.alg
# Smoke round, whose figures mean nothing (tests/framework/b598_gql.rs runs
# it): add --set synthetic.nodes=300 --set synthetic.edges=1200
# --set task.repeat.count=2
#
# Calibration: this file was not compared A/A; its size and its repetitions
# are the calibrated ones of algs/calibration/engine.alg (20 000 nodes,
# 80 000 edges, 23 runs of which warm.skip drops 3, warmup.sec=0).

graph.source=synthetic
synthetic.nodes=20000
synthetic.edges=80000
synthetic.types=4
synthetic.skew=0.5
synthetic.props=true
batch.size=1000
memory.cap=256M
source.forever=false
tasks.file=composition.tasks
tasks.per.category=3
tasks.sample=MATCH (n:N) WHERE EXISTS { MATCH (n)-[:T0]->() } RETURN n.id AS id ORDER BY id LIMIT 200
task.repeat.count=23
warmup.sec=0
report.metrics=page_cache.hits,page_cache.page_faults,db.query.execution.latency.millis,store.spill_bytes
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
OpenSession
{ "Measured" QueryAll } : *
ResetInputs
{ "Profiled" Profile } : *
ResetInputs
{ "Explained" Explain } : *
CloseSession
CloseDatabase

RepSumByName
