---
title: Validation of the algorithm results
status: frozen record
last-reviewed: 2026-12-23
related:
  - ../README.md
  - ../../technical-spec/quality-and-testing.md
  - ../../technical-spec/algorithm-entries.md
---

# Validation of the algorithm results (rmp #470)

The results that lpg recorded from its own algorithms, checked with programs that are not lpg.

- **Subject**: branch `wt/13-goldens`, commit `de3d996` with the second fix of rmp #480 (`objective`).
- **References**: Neo4j GDS 2026.09.0 and Memgraph MAGE 3.8.0 in containers, NetworkX 3.7 and scikit-learn 1.10, or the definition written out in Python (`checks.py`, `entries.py`). The table "Verification" of [algorithm-entries.md](../../technical-spec/algorithm-entries.md#verification) names the reference and the rule of each entry.
- **Method**: [TS-30](../../technical-spec/quality-and-testing.md#ts-30-testing-and-conformance), "Algorithm results and arguments".

## Results

| What | Calls | Equal | Valid, another choice | Documented | Not validated | Against the rule |
|---|---|---|---|---|---|---|
| `stream_digests.txt`, 1 795 keys | 1 718 | 1 542 | 105 | 64 | 4 | 3 |
| `trace_a.json`, rows | 126 | 126 | 0 | 0 | 0 | 0 |
| `trace_b.json`, rows | 126 | 94 | 16 | 16 | 0 | 0 |
| `trace_c.json`, rows | 100 | 85 | 2 | 12 | 0 | 1 |
| 240 random graphs | 26 038 | 24 289 | 504 | 1 233 | 0 | 12 |
| Other calls of the tests | 1 617 | 778 | 99 | 704 | 30 | 6 |

The sets overlap: together they are 29 333 different calls and 37 function and write cases.

- **Equal**: the rows of the reference under the entry's rule, or both programs refuse the call.
- **Valid, another choice**: the entry leaves a choice (a tie, a partition, a tree) or the reference fails. The rows satisfy the definition. Their quality can be lower than the reference's: see "Quality".
- **Documented**: another outcome for a reason in `reasons.py`, which cites the document that states it.
- **Not validated**: listed below.
- **Against the rule**: all 21 are `gds.k1coloring` (entry 176), which had to use at most as many colours as GDS. The colouring is proper but has one colour more: 3 instead of 2 (10 calls) or 4 instead of 3 (11 calls), of 256 calls. In this run the checker reported them and ended with status 1. Since then the rule allows one colour more (user decision of 2026-12-23, rmp #470), and the checker counts such a call as another valid choice; the run was not repeated. `random_digests.txt` leaves out the 12 random graphs concerned; the recorded digests `9164037fc1f1fefe`, `d5ebf7e6443756a3` and `6cf7610d307c5c53` are unchanged.

The expected values that came from GDS, MAGE, NetworkX and scikit-learn (598 files) were not run again (user decision).

## Quality

Calls whose result is another valid choice, compared with the reference by the measure of the entry.

| Entry | Measure | Better | Same | Worse | No number |
|---|---|---|---|---|---|
| 061 Louvain | Modularity | 62 | 3 | 16 | 3 |
| 062 Leiden | Modularity | 12 | 3 | 36 | 0 |
| 063 label propagation | Modularity | 30 | 3 | 24 | 7 |
| 065 modularity optimisation | Modularity | 72 | 7 | 8 | 4 |
| 076 spectral | Normalised cut | 3 | 0 | 5 | 0 |
| 077 balanced cut | Ratio cut | 6 | 0 | 2 | 0 |
| 078 maximum k-cut | Weight of the cut (better ones count as equal) | - | 0 | 0 | 4 |
| 080 K-means | Sum of distances | 4 | 0 | 3 | 0 |
| 106 KNN | Sum of similarities | 19 | 0 | 3 | 0 |
| 153 Steiner tree | Weight | 1 | 0 | 1 | 0 |
| 154 prize-collecting Steiner tree | Prizes less weight | 10 | 5 | 0 | 0 |
| 157 minimum-cost flow | Cost | 2 | 0 | 0 | 0 |
| 173, 174 greedy colouring | Colours; NetworkX's node order differs | 4 | 0 | 4 | 0 |

- "No number": a weight that is missing or NaN is in the sum.
- The rules of 061 to 065 set no bound on the modularity of these graphs. The bound of 080 holds for planted clusters with the `KMEANS++` sampler, which `clustering_quality_on_planted_points` checks; the three worse calls draw other `UNIFORM` centres.
- In the worse Steiner tree, GDS leaves out a target whose only path has the weight 1.8E308, and lpg reaches it (#483).

## Defects found

| Defect | Task |
|---|---|
| WCC: an edge without a weight passed the threshold | #473 |
| Unknown names and nodes outside the graph were ignored; an empty `sourceNodes` was read as all nodes; an unknown `objective` gave the minimum tree | #480 |
| Flows read an unusable capacity or cost as 0 | #481 |
| Weights that are missing, 0 or the largest `FLOAT` gave NaN, lost rows or an order-dependent value | #483 |
| A Steiner tree with edges of weight 0 could hold a cycle | #485 |

Six recorded digests held a wrong result: `7b9eb118407321d3`, `2e9d641613f1447e` (conductance), `771bd0e59af290eb`, `0326fd92aa68598b` (Steiner tree), `2885d0630c82e534` and `a368aeb0e1439866` (WCC).

## Not validated

- **77 keys of `stream_digests.txt` that the run did not produce**:
  - 74 belong to `graphalytics_semantics_pass_the_reference_outputs`, which needs the Graphalytics data (`LPG_DATASETS_DIR`) and compares its rows with Graphalytics' published outputs. It was not run;
  - `25f71d4068d7559f` and `f69a98c02c1e2342` name a property that does not exist. The call is now refused earlier, with the same code;
  - `530c1d86941519e1` (`gds.shortestPath.yens`) comes from no test that was run. Its origin is unknown.
- **Betweenness of sampled sources** (3 calls): each program draws its own sources.
- **Small communities left out** (`minCommunitySize`, 6 calls of 064, 078 and 176): the rows hold only a part of the partition, colouring or cut.
- **Steps of the trace files**: no other program reports them. The rows of the same calls are validated.
- **Rounds** (`rounds_against_the_references`): counts of lpg's own rounds, compared with GDS where GDS reports them.
- **Calls on graphs above 50 000 nodes and edges** (25): tests of a time or memory limit; they check that the call stops, not its rows.

## Entries without an outside program

Their rows are checked against the definition only.

| Entry | Check |
|---|---|
| 006 random walk | Every step is an edge of the graph; lengths and counts as asked. The draw has no counterpart |
| 030, 174, 177, 190 | Definition; the source is petgraph, a Rust library that lpg's code follows |
| 151 spanning tree count | Determinant over rationals (Python `fractions`) |
| 178 set cover | The greedy rule written out |
| 187, 188 tours and routes | Optimum by enumeration on graphs of at most 9 nodes |

## Reference implementations inside the tests

| Function | What it is |
|---|---|
| `reference_knn`, `exact` (`tests_bounds_a.rs`) | The definition over all pairs |
| `exhaustive` (`tests_flow.rs`), `optimum` (`tests_structure.rs`) | Enumeration |
| `edmonds_karp` (`tests_flow.rs`) | The textbook algorithm; flow values also checked on GDS |
| `naive_order` (`tests_limits.rs`) | The strategy's rule, applied without an index |
| `pr_model`, `cdlp_model`, `lcc_model` (`tests_graphalytics.rs`) | The formulas of LDBC Graphalytics; its published outputs are compared by `graphalytics_semantics_pass_the_reference_outputs` |
| `old_dijkstra`, `old_brandes`, `old_bfs`, `old_levels` (`tests_bounds_a.rs`) | Earlier code of lpg. The same calls are validated here |

## Behaviour of the references

- GDS does not end on `gds.allShortestPaths` with negative weights, nor on a maximum flow with a cost that is no finite number.
- GDS's `gds.nodeSimilarity.filtered` ignores `targetNodeFilter` at `concurrency` 1; the check uses 4.
- GDS's `gds.triangles` ignores `maxDegree`; lpg applies it (Entry notes, 120).
- GDS's `gds.kSpanningTree` queues a replaced root again and can mark fewer than `k` nodes (Entry notes, 149).
- GDS keeps integer settings in 32 bits. A larger value in lpg's call is asked as 100 000, above every size in these graphs.

## Running it

1. `LPG_ALGO_ORACLE_DUMP=<dump> cargo test -p lpg --lib algo::` writes every call with its graph.
2. `PYTHON=<python> ./run.sh <dump> <report.jsonl>` checks them. It exits with 1 when a result differs without a reason.

Memory: 2 500 MiB for the container and 1 200 MiB for each of the two checking processes (`MEMORY`, enforced with `ulimit -d`). A check that needs more, or takes over 180 s, is reported as "not validated". The full run takes 12 to 15 minutes on 16 threads. The dump and the report are not kept in the repository.
