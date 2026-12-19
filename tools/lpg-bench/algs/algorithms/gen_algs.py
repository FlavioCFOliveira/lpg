#!/usr/bin/env python3
"""Generates tools/lpg-bench/algs/algorithms/*.alg and the #128 study table
from one specification, so that the table and the files agree."""

import os
import sys

OUT = sys.argv[1]
TABLE = sys.argv[2]

# ---------------------------------------------------------------- helpers

def lst(items):
    return "gql:RETURN [" + ", ".join(f"'{i}'" for i in items) + "]"


def node(label, ident):
    return f"gql:MATCH (n:{label} {{id: {ident}}}) RETURN n"


def nodes(label, ids):
    return "gql:RETURN [" + ", ".join(
        f"VALUE {{MATCH (n:{label} {{id: {i}}}) RETURN n}}" for i in ids) + "]"


# lpg refuses a sort key it does not project (42001: GQ14 Complex
# expressions in sort keys; GA07 Ordering by discarded binding variables),
# so the key is projected after the value; the commas this needs are
# allowed inside a double-quoted "gql:..." task parameter. The first
# column of the first row is the parameter's value.
def extreme(label, fn, var="n"):
    order = " DESC" if fn == "MAX" else ""
    return f'"gql:MATCH ({var}:{label}) RETURN {var}, {var}.id AS k ORDER BY k{order} LIMIT 1"'


def first_src(label, rel, ret):
    return f'"gql:MATCH (a:{label})-[:{rel}]->(:{label}) RETURN {ret}, a.id AS k ORDER BY k LIMIT 1"'


def first_dst(label, rel, ret):
    # The least neighbour of the least source.
    return f'"gql:MATCH (a:{label})-[:{rel}]->(b:{label}) RETURN {ret}, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1"'


P_MIN = extreme("Person", "MIN", "p")
P_MAX = extreme("Person", "MAX", "p")
WT2 = node("V", 2)
# The vertex of greatest id of the loaded graph: 2394384 on the whole of
# wiki-Talk, a vertex of the prefix at graph.scale=dev (rmp #211).
WTFAR = extreme("V", "MAX")
KSRC = node("V", 239044)
# The vertex of greatest id of the loaded graph: 832246 on the whole of kgs
# (one edge), a vertex of the prefix at graph.scale=dev (rmp #211).
KFAR = extreme("V", "MAX")
S0 = node("N", 0)
S1 = node("N", 1)

PRIMES = [7919, 104729, 1299709, 15485863, 179424673, 2147483647, 32452843, 49979687]


def vec_expr(var, dims=8):
    return "[" + ", ".join(
        f"(({var}.id * {p} + {i + 1}) - ({var}.id * {p} + {i + 1}) / 1000003 * 1000003) / 1000003.0e0" for i, p in enumerate(PRIMES[:dims])) + "]"


def prep(name, query, comment):
    """A one-off GQL write (GqlWrite, rmp #207): records = properties set,
    checked across processes."""
    return [f"# write: {comment}",
            f'{{ "set-{name}" GqlWrite(gql={query}) }}']


def prep_vectors(label):
    return prep(f"vectors-{label}", f"MATCH (n:{label}) SET n.v = {vec_expr('n')}",
                f"synthetic 8-dimensional vector n.v on every :{label} (fixed-constant hash of n.id, values in [0, 1))")


def prep_coords(label):
    return prep(f"coords-{label}",
                f"MATCH (n:{label}) SET n.lat = ((n.id * 7919 + 13) - (n.id * 7919 + 13) / 180000 * 180000) / 1000.0e0 - 90.0e0 SET n.lng = ((n.id * 104729 + 7) - (n.id * 104729 + 7) / 360000 * 360000) / 1000.0e0 - 180.0e0",
                f"synthetic n.lat in [-90, 90) and n.lng in [-180, 180) on every :{label} (fixed-constant hash of n.id)")


def prep_prize(label):
    return prep(f"prize-{label}", f"MATCH (n:{label}) SET n.prize = ((n.id * 7919 + 3) - (n.id * 7919 + 3) / 100 * 100) + 1.0e0",
                f"synthetic node prize n.prize in 1..100 on every :{label} (fixed-constant hash of n.id)")


def kv(params):
    return ", ".join(f"{k}={v}" for k, v in params)


def run(name, entry, params, reps, task="Algorithm"):
    p = kv(params)
    args = f"{entry}, {p}" if p else f"{entry}"
    return f'{{ "{name}" {task}({args}) }} : {reps}'


def phases(name, entry, params, computes=3):
    p = kv(params)
    args = f"{entry}, computes={computes}, {p}" if p else f"{entry}, computes={computes}"
    return f'{{ "{name}-phases" AlgorithmPhases({args}) }}'


def project(name, entry, params, reps=3):
    return f'{{ "{name}" AlgorithmProject({entry}, {kv(params)}) }} : {reps}'


def load(source, indexes, extra=()):
    out = [f"SetProp(graph.source, {source})"]
    out += list(extra)
    out += ["ResetSystemErase", "CreateDatabase", "BulkImport"]
    out += [f"CreateIndex(range, node, {l}, {k})" for l, k in indexes]
    out += ["OpenSession"]
    return out


def close():
    return ["CloseSession", "CloseDatabase"]


def indent(lines, n=4):
    return [(" " * n + l) if l else l for l in lines]


def conc_loop(name, body):
    return [f'{{ "{name}"'] + indent(body + ["NewRound"]) + ["} : 5"]


def sweep(nodes, edges, body, label="N"):
    out = ["SetProp(graph.source, synthetic)",
           f"SetProp(synthetic.nodes, n:{':'.join(map(str, nodes))})",
           f"SetProp(synthetic.edges, m:{':'.join(map(str, edges))})",
           '{ "SizeRounds"']
    inner = ["ResetSystemErase", "CreateDatabase", "BulkImport",
             f"CreateIndex(range, node, {label}, id)", "OpenSession"] + body + close() + ["NewRound"]
    return out + indent(inner) + [f"}} : {len(nodes)}"]


def sub_sweep(tag, base, sizes, body, label, idx_key="id", start=None, types=None, seed=1):
    """Size rounds over seeded random-walk subgraph samples of a dataset
    (feeds::subgraph, rmp #207): the size is the by-round property
    sizes.<tag>, so the growth panel fits the real-data sizes."""
    params = f"n=sizes.{tag}, seed={seed}"
    if start is not None:
        params += f", start={start}"
    if types:
        params += ", types=" + ";".join(types)
    out = [f"SetProp(graph.source, {base}:subgraph({params}))",
           f"SetProp(sizes.{tag}, n_{tag}:{':'.join(map(str, sizes))})",
           f'{{ "SizeRounds-{tag}"']
    inner = ["ResetSystemErase", "CreateDatabase", "BulkImport",
             f"CreateIndex(range, node, {label}, {idx_key})", "OpenSession"] + body + close() + ["NewRound"]
    return out + indent(inner) + [f"}} : {len(sizes)}"]


def prefix_sweep(tag, base, sizes, body, label, idx_key="id"):
    """Size rounds over nested BFS-closed prefixes of a Graphalytics graph
    (feeds::subgraph, rmp #211): the size is the by-round property
    sizes.<tag>, so the growth panel fits the real-data sizes. Every size is
    at most the graph's development prefix (feeds::scale::DEV_PREFIX), so
    the sweep is the same graph at both scales."""
    out = [f"SetProp(graph.source, {base}:prefix(n=sizes.{tag}))",
           f"SetProp(sizes.{tag}, n_{tag}:{':'.join(map(str, sizes))})",
           f'{{ "SizeRounds-{tag}"']
    inner = ["ResetSystemErase", "CreateDatabase", "BulkImport",
             f"CreateIndex(range, node, {label}, {idx_key})", "OpenSession"] + body + close() + ["NewRound"]
    return out + indent(inner) + [f"}} : {len(sizes)}"]


def growth(group, members):
    """The property that lets the growth panel fit a sweep written as named
    sequences (growth.sizes.<group>, rmp #207)."""
    return f"growth.sizes.{group}=" + ", ".join(f"{n}@{v}" for n, v in members)


def fn_run(name, entry, params, reps, routine=None):
    """A function routine (107, 112-117) as an Algorithm task: arguments by
    name, no configuration record (rmp #207)."""
    p = ([("routine", routine)] if routine else []) + params
    return f'{{ "{name}" Algorithm({entry}, {kv(p)}) }} : {reps}'


def fixed_synthetic(n, m):
    return ["SetProp(graph.source, synthetic)", f"SetProp(synthetic.nodes, {n})",
            f"SetProp(synthetic.edges, {m})", "ResetSystemErase", "CreateDatabase", "BulkImport",
            "CreateIndex(range, node, N, id)", "OpenSession"]


def swept(name, body):
    """The report name of the sequence `name` in `body`: a sequence repeated
    N times is reported as `name_N` (Lucene's naming), and CacheSweep reads
    the runs by that name (long-run step 2: `CacheSweep(cap-001-bfs)` matched
    no run, the report calls it `cap-001-bfs_2`)."""
    for line in body:
        if line.startswith(f'{{ "{name}" ') and "} : " in line:
            return f"{name}_{line.rsplit('} : ', 1)[1].strip()}"
    raise ValueError(f"CacheSweep: no sequence {name} in the body")


def caps(values, body, sweeps):
    out = close() + [f"SetProp(memory.cap, cap:{':'.join(values)})", '{ "CapRounds"']
    out += indent(["OpenDatabase", "OpenSession"] + body + close() + ["NewRound"])
    out += [f"}} : {len(values)}"]
    out += [f"CacheSweep({swept(s, body)})" for s in sweeps]
    return out


GREATEST_V = extreme("V", "MAX")
LEAST_PERSON = extreme("Person", "MIN", "p")
WT_BASE, KGS_BASE, DOTA_BASE, SNB_BASE = "graphalytics:wiki-Talk", "graphalytics:kgs", "graphalytics:dota-league", "snb"
KNOWS_SIZES = [200, 400, 800, 1600]

C1 = [("concurrency", "1")]
C4 = [("concurrency", "4")]

# Projections used repeatedly.
WT = [("nodeLabels", "V"), ("relationshipTypes", "E")]
KG = [("nodeLabels", "V"), ("relationshipTypes", "E"), ("orientation", "UNDIRECTED")]
KGW = KG + [("relationshipWeightProperty", "weight")]
DO = [("nodeLabels", "V"), ("relationshipTypes", "E"), ("orientation", "UNDIRECTED")]
KN = [("nodeLabels", "Person"), ("relationshipTypes", "KNOWS")]
KNW = KN + [("relationshipWeightProperty", "creationDate")]
RO = [("nodeLabels", lst(["Comment", "Post"])), ("relationshipTypes", "REPLY_OF")]
PBB = [("nodeLabels", lst(["Entity", "Contract"])), ("relationshipTypes", lst(["CONTRACTS", "AWARDED_TO", "INVITED_TO"]))]
SY = [("nodeLabels", "N")]

SNB_IDX = [("Person", "id"), ("Place", "id"), ("TagClass", "id"), ("Tag", "id")]
V_IDX = [("V", "id")]

COMMON_PROPS = [
    "batch.size=1000",
    "concurrency=conc:1:2:4:8:16",
    "synthetic.types=2",
    "report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes",
    "log.step=0",
    "task.max.depth.log=1",
]

FILES = {}
ROWS = []  # study table rows


def row(alg, name, file, inp, size, params, conc, cx, mem, check):
    ROWS.append((alg, name, file, inp, size, params, conc, cx, mem, check))


CHK = "repetition checksum; equal across `concurrency` (TS-25 Determinism)"
CHK1 = "repetition checksum (single worker)"
SWEEP_NOTE = "seeded synthetic sweep (Zipf α = skew), size rounds"

# ============================================================ traversal.alg
b = []
b += ["# --- Size rounds: ALG-011 on BFS-closed prefixes of wiki-Talk (worst case O(n^2), petgraph dominators.rs:172)."]
b += prefix_sweep("wt", WT_BASE, [1000, 5000, 20000, 80000], [
    run("011-dominators-sweep", "011", C1 + WT + [("sourceNode", WT2)], 2),
], "V")
b += ["", "# --- LDBC SNB: ALG-004 on KNOWS (social), ALG-007 on REPLY_OF (a DAG)."]
b += load("snb", SNB_IDX)
b += conc_loop("ConcRounds-snb", [
    run("007-topological-sort", "007", RO, 3),
    run("007-topological-sort-maxdist", "007", RO + [("computeMaxDistanceFromSource", "true")], 3),
])
for h in (2, 3, 4):
    b.append(run(f"004-path-expand-hops{h}", "004", C1 + KN + [("start", P_MIN), ("relationships", "KNOWS>"), ("labels", "gql:RETURN []"), ("minHops", "1"), ("maxHops", str(h))], 3))
b.append(run("004-subgraph-nodes", "004", C1 + KN + [("routine", "gds.pathSubgraphNodes.stream"), ("startNode", P_MIN), ("maxHops", "3")], 3))
b.append(run("004-subgraph-all", "004", C1 + KN + [("routine", "gds.pathSubgraphAll.stream"), ("startNode", P_MIN), ("maxHops", "3")], 3))
b.append(phases("004-path-expand-hops3", "004", C1 + KN + [("start", P_MIN), ("relationships", "KNOWS>"), ("labels", "gql:RETURN []"), ("minHops", "1"), ("maxHops", "3")]))
b.append(phases("007-topological-sort", "007", C4 + RO))
b += close()
b += ["", "# --- wiki-Talk (directed, unweighted): ALG-001, 002, 003, 006, 008, 009, 011."]
b += load("graphalytics:wiki-Talk", V_IDX)
b.append(project("wt-project-natural", "034", C1 + WT))
b += conc_loop("ConcRounds-wt", [
    run("001-bfs", "001", WT + [("sourceNode", WT2)], 2),
    run("006-random-walk", "006", WT + [("walksPerNode", "1"), ("walkLength", "10")], 2),
])
singles = [
    ("002-dfs", "002", WT + [("sourceNode", WT2)]),
    ("003-at-hop", "003", WT + [("arg.node", WT2), ("arg.rel_type", lst(["E"])), ("arg.distance", "2")]),
    ("003-by-hop", "003", WT + [("routine", "neighbors.by_hop"), ("arg.node", WT2), ("arg.rel_type", lst(["E"])), ("arg.distance", "2")]),
    ("008-descendants", "008", WT + [("routine", "graph_util.descendants"), ("arg.node", WT2)]),
    ("008-ancestors", "008", WT + [("arg.node", WTFAR)]),
    ("009-has-path", "009", WT + [("sourceNode", WT2), ("targetNode", WTFAR)]),
    ("011-dominators", "011", WT + [("sourceNode", WT2)]),
]
for n, e, p in singles:
    b.append(run(n, e, C1 + p, 3))
b.append(phases("001-bfs", "001", C4 + WT + [("sourceNode", WT2)]))
b.append(phases("006-random-walk", "006", C4 + WT + [("walksPerNode", "1"), ("walkLength", "10")]))
for n, e, p in singles:
    b.append(phases(n, e, C1 + p))
b += ["", "# --- Memory caps on wiki-Talk: B and B* entries under a falling cap (refusals 51N72/51N73 are findings)."]
b += caps(["64M", "256M", "1G"], [
    run("cap-001-bfs", "001", C4 + WT + [("sourceNode", WT2)], 2),
    run("cap-006-random-walk", "006", C4 + WT + [("walksPerNode", "1"), ("walkLength", "10")], 2),
    run("cap-009-has-path", "009", C1 + WT + [("sourceNode", WT2), ("targetNode", WTFAR)], 2),
    run("cap-011-dominators", "011", C1 + WT + [("sourceNode", WT2)], 2),
], ["cap-001-bfs", "cap-011-dominators"])
FILES["traversal"] = dict(
    title="traversal entries ALG-001, 002, 003, 004, 006, 007, 008, 009, 011",
    cap="1G", skew="1.0", body=b,
    datasets="wiki-Talk prefix size rounds (ALG-011), snb (KNOWS, REPLY_OF), graphalytics:wiki-Talk",
)

row("001", "Breadth-first search", "traversal", "wiki-Talk V/E, NATURAL, unweighted", "n 2 394 385, m 5 021 410", "sourceNode = vertex 2 (Graphalytics BFS source)", "1, 2, 4, 8, 16", "O(n + m): BFS (Moore 1959); lpg follows GDS's visit order (traversal.rs:7)", "B", CHK)
row("002", "Depth-first search", "traversal", "wiki-Talk V/E, NATURAL", "as 001", "sourceNode = vertex 2", "1", "O(n + m): DFS (Tarjan 1972)", "B", CHK1)
row("003", "Neighbourhood at hop", "traversal", "wiki-Talk V/E; routines at_hop and by_hop", "as 001", "node = vertex 2, rel_type ['E'], distance 2", "1", "O(n + m) of the part reached within `distance` (BFS; MAGE neighbors port, traversal.rs:12)", "B", CHK1)
row("004", "Path expansion (pathExpand)", "traversal", "SNB KNOWS (Person/KNOWS), NATURAL", "n 1 528, m 28 146 (both directions stored, rmp #110)", "start = Person of least id, relationships 'KNOWS>', labels [], minHops 1, maxHops 2, 3, 4 (named sweep)", "1", "O(Σ paths ≤ maxHops) ≤ O(Δ^maxHops), exponential in maxHops (MAGE path.cpp DFS port, traversal.rs:18)", "B*", CHK1)
row("004b", "Reachable subgraph (pathSubgraphNodes, pathSubgraphAll)", "traversal", "SNB KNOWS", "as 004", "startNode = Person of least id, maxHops 3", "1", "O(n + m): BFS bounded by maxHops (traversal.rs:18)", "B / C (All)", CHK1)
row("006", "Random walk", "traversal", "wiki-Talk V/E", "as 001", "walksPerNode 1, walkLength 10, randomSeed default 0 (R)", "1, 2, 4, 8, 16", "O(n · walksPerNode · walkLength · Δ) worst: a step builds a choice list of up to the degree (traversal.rs:941-1000); bound derived, not audited", "B", CHK)
row("007", "Topological sort", "traversal", "SNB REPLY_OF (Comment, Post), a DAG", "n 286 744, m 151 043", "default; computeMaxDistanceFromSource true (second sequence)", "1, 2, 4, 8, 16", "O(n + m): Kahn 1962 levels (traversal.rs:32)", "B", CHK)
row("008", "Ancestors and descendants", "traversal", "wiki-Talk V/E", "as 001", "descendants of vertex 2; ancestors of vertex 2394384", "1", "O(n + m): BFS over in- or out-edges (traversal.rs:37)", "B", CHK1)
row("009", "Reachability test", "traversal", "wiki-Talk V/E", "as 001", "sourceNode vertex 2, targetNode vertex 2394384", "1", "O(n + m): petgraph `has_path_connecting` (petgraph 0.8.3 docs)", "B", CHK1)
row("011", "Dominators", "traversal", "wiki-Talk V/E; wiki-Talk prefix size rounds", "as 001; prefixes n 1k-80k nodes", "sourceNode vertex 2", "1", "O(n²): petgraph `simple_fast`, Cooper-Harvey-Kennedy (petgraph dominators.rs:172), plus frontier pairs sorted O(F log F)", "B*", CHK1)

# ============================================================ paths.alg
b = []
b += ["# --- Size rounds on BFS-closed prefixes of kgs (UNDIRECTED, weight): super-linear entries.",
      "# Target: the sample's node of greatest id."]
b += prefix_sweep("kgs", KGS_BASE, [150, 300, 600, 1200], [
    run("019-bellman-ford-sweep", "019", C4 + KGW + [("sourceNode", KSRC)], 2),
    run("020-negative-cycle-sweep", "020", C1 + KGW + [("sourceNode", KSRC)], 2),
    run("021-spfa-sweep", "021", C1 + KGW + [("sourceNode", KSRC)], 2),
    run("024-johnson-sweep", "024", C4 + KGW, 2),
    run("025-floyd-warshall-sweep", "025", C1 + KGW, 2),
    run("026-seidel-sweep", "026", C1 + KG, 2),
    run("027-all-pairs-sweep", "027", C4 + KG, 2),
    run("029-yens-sweep", "029", C4 + KGW + [("sourceNode", KSRC), ("targetNode", GREATEST_V), ("k", "3")], 2),
    run("031-all-simple-paths-sweep", "031", C1 + KG + [("arg.start_node", KSRC), ("arg.end_node", GREATEST_V), ("arg.relationship_types", lst(["E"])), ("arg.max_length", "3")], 2),
], "V")
b += ["", "# --- LDBC SNB: all-pairs and path-enumeration entries on KNOWS; ALG-032 on REPLY_OF."]
b += load("snb", SNB_IDX)
b += conc_loop("ConcRounds-snb", [
    run("024-johnson", "024", KNW, 3),
    run("027-all-pairs", "027", KN, 3),
    run("029-yens-k20", "029", KNW + [("sourceNode", P_MIN), ("targetNode", P_MAX), ("k", "20")], 3),
    run("032-longest-path-dag", "032", RO, 3),
])
snb_single = [
    ("020-negative-cycle", "020", KNW + [("sourceNode", P_MIN)]),
    ("025-floyd-warshall", "025", KNW),
    ("026-seidel", "026", KN),
]
for n, e, p in snb_single:
    b.append(run(n, e, C1 + p, 2))
for L in (3, 4, 5):
    b.append(run(f"031-all-simple-paths-L{L}", "031", C1 + KN + [("arg.start_node", P_MIN), ("arg.end_node", P_MAX), ("arg.relationship_types", lst(["KNOWS"])), ("arg.max_length", str(L))], 2))
for n, e, p in [("024-johnson", "024", C4 + KNW), ("027-all-pairs", "027", C4 + KN),
                ("029-yens-k20", "029", C4 + KNW + [("sourceNode", P_MIN), ("targetNode", P_MAX), ("k", "20")]),
                ("032-longest-path-dag", "032", C4 + RO)] + [(n, e, C1 + p) for n, e, p in snb_single]:
    b.append(phases(n, e, p, 2))
b += close()
b += ["", "# --- wiki-Talk: ALG-013, Graphalytics BFS (source 2) checked against the reference output."]
b += load("graphalytics:wiki-Talk", V_IDX)
b.append(run("013-unweighted-sssp", "013", C1 + WT + [("sourceNode", WT2)], 3))
b.append(phases("013-unweighted-sssp", "013", C1 + WT + [("sourceNode", WT2)]))
b.append('{ "013-graphalytics-bfs" GraphalyticsKernel(bfs) } : 3')
b += close()
b += ["", "# --- kgs (undirected, weight): weighted single-source and pair entries; Graphalytics SSSP (source 239044)."]
b += load("graphalytics:kgs", V_IDX)
b.append(project("kgs-project-weighted", "034", C1 + KGW))
b += conc_loop("ConcRounds-kgs", [
    run("019-bellman-ford", "019", KGW + [("sourceNode", KSRC)], 2),
    run("023-delta-stepping", "023", KGW + [("sourceNode", KSRC)], 2),
    run("029-yens-k3", "029", KGW + [("sourceNode", KSRC), ("targetNode", KFAR), ("k", "3")], 2),
])
b += prep("coords-astar", "MATCH (n:V) SET n.lat = ((n.id * 7919 + 13) - (n.id * 7919 + 13) / 1000 * 1000) / 10000000000.0e0 SET n.lon = ((n.id * 104729 + 7) - (n.id * 104729 + 7) / 1000 * 1000) / 10000000000.0e0",
          "synthetic n.lat, n.lon in [0, 1e-7) degrees on every :V; the haversine bound stays below kgs's least weight 0.000135, so A*'s heuristic is admissible")
kgs_single = [
    ("014-dijkstra-pair", "014", KGW + [("sourceNode", KSRC), ("targetNode", KFAR)]),
    ("014-dijkstra-sssp", "014", KGW + [("routine", "gds.allShortestPaths.dijkstra.stream"), ("sourceNode", KSRC)]),
    ("015-bidirectional-dijkstra", "015", KGW + [("sourceNode", KSRC), ("targetNode", KFAR)]),
    ("018-astar", "018", KGW + [("sourceNode", KSRC), ("targetNode", KFAR), ("latitudeProperty", "lat"), ("longitudeProperty", "lon")]),
    ("021-spfa", "021", KGW + [("sourceNode", KSRC)]),
    ("028-all-shortest-paths-pair", "028", KGW + [("sourceNode", KSRC), ("targetNode", KFAR)]),
    ("030-kth-shortest-k3", "030", KGW + [("sourceNode", KSRC), ("k", "3")]),
]
for n, e, p in kgs_single:
    b.append(run(n, e, C1 + p, 3))
b.append('{ "014-graphalytics-sssp" GraphalyticsKernel(sssp) } : 3')
for n, e, p in [("019-bellman-ford", "019", C4 + KGW + [("sourceNode", KSRC)]),
                ("023-delta-stepping", "023", C4 + KGW + [("sourceNode", KSRC)]),
                ("029-yens-k3", "029", C4 + KGW + [("sourceNode", KSRC), ("targetNode", KFAR), ("k", "3")])] + [(n, e, C1 + p) for n, e, p in kgs_single]:
    b.append(phases(n, e, p, 2))
b += ["", "# --- Memory caps on kgs (n 832 247): B and B* entries."]
b += caps(["64M", "256M", "1G"], [
    run("cap-014-dijkstra-sssp", "014", C1 + KGW + [("routine", "gds.allShortestPaths.dijkstra.stream"), ("sourceNode", KSRC)], 2),
    run("cap-019-bellman-ford", "019", C4 + KGW + [("sourceNode", KSRC)], 2),
    run("cap-023-delta-stepping", "023", C4 + KGW + [("sourceNode", KSRC)], 2),
    run("cap-021-spfa", "021", C1 + KGW + [("sourceNode", KSRC)], 2),
    run("cap-030-kth-shortest-k3", "030", C1 + KGW + [("sourceNode", KSRC), ("k", "3")], 2),
], ["cap-014-dijkstra-sssp", "cap-023-delta-stepping"])
FILES["paths"] = dict(title="shortest and weighted path entries ALG-013 to ALG-032", cap="1G", skew="1.0", body=b,
                      datasets="kgs prefix size rounds, snb (KNOWS, REPLY_OF), graphalytics:wiki-Talk, graphalytics:kgs")

SWP = "kgs prefix size rounds, n 150, 300, 600, 1200 nodes (UNDIRECTED, weight)"
row("013", "Unweighted shortest paths", "paths", "wiki-Talk V/E", "as 001", "sourceNode vertex 2", "1", "O(n + m) per source (BFS tree, paths.rs:473-541)", "B", CHK1 + "; Graphalytics BFS reference (GraphalyticsKernel(bfs), exact rule)")
row("014", "Dijkstra (pair and single-source)", "paths", "kgs V/E, UNDIRECTED, weight", "n 832 247, m 17 891 698", "pair 239044 → 832246; SSSP from 239044 (allShortestPaths.dijkstra)", "1", "O((n + m) log n): binary-heap Dijkstra (Dijkstra 1959; kernels.rs heap)", "B", CHK1 + "; Graphalytics SSSP reference (GraphalyticsKernel(sssp), ε 1e-4)")
row("015", "Bidirectional Dijkstra", "paths", "kgs, UNDIRECTED, weight", "as 014", "239044 → 832246", "1", "O((n + m) log n): petgraph `bidirectional_dijkstra` port (paths.rs origins)", "B", CHK1)
row("018", "A*", "paths", "kgs, UNDIRECTED, weight; **synthetic** lat/lon", "as 014", "239044 → 832246; lat, lon from a fixed hash of id in [0, 1e-7) degrees (admissible: haversine < least weight 0.000135)", "1", "O((n + m) log n) with a consistent heuristic; petgraph astar.rs:40 states no bound (unverified)", "B", CHK1)
row("019", "Bellman-Ford", "paths", "kgs, UNDIRECTED, weight; " + SWP, "as 014", "sourceNode 239044", "1, 2, 4, 8, 16 (sweep: 4)", "O(R · m), R ≤ n synchronous rounds → O(n · m) (Bellman 1958; petgraph bellman_ford.rs:33)", "B", CHK)
row("020", "Negative-cycle detection", "paths", "SNB KNOWS, weight creationDate (positive: no cycle, full pass); " + SWP, "n 1 528, m 28 146", "sourceNode Person of least id", "1", "O(n · m): petgraph `find_negative_cycle` (bellman_ford.rs:140)", "B", CHK1)
row("021", "SPFA", "paths", "kgs, UNDIRECTED, weight; " + SWP, "as 014", "sourceNode 239044", "1", "O(n · m) worst, O(m) average (petgraph spfa.rs:28)", "B", CHK1)
row("023", "Delta-stepping", "paths", "kgs, UNDIRECTED, weight", "as 014", "sourceNode 239044, delta default 2.0", "1, 2, 4, 8, 16", "O(n · m) worst; O(n + m + d · L / Δ) average on random weights (Meyer and Sanders 2003); not proved for lpg's LAGraph-method version (unverified)", "B", CHK)
row("024", "Johnson", "paths", "SNB KNOWS, weight creationDate; " + SWP, "n 1 528, m 28 146 (n² = 2.3 M rows)", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · m log n + n² log n) (petgraph johnson.rs:38)", "B*", CHK)
row("025", "Floyd-Warshall", "paths", "SNB KNOWS, weight creationDate; " + SWP, "as 024", "—", "1", "O(n³) (petgraph floyd_warshall.rs:25)", "C", CHK1)
row("026", "Seidel", "paths", "SNB KNOWS (U); " + SWP, "as 024", "—", "1", "O(k³ log k) per component of k nodes: APD with dense nalgebra products (Seidel 1995; graphalgs seidel port)", "C", CHK1)
row("027", "All-pairs shortest distances", "paths", "SNB KNOWS, unweighted; " + SWP, "as 024", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · (n + m)) unweighted, one BFS per source (paths.rs:1342-1372)", "B*", CHK)
row("028", "All shortest paths between nodes", "paths", "kgs, UNDIRECTED, weight", "as 014", "239044 → 832246", "1", "O((n + m) log n) plus the output (number of shortest paths, exponential worst) (paths.rs:1384-1469)", "B", CHK1)
row("029", "Yen's k shortest paths", "paths", "kgs, UNDIRECTED, weight (k 3); SNB KNOWS weight creationDate (k 20); " + SWP + " (k 3)", "as 014; as 024", "kgs 239044 → 832246; SNB least → greatest Person id", "1, 2, 4, 8, 16 (sweep: 4)", "O(k · n · (m + n log n)) (Yen 1971; pathfinding yen port)", "B*", CHK)
row("030", "Length of the k-th shortest path", "paths", "kgs, UNDIRECTED, weight", "as 014", "sourceNode 239044, k 3", "1", "O(k · m · log(k · m)) (petgraph k_shortest_path.rs:30)", "B", CHK1)
row("031", "All simple paths", "paths", "SNB KNOWS; " + SWP + " (max_length 3)", "as 024", "start least, end greatest Person id, ['KNOWS'], max_length 3, 4, 5 (named sweep)", "1", "O(Δ^L) per start, exponential in max_length (MAGE algo.cpp DFS port)", "B", CHK1)
row("032", "Longest path in a DAG", "paths", "SNB REPLY_OF (Comment, Post), unweighted", "n 286 744, m 151 043", "—", "1, 2, 4, 8, 16", "O(n + m): topological levels (paths.rs, kernels::levels)", "B", CHK)

# ============================================================ centrality.alg
b = []
b += ["# --- Size rounds: the O(n·m) entries on random-walk subgraphs of SNB KNOWS (social; 1 600 takes every person with a KNOWS edge), concurrency 4."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [
    run("035-betweenness-sweep", "035", C4 + KN, 2),
    run("038-closeness-sweep", "038", C4 + KN, 2),
    run("039-harmonic-sweep", "039", C4 + KN, 2),
    run("059-celf-sweep", "059", C4 + KN + [("seedSetSize", "5"), ("monteCarloSimulations", "20")], 2),
], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB KNOWS (social): exact all-sources centralities and CELF."]
b += load("snb", SNB_IDX)
b += conc_loop("ConcRounds-snb", [
    run("035-betweenness", "035", KN, 3),
    run("038-closeness", "038", KN, 3),
    run("039-harmonic", "039", KN, 3),
    run("059-celf", "059", KN + [("seedSetSize", "5")], 3),
])
for n, e, p in [("035-betweenness", "035", KN), ("038-closeness", "038", KN), ("039-harmonic", "039", KN), ("059-celf", "059", KN + [("seedSetSize", "5")])]:
    b.append(phases(n, e, C4 + p))
b += close()
b += ["", "# --- wiki-Talk (directed): linear and iterative centralities; Graphalytics PageRank (d 0.85, 10 iterations)."]
b += load("graphalytics:wiki-Talk", V_IDX)
b.append(project("wt-project-natural", "034", C1 + WT))
wt_par = [
    ("034-degree", "034", WT),
    ("035-betweenness-sampled", "035", WT + [("samplingSize", "64"), ("samplingSeed", "0")]),
    ("040-eigenvector", "040", WT),
    ("042-pagerank", "042", WT),
    ("042-pagerank-graphalytics", "042", WT + [("dampingFactor", "0.85"), ("maxIterations", "10"), ("semantics", "GRAPHALYTICS")]),
    ("043-personalised-pagerank", "043", WT + [("sourceNodes", WT2)]),
    ("044-articlerank", "044", WT),
    ("045-hits", "045", WT),
]
b += conc_loop("ConcRounds-wt", [run(n, e, p, 2) for n, e, p in wt_par] + ['{ "042-graphalytics-pr" GraphalyticsKernel(pr) } : 2'])
b.append(run("041-katz", "041", C1 + WT, 3))
for n, e, p in wt_par:
    b.append(phases(n, e, C4 + p))
b.append(phases("041-katz", "041", C1 + WT))
b += ["", "# --- Memory caps on wiki-Talk (n 2 394 385): class B entries."]
b += caps(["64M", "256M", "1G"], [
    run("cap-034-degree", "034", C4 + WT, 2),
    run("cap-040-eigenvector", "040", C4 + WT, 2),
    run("cap-042-pagerank", "042", C4 + WT, 2),
    run("cap-045-hits", "045", C4 + WT, 2),
    run("cap-041-katz", "041", C1 + WT, 2),
], ["cap-042-pagerank", "cap-045-hits"])
FILES["centrality"] = dict(title="centrality entries ALG-034 to ALG-059", cap="1G", skew="1.0", body=b,
                           datasets="SNB KNOWS subgraph size rounds, snb (KNOWS), graphalytics:wiki-Talk")

SWC = "SNB KNOWS random-walk subgraph size rounds n 200, 400, 800, all (1 600 caps at the persons with a KNOWS edge)"
row("034", "Degree centrality", "centrality", "wiki-Talk V/E", "as 001", "—", "1, 2, 4, 8, 16", "O(n + m)", "B", CHK)
row("035", "Betweenness centrality", "centrality", "SNB KNOWS (exact); wiki-Talk (samplingSize 64, samplingSeed 0); " + SWC, "n 1 528, m 28 146; as 001", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · m) unweighted (Brandes 2001); sampled O(s · m)", "B*", CHK)
row("038", "Closeness centrality", "centrality", "SNB KNOWS; " + SWC, "n 1 528, m 28 146", "useWassermanFaust default false", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · (n + m)): one BFS per source (centrality.rs:546-583)", "B", CHK)
row("039", "Harmonic centrality", "centrality", "SNB KNOWS; " + SWC, "as 038", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · (n + m)) (centrality.rs:585-596)", "B", CHK)
row("040", "Eigenvector centrality", "centrality", "wiki-Talk V/E", "as 001", "defaults (maxIterations 20, tolerance 1e-7)", "1, 2, 4, 8, 16", "O(I · (n + m)) power iteration", "B", CHK)
row("041", "Katz centrality", "centrality", "wiki-Talk V/E", "as 001", "alpha 0.2, epsilon 0.01 (defaults)", "1", "O(I · (m + n log n)): an edge pass and a sort per iteration (centrality.rs Katz loop)", "B", CHK1)
row("042", "PageRank", "centrality", "wiki-Talk V/E; GDS and GRAPHALYTICS semantics", "as 001", "defaults; GRAPHALYTICS: d 0.85, 10 iterations", "1, 2, 4, 8, 16", "O(I · (n + m))", "B", CHK + "; Graphalytics PR reference (GraphalyticsKernel(pr), ε 1e-4)")
row("043", "Personalised PageRank", "centrality", "wiki-Talk V/E", "as 001", "sourceNodes vertex 2", "1, 2, 4, 8, 16", "O(I · (n + m))", "B", CHK)
row("044", "ArticleRank", "centrality", "wiki-Talk V/E", "as 001", "defaults", "1, 2, 4, 8, 16", "O(I · (n + m))", "B", CHK)
row("045", "HITS", "centrality", "wiki-Talk V/E", "as 001", "hitsIterations 20 (default)", "1, 2, 4, 8, 16", "O(I · (n + m))", "B", CHK)
row("059", "Influence maximisation (CELF)", "centrality", "SNB KNOWS; " + SWC + " (monteCarloSimulations 20)", "n 1 528, m 28 146", "seedSetSize 5, monteCarloSimulations 100 (SNB), propagationProbability 0.1, randomSeed 0 (R)", "1, 2, 4, 8, 16 (sweep: 4)", "O(n · R · m) worst for CELF's first pass, R simulations (Leskovec et al. 2007)", "B", CHK)

# ============================================================ community.alg
b = []
b += ["# --- Fixed synthetic graph (n 10 000, m 40 000) with synthetic vectors: ALG-080, 081 over concurrency."]
b += fixed_synthetic(10000, 40000)
b += prep_vectors("N")
b += conc_loop("ConcRounds-vectors", [
    run("080-kmeans", "080", SY + [("nodeProperty", "v"), ("k", "10")], 3),
    run("081-hdbscan", "081", SY + [("nodeProperty", "v")], 3),
])
b.append(phases("080-kmeans", "080", C4 + SY + [("nodeProperty", "v"), ("k", "10")]))
b.append(phases("081-hdbscan", "081", C4 + SY + [("nodeProperty", "v")]))
b += close()
b += ["", "# --- Size rounds: HDBSCAN (O(N^2 d)) on seeded synthetic graphs with synthetic vectors (no dataset holds vectors)."]
b += sweep([250, 500, 1000, 2000], [1000, 2000, 4000, 8000], prep_vectors("N") + [
    run("081-hdbscan-sweep", "081", C4 + SY + [("nodeProperty", "v")], 2),
])
b += ["", "# --- Size rounds: dense spectral entries (O(n^3)) on random-walk subgraphs of SNB KNOWS."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [
    run("076-spectral-sweep", "076", C1 + KN + [("arg.num_clusters", "8")], 2),
    run("077-balanced-cut-sweep", "077", C1 + KN + [("arg.num_clusters", "8")], 2),
], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB KNOWS: spectral clustering (dense N x N, class C)."]
b += load("snb", SNB_IDX)
for n, e in (("076-spectral", "076"), ("077-balanced-cut", "077")):
    b.append(run(n, e, C1 + KN + [("arg.num_clusters", "8")], 3))
    b.append(phases(n, e, C1 + KN + [("arg.num_clusters", "8")], 2))
b += close()
b += ["", "# --- kgs (undirected, weight): modularity and label-propagation family; Graphalytics CDLP (10 iterations)."]
b += load("graphalytics:kgs", V_IDX)
b.append(project("kgs-project-weighted", "034", C1 + KGW))
kc = [
    ("061-louvain", "061", KGW),
    ("062-leiden", "062", KGW),
    ("063-label-propagation", "063", KGW),
    ("063-label-propagation-graphalytics", "063", KG + [("maxIterations", "10"), ("semantics", "GRAPHALYTICS")]),
    ("064-sllpa", "064", KG + [("maxIterations", "10")]),
    ("065-modularity-optimisation", "065", KGW),
    ("078-max-k-cut", "078", KGW),
]
b += conc_loop("ConcRounds-kgs", [run(n, e, p, 2) for n, e, p in kc] + ['{ "063-graphalytics-cdlp" GraphalyticsKernel(cdlp) } : 2'])
b.append("# write: Louvain's write mode stores communityProperty 'community' for ALG-082 (measured as a write-mode run).")
b.append(run("061-louvain-write-community", "061", C4 + KGW + [("routine", "gds.louvain.write"), ("writeProperty", "community")], 1))
q = [("082-modularity", "082", KGW + [("communityProperty", "community")]),
     ("082-conductance", "082", KGW + [("routine", "gds.conductance.stream"), ("communityProperty", "community")])]
b += conc_loop("ConcRounds-quality", [run(n, e, p, 3) for n, e, p in q])
for n, e, p in kc + q:
    b.append(phases(n, e, C4 + p, 2))
b += ["", "# --- Memory caps on kgs: the B* entries (disk Net) and ALG-082."]
b += caps(["64M", "256M", "1G"], [run("cap-" + n, e, C4 + p, 2) for n, e, p in kc if "graphalytics" not in n] +
          [run("cap-082-modularity", "082", C4 + KGW + [("communityProperty", "community")], 2)],
          ["cap-061-louvain", "cap-063-label-propagation"])
FILES["community"] = dict(title="community and clustering entries ALG-061 to ALG-082", cap="1G", skew="1.0", body=b,
                          datasets="synthetic (fixed n 10 000, and size rounds of ALG-081), SNB KNOWS subgraph size rounds, snb (KNOWS), graphalytics:kgs")

row("061", "Louvain", "community", "kgs V/E, UNDIRECTED, weight", "as 014", "defaults (maxIterations 10, maxLevels 10)", "1, 2, 4, 8, 16", "O(L · I · m): local moving per level (Blondel et al. 2008, empirically near-linear)", "B*", CHK)
row("062", "Leiden", "community", "kgs, UNDIRECTED (U), weight", "as 014", "defaults, randomSeed 0 (R)", "1, 2, 4, 8, 16", "O(L · I · m) (Traag, Waltman and van Eck 2019)", "B*", CHK)
row("063", "Label propagation", "community", "kgs, UNDIRECTED, weight (GDS); unweighted with semantics GRAPHALYTICS, 10 iterations", "as 014", "defaults; GRAPHALYTICS maxIterations 10", "1, 2, 4, 8, 16", "O(I · m) (Raghavan, Albert and Kumara 2007)", "B*", CHK + "; Graphalytics CDLP reference (GraphalyticsKernel(cdlp), exact rule)")
row("064", "SLLPA", "community", "kgs, UNDIRECTED", "as 014", "maxIterations 10, randomSeed 0 (R)", "1, 2, 4, 8, 16", "O(T · m) (Xie, Szymanski and Liu 2011)", "B*", CHK)
row("065", "Modularity optimisation", "community", "kgs, UNDIRECTED, weight", "as 014", "defaults", "1, 2, 4, 8, 16", "O(I · m), one level of local moving", "B*", CHK)
row("076", "Spectral clustering", "community", "SNB KNOWS; " + "SNB KNOWS random-walk subgraph size rounds n 200, 400, 800, all", "n 1 528 (3·N²·8 B = 56 MB)", "num_clusters 8, randomSeed 0 (R)", "1", "O(n³): dense `SymmetricEigen` (nalgebra) + k-means O(restarts · I · n · k · e)", "C", CHK1)
row("077", "Balanced-cut clustering", "community", "as 076", "as 076", "num_clusters 8 (R)", "1", "O(n³), as 076", "C", CHK1)
row("078", "Approximate maximum k-cut", "community", "kgs, UNDIRECTED, weight", "as 014", "k 2, iterations 8, randomSeed 0 (R)", "1, 2, 4, 8, 16", "O(iterations · (n + m) · k) plus VNS (GDS approxmaxkcut, studied; unverified)", "B*", CHK)
row("080", "K-means", "community", "**synthetic** graph n 10 000, m 40 000 with **synthetic** 8-dimensional vector n.v", "n 10 000", "nodeProperty v, k 10, randomSeed 0 (R)", "1, 2, 4, 8, 16", "O(restarts · I · n · k · d) (Lloyd)", "B", CHK)
row("081", "HDBSCAN", "community", "as 080; synthetic size rounds n 250-2000 with vectors", "n 10 000", "nodeProperty v, minClusterSize 5, samples 10", "1, 2, 4, 8, 16 (sweep: 4)", "O(N² · d) (algorithm-entries.md memory table row 081; Campello, Moulavi and Sander 2013)", "B", CHK)
row("082", "Partition quality", "community", "kgs, UNDIRECTED, weight, after Louvain write `community`", "as 014", "communityProperty community; routines modularity and conductance", "1, 2, 4, 8, 16", "O(n + m)", "B", CHK)

# ============================================================ components.alg
b = []
b += ["# --- Size rounds: round-based entries ALG-083 (O(D·m)) and ALG-093 (O(R·(n+m))) on BFS-closed prefixes of kgs (UNDIRECTED)."]
b += prefix_sweep("kgs", KGS_BASE, [3125, 6250, 12500, 25000], [
    run("083-wcc-sweep", "083", C4 + KG, 2),
    run("093-kcore-sweep", "093", C4 + KG, 2),
], "V")
b += ["", "# --- wiki-Talk (directed): WCC with the Graphalytics reference, SCC, condensation."]
b += load("graphalytics:wiki-Talk", V_IDX)
b += conc_loop("ConcRounds-wt", [run("083-wcc", "083", WT, 2), '{ "083-graphalytics-wcc" GraphalyticsKernel(wcc) } : 2'])
for n, e in (("085-scc", "085"), ("086-condensation", "086")):
    b.append(run(n, e, C1 + WT, 3))
b.append(phases("083-wcc", "083", C4 + WT))
b.append(phases("085-scc", "085", C1 + WT))
b.append(phases("086-condensation", "086", C1 + WT))
b += close()
b += ["", "# --- kgs (undirected): undirected-only entries (U) and the k-core."]
b += load("graphalytics:kgs", V_IDX)
b += conc_loop("ConcRounds-kgs", [run("093-kcore", "093", KG, 2), run("083-wcc-kgs", "083", KG, 2),
                                  '{ "083-graphalytics-wcc-kgs" GraphalyticsKernel(wcc) } : 2'])
ks = [("084-connected-components", "084"), ("089-biconnected", "089"), ("090-articulation-points", "090"), ("091-bridges", "091")]
for n, e in ks:
    b.append(run(n, e, C1 + KG, 3))
b.append(phases("093-kcore", "093", C4 + KG))
for n, e in ks:
    b.append(phases(n, e, C1 + KG, 2))
b += ["", "# --- Memory caps on kgs: ALG-089 (class C, ~16 B per edge) and the B* low-link entries."]
b += caps(["64M", "256M", "1G"], [run("cap-" + n, e, C1 + KG, 2) for n, e in ks] + [run("cap-093-kcore", "093", C4 + KG, 2)],
          ["cap-089-biconnected", "cap-090-articulation-points"])
FILES["components"] = dict(title="connectivity entries ALG-083 to ALG-093", cap="1G", skew="1.0", body=b,
                           datasets="kgs prefix size rounds, graphalytics:wiki-Talk, graphalytics:kgs")

row("083", "Weakly connected components", "components", "wiki-Talk V/E; kgs; kgs prefix size rounds n 3125-25000 (UNDIRECTED)", "as 001; as 014", "defaults", "1, 2, 4, 8, 16 (sweep: 4)", "O(D · m): min-label rounds, D ≤ n (components.rs:8)", "B", CHK + "; Graphalytics WCC reference on wiki-Talk and kgs (equivalence rule)")
row("084", "Connected components", "components", "kgs (U)", "as 014", "—", "1", "O(m · α(n)): union-find (Tarjan 1975; petgraph UnionFind)", "B", CHK1)
row("085", "Strongly connected components", "components", "wiki-Talk V/E", "as 001", "—", "1", "O(n + m): Tarjan (petgraph tarjan_scc.rs:173)", "B", CHK1)
row("086", "Condensation", "components", "wiki-Talk V/E", "as 001", "—", "1", "O(n + m) plus the component-edge sort O(m log m) (components.rs:38)", "B*", CHK1)
row("089", "Biconnected components", "components", "kgs (U)", "as 014 (≈ 16 B per edge reserved)", "—", "1", "O(n + m): Hopcroft and Tarjan 1973 edge stack (components.rs:44)", "C", CHK1)
row("090", "Articulation points", "components", "kgs (U)", "as 014", "—", "1", "O(n + m) low-link, plus the sorted-CSR derivation O(m log m) (components.rs:50)", "B*", CHK1)
row("091", "Bridges", "components", "kgs (U)", "as 014", "—", "1", "as 090", "B*", CHK1)
row("093", "k-core decomposition", "components", "kgs (U); kgs prefix size rounds n 3125-25000", "as 014", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(R · (n + m)), R synchronous peeling rounds ≤ n (components.rs:63); bound derived, not audited", "B", CHK)

# ============================================================ link-prediction.alg
b = []
b += ["# --- Size rounds: ALG-105 (up to O(n^2) pairs) on random-walk subgraphs of SNB KNOWS."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [run("105-node-similarity-sweep", "105", C4 + KN, 2)], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB: node similarity on Person-HAS_INTEREST->Tag (bipartite) and KNOWS; link prediction on KNOWS pairs."]
b += load("snb", SNB_IDX)
PT = [("nodeLabels", lst(["Person", "Tag"])), ("relationshipTypes", "HAS_INTEREST")]
ns = [("105-node-similarity-interests", "105", PT),
      ("105-node-similarity-knows", "105", KN),
      ("105-node-similarity-filtered", "105", PT + [("routine", "gds.nodeSimilarity.filtered.stream"), ("sourceNodeFilter", "Person"), ("targetNodeFilter", "Person")])]
b += conc_loop("ConcRounds-snb", [run(n, e, p, 3) for n, e, p in ns])
for n, e, p in ns:
    b.append(phases(n, e, C4 + p))
b.append("# write: Louvain's write mode stores n.community on Person for gds.linkprediction.sameCommunity (ALG-116).")
b.append(run("061-louvain-write-community", "061", C4 + KN + [("routine", "gds.louvain.write"), ("writeProperty", "community")], 1))
# The KNOWS edge from the least Person id with one, to its least-id end
# (no top-level comma: task parameters split on commas).
PA = first_src("Person", "KNOWS", "a")
PB = first_dst("Person", "KNOWS", "b")
LP = [("112", "adamic-adar"), ("113", "common-neighbours"), ("114", "preferential-attachment"), ("115", "resource-allocation"), ("117", "total-neighbours")]
b.append("# ALG-112 to 117 as Algorithm tasks (Session::run_algorithm): one KNOWS edge (PA -> PB); config relationshipQuery KNOWS, and all types.")
for e, nm in LP:
    b.append(fn_run(f"{e}-{nm}-knows", e, [("node1", PA), ("node2", PB), ("config", "{relationshipQuery: 'KNOWS'}")], 20))
    b.append(fn_run(f"{e}-{nm}-all-types", e, [("node1", PA), ("node2", PB)], 20))
b.append(fn_run("116-same-community", "116", [("node1", PA), ("node2", PB), ("communityProperty", "community")], 20))
b.append("# ALG-112 to 117 through GQL CALL (link-prediction.tasks): the per-call distribution over 20 sampled KNOWS pairs per function x 5 repetitions (all types).")
b.append('{ "112-117-link-prediction" QueryAll } : 600')
b += ["", "# --- Memory caps on SNB: ALG-105 (top-k lists O(N·topK))."]
b += caps(["16M", "64M", "256M"], [run("cap-" + n, e, C4 + p, 2) for n, e, p in ns[:2]], ["cap-105-node-similarity-interests"])
lp_props = ["tasks.file=link-prediction.tasks", "tasks.per.category=20", "task.repeat.count=5", "source.forever=true"]
for c in ["AdamicAdar", "CommonNeighbors", "PreferentialAttachment", "ResourceAllocation", "SameCommunity", "TotalNeighbors"]:
    lp_props.append(f"tasks.sample.{c}=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200")
FILES["link-prediction"] = dict(title="node similarity and link prediction entries ALG-105, ALG-112 to ALG-117", cap="1G", skew="1.0", body=b,
                                datasets="SNB KNOWS subgraph size rounds, snb (Person-HAS_INTEREST->Tag, KNOWS)", props=lp_props)

row("105", "Node similarity", "link-prediction", "SNB Person-HAS_INTEREST->Tag (bipartite) and KNOWS; filtered variant (source and target filter Person); SNB KNOWS random-walk subgraph size rounds n 200, 400, 800, all", "Person 1 528 + Tag 16 080 nodes, 35 475 edges; KNOWS as 004", "topK 10, JACCARD (defaults)", "1, 2, 4, 8, 16 (sweep: 4)", "O(Σ_v deg(v)²), up to O(n²) pairs (algorithm-entries.md memory table row 105)", "B", CHK)
for a, nm in (("112", "Adamic-Adar"), ("113", "Common neighbours"), ("114", "Preferential attachment"), ("115", "Resource allocation"), ("117", "Total neighbours")):
    row(a, nm, "link-prediction", "SNB KNOWS: Algorithm on the KNOWS edge from the least Person id that has one to its least-id end (Session::run_algorithm, 20 runs, config relationshipQuery 'KNOWS' and all types); QueryAll: 200 KNOWS pairs, 20 drawn by the static seed, `CALL gds.linkprediction.…($a, $b)` (the per-call distribution over pairs)", "per call: deg(a) + deg(b) over KNOWS, or over every type", "config {relationshipQuery: 'KNOWS'} (map literal) and the default (direction BOTH, all types)", "— (function)", "O(deg(a) + deg(b)): merge of sorted adjacency ranges (functions.rs:373-498)" if a != "114" else "O(deg(a) + deg(b)) degree counting (functions.rs)", "A*", "query checksum per (query, parameters), equal on each repetition")
row("116", "Same community", "link-prediction", "as 112 (Algorithm and QueryAll), after Louvain write `community` on Person/KNOWS", "per call", "communityProperty 'community'", "— (function)", "O(1): two property reads (functions.rs:631-656)", "A", "query checksum per (query, parameters)")

# ============================================================ similarity.alg
b = []
b += ["# --- Fixed synthetic graph (n 40 000, m 160 000) with synthetic 8-dimensional vectors n.v: ALG-106 over concurrency, ALG-107 through GQL."]
b += fixed_synthetic(40000, 160000)
b += prep_vectors("N")
b += conc_loop("ConcRounds-knn", [run("106-knn", "106", SY + [("nodeProperties", "v"), ("topK", "10")], 3)])
b.append(phases("106-knn", "106", C4 + SY + [("nodeProperties", "v"), ("topK", "10")]))
b.append("# ALG-106 with each similarity metric of a list property (nodeProperties as a map literal of property to metric).")
for m in ("COSINE", "EUCLIDEAN", "PEARSON", "JACCARD", "OVERLAP"):
    b.append(run(f"106-knn-{m.lower()}", "106", C4 + SY + [("nodeProperties", "{v: '" + m + "'}"), ("topK", "10")], 2))
V1 = first_src("N", "T0", "a.v")
V2 = first_dst("N", "T0", "b.v")
SIMF = ["cosine", "pearson", "euclidean", "euclideanDistance", "jaccard", "overlap"]
b.append("# ALG-107 as Algorithm tasks (Session::run_algorithm): the vectors of one T0 edge (V1, V2).")
for f in SIMF:
    b.append(fn_run(f"107-{f}", "107", [("vector1", V1), ("vector2", V2)], 50, routine=f"gds.similarity.{f}"))
b.append("# ALG-107 through GQL CALL (similarity.tasks): the per-call distribution over 50 sampled vector pairs per function x 5 repetitions.")
b.append('{ "107-vector-functions" QueryAll } : 1500')
b += close()
b += ["", "# --- Size rounds: ALG-106 (NN-descent, empirically ~n^1.14)."]
b += sweep([5000, 10000, 20000, 40000], [20000, 40000, 80000, 160000], prep_vectors("N") + [
    run("106-knn-sweep", "106", C4 + SY + [("nodeProperties", "v"), ("topK", "10")], 2)])
sim_props = ["tasks.file=similarity.tasks", "tasks.per.category=50", "task.repeat.count=5", "source.forever=true"]
for c in ["Cosine", "Pearson", "Euclidean", "EuclideanDistance", "Jaccard", "Overlap"]:
    sim_props.append(f"tasks.sample.{c}=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200")
FILES["similarity"] = dict(title="vector entries ALG-106 and ALG-107", cap="1G", skew="1.0", body=b,
                           datasets="synthetic graphs with synthetic vectors (fixed n 40 000, and size rounds)", props=sim_props)

row("106", "K-nearest neighbours", "similarity", "**synthetic** graph n 40 000, m 160 000, **synthetic** 8-dimensional n.v (fixed-constant hash of id); size rounds n 5k-40k", "n 40 000", "nodeProperties v, topK 10, randomSeed 0 (R), other defaults; each metric COSINE, EUCLIDEAN, PEARSON, JACCARD, OVERLAP as a map {v: '<metric>'}", "1, 2, 4, 8, 16 (sweep: 4)", "O(n^1.14) empirical, O(n · k² · ρ) per iteration (Dong, Charikar and Li 2011)", "B", CHK)
row("107", "Vector similarity functions", "similarity", "**synthetic** vectors: Algorithm on the T0 edge from the least id that has one to its least-id end (Session::run_algorithm, 50 runs per function); QueryAll: 200 sampled pairs (a)-[:T0]->(b), 50 per function by the static seed, `CALL gds.similarity.<f>($v1, $v2)`; f = cosine, pearson, euclidean, euclideanDistance, jaccard, overlap", "d 8 per vector", "—", "— (function)", "O(d) per call (functions.rs:171-219)", "A", "query checksum per (query, parameters)")

# ============================================================ structure.alg
b = []
b += ["# --- Size rounds: triangle entries (O(m^1.5)) on BFS-closed prefixes of dota-league (the densest graph, UNDIRECTED)."]
b += prefix_sweep("dota", DOTA_BASE, [250, 500, 1000, 2000], [
    run("120-triangle-count-sweep", "120", C4 + DO, 2),
    run("121-clustering-coefficient-sweep", "121", C4 + DO, 2),
], "V")
b += ["", "# --- Size rounds: all-sources measures (O(n·m)) and the dense Laplacian (O(n^2)) on random-walk subgraphs of SNB KNOWS."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [
    run("123-eccentricity-sweep", "123", C1 + KN, 2),
    run("128-girth-sweep", "128", C1 + KN, 2),
    run("143-laplacian-sweep", "143", C1 + KN, 2),
], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB: all-sources measures on KNOWS; transitive closure and reduction on DAGs of growing size; the degree-sequence test."]
b += load("snb", SNB_IDX)
for n, e in (("123-eccentricity", "123"), ("128-girth", "128"), ("143-laplacian", "143")):
    b.append(run(n, e, C1 + KN, 3))
    b.append(phases(n, e, C1 + KN, 2))
dags = [("tagclass", [("nodeLabels", "TagClass"), ("relationshipTypes", "IS_SUBCLASS_OF")]),
        ("place", [("nodeLabels", "Place"), ("relationshipTypes", "IS_PART_OF")]),
        ("place-organisation", [("nodeLabels", lst(["Place", "Organisation"])), ("relationshipTypes", lst(["IS_PART_OF", "IS_LOCATED_IN"]))]),
        ("tag-tagclass", [("nodeLabels", lst(["Tag", "TagClass"])), ("relationshipTypes", lst(["HAS_TYPE", "IS_SUBCLASS_OF"]))])]
b.append("# DAG size sweep (named): TagClass 71 nodes, Place 1 460, Place+Organisation 9 415, Tag+TagClass 16 151.")
for dn, dp in dags:
    b.append(run(f"205-transitive-closure-{dn}", "205", C1 + dp, 2))
    b.append(run(f"206-transitive-reduction-{dn}", "206", C1 + dp, 2))
DAG_N = [71, 1460, 9415, 16151]
STRUCT_GROWTH = [growth("205-transitive-closure", [(f"205-transitive-closure-{dn}", n) for (dn, _), n in zip(dags, DAG_N)]),
                 growth("206-transitive-reduction", [(f"206-transitive-reduction-{dn}", n) for (dn, _), n in zip(dags, DAG_N)])]
b.append(phases("205-transitive-closure-place", "205", C1 + dags[1][1], 2))
b.append(phases("206-transitive-reduction-place", "206", C1 + dags[1][1], 2))
import random as _r
_rng = _r.Random(128)  # fixed seed of the generator: the sequences are file content
def degseq(k):
    s = sorted((min(k - 1, int(1 + _rng.paretovariate(1.5))) for _ in range(k)), reverse=True)
    if sum(s) % 2:
        s[-1] += 1
    return "gql:RETURN [" + ", ".join(map(str, s)) + "]"
TC = [("nodeLabels", "TagClass"), ("relationshipTypes", "IS_SUBCLASS_OF")]
for k in (100, 1000):
    b.append(run(f"204-degree-sequence-{k}", "204", C1 + TC + [("degreeSequence", degseq(k))], 3))
STRUCT_GROWTH.append(growth("204-degree-sequence", [(f"204-degree-sequence-{k}", k) for k in (100, 1000)]))
b += close()
b += ["", "# --- Portal BASE: bipartiteness of the Entity-Contract graph."]
b += load("portal-base", [])
b.append(run("194-bipartiteness", "194", C1 + PBB, 3))
b.append(phases("194-bipartiteness", "194", C1 + PBB))
b += close()
b += ["", "# --- dota-league (undirected, m 50 870 313, mean degree ~1 660): triangles and LCC with the Graphalytics reference; tournament test on the most edges."]
b += load("graphalytics:dota-league", V_IDX)
dt = [("120-triangle-count", "120", DO), ("121-clustering-coefficient", "121", DO),
      ("121-clustering-coefficient-graphalytics", "121", DO + [("semantics", "GRAPHALYTICS")])]
b += conc_loop("ConcRounds-dota", [run(n, e, p, 2) for n, e, p in dt] + ['{ "121-graphalytics-lcc" GraphalyticsKernel(lcc) } : 2'])
b.append(run("203-tournament", "203", C1 + [("nodeLabels", "V"), ("relationshipTypes", "E")], 3))
for n, e, p in dt:
    b.append(phases(n, e, C4 + p, 2))
b.append(phases("203-tournament", "203", C1 + [("nodeLabels", "V"), ("relationshipTypes", "E")], 2))
b += ["", "# --- Memory caps on dota-league: B* entries (disk Simple, sorter)."]
b += caps(["64M", "256M", "1G"], [run("cap-120-triangle-count", "120", C4 + DO, 2), run("cap-121-clustering-coefficient", "121", C4 + DO, 2),
                                  run("cap-203-tournament", "203", C1 + [("nodeLabels", "V"), ("relationshipTypes", "E")], 2)],
          ["cap-120-triangle-count", "cap-203-tournament"])
FILES["structure"] = dict(title="graph measures and structure tests ALG-120 to ALG-206", cap="1G", skew="1.0", body=b,
                          datasets="dota-league prefix and SNB KNOWS subgraph size rounds, snb, portal-base, graphalytics:dota-league",
                          props=STRUCT_GROWTH)

row("120", "Triangle count and listing", "structure", "dota-league V/E (U); dota-league prefix size rounds n 250-2000 nodes", "n 61 170, m 50 870 313", "—", "1, 2, 4, 8, 16 (sweep: 4)", "O(m^1.5) with the degree-ordered orientation (Chiba and Nishizeki 1985; measures.rs:42)", "B*", CHK)
row("121", "Clustering coefficient", "structure", "dota-league (U); GDS and GRAPHALYTICS semantics (UNDIRECTED); dota-league subgraph size rounds", "as 120", "—; semantics GRAPHALYTICS", "1, 2, 4, 8, 16 (sweep: 4)", "O(m^1.5) (measures.rs:6-42)", "B*", CHK + "; Graphalytics LCC reference on dota-league (GraphalyticsKernel(lcc), ε 1e-4)")
row("123", "Eccentricity and related measures", "structure", "SNB KNOWS; " + SWC, "n 1 528, m 28 146", "unweighted", "1", "O(n · (n + m)): one BFS per node (graphalgs metrics.rs copy, measures.rs:60)", "B", CHK1)
row("128", "Girth", "structure", "SNB KNOWS; " + SWC, "as 123", "—", "1", "O(n · (n + m)): BFS from each node (measures.rs:68)", "B", CHK1)
row("143", "Laplacian matrix", "structure", "SNB KNOWS; " + SWC, "as 123 (8·N² B = 18.7 MB)", "unweighted", "1", "O(n² + m): dense n × n fill (graphalgs laplacian copy, measures.rs:79)", "C", CHK1)
row("194", "Bipartiteness", "structure", "Portal BASE quick, Entity + Contract, CONTRACTS + AWARDED_TO + INVITED_TO (U)", "n 97 898, m 196 453", "—", "1", "O(n + m): BFS two-colouring (rustworkx-core copy, structure.rs:17)", "B", CHK1)
row("203", "Tournament tests", "structure", "dota-league V/E", "as 120", "—", "1", "O(m log m): pair sort through the sorter, then O(n) (structure.rs:150-175)", "B*", CHK1)
row("204", "Degree-sequence realisability", "structure", "argument only; projection kept tiny (TagClass/IS_SUBCLASS_OF)", "k 100 and 1 000 degrees (fixed Pareto(1.5) sequences written in the file by the generator; growth.sizes over k)", "degreeSequence", "1", "O(k log k): Erdős-Gallai (graphalgs tournament.rs copy)", "A", CHK1)
row("205", "Transitive closure", "structure", "SNB DAGs: TagClass/IS_SUBCLASS_OF; Place/IS_PART_OF; Place+Organisation/IS_PART_OF+IS_LOCATED_IN; Tag+TagClass/HAS_TYPE+IS_SUBCLASS_OF (named size sweep, fitted through growth.sizes)", "n 71, 1 460, 9 415, 16 151 (2·n² B reserved: up to 522 MB)", "—", "1", "O(n + Σ_{(x,y)∈E_red} d(y)), O(n³) worst (petgraph tred.rs:112), plus O(n²) reservation", "C", CHK1)
row("206", "Transitive reduction", "structure", "as 205", "as 205", "—", "1", "as 205", "C", CHK1)

# ============================================================ trees.alg
b = []
b += ["# --- Size rounds: ALG-154 (O(n·m), trees.rs:78) on random-walk subgraphs of SNB KNOWS with synthetic prizes."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, prep("prize-Person-sweep", "MATCH (n:Person) SET n.prize = ((n.id * 7919 + 3) - (n.id * 7919 + 3) / 100 * 100) + 1.0e0",
                                                   "synthetic node prize n.prize in 1..100 on every :Person of the sample (fixed-constant hash of n.id)") + [
    run("154-prize-steiner-sweep", "154", C1 + KN + [("prizeProperty", "prize")], 2)], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB: number of spanning trees on trees and forests whose count fits INTEGER; ALG-154 on KNOWS."]
b += load("snb", SNB_IDX)
THING = "gql:MATCH (t:TagClass {name: 'Thing'}) RETURN t"
st = [("151-spanning-trees-tagclass-undirected", TC + [("orientation", "UNDIRECTED")]),
      ("151-spanning-trees-tagclass-rooted", TC + [("rootNode", THING)]),
      ("151-spanning-trees-place-forest", [("nodeLabels", "Place"), ("relationshipTypes", "IS_PART_OF"), ("orientation", "UNDIRECTED")])]
for n, p in st:
    b.append(run(n, "151", C1 + p, 3))
b.append(phases(st[0][0], "151", C1 + st[0][1]))
b += prep_prize("Person")
b.append(run("154-prize-steiner", "154", C1 + KN + [("prizeProperty", "prize")], 3))
b.append(phases("154-prize-steiner", "154", C1 + KN + [("prizeProperty", "prize")], 2))
b += close()
b += ["", "# --- kgs (undirected, weight): spanning trees and the Steiner tree from vertex 239044."]
b += load("graphalytics:kgs", V_IDX)
# The Steiner terminals: the vertex of greatest id up to 100000, 300000,
# 500000 and 700000; on the whole of kgs those ids themselves (the ids are
# 0 to 832246), on the prefix of graph.scale=dev vertices of the prefix
# (rmp #211).
# The greatest ids are bound once by LET, then each terminal is found by
# its id: as a filter `n.id = VALUE {...}` the uncorrelated subquery was
# evaluated once per candidate node, O(n^2) per call, hours on the kgs dev
# prefix in each run's unmeasured setup (rmp #128 family run, FINDING).
# The value is the same list, with null for a threshold no vertex is below.
TG_IDS = [100000, 300000, 500000, 700000]
TG = ('"gql:LET ' + ", ".join(
    f"k{j} = VALUE {{MATCH (m:V) WHERE m.id <= {i} RETURN max(m.id)}}" for j, i in enumerate(TG_IDS))
    + " RETURN [" + ", ".join(f"VALUE {{MATCH (n:V {{id: k{j}}}) RETURN n}}" for j in range(len(TG_IDS)))
    + ']"')
b += conc_loop("ConcRounds-kgs", [run("153-steiner", "153", KGW + [("sourceNode", KSRC), ("targetNodes", TG)], 2)])
b.append(run("147-mst", "147", C1 + KGW + [("sourceNode", KSRC)], 3))
b.append(phases("147-mst", "147", C1 + KGW + [("sourceNode", KSRC)]))
b.append(phases("153-steiner", "153", C4 + KGW + [("sourceNode", KSRC), ("targetNodes", TG)], 2))
b.append("# ALG-149 has a write mode only: it writes kst on the k tree nodes (measured with its write-back).")
b.append(run("149-k-spanning-tree", "149", C1 + KGW + [("routine", "gds.kSpanningTree.write"), ("sourceNode", KSRC), ("k", "1000"), ("writeProperty", "kst")], 3))
b += ["", "# --- Memory caps on kgs."]
b += caps(["64M", "256M", "1G"], [run("cap-147-mst", "147", C1 + KGW + [("sourceNode", KSRC)], 2),
                                  run("cap-153-steiner", "153", C4 + KGW + [("sourceNode", KSRC), ("targetNodes", TG)], 2)],
          ["cap-147-mst"])
FILES["trees"] = dict(title="spanning and Steiner tree entries ALG-147 to ALG-154", cap="1G", skew="1.0", body=b,
                      datasets="SNB KNOWS subgraph size rounds, snb (TagClass, Place, KNOWS), graphalytics:kgs")

row("147", "Minimum spanning tree", "trees", "kgs V/E (U), weight", "as 014", "sourceNode 239044, objective minimum", "1", "O((n + m) log n): Prim (trees.rs:7)", "B", CHK1)
row("149", "k-spanning tree", "trees", "kgs (U), weight; write mode only", "as 014", "sourceNode 239044, k 1000, writeProperty kst", "1", "O((n + m) log n) (trees.rs:18)", "B", "write summary row checksum on each repetition (data version advances per write)")
row("151", "Number of spanning trees", "trees", "SNB TagClass tree (UNDIRECTED; directed with rootNode 'Thing'); Place forest (UNDIRECTED, count 0)", "n 71; n 1 460", "rootNode TagClass 'Thing' (directed form)", "1", "O(n³): exact determinant modulo two primes (trees.rs:31; Kirchhoff)", "C", CHK1)
row("153", "Steiner tree", "trees", "kgs (UNDIRECTED), weight", "as 014", "sourceNode 239044, targetNodes ids 100000, 300000, 500000, 700000", "1, 2, 4, 8, 16", "O(t · R · m): synchronous Bellman-Ford rounds per target, R ≤ n (trees.rs:47)", "B", CHK)
row("154", "Prize-collecting Steiner tree", "trees", "SNB KNOWS (U) with **synthetic** prize; " + SWC + " with prizes", "n 1 528, m 28 146", "prizeProperty prize (1..100, fixed-constant hash of id), unit weights", "1", "O(n · m): each event scans every edge (trees.rs:78)", "C", CHK1)

# ============================================================ flow.alg
b = []
b += ["# --- Size rounds on BFS-closed prefixes of kgs (UNDIRECTED, weight as capacity and cost):",
      "# ALG-155 (O(n^2 m) generic push-relabel) and ALG-157, to the sample's node of greatest id."]
b += prefix_sweep("kgs", KGS_BASE, [2000, 4000, 8000, 16000], [
    run("155-max-flow-sweep", "155", C4 + KG + [("sourceNodes", KSRC), ("targetNodes", GREATEST_V), ("capacityProperty", "weight")], 2),
    run("157-min-cost-flow-sweep", "157", C1 + KG + [("sourceNodes", KSRC), ("targetNodes", GREATEST_V), ("capacityProperty", "weight"), ("costProperty", "weight")], 2),
], "V")
b += ["", "# --- LDBC SNB KNOWS: maximum flow between two persons, capacity creationDate."]
b += load("snb", SNB_IDX)
FK = KN + [("sourceNodes", P_MIN), ("targetNodes", P_MAX), ("capacityProperty", "creationDate")]
b += conc_loop("ConcRounds-snb", [run("155-max-flow", "155", FK, 3)])
b.append(phases("155-max-flow", "155", C4 + FK))
b += close()
b += ["", "# --- kgs (UNDIRECTED, weight as capacity and as cost): minimum-cost flow 239044 -> the vertex of greatest id (on the whole graph 832246, which has one edge)."]
b += load("graphalytics:kgs", V_IDX)
F157 = KG + [("sourceNodes", KSRC), ("targetNodes", KFAR), ("capacityProperty", "weight"), ("costProperty", "weight")]
b.append(run("157-min-cost-flow", "157", C1 + F157, 3))
b.append(phases("157-min-cost-flow", "157", C1 + F157, 2))
b += ["", "# --- Memory caps on kgs: ALG-157's residual network O(E) (class C)."]
b += caps(["512M", "1G", "4G"], [run("cap-157-min-cost-flow", "157", C1 + F157, 2)], ["cap-157-min-cost-flow"])
FILES["flow"] = dict(title="flow entries ALG-155 and ALG-157", cap="4G", skew="1.0", body=b,
                     datasets="kgs prefix size rounds, snb (KNOWS), graphalytics:kgs (157; 155 in flow-kgs.alg)")

b = []
b += ["# --- kgs (UNDIRECTED, weight as capacity): maximum flow 239044 -> the vertex of greatest id (832246 on the whole graph) over concurrency.",
      "# Under a time limit (task parameter timeout=10min, rmp #207; the load is not limited): lpg's push-relabel (src/algo/flow.rs:13-29,",
      "# 335-421) has no gap or global-relabel heuristic and fills a height array over all n nodes every",
      "# round (flow.rs:397); excess that cannot reach the sink returns to the source only after the heights",
      "# pass n. On kgs (n 832 247) that may take a number of rounds of the order of n (inferred from the",
      "# code, not measured). A run past the limit is stopped by lpg's transaction time limit (25N14) and",
      "# reported as timed out with its elapsed time; that, or the elapsed time of a completed run, is the finding."]
b += load("graphalytics:kgs", V_IDX)
F155 = KG + [("sourceNodes", KSRC), ("targetNodes", KFAR), ("capacityProperty", "weight")]
b += conc_loop("ConcRounds-kgs", [run("155-max-flow-kgs", "155", F155 + [("timeout", "10min")], 1)])
b.append(phases("155-max-flow-kgs", "155", C4 + F155 + [("timeout", "10min")], 1))
b += close()
FILES["flow-kgs"] = dict(title="ALG-155 maximum flow on kgs under a time limit", cap="4G", skew="1.0", body=b,
                         datasets="graphalytics:kgs")

row("155", "Maximum flow", "flow (+ flow-kgs)", "SNB KNOWS, capacity creationDate; kgs prefix size rounds, n 2k-16k nodes, weight as capacity; kgs (UNDIRECTED, weight as capacity) in flow-kgs.alg under the time limit timeout=10min", "n 1 528; subgraphs up to 16 000 nodes; kgs as 014", "SNB least → greatest Person id; subgraph 239044 → greatest id of the sample; kgs 239044 → 832246", "1, 2, 4, 8, 16 (sweep: 4)", "O(n² · m): generic push-relabel (Goldberg and Tarjan 1988); lpg has no gap or global relabel (flow.rs:13-29)", "C", CHK)
row("157", "Minimum-cost flow", "flow", "kgs (UNDIRECTED), weight as capacity and as cost; kgs prefix size rounds (as 155)", "as 014", "239044 → 832246 (degree 1: at most one augmenting path); subgraph 239044 → greatest id of the sample", "1", "O(n · m) Bellman-Ford potentials (early exit) + O(F · (m + n) log n), F augmentations (NetworKit SSP port, flow.rs:30)", "C", CHK1)

# ============================================================ matching.alg
b = []
b += ["# --- Size rounds: maximum matching (O(n^3), petgraph matching.rs:337) on random-walk subgraphs of SNB KNOWS."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [run("161-maximum-matching-sweep", "161", C1 + KN, 2)], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB KNOWS: maximum and greedy matching."]
b += load("snb", SNB_IDX)
b.append(run("161-maximum-matching", "161", C1 + KN, 3))
b.append(run("161-greedy-matching", "161", C1 + KN + [("greedy", "true")], 3))
b.append(phases("161-maximum-matching", "161", C1 + KN))
b += close()
b += ["", "# --- Portal BASE: maximum bipartite matching of the Entity-Contract graph."]
b += load("portal-base", [])
b.append(run("163-bipartite-matching", "163", C1 + PBB, 3))
b.append(phases("163-bipartite-matching", "163", C1 + PBB))
b += close()
b += ["", "# --- kgs (U): greedy maximal matching (petgraph UnGraph copy, n*64 + m*48 B reserved)."]
b += load("graphalytics:kgs", V_IDX)
b.append(run("161-greedy-matching-kgs", "161", C1 + KG + [("greedy", "true")], 3))
b.append(phases("161-greedy-matching-kgs", "161", C1 + KG + [("greedy", "true")], 2))
b += ["", "# --- Memory caps on kgs: the class-C copy."]
b += caps(["512M", "1G", "2G"], [run("cap-161-greedy-matching-kgs", "161", C1 + KG + [("greedy", "true")], 2)], ["cap-161-greedy-matching-kgs"])
FILES["matching"] = dict(title="matching entries ALG-161 and ALG-163", cap="2G", skew="1.0", body=b,
                         datasets="SNB KNOWS subgraph size rounds, snb (KNOWS), portal-base, graphalytics:kgs")

row("161", "Maximum and maximal matching", "matching", "SNB KNOWS (U) maximum and greedy; kgs (U) greedy; " + SWC + " (maximum)", "n 1 528; kgs as 014", "greedy false / true", "1", "O(n³) maximum: Gabow (petgraph matching.rs:337); O(n + m) greedy (matching.rs:205)", "C", CHK1)
row("163", "Bipartite matching", "matching", "Portal BASE quick, Entity + Contract, CONTRACTS + AWARDED_TO + INVITED_TO (U)", "n 97 898, m 196 453", "—", "1", "O(n · m): Kuhn's augmenting paths (MAGE port, matching.rs:15)", "B*", CHK1)

# ============================================================ cliques-colouring.alg
b = []
b += ["# --- Size rounds: clique entries (exponential worst case) on random-walk subgraphs of SNB KNOWS."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [
    run("169-maximal-cliques-sweep", "169", C1 + KN, 2),
    run("171-clique-counting-sweep", "171", C4 + KN, 2),
], "Person", types=["KNOWS"])
b += ["", "# --- Size rounds: Jones-Plassmann rounds (ALG-176) on BFS-closed prefixes of kgs (UNDIRECTED)."]
b += prefix_sweep("kgs", KGS_BASE, [3125, 6250, 12500, 25000], [
    run("176-k1-colouring-sweep", "176", C4 + KG, 2),
], "V")
b += ["", "# --- LDBC SNB KNOWS (social): cliques."]
b += load("snb", SNB_IDX)
b += conc_loop("ConcRounds-snb", [run("171-clique-counting", "171", KN, 3)])
b.append(run("169-maximal-cliques", "169", C1 + KN, 3))
b.append(phases("169-maximal-cliques", "169", C1 + KN))
b.append(phases("171-clique-counting", "171", C4 + KN))
b += close()
b += ["", "# --- kgs (U): colourings."]
b += load("graphalytics:kgs", V_IDX)
b += conc_loop("ConcRounds-kgs", [run("176-k1-colouring", "176", KG, 2)])
for n, e in (("173-greedy-colouring", "173"), ("174-dsatur", "174")):
    b.append(run(n, e, C1 + KG, 3))
    b.append(phases(n, e, C1 + KG, 2))
b.append("# ALG-173 with each NetworkX strategy (arg.parameters as a map literal; matching.rs strategy_order).")
for strat in ("random_sequential", "smallest_last", "independent_set", "connected_sequential_bfs", "connected_sequential_dfs", "saturation_largest_first"):
    b.append(run(f"173-greedy-colouring-{strat.replace('_', '-')}", "173", C1 + KG + [("arg.parameters", "{strategy: '" + strat + "'}")], 2))
b.append(phases("176-k1-colouring", "176", C4 + KG, 2))
b += ["", "# --- Memory caps on kgs: B* colourings and DSatur's class-C structures."]
b += caps(["64M", "256M", "1G"], [run("cap-173-greedy-colouring", "173", C1 + KG, 2), run("cap-174-dsatur", "174", C1 + KG, 2),
                                  run("cap-176-k1-colouring", "176", C4 + KG, 2)], ["cap-174-dsatur"])
FILES["cliques-colouring"] = dict(title="clique and colouring entries ALG-169 to ALG-176", cap="1G", skew="1.0", body=b,
                                  datasets="SNB KNOWS subgraph and kgs prefix size rounds, snb (KNOWS), graphalytics:kgs")

row("169", "Maximal cliques", "cliques-colouring", "SNB KNOWS (U); " + SWC, "n 1 528, m 28 146", "—", "1", "O(3^{n/3}) worst: Bron-Kerbosch with pivot (petgraph maximal_cliques.rs:82; Tomita et al. 2006)", "B*", CHK1)
row("171", "Clique counting", "cliques-colouring", "SNB KNOWS (U); " + SWC, "as 169", "—", "1, 2, 4, 8, 16 (sweep: 4)", "exponential in the clique number ω; cliques among higher-index neighbours per node (matching.rs:31, written in lpg); no bound stated (unverified)", "B*", CHK)
row("173", "Greedy colouring", "cliques-colouring", "kgs (U)", "as 014", "strategy largest_first (default) and, through arg.parameters {strategy: …} (map literal), random_sequential, smallest_last, independent_set, connected_sequential_bfs, connected_sequential_dfs, saturation_largest_first; randomSeed 0 (R)", "1", "O(n log n + m) (NetworkX greedy_color port, matching.rs:41)", "B*", CHK1)
row("174", "DSatur colouring", "cliques-colouring", "kgs (U)", "as 014", "—", "1", "O((n + m) log n) (petgraph coloring.rs:24)", "C", CHK1)
row("176", "K-1 colouring", "cliques-colouring", "kgs (U); kgs prefix size rounds n 3125-25000", "as 014", "defaults", "1, 2, 4, 8, 16 (sweep: 4)", "O(R · m), R Jones-Plassmann rounds ≤ n (Jones and Plassmann 1993; matching.rs:55)", "B*", CHK)

# ============================================================ cycles.alg
def k4_blocks(d):
    """One GqlWrite of the K4 blocks of ALG-181's input (rmp #232): an edge
    of type C from each node to the node d places further round its block
    of four consecutive ids (ids 4k..4k+3); with d = 1, 2, 3 each block is
    the complete digraph on 4 nodes."""
    mod4 = lambda x: f"({x} - {x} / 4 * 4)"
    target = f"a.id - {mod4('a.id')} + {mod4(f'(a.id + {d})')}"
    return prep(f"circuits-k4-{d}", f"MATCH (a:N) MATCH (b:N {{id: {target}}}) INSERT (a)-[:C]->(b)",
                f"edges :C from each :N to the node {d} further round its block of four ids")


b = []
b += ["# --- Size rounds, uniform (skew 0) and sparse (m = n/2): components with few independent cycles,",
      "# as ALG-180 enumerates combinations of fundamental cycles (fails above 63 per component, cycles.rs:6).",
      "# ALG-181 then runs on edges :C written into the same nodes: n/4 disjoint complete digraphs on 4 nodes",
      "# (ids 4k..4k+3), each with 20 elementary circuits (sum over i = 2..4 of C(4, i)(i - 1)!), so 5n circuits",
      "# per round: 10 000, 20 000, 40 000, 80 000 (NetworkX simple_cycles: 10 000 at n 2 000). The random edges",
      "# held no circuit (rmp #225) and change with the run seed, so ALG-181 reads :C only (rmp #232)."]
b += sweep([2000, 4000, 8000, 16000], [1000, 2000, 4000, 8000], [
    run("180-cycles-sweep", "180", C1 + SY, 2),
] + k4_blocks(1) + k4_blocks(2) + k4_blocks(3) + [
    run("181-elementary-circuits-sweep", "181", C1 + SY + [("relationshipTypes", "C")], 2),
])
b += ["", "# --- wiki-Talk (directed): greedy feedback arc set (petgraph DiGraph copy, n*128 + m*96 B reserved)."]
b += load("graphalytics:wiki-Talk", V_IDX)
b.append(run("177-feedback-arc-set", "177", C1 + WT, 3))
b.append(phases("177-feedback-arc-set", "177", C1 + WT, 2))
b += ["", "# --- Memory caps on wiki-Talk: the class-C copy (about 788 MB)."]
b += caps(["512M", "1G", "2G"], [run("cap-177-feedback-arc-set", "177", C1 + WT, 2)], ["cap-177-feedback-arc-set"])
FILES["cycles"] = dict(title="cycle entries ALG-177, ALG-180, ALG-181", cap="2G", skew="0", body=b,
                       datasets="synthetic size rounds (uniform, m = n/2), graphalytics:wiki-Talk")

row("177", "Greedy feedback arc set", "cycles", "wiki-Talk V/E", "as 001 (≈ 788 MB reserved)", "—", "1", "O(n + m) (petgraph feedback_arc_set.rs:31; Eades, Lin and Smyth 1993)", "C", CHK1)
row("180", "Cycle detection", "cycles", "synthetic size rounds, uniform (skew 0), n 2k-16k, m = n/2 (U)", "n 2 000-16 000", "—", "1", "O(2^c · (n + m)) per component, c fundamental cycles ≤ 63 (MAGE cycles.cpp port, cycles.rs:6)", "C", CHK1)
row("181", "Simple-cycle enumeration", "cycles", "the nodes of 180's size rounds with edges :C forming n/4 disjoint complete digraphs on 4 nodes (GqlWrite), directed, :C only", "n 2 000-16 000, m 3n, 5n circuits (10 000-80 000)", "—", "1", "O((n + m)(C + 1)), C circuits (Johnson 1975; graphalgs elementary_circuits copy, cycles.rs:17; bound not re-proved for the copy)", "B*", CHK1)

# ============================================================ isomorphism.alg
b = []
b += ["# --- Size rounds: VF2 with the second projection equal to the first (the matching path, O(n^2) best case), on random-walk subgraphs of SNB KNOWS."]
KNK = KN + [("otherNodeLabels", "Person"), ("otherRelationshipTypes", "KNOWS")]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, [
    run("189-isomorphic-sweep", "189", C1 + KNK, 2),
    run("190-subgraph-isomorphic-sweep", "190", C1 + KNK, 2),
], "Person", types=["KNOWS"])
b += ["", "# --- LDBC SNB Place hierarchy (City -> Country -> Continent): patterns of growing size."]
b += load("snb", SNB_IDX)
PL = [("nodeLabels", "Place"), ("relationshipTypes", "IS_PART_OF")]
b.append(run("189-isomorphic-place", "189", C1 + PL + [("otherNodeLabels", "Place"), ("otherRelationshipTypes", "IS_PART_OF")], 3))
for pn, pl in (("continent", "Continent"), ("continent-country", lst(["Continent", "Country"])), ("place", "Place")):
    b.append(run(f"190-subgraph-{pn}", "190", C1 + PL + [("otherNodeLabels", pl), ("otherRelationshipTypes", "IS_PART_OF")], 3))
ISO_GROWTH = [growth("190-subgraph-pattern", [("190-subgraph-continent", 6), ("190-subgraph-continent-country", 117), ("190-subgraph-place", 1460)])]
b.append(phases("190-subgraph-continent-country", "190", C1 + PL + [("otherNodeLabels", lst(["Continent", "Country"])), ("otherRelationshipTypes", "IS_PART_OF")]))
b += close()
FILES["isomorphism"] = dict(title="isomorphism entries ALG-189 and ALG-190", cap="1G", skew="1.0", body=b,
                            datasets="SNB KNOWS subgraph size rounds, snb (Place hierarchy)", props=ISO_GROWTH)

row("189", "Graph isomorphism", "isomorphism", SWC + ": (Person, KNOWS) against itself; SNB Place/IS_PART_OF against itself", "n 200-1 528; n 1 460", "otherNodeLabels, otherRelationshipTypes = the first projection", "1", "VF2: O(n²) best, O(n! · n) worst (Cordella et al. 2004; petgraph is_isomorphic_matching)", "C", CHK1)
row("190", "Subgraph isomorphism", "isomorphism", "SNB KNOWS subgraph size rounds (equal projections); SNB Place/IS_PART_OF target, patterns Continent (6), Continent+Country (117), Place (1 460), fitted through growth.sizes", "as 189", "otherNodeLabels by pattern, otherRelationshipTypes IS_PART_OF", "1", "as 189", "C", CHK1)

# ============================================================ other.alg
b = []
b += ["# --- Fixed synthetic graph (n 1 000, m 4 000) with synthetic coordinates: TSP by number of points; set cover."]
b += fixed_synthetic(1000, 4000)
b += prep_coords("N")
for k in (8, 16, 32, 64, 128):
    b.append(run(f"187-tsp-k{k}", "187", C1 + SY + [("arg.points", nodes("N", range(k)))], 3))
OTHER_GROWTH = [growth("187-tsp", [(f"187-tsp-k{k}", k) for k in (8, 16, 32, 64, 128)]),
                growth("178-set-cover", [("178-set-cover-64", 64), ("178-set-cover-256", 256)])]
b.append(run("187-tsp-k64-2approx", "187", C1 + SY + [("arg.points", nodes("N", range(64))), ("arg.method", "2_approx")], 3))
b.append(run("187-tsp-k64-greedy", "187", C1 + SY + [("arg.points", nodes("N", range(64))), ("arg.method", "greedy")], 3))
b.append(phases("187-tsp-k64", "187", C1 + SY + [("arg.points", nodes("N", range(64)))]))
def cover(pairs, elems, sets):
    e = [i % elems for i in range(pairs)]
    s = [elems + (i * 7 + i // elems) % sets for i in range(pairs)]
    return [("arg.element_vertexes", nodes("N", e)), ("arg.set_vertexes", nodes("N", s))]
for pairs, elems, sets in ((64, 16, 8), (256, 64, 32)):
    b.append(run(f"178-set-cover-{pairs}", "178", C1 + SY + cover(pairs, elems, sets), 3))
b += close()
b += ["", "# --- Size rounds: vehicle routing over every projected node (32*N^2 B) on random-walk subgraphs of SNB KNOWS, synthetic coordinates per round."]
b += sub_sweep("knows", SNB_BASE, KNOWS_SIZES, prep("coords-Person-sweep",
                                                   "MATCH (n:Person) SET n.lat = ((n.id * 7919 + 13) - (n.id * 7919 + 13) / 180000 * 180000) / 1000.0e0 - 90.0e0 SET n.lng = ((n.id * 104729 + 7) - (n.id * 104729 + 7) / 360000 * 360000) / 1000.0e0 - 180.0e0",
                                                   "synthetic n.lat in [-90, 90) and n.lng in [-180, 180) on every :Person of the sample (fixed-constant hash of n.id)") + [
    run("188-vrp-sweep", "188", C1 + KN + [("arg.depot_node", LEAST_PERSON)], 2),
    run("188-vrp-4-vehicles-sweep", "188", C1 + KN + [("arg.depot_node", LEAST_PERSON), ("arg.number_of_vehicles", "4")], 2),
], "Person", types=["KNOWS"])
FILES["other"] = dict(title="routing and covering entries ALG-178, ALG-187, ALG-188", cap="1G", skew="1.0", body=b,
                      datasets="a fixed synthetic graph (n 1 000) with synthetic coordinates, SNB KNOWS subgraph size rounds with synthetic coordinates",
                      props=OTHER_GROWTH)

row("178", "Set cover", "other", "**synthetic** membership pairs on the fixed synthetic graph: 64 pairs (16 elements, 8 sets) and 256 pairs (64, 32), pairs written in the file", "p 64, 256 (growth.sizes over p)", "element_vertexes, set_vertexes (lists of nodes)", "1", "O(s · p): each pick scans the pairs (classic greedy, Chvátal 1979; matching.rs:78); bound of lpg's loop not audited", "A", CHK1)
row("187", "Travelling salesman", "other", "fixed synthetic graph n 1 000 with **synthetic** lat/lng; points = ids 0..k−1", "k 8, 16, 32, 64, 128 (named sweep, fitted through growth.sizes)", "method 1.5_approx (default), 2_approx and greedy at k 64", "1", "O(k³): Christofides with the blossom matching (blossom.rs:2, Galil O(n³)) + O(k²) distances", "A", CHK1)
row("188", "Vehicle routing", "other", SWC + " with **synthetic** lat/lng", "n 200-1 528 (32·N² B: up to 75 MB)", "depot_node Person of least id; number_of_vehicles default and 4", "1", "O(n² log n): Clarke-Wright savings sort + 2-opt per route (cycles.rs:39)", "C", CHK1)

# ============================================================ quick.alg
b = []
b += ["# --- The 14 small Graphalytics graphs: every kernel each lists, checked against its reference output."]
SMALL = {
    "example-directed": ["bfs", "cdlp", "lcc", "pr", "sssp", "wcc"],
    "example-undirected": ["bfs", "cdlp", "lcc", "pr", "sssp", "wcc"],
}
for k in ("bfs", "cdlp", "lcc", "pr", "sssp", "wcc"):
    for d in ("directed", "undirected"):
        SMALL[f"test-{k}-{d}"] = [k]
quick_entries = []
VV = [("nodeLabels", "V"), ("relationshipTypes", "E")]
VW = VV + [("relationshipWeightProperty", "weight")]
Q1, Q10, Q5 = node("V", 1), node("V", 10), node("V", 5)
def qe(name, entry, params, par=False):
    quick_entries.append((name, entry, params, par))
qe("001", "001", VV + [("sourceNode", Q1)], True)
qe("002", "002", VV + [("sourceNode", Q1)])
qe("003", "003", VV + [("arg.node", Q1), ("arg.rel_type", lst(["E"])), ("arg.distance", "2")])
qe("004-expand", "004", VV + [("start", Q1), ("relationships", "E>"), ("labels", "gql:RETURN []"), ("minHops", "1"), ("maxHops", "3")])
qe("004-subgraph-all", "004", VV + [("routine", "gds.pathSubgraphAll.stream"), ("startNode", Q1), ("maxHops", "3")])
qe("006", "006", VV + [("walksPerNode", "2"), ("walkLength", "5")], True)
qe("008", "008", VV + [("routine", "graph_util.descendants"), ("arg.node", Q1)])
qe("009", "009", VV + [("sourceNode", Q1), ("targetNode", Q10)])
qe("011", "011", VV + [("sourceNode", Q1)])
qe("013", "013", VV + [("sourceNode", Q1)])
qe("014", "014", VW + [("sourceNode", Q1), ("targetNode", Q10)])
qe("015", "015", VW + [("sourceNode", Q1), ("targetNode", Q10)])
qe("018", "018", VW + [("sourceNode", Q1), ("targetNode", Q10), ("latitudeProperty", "lat"), ("longitudeProperty", "lng")])
qe("019", "019", VW + [("sourceNode", Q1)], True)
qe("020", "020", VW + [("sourceNode", Q1)])
qe("021", "021", VW + [("sourceNode", Q1)])
qe("023", "023", VW + [("sourceNode", Q1)], True)
qe("024", "024", VW, True)
qe("025", "025", VW)
qe("026", "026", VV)
qe("027", "027", VW, True)
qe("028", "028", VW + [("sourceNode", Q1), ("targetNode", Q10)])
qe("029", "029", VW + [("sourceNode", Q1), ("targetNode", Q10), ("k", "3")], True)
qe("030", "030", VW + [("sourceNode", Q1), ("k", "2")])
qe("031", "031", VV + [("arg.start_node", Q1), ("arg.end_node", Q10), ("arg.relationship_types", lst(["E"])), ("arg.max_length", "4")])
qe("034", "034", VV, True)
qe("035", "035", VV, True)
qe("038", "038", VV, True)
qe("039", "039", VV, True)
qe("040", "040", VV, True)
qe("041", "041", VV)
qe("042", "042", VV, True)
qe("043", "043", VV + [("sourceNodes", Q1)], True)
qe("044", "044", VV, True)
qe("045", "045", VV, True)
qe("059", "059", VV + [("seedSetSize", "2")], True)
qe("061", "061", VW, True)
qe("062", "062", VW, True)
qe("063", "063", VW, True)
qe("064", "064", VV + [("maxIterations", "5")], True)
qe("065", "065", VW, True)
qe("076", "076", VV + [("arg.num_clusters", "2")])
qe("077", "077", VV + [("arg.num_clusters", "2")])
qe("078", "078", VW, True)
qe("080", "080", VV + [("nodeProperty", "v"), ("k", "2")], True)
qe("081", "081", VV + [("nodeProperty", "v"), ("minClusterSize", "2"), ("samples", "2")], True)
qe("082", "082", VV + [("communityProperty", "community")], True)
qe("083", "083", VV, True)
qe("084", "084", VV)
qe("085", "085", VV)
qe("086", "086", VV)
qe("089", "089", VV)
qe("090", "090", VV)
qe("091", "091", VV)
qe("093", "093", VV, True)
qe("105", "105", VV, True)
qe("106", "106", VV + [("nodeProperties", "v"), ("topK", "2")], True)
qe("120", "120", VV, True)
qe("121", "121", VV, True)
qe("123", "123", VV)
qe("128", "128", VV)
qe("143", "143", VV)
qe("147", "147", VW + [("sourceNode", Q1)])
qe("149", "149", VW + [("routine", "gds.kSpanningTree.write"), ("sourceNode", Q1), ("k", "3"), ("writeProperty", "kst")])
qe("151", "151", VV + [("orientation", "UNDIRECTED")])
qe("153", "153", VW + [("sourceNode", Q1), ("targetNodes", nodes("V", [5, 10]))], True)
qe("154", "154", VW + [("prizeProperty", "prize")])
qe("155", "155", VV + [("sourceNodes", Q1), ("targetNodes", Q10), ("capacityProperty", "weight")], True)
qe("157", "157", VV + [("sourceNodes", Q1), ("targetNodes", Q10), ("capacityProperty", "weight"), ("costProperty", "weight")])
qe("161", "161", VV)
qe("163", "163", VV)
qe("169", "169", VV)
qe("171", "171", VV, True)
qe("173", "173", VV)
qe("174", "174", VV)
qe("176", "176", VV, True)
qe("177", "177", VV)
qe("178", "178", VV + [("arg.element_vertexes", nodes("V", [1, 2, 3, 4])), ("arg.set_vertexes", nodes("V", [5, 5, 6, 6]))])
qe("180", "180", VV)
qe("181", "181", VV)
qe("187", "187", VV + [("arg.points", nodes("V", range(1, 9)))])
qe("188", "188", VV + [("arg.depot_node", Q1)])
qe("189", "189", VV + [("otherNodeLabels", "V"), ("otherRelationshipTypes", "E")])
qe("190", "190", VV + [("otherNodeLabels", "V"), ("otherRelationshipTypes", "E")])
qe("194", "194", VV)
qe("203", "203", VV)
qe("204", "204", VV + [("degreeSequence", "gql:RETURN [3, 3, 2, 2, 2, 1, 1]")])
DAGQ = []  # run on example-undirected under NATURAL (edges u < v: a DAG)
Q2, Q9 = node("V", 2), node("V", 9)
for e in ("007", "032", "205", "206"):
    DAGQ.append((e, e, VV, e in ("007", "032")))
for g, ks in SMALL.items():
    b += [f"# {g}"] + load(f"graphalytics:{g}", V_IDX)
    for k in ks:
        b.append(f'{{ "quick-{g}-{k}" GraphalyticsKernel({k}) }} : 2')
    if g == "example-directed":
        b += ["# every entry on example-directed (10 vertices, 17 weighted edges, with cycles); parallel entries at concurrency 1 and 4 (equal results required)."]
        b += prep_vectors("V") + prep_coords("V") + prep_prize("V")
        b.append(run("quick-061-louvain-write-community", "061", C1 + VV + [("routine", "gds.louvain.write"), ("writeProperty", "community")], 1))
        for name, e, p, par in quick_entries:
            if par:
                b.append(run(f"quick-{name}-c1", e, C1 + p, 2))
                b.append(run(f"quick-{name}-c4", e, C4 + p, 2))
            else:
                b.append(run(f"quick-{name}", e, C1 + p, 2))
        QV1 = first_src("V", "E", "a.v")
        QV2 = first_dst("V", "E", "b.v")
        QA = first_src("V", "E", "a")
        QB = first_dst("V", "E", "b")
        b.append("# ALG-107 and 112 to 117 as Algorithm tasks (no configuration record).")
        for f in ("cosine", "pearson", "euclidean", "euclideanDistance", "jaccard", "overlap"):
            b.append(fn_run(f"quick-107-{f}", "107", [("vector1", QV1), ("vector2", QV2)], 2, routine=f"gds.similarity.{f}"))
        for e in ("112", "113", "114", "115", "117"):
            b.append(fn_run(f"quick-{e}", e, [("node1", QA), ("node2", QB), ("config", "{relationshipQuery: 'E'}")], 2))
        b.append(fn_run("quick-116", "116", [("node1", QA), ("node2", QB)], 2))
        b.append("# ALG-107 and 112 to 117 through GQL CALL over sampled edges (quick.tasks).")
        b.append('{ "quick-functions" QueryAll } : 120')
    if g == "example-undirected":
        b += ["# the DAG entries on example-undirected read NATURAL (every edge u -> v with u < v: acyclic)."]
        for name, e, p, par in DAGQ:
            if par:
                b.append(run(f"quick-{name}-c1", e, C1 + p, 2))
                b.append(run(f"quick-{name}-c4", e, C4 + p, 2))
            else:
                b.append(run(f"quick-{name}", e, C1 + p, 2))
    b += close()
q_props = ["tasks.file=quick.tasks", "tasks.per.category=2", "task.repeat.count=5", "source.forever=true"]
for c in ["Cosine", "Pearson", "Euclidean", "EuclideanDistance", "Jaccard", "Overlap"]:
    q_props.append(f"tasks.sample.{c}=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb")
for c in ["AdamicAdar", "CommonNeighbors", "PreferentialAttachment", "ResourceAllocation", "SameCommunity", "TotalNeighbors"]:
    q_props.append(f"tasks.sample.{c}=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb")
FILES["quick"] = dict(title="quick tier: every entry on the small Graphalytics graphs", cap="256M", skew="1.0", body=b,
                      datasets="the 14 small Graphalytics graphs (example-directed, example-undirected, test-{bfs,cdlp,lcc,pr,sssp,wcc}-{directed,undirected})",
                      props=q_props)

# ---------------------------------------------------------------- headers
PURPOSE = {
    "traversal": "what each traversal entry costs on a large directed graph (wiki-Talk), on the\n# social graph (KNOWS) and on a DAG (REPLY_OF)",
    "paths": "what each path entry costs: single-source and pair searches on the weighted\n# undirected kgs, BFS on wiki-Talk, all-pairs and enumeration entries on KNOWS, and\n# the super-linear entries over size rounds",
    "centrality": "what each centrality entry costs: iterative ranks on wiki-Talk, exact\n# all-sources centralities on KNOWS, and their growth over size rounds",
    "community": "what each community and clustering entry costs on the weighted undirected kgs,\n# spectral clustering on KNOWS, and the vector entries on synthetic vectors",
    "components": "what each connectivity entry costs on wiki-Talk (directed) and kgs (undirected)",
    "link-prediction": "what node similarity costs on a bipartite (Person-Tag) and a social (KNOWS)\n# graph, and what each link-prediction function costs per call",
    "similarity": "what K-nearest neighbours and the vector functions cost on synthetic vectors\n# (no dataset of the project holds vectors)",
    "structure": "what the graph measures and structure tests cost: triangles on the densest graph\n# (dota-league), all-sources measures on KNOWS, closure and reduction on DAGs of\n# growing size, bipartiteness on Portal BASE",
    "trees": "what the spanning and Steiner tree entries cost on the weighted undirected kgs,\n# on trees of the SNB hierarchy, and over size rounds",
    "flow": "what the flow entries cost on KNOWS, kgs (157) and over size rounds; ALG-155 on kgs\n# is in flow-kgs.alg, under a time limit",
    "flow-kgs": "ALG-155 on kgs under a 10-minute time limit per run, since its run time is not\n# bounded in practice (below)",
    "matching": "what the matching entries cost on KNOWS, the Portal BASE bipartite graph and kgs",
    "cliques-colouring": "what the clique and colouring entries cost on KNOWS, kgs and over size rounds",
    "cycles": "what the cycle entries cost: feedback arc set on wiki-Talk, cycle enumeration over\n# size rounds of sparse graphs",
    "isomorphism": "what VF2 costs on equal projections over size rounds and on patterns of the SNB\n# Place hierarchy",
    "other": "what TSP costs by number of points, set cover by number of pairs, and vehicle\n# routing over size rounds",
    "quick": "a fast tier that runs every entry once on graphs of at most 50 vertices, so a\n# mistake in any task line shows in seconds, and checks every Graphalytics kernel\n# on the 14 small graphs against its reference output",
}

HEAD_COMMON = """#
# Pattern: Lucene conf/*.alg rounds of a setting (lucene/benchmark @ 3d903e3) and
# luceneutil per-task competitions (@ 0617f58), both Apache-2.0; the study table
# with each entry's input, parameters, complexity and memory class is rmp #128's
# DECISION comments.
#
# Scale: graph.scale=dev (default) loads the development subsets (snb: SF0.1;
# portal-base: the 2025 files; graphalytics:<wiki-Talk|kgs|dota-league>: the
# BFS-closed prefix of feeds::scale::DEV_PREFIX), graph.scale=full the full data
# (snb: SF1; portal-base: every file; the whole graphs); rmp #211.
#
# Rounds: parallel entries run in a "ConcRounds" sequence over concurrency 1, 2, 4,
# 8, 16 (column conc); single-thread entries pass concurrency=1. "SizeRounds-<tag>"
# load, at each size, nested BFS-closed prefixes of a Graphalytics graph
# (graph.source=graphalytics:<graph>:prefix(n=sizes.<tag>), at most the
# development prefix, so the same graphs at both scales; rmp #211), a seeded
# random-walk subgraph sample of SNB KNOWS (graph.source=snb:subgraph(n=sizes.knows,
# ...); rmp #207), or, where an entry needs a synthetic shape or property, a
# seeded synthetic graph (columns n, m; Zipf skew synthetic.skew); the samples
# derive from the static seed, so every process loads the same graph. The panel
# fits the growth exponent over the rounds; a sweep written as named sequences
# is fitted through its property growth.sizes.<group>. Entries there pass their
# concurrency explicitly.
# "CapRounds" reopen the last dataset under the memory.cap values (column cap).
# Synthetic properties (vectors, coordinates, prizes, capacities) are written by
# a "set-*" GqlWrite statement; values are a fixed-constant hash of the node key,
# the same in every process.
#
# Metrics to read: elapsedSec per named sequence and round; the phase split
# (algorithm.projection.* against algorithm.compute.*; phase.* of the *-phases
# sequences, 3 computations on one projection); speedup, efficiency and the
# Karp-Flatt serial fraction over ConcRounds; the growth exponent over
# SizeRounds next to the complexity of the #128 table; heap peak and
# store.spill_bytes; the cache verdict and the CacheSweep tables of CapRounds;
# refusals (51N72, 51N73) and failures, which are findings.
#
# Checks: every Algorithm and AlgorithmPhases run records its result checksum
# keyed by routine, configuration without concurrency, and data version, so
# each repetition and every concurrency must agree (TS-25 Determinism,
# FR-ALG-006); GraphalyticsKernel compares with the reference outputs; QueryAll
# keys each function call by query and parameters; GqlWrite checks its counters.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/{name}.alg
#      (I/O and durability columns are valid on persistent storage only.)
"""


# The entries algs/calibration/algorithms.alg compared A/A (rmp #129), and
# what that calibration found; emitted in every file's header.
CALIBRATED = ["034", "035", "042", "063", "083", "093", "120"]
CAL_INPUT = (
    "a wiki-Talk prefix of 2 000 vertices and 132 461 edges: sampled betweenness (035), label propagation "
    "(063), PageRank (042), WCC (083), k-core (093) and triangle count (120) cv 1.5 to 4.7 %; degree (034) "
    "5.5 % (not stable by this rule). The 500-vertex prefix ended within warmup.sec and has no figure; the "
    "size rounds and development data of this suite were not compared A/A.")
CAL_REPS = "8 runs (warm.skip 3 + 5 kept): 3 kept runs give a cv within 0.8 points of the cv from 5."


def wrap74(text):
    import re
    import textwrap
    t = re.sub(r"(\d) (?=\d{3}\b)", "\\1\x00", text.replace(" %", "\x00%"))
    return ["# " + l.replace("\x00", " ") for l in textwrap.wrap(t, 74, break_on_hyphens=False)]


def calibration_block(spec):
    import re
    entries = sorted({m.group(1) for l in spec["body"] for m in re.finditer(r"\bAlgorithm(?:Phases|Project)?\((\d{3})", l)})
    cal = [e for e in entries if e in CALIBRATED]
    other = [e for e in entries if e not in CALIBRATED]
    lines = ["#"]
    lines += wrap74(
        "Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30 Calibration): this file was "
        "not compared A/A on its own (the calibration's 8-hour budget); algs/calibration/algorithms.alg "
        "calibrated one entry of each main family through Algorithm.")
    lines += wrap74("Calibrated entries in this file: " + (", ".join(cal) if cal else "none") + ".")
    lines += wrap74("Not calibrated: " + (", ".join(other) if other else "none")
                    + "; GraphalyticsKernel, GqlWrite and QueryAll runs where present.")
    lines += wrap74("Smallest input with a stable A/A cv (at most 5 % over 20 processes): " + CAL_INPUT)
    lines += wrap74("Smallest repetition count: " + CAL_REPS)
    return lines


def emit(name, spec):
    lines = [f"# algorithms/{name}.alg - {spec['title']} (rmp #128; TS-30 Suites).", "#",
             f"# Purpose: {PURPOSE[name]}.", f"# Data: {spec['datasets']}."]
    lines += HEAD_COMMON.replace("{name}", name).rstrip("\n").split("\n")
    lines += calibration_block(spec)
    lines.append("")
    first = next((l for l in spec["body"] if l.startswith("SetProp(graph.source,")), None)
    src = first.split(",", 1)[1].strip()[:-1] if first else "synthetic"
    lines.append(f"graph.source={src}")
    lines.append(f"memory.cap={spec['cap']}")
    lines += COMMON_PROPS
    lines.append(f"synthetic.skew={spec['skew']}")
    lines += spec.get("props", [])
    lines.append("")
    lines += spec["body"]
    lines += ["", "RepSumByNameRound", "RepSumByName", ""]
    text = "\n".join(lines)
    with open(os.path.join(OUT, f"{name}.alg"), "w") as f:
        f.write(text)


os.makedirs(OUT, exist_ok=True)
for n, s in FILES.items():
    emit(n, s)

with open(os.path.join(OUT, "link-prediction.tasks"), "w") as f:
    f.write("""# algorithms/link-prediction.tasks - ALG-112 to 117 through GQL (rmp #128).
# luceneutil's task-file form (tasks/*.tasks @ 0617f58, Apache-2.0):
# Category: <GQL template>. $a and $b are Person nodes of a KNOWS edge,
# sampled at setup by tasks.sample.<Category> in link-prediction.alg. The
# configuration argument keeps its default (direction BOTH, every type);
# link-prediction.alg's Algorithm tasks pass {relationshipQuery: 'KNOWS'}.
AdamicAdar: CALL gds.linkprediction.adamicAdar($a, $b)
CommonNeighbors: CALL gds.linkprediction.commonNeighbors($a, $b)
PreferentialAttachment: CALL gds.linkprediction.preferentialAttachment($a, $b)
ResourceAllocation: CALL gds.linkprediction.resourceAllocation($a, $b)
SameCommunity: CALL gds.linkprediction.sameCommunity($a, $b)
TotalNeighbors: CALL gds.linkprediction.totalNeighbors($a, $b)
""")
with open(os.path.join(OUT, "similarity.tasks"), "w") as f:
    f.write("""# algorithms/similarity.tasks - ALG-107 through GQL (rmp #128).
# luceneutil's task-file form (tasks/*.tasks @ 0617f58, Apache-2.0).
# $v1 and $v2 are the synthetic vectors n.v of the two ends of a T0 edge,
# sampled at setup by tasks.sample.<Category> in similarity.alg.
Cosine: CALL gds.similarity.cosine($v1, $v2)
Pearson: CALL gds.similarity.pearson($v1, $v2)
Euclidean: CALL gds.similarity.euclidean($v1, $v2)
EuclideanDistance: CALL gds.similarity.euclideanDistance($v1, $v2)
Jaccard: CALL gds.similarity.jaccard($v1, $v2)
Overlap: CALL gds.similarity.overlap($v1, $v2)
""")
with open(os.path.join(OUT, "quick.tasks"), "w") as f:
    f.write("""# algorithms/quick.tasks - the function entries of the quick tier (rmp #128).
# luceneutil's task-file form (tasks/*.tasks @ 0617f58, Apache-2.0). $v1, $v2
# are the synthetic vectors of an edge's ends; $a, $b its end nodes.
Cosine: CALL gds.similarity.cosine($v1, $v2)
Pearson: CALL gds.similarity.pearson($v1, $v2)
Euclidean: CALL gds.similarity.euclidean($v1, $v2)
EuclideanDistance: CALL gds.similarity.euclideanDistance($v1, $v2)
Jaccard: CALL gds.similarity.jaccard($v1, $v2)
Overlap: CALL gds.similarity.overlap($v1, $v2)
AdamicAdar: CALL gds.linkprediction.adamicAdar($a, $b)
CommonNeighbors: CALL gds.linkprediction.commonNeighbors($a, $b)
PreferentialAttachment: CALL gds.linkprediction.preferentialAttachment($a, $b)
ResourceAllocation: CALL gds.linkprediction.resourceAllocation($a, $b)
SameCommunity: CALL gds.linkprediction.sameCommunity($a, $b)
TotalNeighbors: CALL gds.linkprediction.totalNeighbors($a, $b)
""")

# ---------------------------------------------------------------- table
hdr = "| ALG | Name | File | Input and projection | Size | Parameters | `concurrency` | Time complexity (source) | Mem. | Result check |\n|---|---|---|---|---|---|---|---|---|---|\n"
order = sorted(ROWS, key=lambda r: (r[0][:3], r[0]))
with open(TABLE, "w") as f:
    f.write(hdr)
    for r in order:
        f.write("| " + " | ".join(x.replace("|", "\\|") for x in r) + " |\n")
# The stated time complexity per entry, for the growth panel of lpg-bench
# (rmp #193; coordinator DECISION 1617 point 3): ALG<TAB>complexity, the
# text of the table's column up to its source note.
with open(os.path.join(OUT, "complexity.tsv"), "w") as f:
    f.write("# Generated by gen_algs.py from the rmp #128 study table: entry<TAB>stated time complexity.\n")
    for r in order:
        f.write(r[0] + "\t" + r[7].split(": ")[0].strip() + "\n")
print(len(ROWS), "rows;", len(FILES), "files")
