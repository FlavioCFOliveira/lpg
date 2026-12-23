"""One check per procedure of the dump (rmp #470).

`CHECKS[procedure]` takes a `Call` and returns a verdict. The rule of each
entry is the one of `docs/technical-spec/algorithm-entries.md`,
Verification; where GDS has the entry its rows are the reference, else the
definition is computed in `checks.py` with NetworkX or directly.
"""
import itertools
import math
import random
import re
import statistics
from collections import Counter, defaultdict

import networkx as nx

import checks as k
from checks import INF, close
from gds import Refused

PATHS = ("index sourceNode targetNode totalCost nodeIds costs path").split()
COLUMNS = {
    "gds.bfs.stream": "sourceNode nodeIds path",
    "gds.dfs.stream": "sourceNode nodeIds path",
    "neighbors.at_hop": "node",
    "neighbors.by_hop": "nodes",
    "gds.pathExpand.stream": "path",
    "gds.pathSubgraphNodes.stream": "node",
    "gds.pathSubgraphAll.stream": "nodes rels",
    "gds.randomWalk.stream": "nodeIds path",
    "gds.dag.topologicalSort.stream": "nodeId maxDistanceFromSource",
    "graph_util.ancestors": "nodes",
    "graph_util.descendants": "nodes",
    "gds.hasPathConnecting.stream": "sourceNode targetNode connected",
    "gds.dominatorsSimpleFast.stream": "nodeId immediateDominator dominanceFrontier",
    "gds.bellmanFord.stream":
        "index sourceNode targetNode totalCost nodeIds costs route isNegativeCycle",
    "gds.findNegativeCycle.stream": "nodeIds path",
    "gds.johnson.stream": "s t distance",
    "gds.floydWarshall.stream": "s t distance",
    "gds.seidel.stream": "s t distance",
    "gds.allShortestPaths.stream": "sourceNodeId targetNodeId distance",
    "gds.kShortestPath.stream": "nodeId cost",
    "algo.all_simple_paths": "path",
    "katz_centrality.get": "nodeId score",
    "gds.hits.stream": "nodeId values",
    "gds.influenceMaximization.celf.stream": "nodeId spread",
    "gds.louvain.stream": "nodeId intermediateCommunityIds communityId",
    "gds.leiden.stream": "nodeId intermediateCommunityIds communityId",
    "gds.labelPropagation.stream": "nodeId communityId",
    "gds.sllpa.stream": "nodeId values",
    "gds.modularityOptimization.stream": "nodeId communityId",
    "cugraph.spectral_clustering.get": "nodeId communityId",
    "cugraph.balanced_cut_clustering.get": "nodeId communityId",
    "gds.maxkcut.stream": "nodeId communityId",
    "gds.kmeans.stream": "nodeId communityId distanceFromCentroid silhouette",
    "gds.hdbscan.stream": "nodeId label",
    "gds.modularity.stream": "communityId modularity",
    "gds.conductance.stream": "community conductance",
    "gds.wcc.stream": "nodeId componentId",
    "gds.connectedComponents.stream": "nodeId componentId",
    "gds.scc.stream": "nodeId componentId",
    "gds.condensation.stream": "componentId nodeIds successorComponentIds",
    "biconnected_components.get": "bcc_id s t",
    "gds.articulationPoints.stream": "nodeId resultingComponents",
    "gds.bridges.stream": "from to remainingSizes",
    "gds.kcore.stream": "nodeId coreValue",
    "gds.nodeSimilarity.stream": "node1 node2 similarity",
    "gds.nodeSimilarity.filtered.stream": "node1 node2 similarity",
    "gds.knn.stream": "node1 node2 similarity",
    "gds.knn.filtered.stream": "node1 node2 similarity",
    "gds.triangleCount.stream": "nodeId triangleCount",
    "gds.triangles": "nodeA nodeB nodeC",
    "gds.localClusteringCoefficient.stream": "nodeId localClusteringCoefficient",
    "gds.eccentricity.stream": "nodeId eccentricity",
    "gds.girth.stream": "girth",
    "gds.laplacianMatrix.stream": "nodeId values",
    "gds.spanningTree.stream": "nodeId parentId weight",
    "gds.countSpanningTrees.stream": "count",
    "gds.steinerTree.stream": "nodeId parentId weight",
    "gds.prizeSteinerTree.stream": "nodeId parentId weight",
    "gds.maxFlow.stream": "source target flow",
    "gds.maxFlow.minCost.stream": "source target flow",
    "gds.maximumMatching.stream": "node1 node2",
    "bipartite_matching.max": "size",
    "gds.maximalCliques.stream": "cliqueId nodeIds",
    "gds.cliqueCounting.stream": "nodeId counts",
    "graph_coloring.color_graph": "nodeId color",
    "gds.dsaturColoring.stream": "nodeId color",
    "gds.k1coloring.stream": "nodeId color",
    "gds.greedyFeedbackArcSet.stream": "sourceNode targetNode relationshipId",
    "set_cover.greedy": "node",
    "cycles.get": "cycle_id node",
    "gds.elementaryCircuits.stream": "cycleId nodeIds path",
    "tsp.solve": "sources destinations",
    "vrp.route": "from to",
    "gds.isIsomorphic.stream": "isomorphic",
    "gds.isIsomorphicSubgraph.stream": "isomorphic",
    "gds.isBipartiteUndirected.stream": "nodeId side",
    "gds.isTournament.stream": "tournament transitive",
    "gds.isDegreeSequenceGraphlike.stream": "graphlike",
    "gds.transitiveClosure.stream": "sourceNode targetNode",
    "gds.transitiveReduction.stream": "sourceNode targetNode relationshipId",
}
for f in "degree betweenness closeness closeness.harmonic eigenvector pageRank articleRank".split():
    COLUMNS[f"gds.{f}.stream"] = "nodeId score"
for f in ("unweightedShortestPaths shortestPath.dijkstra allShortestPaths.dijkstra "
          "bidirectionalDijkstra shortestPath.astar spfa allShortestPaths.delta "
          "allShortestPathsBetweenNodes shortestPath.yens dag.longestPath").split():
    COLUMNS[f"gds.{f}.stream"] = " ".join(PATHS)
COLUMNS = {p: c.split() for p, c in COLUMNS.items()}

CHECKS, SOURCE = {}, {}


def entry(source, *procs):
    def add(f):
        for p in procs:
            CHECKS[p], SOURCE[p] = f, source
        return f
    return add


def by(rows, a, b):
    out = {r[a]: r[b] for r in rows}
    return out if len(out) == len(rows) else {"a key twice": len(rows)}


def same(a, b, t=k.TOL):
    """Equality of nested values, floats under rule F."""
    if isinstance(a, float) or isinstance(b, float):
        return (isinstance(a, (int, float)) and isinstance(b, (int, float))
                and close(a, b, t))
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(same(x, y, t) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(same(a[x], b[x], t) for x in a)
    return a == b


def difference(got, want, t=k.TOL):
    if got.keys() != want.keys():
        return f"keys {sorted(got)[:12]} instead of {sorted(want)[:12]}"
    bad = [(x, got[x], want[x]) for x in want if not same(got[x], want[x], t)]
    return f"{len(bad)} values differ: {bad[:3]}" if bad else None


def crashed(fault):
    """Whether GDS failed inside its own code; raises a real refusal."""
    if not re.search("IndexOutOfBounds|NegativeArraySize|NullPointer|OutOfMemory|"
                     "Cannot infer type|does not end", str(fault)):
        raise fault
    return True


# Traversal ---------------------------------------------------------------


@entry("GDS", "gds.bfs.stream", "gds.dfs.stream")
def search(c):
    want = c.gds()
    got = [r["nodeIds"] for r in c.rows]
    ref = [r["nodeIds"] for r in want]
    if got == ref:
        return None
    if len(got) != 1 or len(ref) != 1:
        return f"{got} instead of {ref}"
    ids = got[0]
    if not c.cfg["targetNodes"] and set(ids) != set(ref[0]):
        return f"node set {ids} instead of {ref[0]}"
    if "dfs" in c.proc:
        e = None if c.cfg["maxDepth"] >= 0 else k.dfs_preorder(c.p, ids)
        return e or c.weaker("another order than GDS: a DFS preorder"
                             if c.cfg["maxDepth"] < 0 else f"maxDepth order {ids} {ref[0]}")
    depth = c.p.reach(ids[0])
    d = [depth[x] for x in ids]
    if d != sorted(d):
        return f"depths {d}"
    return c.weaker("another order than GDS at equal depth")


MAGE = {
    "neighbors.at_hop": lambda rows: Counter(r[0] for r in rows),
    "neighbors.by_hop": lambda rows: [sorted(r[0]) for r in rows],
    "gds.pathExpand.stream": lambda rows: Counter(tuple(r[0]) for r in rows),
    "gds.pathSubgraphNodes.stream": lambda rows: Counter(r[0] for r in rows),
    "gds.pathSubgraphAll.stream":
        lambda rows: [(sorted(r[0]), sorted(r[1])) for r in rows],
    "algo.all_simple_paths": lambda rows: Counter(tuple(r[0]) for r in rows),
    "cycles.get": lambda rows: Counter(
        tuple(sorted(n for i, n in rows if i == ring)) for ring in {r[0] for r in rows}),
}


def large(c):
    """Whether the rows of a call on a graph too large to load into MAGE are
    those of the definition; None where this does not tell."""
    row = list(c.rows[0].values()) if len(c.rows) == 1 else None
    if c.proc == "algo.all_simple_paths" and all(len(x) <= 1 for x in c.p.out.values()):
        # One edge at most leaves each node: at most one path.
        at, path = c.args[0], [c.args[0]]
        while at != c.args[1] and c.p.out[at]:
            at, edge = c.p.out[at][0]
            path += [edge, at]
        return (row and row[0]) == (path if at == c.args[1] else None)
    if c.proc == "neighbors.by_hop" and c.args[1:] == [[], 1]:
        return bool(row) and sorted(row[0]) == sorted({v for v, _ in c.p.out[c.args[0]]})
    if c.proc == "gds.pathSubgraphAll.stream" and c.cfg["maxHops"] is None \
            and not (c.cfg["labelFilter"] or c.cfg["relationshipFilter"] or c.cfg["minHops"]):
        seen = c.p.reach(c.cfg["startNode"][0])
        return bool(row) and (sorted(row[0]), sorted(row[1])) == (
            sorted(seen), sorted({i for u, v, i in c.p.arcs if u in seen}))
    return None


@entry("MAGE", *MAGE)
def mage(c):
    want = c.mage()
    if want is None:
        got = large(c)
        return c.unchecked("MAGE has no answer") if got is None else \
            c.weaker("the definition's rows (too large for MAGE here)") if got else \
            "not the definition's rows"
    if "error" in want:
        return c.unchecked("MAGE: " + want["error"][:120])
    form = MAGE[c.proc]
    got, want = form([list(r.values()) for r in c.rows]), form(want["rows"])
    if got == want:
        return None
    if c.cfg["orientation"] == "UNDIRECTED" and set(got) == set(want) \
            and "pathSubgraph" not in c.proc:
        return c.weaker("MAGE's paths, once per relationship list (entry note 004, 031)")
    if c.proc == "gds.pathSubgraphNodes.stream" and set(got) == set(want) \
            and any(x[:1] == "<" and x[-1:] == ">" for x in c.cfg["relationshipFilter"]):
        return c.weaker("MAGE's nodes; how often is undefined there (entry note 004, 031)")
    if isinstance(got, Counter):
        return f"more than MAGE {list((got - want).items())[:4]}, " \
               f"less {list((want - got).items())[:4]}"
    return f"{got} instead of {want}"


@entry("definition", "graph_util.ancestors", "graph_util.descendants")
def relatives(c):
    g = c.p.digraph()
    f = nx.ancestors if "ancestors" in c.proc else nx.descendants
    got = c.rows[0]["nodes"]
    want = f(g, c.args[0]) if c.args[0] in g else set()
    return None if sorted(got) == sorted(want) else f"{got} instead of {want}"


@entry("NetworkX", "gds.hasPathConnecting.stream")
def connected(c):
    want = c.cfg["targetNode"] in c.p.reach(c.cfg["sourceNode"])
    return None if [r["connected"] for r in c.rows] == [want] else f"not {want}"


@entry("NetworkX", "gds.dominatorsSimpleFast.stream")
def dominators(c):
    g, s = c.p.digraph(), c.cfg["sourceNode"]
    idom = nx.immediate_dominators(g, s)
    front = nx.dominance_frontiers(g, s)
    got = {r["nodeId"]: (r["immediateDominator"], sorted(r["dominanceFrontier"]))
           for r in c.rows}
    want = {v: (idom.get(v), sorted(front.get(v, ()))) for v in {s, *idom}}
    for v, (d, f) in want.items():
        if v not in got or got[v][1] != f or (v != s and got[v][0] != d):
            return f"node {v}: {got.get(v)} instead of {(d, f)}"
    # An unreachable node has no dominator.
    if any(got[v] != (None, []) for v in got.keys() - want.keys()):
        return "an unreachable node with a dominator"
    return None if got.keys() in (want.keys(), set(c.p.nodes)) else "node sets"


@entry("definition", "gds.randomWalk.stream")
def random_walk(c):
    starts = c.cfg["sourceNodes"] or c.p.nodes
    count = Counter(r["nodeIds"][0] for r in c.rows)
    want = Counter({s: c.cfg["walksPerNode"] for s in set(starts) if c.p.out[s]})
    if count != want:
        return f"walks per node {count} instead of {want}"
    for r in c.rows:
        w = r["nodeIds"]
        if any(v not in {x for x, _ in c.p.out[u]} for u, v in zip(w, w[1:])):
            return f"{w} is no walk"
        if len(w) != c.cfg["walkLength"] and c.p.out[w[-1]]:
            return f"{w} ends early"
    return None


@entry("GDS", "gds.dag.topologicalSort.stream")
def topological(c):
    degree = Counter(v for _, v, _ in c.p.arcs)
    ready = [v for v in c.p.nodes if not degree[v]]
    depth = {v: 0.0 for v in ready}
    while ready:
        u = ready.pop()
        for v, _ in c.p.out[u]:
            depth[v] = max(depth.get(v, 0.0), depth[u] + 1.0)
            degree[v] -= 1
            if not degree[v]:
                ready.append(v)
    done = {v: d for v, d in depth.items() if degree[v] <= 0}
    ids = [r["nodeId"] for r in c.rows]
    if sorted(ids) != sorted(done):
        return f"nodes {ids} instead of {sorted(done)}"
    at = {v: i for i, v in enumerate(ids)}
    if any(at[u] > at[v] for u, v, _ in c.p.arcs if u in at and v in at):
        return "no topological order"
    if c.cfg["computeMaxDistanceFromSource"]:
        e = difference(by(c.rows, "nodeId", "maxDistanceFromSource"), done)
        if e:
            return e
    want = c.gds()
    # GDS fills the places of the nodes it does not sort with node 0.
    ref = by([r for r in want[:len(ids)]], "nodeId", "maxDistanceFromSource")
    return difference(by(c.rows, "nodeId", "maxDistanceFromSource"), ref)


# Shortest paths ----------------------------------------------------------


def path_rows(c, name, targets=None):
    s = c.cfg["sourceNode"]
    return k.tree_paths(c.p, name, c.rows, s, targets)


def costs_of(rows):
    return {r["targetNode"]: r["totalCost"] for r in rows}


@entry("GDS", "gds.allShortestPaths.dijkstra.stream", "gds.allShortestPaths.delta.stream",
       "gds.shortestPath.dijkstra.stream", "gds.shortestPath.astar.stream")
def shortest(c):
    name = c.cfg["relationshipWeightProperty"]
    targets = None
    if "shortestPath." in c.proc:
        targets = set(c.cfg.get("targetNodes") or []) | {c.cfg["targetNode"]} - {None}
    e = next(filter(None, (k.path_error(c.p, name, r) for r in c.rows)), None)
    if e:
        return e
    try:
        got, want = costs_of(c.rows), costs_of(c.gds())
    except Refused as fault:
        # GDS fails with small deltas against large weights.
        crashed(fault)
        return path_rows(c, name, targets) or c.weaker("GDS fails, the exact distances")
    e = difference(got, want)
    if e and "astar" not in c.proc:
        exact = path_rows(c, name, targets)
        return f"{e}; exact: {exact}" if exact else \
            c.weaker(f"the exact distances, GDS not: {e}")
    return e


@entry("NetworkX", "gds.bidirectionalDijkstra.stream")
def pair(c):
    return path_rows(c, c.cfg["relationshipWeightProperty"], {c.cfg["targetNode"]})


@entry("NetworkX", "gds.spfa.stream")
def spfa(c):
    return path_rows(c, c.cfg["relationshipWeightProperty"])


@entry("NetworkX", "gds.unweightedShortestPaths.stream")
def unweighted(c):
    s, t = c.cfg["sourceNode"], c.cfg["targetNode"]
    rows = defaultdict(list)
    for r in c.rows:
        rows[r["sourceNode"]].append(r)
    for u in c.p.nodes if s is None else [s]:
        targets = None if t is None else {t}
        e = k.tree_paths(c.p, None, rows.pop(u, []), u, targets,
                         {v: float(d) for v, d in c.p.reach(u).items()})
        if e:
            return f"from {u}: {e}"
    return f"sources {list(rows)}" if rows else None


@entry("GDS", "gds.bellmanFord.stream")
def bellman_ford(c):
    name = c.cfg["relationshipWeightProperty"]
    try:
        want = c.gds()
    except Refused as fault:
        crashed(fault)
        want = c.rows  # the definitions below decide alone
    neg = [any(r["isNegativeCycle"] for r in x) for x in (c.rows, want)]
    if neg[0] != neg[1]:
        return f"negative cycle {neg[0]}, GDS {neg[1]}"
    exact = c.p.distances(c.cfg["sourceNode"], name)
    if (exact is None) != neg[0]:
        return f"negative cycle {neg[0]}, by definition {exact is None}"
    if neg[0]:
        for r in c.rows:
            if not (r["isNegativeCycle"] and r["totalCost"] < 0
                    and r["nodeIds"][0] == r["nodeIds"][-1]):
                return f"no negative cycle: {r}"
            e = k.path_error(c.p, name, r)
            if e:
                return e
        return None
    return path_rows(c, name) or difference(costs_of(c.rows), costs_of(want))


@entry("NetworkX", "gds.findNegativeCycle.stream")
def negative_cycle(c):
    name = c.cfg["relationshipWeightProperty"]
    exact = c.p.distances(c.cfg["sourceNode"], name)
    if not c.rows:
        return "no row for a negative cycle" if exact is None else None
    if exact is not None:
        return f"{c.rows} without a negative cycle"
    ids = c.rows[0]["nodeIds"]
    ring = ids if ids[0] == ids[-1] and len(ids) > 1 else ids + ids[:1]
    total = 0.0
    for u, v in zip(ring, ring[1:]):
        ws = [c.p.weight(i, name) for x, i in c.p.out[u] if x == v]
        if not ws:
            return f"{ids}: no edge {u}->{v}"
        total += min(ws)
    return None if total < 0 else f"{ids} weighs {total}"


def all_pairs(c, name, keep=lambda d: True):
    want = {}
    for s in c.p.nodes:
        d = c.p.distances(s, name)
        if d is None:
            return None
        want.update({(s, t): x for t, x in d.items() if keep(x)})
    return want


@entry("NetworkX", "gds.johnson.stream", "gds.floydWarshall.stream")
def every_pair(c):
    want = all_pairs(c, c.cfg["relationshipWeightProperty"])
    if want is None:
        return "rows with a negative cycle"
    got = {(r["s"], r["t"]): r["distance"] for r in c.rows}
    # A pair at an infinite distance is one without a path, row or not.
    got, want = ({x: d for x, d in m.items() if d < INF} for m in (got, want))
    return difference(got, want)


@entry("NetworkX", "gds.seidel.stream")
def seidel(c):
    return difference({(r["s"], r["t"]): r["distance"] for r in c.rows},
                      all_pairs(c, None))


@entry("GDS", "gds.allShortestPaths.stream")
def distances(c):
    key = lambda rows: {(r["sourceNodeId"], r["targetNodeId"]): r["distance"] for r in rows}
    return difference(key(c.rows), key(c.gds()))


@entry("NetworkX", "gds.allShortestPathsBetweenNodes.stream")
def all_shortest(c):
    name, s, t = (c.cfg[x] for x in "relationshipWeightProperty sourceNode targetNode".split())
    d, want = c.p.distances(s, name), set()
    for x, q in k.simple_paths(c.p, name, s, t):
        if not close(x, d[t]):
            break
        want.add(q)
    got = [tuple(r["nodeIds"]) for r in c.rows]
    if len(set(got)) != len(got) or set(got) != want:
        return f"{sorted(got)} instead of {sorted(want)}"
    return next(filter(None, (k.path_error(c.p, name, r) for r in c.rows)), None)


@entry("GDS", "gds.shortestPath.yens.stream")
def yens(c):
    """Yen's method as GDS runs it: parallel edges make distinct paths, but
    a spur leaves out the edges of the found paths by their ends."""
    name = c.cfg["relationshipWeightProperty"]
    e = next(filter(None, (k.path_error(c.p, name, r) for r in c.rows)), None)
    if e:
        return e
    got = [r["totalCost"] for r in c.rows]
    try:
        ref = [r["totalCost"] for r in c.gds()]
    except Refused as fault:
        ref = crashed(fault)
    paths = [str(r["path"]) for r in c.rows]
    s, t = c.cfg["sourceNode"], c.cfg["targetNode"]
    exact = [x for x, _ in itertools.islice(k.simple_paths(c.p, name, s, t), min(c.cfg["k"], 10_000))]
    right = len(set(paths)) == len(paths) and same(got, exact)
    if same(got, ref):
        return None if right else c.weaker(f"as GDS, not the exact {exact}: {got}")
    if right:
        return c.weaker(f"the exact costs {got}, GDS {ref}")
    return f"costs {got}, GDS {ref}, exact {exact}"


@entry("definition", "gds.kShortestPath.stream")
def kth(c):
    s, t, n = c.cfg["sourceNode"], c.cfg["targetNode"], c.cfg["k"]
    found = k.walks(c.p, c.cfg["relationshipWeightProperty"], s, n)
    want = {v: xs[n - 1] for v, xs in found.items() if len(xs) == n}
    got = by(c.rows, "nodeId", "cost")
    if t is not None:
        # The search may stop at the target: the other nodes' costs hold.
        want = {v: x for v, x in want.items() if v in got or v == t}
    return difference(got, want)


@entry("GDS", "gds.dag.longestPath.stream")
def longest(c):
    name = c.cfg["relationshipWeightProperty"]
    e = next(filter(None, (k.path_error(c.p, name, r) for r in c.rows)), None)
    if e:
        return e
    got, want = costs_of(c.rows), costs_of(c.gds())
    e = difference(got, want)
    if e and not difference(got, k.longest_paths(c.p, name)):
        return c.weaker(f"GDS differs from the definition: {e}")
    return e


# Centrality --------------------------------------------------------------


@entry("GDS", "gds.degree.stream", "gds.betweenness.stream", "gds.closeness.stream",
       "gds.closeness.harmonic.stream", "gds.eigenvector.stream", "gds.articleRank.stream")
def score(c):
    if (c.cfg.get("samplingSize") or len(c.p.nodes)) < len(c.p.nodes):
        return c.unchecked("betweenness of sampled sources: each program draws its own")
    got = by(c.rows, "nodeId", "score")
    e = difference(got, by(c.gds(), "nodeId", "score"))
    name = c.cfg.get("relationshipWeightProperty")
    if e and "betweenness" in c.proc and INF in c.p.weights(name):
        # GDS walks an edge of infinite weight, lpg none (`centrality.rs`).
        return (difference(got, k.betweenness(c.p, name))
                or c.weaker("betweenness without the infinite edges, by its definition"))
    if e and "eigenvector" in c.proc and c.cfg["scaler"] in ("NONE", None):
        # GDS divides by 0 where the weights of a node add up to 0.
        want = k.eigenvector(c.p, name, c.cfg["sourceNodes"], c.cfg["maxIterations"],
                             c.cfg["tolerance"])
        if not difference(got, want):
            return c.weaker(f"GDS differs from the power iteration: {e}")
    return e


@entry("GDS", "gds.pageRank.stream")
def page_rank(c):
    if c.cfg["semantics"] != "GRAPHALYTICS":
        return score(c)
    n, d = len(c.p.nodes), c.cfg["dampingFactor"]
    if not n:
        return None if not c.rows else "rows"
    rank = {v: 1 / n for v in c.p.nodes}
    for _ in range(c.cfg["maxIterations"]):
        sinks = sum(rank[v] for v in c.p.nodes if not c.p.out[v])
        new = {v: (1 - d) / n + d * sinks / n for v in c.p.nodes}
        for u, v, _ in c.p.arcs:
            new[v] += d * rank[u] / len(c.p.out[u])
        rank = new
    if c.cfg["scaler"] not in ("NONE", {"type": "NONE"}):
        return c.unchecked("a scaler over the GRAPHALYTICS semantics")
    return difference(by(c.rows, "nodeId", "score"), rank)


@entry("GDS", "gds.hits.stream")
def hits(c):
    return difference(by(c.rows, "nodeId", "values"), by(c.gds(), "nodeId", "values"))


@entry("MAGE", "katz_centrality.get")
def katz(c):
    want = c.mage()
    if want is not None and "rows" in want:
        return difference(by(c.rows, "nodeId", "score"), dict(want["rows"]))
    alpha, epsilon = c.args
    a = [[0.0] * len(c.p.nodes) for _ in c.p.nodes]
    at = {v: i for i, v in enumerate(c.p.nodes)}
    for u, v, _ in c.p.arcs:
        a[at[v]][at[u]] += 1.0
    # The sum over every walk length, which MAGE's bounds enclose.
    x, term = [0.0] * len(a), [1.0] * len(a)
    for _ in range(3000):
        term = [alpha * sum(p * q for p, q in zip(row, term)) for row in a]
        x = [p + q for p, q in zip(x, term)]
        if max(term, default=0.0) < 1e-14 or max(x, default=0.0) > 1e12:
            break
    got = by(c.rows, "nodeId", "score")
    if max(x, default=0.0) > 1e12:
        return c.unchecked("alpha at or above the reciprocal of the spectral radius")
    bad = [(v, got[v], x[at[v]]) for v in c.p.nodes
           if abs(got[v] - x[at[v]]) > epsilon * max(1.0, x[at[v]])]
    return f"{bad[:3]}" if bad else None


@entry("GDS", "gds.influenceMaximization.celf.stream")
def celf(c):
    got = by(c.rows, "nodeId", "spread")
    try:
        want = by(c.gds(), "nodeId", "spread")
    except Refused as fault:
        crashed(fault)
        want = None
    if len(got) != (min(c.cfg["seedSetSize"], len(c.p.nodes)) if want is None else len(want)):
        return f"{len(got)} seeds"
    if want is not None and c.cfg["propagationProbability"] == 1.0:
        return difference({0: sum(got.values())}, {0: sum(want.values())})
    # Rule Q: both seed sets under one estimate, 10 000 cascades each.
    draw, runs = random.Random(1), 10_000

    def spread(seeds, runs=runs):
        sizes = []
        for _ in range(runs):
            seen, stack = set(seeds), list(seeds)
            while stack:
                for v, _ in c.p.out[stack.pop()]:
                    if v not in seen and draw.random() < c.cfg["propagationProbability"]:
                        seen.add(v)
                        stack.append(v)
            sizes.append(len(seen))
        return statistics.fmean(sizes), statistics.pstdev(sizes) / math.sqrt(runs)
    if want is None:  # GDS fails: against a greedy choice of 1 000 cascades
        want = []
        while len(want) < len(got):
            want.append(max(set(c.p.nodes) - set(want),
                            key=lambda v: spread([*want, v], 1_000)[0]))
        (a, x), (b, y) = spread(got), spread(want)
        return c.weaker("GDS fails, no less spread than a greedy choice") \
            if a >= b - 3 * math.hypot(x, y) else f"spread {a}, greedy {b}"
    (a, x), (b, y) = spread(got), spread(want)
    return None if a >= b - 3 * math.hypot(x, y) else f"spread {a}, GDS {b}"


# Communities -------------------------------------------------------------


def community(c):
    got = by(c.rows, "nodeId", "communityId")
    return got, (None if got.keys() <= set(c.p.nodes) and
                 (c.cfg.get("minCommunitySize") or got.keys() == set(c.p.nodes))
                 else "not every node once")


@entry("GDS", "gds.louvain.stream", "gds.leiden.stream", "gds.modularityOptimization.stream",
       "gds.labelPropagation.stream")
def communities(c):
    got, e = community(c)
    if e:
        return e
    if c.cfg.get("semantics") == "GRAPHALYTICS":
        return cdlp(c, got)
    own = c.cfg.get("nodeWeightProperty")
    if own and not any(own in x for x in c.p.props.values()):
        # GDS projects no property that no node has; without a weight no label
        # wins, so each node keeps its own.
        return c.weaker("no weight, each node alone") if len(set(got.values())) == len(got) \
            else "a node changed its label without a weight"
    want = by(c.gds(), "nodeId", "communityId")
    if k.same_partition(got, want):
        return None
    if got.keys() != want.keys():
        if c.cfg.get("minCommunitySize") and "labelPropagation" in c.proc:
            return c.unchecked("another partition than GDS's (algorithm-entries.md, Entry "
                               "notes, 063), without its small communities")
        return f"nodes {sorted(got)} instead of {sorted(want)}"
    name = c.cfg["relationshipWeightProperty"]
    q, r = k.modularity(c.p, name, got), k.modularity(c.p, name, want)
    return c.weaker(f"another partition: modularity {q:.4f}, GDS {r:.4f}", q, r)


def cdlp(c, got):
    label = {v: v for v in c.p.nodes}
    if c.cfg["seedProperty"]:
        # A node without the seed starts with a label of its own.
        for v in c.p.nodes:
            s = c.p.props[v].get(c.cfg["seedProperty"])
            if s is None:
                return c.unchecked("CDLP with a node without a seed")
            label[v] = s
    for _ in range(c.cfg["maxIterations"]):
        new = {}
        for v in c.p.nodes:
            votes = Counter(label[u] for u, _ in c.p.out[v])
            best = max(votes.values(), default=0)
            new[v] = min((x for x, n in votes.items() if n == best), default=label[v])
        if new == label:
            break
        label = new
    if c.cfg["consecutiveIds"]:
        return None if k.same_partition(got, label) else "partition"
    return difference(got, label)


@entry("GDS", "gds.sllpa.stream")
def sllpa(c):
    got, want = by(c.rows, "nodeId", "values"), by(c.gds(), "nodeId", "values")
    if got.keys() != want.keys():
        return "node sets"
    if any(not v["communityIds"] for v in got.values()):
        most = c.cfg["minAssociationStrength"]
        if most < 0.5:
            return c.weaker("a node without a community")
    return None if same(got, want) else c.weaker("GDS draws other speakers (no seed)")


@entry("GDS", "gds.maxkcut.stream")
def max_cut(c):
    got, e = community(c)
    if e:
        return e
    if any(not 0 <= x < c.cfg["k"] for x in got.values()):
        return "a community outside 0..k"
    if c.cfg.get("minCommunitySize"):
        return c.unchecked("a cut without its small communities")
    want = by(c.gds(), "nodeId", "communityId")
    name = c.cfg["relationshipWeightProperty"]
    a, b = k.cut(c.p, name, got), k.cut(c.p, name, want)
    if a >= b - 1e-9:
        return None
    return c.weaker(f"cut {a}, GDS {b}", a, b)


@entry("scikit-learn", "cugraph.spectral_clustering.get", "cugraph.balanced_cut_clustering.get")
def spectral(c):
    got, e = community(c)
    if e:
        return e
    if any(not 0 <= x < max(c.args[0], 1) for x in got.values()):
        return "a cluster outside 0..num_clusters"
    clusters = min(c.args[0], len(got))
    if clusters < 2 or len(got) < 3:
        return None
    # scikit-learn's spectral clustering of the same number of clusters, by
    # the normalised cut (spectral) or the ratio cut (balanced cut).
    want = k.spectral(c.p, clusters)
    size = "balanced" in c.proc
    a, b = k.cut_value(c.p, got, size), k.cut_value(c.p, want, size)
    if k.same_partition(got, want) or close(a, b):
        return None
    return c.weaker(f"cut {a:.4f}, scikit-learn {b:.4f}", -a, -b)


@entry("GDS", "gds.kmeans.stream")
def kmeans(c):
    got, e = community(c)
    if e:
        return e
    want = c.gds()
    ref = by(want, "nodeId", "communityId")
    if k.same_partition(got, ref):
        return difference(
            {r["nodeId"]: [r["distanceFromCentroid"], r["silhouette"]] for r in c.rows},
            {r["nodeId"]: [r["distanceFromCentroid"], r["silhouette"]] for r in want}, 1e-6)
    # A result of its own seeds holds when each distance is the one to the
    # nearest mean of the communities; before convergence it need not be.
    name, groups = c.cfg["nodeProperty"], defaultdict(list)
    vector = {v: c.p.props[v][name] for v in got}
    vector = {v: x if isinstance(x, list) else [x] for v, x in vector.items()}
    for v, g in got.items():
        groups[g].append(vector[v])
    mean = {g: [sum(x) / len(x) for x in zip(*xs)] for g, xs in groups.items()}
    fixed = all(close(r["distanceFromCentroid"], math.dist(vector[r["nodeId"]], mean[
        r["communityId"]]), 1e-6) and r["distanceFromCentroid"] <= 1e-9 + min(
            math.dist(vector[r["nodeId"]], m) for m in mean.values()) for r in c.rows)
    a = sum(r["distanceFromCentroid"] for r in c.rows)
    b = sum(r["distanceFromCentroid"] for r in want)
    return c.weaker(f"another partition, {'a' if fixed else 'no'} fixed point of the "
                    f"method: distances {a:.4f}, GDS {b:.4f}", -a, -b)


@entry("scikit-learn", "gds.hdbscan.stream")
def hdbscan(c):
    """GDS's `samples` leaves the point itself out, lpg's and scikit-learn's
    `min_samples` count it, so scikit-learn is the reference."""
    got = by(c.rows, "nodeId", "label")
    if len(got) < 2:
        return None if set(got.values()) <= {-1} else f"{got}"
    want = k.hdbscan([(v, c.p.props[v][c.cfg["nodeProperty"]]) for v in got],
                     c.cfg["minClusterSize"], c.cfg["samples"])
    if k.same_partition(got, want) and all((got[v] == -1) == (want[v] == -1) for v in got):
        return None
    return f"labels {got}, scikit-learn {want}"


@entry("GDS", "gds.modularity.stream", "gds.conductance.stream")
def quality(c):
    a, b = c.columns
    try:
        want = by(c.gds(), a, b)
    except Refused as fault:
        crashed(fault)
        if "conductance" not in c.proc:
            raise
        want = k.conductance(c.p, c.cfg["relationshipWeightProperty"],
                             c.cfg["communityProperty"])
        e = difference(by(c.rows, a, b), want)
        return e or c.weaker("GDS fails, the definition's values")
    if "conductance" in c.proc:
        # GDS starts a community's sums again after an edge without a weight
        # (`setIfAbsent` takes NaN for absent), so its value depends on the
        # order of the edges.
        name, own = c.cfg["relationshipWeightProperty"], c.cfg["communityProperty"]
        no_value = {c.p.props[s].get(own) for s, _, i in c.p.arcs
                    if name and math.isnan(c.p.weight(i, name))}
        got = by(c.rows, a, b)
        if any(x in no_value for x in got):
            return f"a value for communities without one: {got}"
        e = difference(got, {x: v for x, v in want.items() if x not in no_value})
        return e or (c.weaker("without the communities of a missing weight")
                     if no_value & set(want) else None)
    # GDS gives the nodes without a community one of their own; lpg none.
    want.pop(-(1 << 63), None)
    return difference(by(c.rows, a, b), want)


# Components --------------------------------------------------------------


@entry("GDS", "gds.wcc.stream", "gds.scc.stream")
def components(c):
    got = by(c.rows, "nodeId", "componentId")
    try:
        want = by(c.gds(), "nodeId", "componentId")
    except Refused as fault:
        crashed(fault)
        seeded = any(p.get(c.cfg.get("seedProperty")) is not None for p in c.p.props.values())
        if c.cfg.get("threshold") or seeded or "scc" in c.proc:
            raise
        want = k.partition_of(nx.connected_components(c.p.undirected()))
        return c.weaker("GDS fails, NetworkX's components") \
            if k.same_partition(got, want) else f"{got} instead of {want}"
    if not k.same_partition(got, want):
        return f"{got} instead of {want}"
    if c.cfg.get("seedProperty") and not c.cfg["consecutiveIds"]:
        seeds = {c.p.props[v].get(c.cfg["seedProperty"]) for v in c.p.nodes}
        bad = [v for v in got if want[v] in seeds and got[v] != want[v]]
        if bad:
            return f"seeded ids of {bad[:5]}: {got[bad[0]]} instead of {want[bad[0]]}"
    return None


@entry("NetworkX", "gds.connectedComponents.stream")
def connected_components(c):
    want = k.partition_of(nx.connected_components(c.p.undirected()))
    return None if k.same_partition(by(c.rows, "nodeId", "componentId"), want) else "partition"


@entry("NetworkX", "gds.condensation.stream")
def condensation(c):
    g = nx.condensation(c.p.digraph())
    want = {frozenset(g.nodes[x]["members"]):
            {frozenset(g.nodes[y]["members"]) for y in g.successors(x)} for x in g}
    members = {r["componentId"]: frozenset(r["nodeIds"]) for r in c.rows}
    got = {members[r["componentId"]]: {members[y] for y in r["successorComponentIds"]}
           for r in c.rows}
    twice = any(len(set(r["successorComponentIds"])) != len(r["successorComponentIds"])
                for r in c.rows)
    return None if got == want and not twice else f"{got} instead of {want}"


@entry("NetworkX", "biconnected_components.get")
def biconnected(c):
    got = defaultdict(set)
    for r in c.rows:
        got[r["bcc_id"]].add(frozenset((r["s"], r["t"])))
    want = {frozenset(map(frozenset, x))
            for x in nx.biconnected_component_edges(c.p.simple())}
    got = {frozenset(e for e in x if len(e) == 2) for x in got.values()} - {frozenset()}
    return None if got == want else f"{got} instead of {want}"


@entry("GDS", "gds.articulationPoints.stream")
def articulation(c):
    return difference(by(c.rows, "nodeId", "resultingComponents"),
                      by(c.gds(), "nodeId", "resultingComponents"))


@entry("GDS", "gds.bridges.stream")
def bridges(c):
    def key(rows):
        return sorted(tuple(sorted(zip((r["from"], r["to"]), r["remainingSizes"])))
                      for r in rows)
    got = key(c.rows)
    try:
        want = key(c.gds())
        if got == want:
            return None
    except Refused as fault:
        want = crashed(fault)
    g, exact = c.p.undirected(), []
    for u, v in list(nx.bridges(nx.Graph(g))):
        if g.number_of_edges(u, v) == 1:
            h = g.copy()
            h.remove_edge(u, v)
            exact.append(tuple(sorted((x, len(nx.node_connected_component(h, x)))
                                      for x in (u, v))))
    if got == sorted(exact):
        return c.weaker("GDS fails or differs, NetworkX's bridges")
    return f"{got}, GDS {want}, NetworkX {sorted(exact)}"


@entry("GDS", "gds.kcore.stream")
def kcore(c):
    return difference(by(c.rows, "nodeId", "coreValue"), by(c.gds(), "nodeId", "coreValue"))


# Similarity --------------------------------------------------------------


@entry("GDS", "gds.nodeSimilarity.stream", "gds.nodeSimilarity.filtered.stream")
def node_similarity(c):
    n = len(c.p.nodes)
    if n >= 300 and c.cfg["topK"] >= n and c.cfg["topN"] >= n * n \
            and c.cfg["similarityMetric"] == "JACCARD" \
            and not c.cfg["relationshipWeightProperty"] and not c.cfg["useComponents"]:
        # GDS sorts all pairs in more than its 30 s: the definition's.
        near = {u: {v for v, _ in c.p.out[u]} for u in c.p.nodes}
        near = {u: vs for u, vs in near.items()
                if c.cfg["degreeCutoff"] <= len(vs) <= c.cfg["upperDegreeCutoff"]}
        want = {(u, v): x for u, a in near.items() for v, b in near.items()
                if u != v and (x := len(a & b) / len(a | b)) >= c.cfg["similarityCutoff"]}
        got = {(r["node1"], r["node2"]): r["similarity"] for r in c.rows}
        return difference(got, want) or c.weaker("the definition's pairs, all of them")
    want = c.gds()
    def pairs(rows):
        return {(r["node1"], r["node2"]): r["similarity"] for r in rows}
    def lists(rows):
        out = defaultdict(list)
        for r in rows:
            out[r["node1"]].append(r["similarity"])
        return {x: sorted(y) for x, y in out.items()}
    got, ref = pairs(c.rows), pairs(want)
    e = difference(got, ref)
    if e is None:
        return None
    name = c.cfg["relationshipWeightProperty"]
    if name and len({a[:2] for a in c.p.arcs}) < len(c.p.arcs):
        # Which parallel edge gives the weight is GDS's order of loading.
        exact = k.similarities(c.p, name, c.cfg["similarityMetric"])
        if all(same(x, exact.get(p, math.nan)) for p, x in got.items()) \
                and same(sorted(got), sorted(ref)):
            return c.weaker("the weight of the parallel edge of lowest identifier")
    if c.cfg["topN"] or c.cfg["bottomN"]:
        a, b = sorted(got.values()), sorted(ref.values())
        return c.weaker("a tie at topN") if same(a, b) else e
    d = difference(lists(c.rows), lists(want))
    return d if d else c.weaker("a tie at topK")


@entry("GDS", "gds.knn.stream", "gds.knn.filtered.stream")
def knn(c):
    got = {(r["node1"], r["node2"]): r["similarity"] for r in c.rows}
    try:
        want = c.gds()
    except Refused as fault:
        if "is not supported for property" not in str(fault):
            raise
        # GDS compares the values of integer lists only, lpg also of float lists.
        (name, metric), = c.cfg["nodeProperties"].items()
        own = {v: set(p[name]) for v, p in c.p.props.items()}
        for (u, v), x in got.items():
            a, b = own[u], own[v]
            whole = len(a | b) if metric == "JACCARD" else min(len(a), len(b))
            if not close(x, len(a & b) / whole):
                return f"similarity of {u}, {v}: {x}"
        return c.weaker("GDS refuses the metric, the similarities are the definition's")
    ref = {(r["node1"], r["node2"]): r["similarity"] for r in want}
    wrong = [x for x in got.keys() & ref.keys() if not close(got[x], ref[x], 1e-6)]
    if wrong:
        return f"similarity of {wrong[0]}: {got[wrong[0]]} instead of {ref[wrong[0]]}"
    if same(sorted(got.values()), sorted(ref.values()), 1e-6):
        return None
    a, b = sum(got.values()), sum(ref.values())
    return c.weaker(f"similarities sum to {a:.4f}, GDS {b:.4f}", a, b)


# Structure ---------------------------------------------------------------


@entry("GDS", "gds.triangleCount.stream")
def triangle_count(c):
    return difference(by(c.rows, "nodeId", "triangleCount"),
                      by(c.gds(), "nodeId", "triangleCount"))


@entry("GDS", "gds.triangles")
def triangles(c):
    key = lambda rows: Counter(tuple(sorted(r.values())) for r in rows)
    got, want = key(c.rows), key(c.gds())
    if got == want:
        return None
    most = c.cfg["maxDegree"]
    if got == Counter({t: n for t, n in want.items()
                       if all(len(c.p.out[v]) <= most for v in t)}):
        return c.weaker("GDS's triangles without the nodes above maxDegree (entry note 120)")
    return f"{got} instead of {want}"


@entry("GDS", "gds.localClusteringCoefficient.stream")
def clustering(c):
    got = by(c.rows, "nodeId", "localClusteringCoefficient")
    if c.cfg["semantics"] == "GRAPHALYTICS":
        near = defaultdict(set)
        joined = {(u, v) for u, v, _ in c.p.arcs}
        for u, v in joined:
            if u != v:
                near[u].add(v)
                near[v].add(u)
        want = {}
        for v in c.p.nodes:
            d = len(near[v])
            t = sum((a, b) in joined for a in near[v] for b in near[v] if a != b)
            want[v] = t / (d * (d - 1)) if d > 1 else 0.0
        return difference(got, want)
    return difference(got, by(c.gds(), "nodeId", "localClusteringCoefficient"))


@entry("NetworkX", "gds.eccentricity.stream")
def eccentricity(c):
    name = c.cfg["relationshipWeightProperty"]
    want = {}
    for s in c.p.nodes:
        d = c.p.distances(s, name)
        if d is None:
            return "rows with a negative cycle"
        want[s] = max(d.values()) if len(d) == len(c.p.nodes) else INF
    return difference(by(c.rows, "nodeId", "eccentricity"), want)


@entry("definition", "gds.girth.stream")
def girth(c):
    want = k.girth(c.p, c.cfg["orientation"] != "UNDIRECTED")
    return None if [r["girth"] for r in c.rows] == [want] else f"{c.rows} instead of {want}"


@entry("NetworkX", "gds.laplacianMatrix.stream")
def laplacian(c):
    name, at = c.cfg["relationshipWeightProperty"], {v: i for i, v in enumerate(c.p.nodes)}
    want = {v: [0.0] * len(at) for v in at}
    for u, v, i in c.p.arcs:
        if u == v:
            continue  # D - A: a self-loop cancels itself
        w = c.p.weight(i, name)
        want[u][at[u]] += w
        want[u][at[v]] -= w
    return difference(by(c.rows, "nodeId", "values"), want)


@entry("GDS", "gds.spanningTree.stream")
def spanning(c):
    name = c.cfg["relationshipWeightProperty"]
    e, a = k.tree_error(c.p, name, c.rows, c.cfg["sourceNode"])
    if e:
        return e
    want = c.gds()
    if {r["nodeId"] for r in c.rows} != {r["nodeId"] for r in want}:
        return "node sets"
    b = sum(r["weight"] for r in want if r["parentId"] not in (-1, r["nodeId"]))
    if close(a, b):
        return None
    g, sign = nx.Graph(), 1 if c.cfg["objective"].lower() == "minimum" else -1
    for u, v, i in c.p.arcs:
        w = sign * c.p.weight(i, name)
        if u != v and (not g.has_edge(u, v) or w < g[u][v]["weight"]):
            g.add_edge(u, v, weight=w)
    part = [x for x in nx.connected_components(g) if c.cfg["sourceNode"] in x]
    exact = sign * nx.minimum_spanning_tree(g.subgraph(part[0])).size("weight") if part else 0
    return f"weight {a}, GDS {b}, exact {exact}"


@entry("definition", "gds.countSpanningTrees.stream")
def count_trees(c):
    root = c.cfg["rootNode"]
    if root is None:
        root = c.p.nodes[0] if c.p.nodes else None
    want = k.spanning_trees(c.p, root)
    return None if [r["count"] for r in c.rows] == [want] else f"{c.rows} instead of {want}"


@entry("GDS", "gds.steinerTree.stream")
def steiner(c):
    name, s = c.cfg["relationshipWeightProperty"], c.cfg["sourceNode"]
    e, a = k.tree_error(c.p, name, c.rows, s)
    if e:
        return e
    targets = set(c.cfg["targetNodes"])
    if (targets & c.p.reach(s).keys()) - {r["nodeId"] for r in c.rows} - {s}:
        return "a reachable target without a path"
    try:
        want = c.gds()
    except Refused as fault:
        crashed(fault)
        return c.weaker("GDS fails; a tree that reaches every reachable target")
    b = sum(r["weight"] for r in want if r["parentId"] not in (-1, r["nodeId"]))
    return None if close(a, b) else c.weaker(f"weight {a}, GDS {b}", -a, -b)


@entry("GDS", "gds.prizeSteinerTree.stream")
def prize(c):
    name = c.cfg["relationshipWeightProperty"]

    def value(rows):
        nodes = {r["nodeId"] for r in rows}
        nodes |= {r["parentId"] for r in rows if r["parentId"] in c.p.labels}
        edges = [r for r in rows if r["parentId"] not in (-1, r["nodeId"])]
        g = nx.Graph([(r["nodeId"], r["parentId"]) for r in edges])
        ok = not nodes or (len(edges) == len(nodes) - 1
                           and (len(nodes) == 1 or nx.is_connected(g)))
        for r in edges:
            ws = [c.p.weight(i, name) for x, i in c.p.out[r["parentId"]] if x == r["nodeId"]]
            ok = ok and any(close(w, r["weight"]) for w in ws)
        prizes = [c.p.props[v].get(c.cfg["prizeProperty"]) for v in nodes]
        prizes = sum(max(0.0, x) for x in prizes if isinstance(x, (int, float)))
        return ok, prizes - sum(r["weight"] for r in edges), nodes
    ok, a, nodes = value(c.rows)
    if not ok:
        return f"no tree: {c.rows}"
    try:
        _, b, ref = value(c.gds())
    except Refused as fault:
        crashed(fault)
        return c.weaker(f"GDS fails; a tree of net worth {a}")
    if nodes == ref and close(a, b):
        return None
    return c.weaker(f"net worth {a}, GDS {b}", a, b)


# Flow, matching, colouring ----------------------------------------------


@entry("GDS", "gds.maxFlow.stream", "gds.maxFlow.minCost.stream")
def flow(c):
    name = c.cfg["capacityProperty"]
    s, t = set(c.cfg["sourceNodes"]), set(c.cfg["targetNodes"])
    if name is None:
        return f"rows without a capacity: {c.rows}" if c.rows else None
    e, a = k.flow_error(c.p, name, s, t, c.rows)
    if e:
        return e
    exact = k.max_flow(c.p, name, s - t, t - s)
    try:
        want = c.gds()
    except Refused as fault:
        # GDS fails inside its own flow code on some graphs, and refuses
        # negative costs (entry note 155, 157).
        if "Negative costs" not in str(fault):
            crashed(fault)
        if not close(a, exact, 1e-6):
            return f"flow {a}, exact {exact}"
        if c.cfg.get("costProperty"):
            cost, cycle = k.flow_cost(c.p, name, c.cfg["costProperty"], c.rows)
            if cycle:
                return f"cost {cost}: the residual graph has a negative cycle"
        return c.weaker("GDS fails or refuses, NetworkX's value at least cost")
    e, b = k.flow_error(c.p, name, s, t, [r for r in want if r["flow"] > 0])
    if not (close(a, b, 1e-6) and close(a, exact, 1e-6)):
        return f"flow {a}, GDS {b} ({e}), exact {exact}"
    cost = c.cfg.get("costProperty")
    if cost:
        a, cycle = k.flow_cost(c.p, name, cost, c.rows)
        b, _ = k.flow_cost(c.p, name, cost, want)
        if cycle:
            return f"cost {a}, GDS {b}: the residual graph has a negative cycle"
        if not close(a, b, 1e-6):
            return c.weaker(f"cost {a}, GDS {b}: no negative residual cycle, so optimal", a, b)
    return None


@entry("NetworkX", "gds.maximumMatching.stream")
def matching(c):
    g = c.p.simple()
    m = {frozenset((r["node1"], r["node2"])) for r in c.rows}
    if len(m) != len(c.rows) or not nx.is_matching(g, {tuple(e) for e in m}):
        return f"no matching: {c.rows}"
    if c.cfg["greedy"]:
        ok = nx.is_maximal_matching(g, {tuple(e) for e in m})
        return None if ok else "not maximal"
    want = len(nx.max_weight_matching(g, maxcardinality=True))
    return None if len(m) == want else f"{len(m)} pairs instead of {want}"


@entry("NetworkX", "bipartite_matching.max")
def bipartite_matching(c):
    g, loops = c.p.simple(), any(e[1] == e[2] for e in c.p.edges)
    got = c.rows[0]["size"]
    if loops or not nx.is_bipartite(g):
        return None if got == 0 else f"{got} on a graph that is not bipartite"
    want = len(nx.max_weight_matching(g, maxcardinality=True))
    return None if got == want else f"{got} instead of {want}"


@entry("NetworkX", "gds.maximalCliques.stream")
def cliques(c):
    want = Counter(frozenset(x) for x in nx.find_cliques(c.p.simple()))
    got = Counter(frozenset(r["nodeIds"]) for r in c.rows)
    return None if got == want else f"{got} instead of {want}"


@entry("GDS", "gds.cliqueCounting.stream")
def clique_counts(c):
    got = by(c.rows, "nodeId", "counts")
    try:
        return difference(got, by(c.gds(), "nodeId", "counts"))
    except Refused as fault:
        # GDS fails on a graph with a node whose edges are all self-loops.
        crashed(fault)
    counts = {v: Counter() for v in c.p.nodes}
    for q in nx.enumerate_all_cliques(c.p.simple()):
        for v in q:
            counts[v][len(q)] += 1
    want = {v: [n[x] for x in range(3, max(n, default=0) + 1)] for v, n in counts.items()}
    return difference(got, want) or c.weaker("GDS fails, NetworkX's cliques")


@entry("NetworkX", "graph_coloring.color_graph", "gds.dsaturColoring.stream")
def coloring(c):
    got = by(c.rows, "nodeId", "color")
    e = k.coloring_error(c.p, got)
    if e:
        return e
    strategy = "DSATUR"
    if c.args:
        strategy = (c.args[0] or {}).get("strategy", "largest_first")
    if strategy == "random_sequential":
        return None
    want = nx.greedy_color(c.p.simple(), strategy=strategy)
    a, b = len(set(got.values())), len(set(want.values()))
    return None if a == b else c.weaker(f"{a} colours, NetworkX {b} ({strategy})", -a, -b)


@entry("GDS", "gds.k1coloring.stream")
def k1(c):
    got = by(c.rows, "nodeId", "color")
    if c.cfg.get("minCommunitySize"):
        return c.unchecked("a colouring without its small colours")
    e = k.coloring_error(c.p, got)
    if e:
        return e
    want = by(c.gds(), "nodeId", "color")
    a, b = len(set(got.values())), len(set(want.values()))
    if a <= b:
        return None
    if a == b + 1:
        return c.weaker(f"{a} colours, GDS {b}", -a, -b)
    return f"{a} colours, GDS {b}: against the rule of entry 176"


@entry("definition", "gds.greedyFeedbackArcSet.stream")
def feedback(c):
    # Under UNDIRECTED a relationship is two arcs.
    left = Counter(c.p.arcs)
    left.subtract((r["sourceNode"], r["targetNode"], r["relationshipId"]) for r in c.rows)
    if min(left.values(), default=0) < 0:
        return "no such arc, or one twice"
    g = nx.DiGraph((u, v) for (u, v, _), n in left.items() if n)
    return None if nx.is_directed_acyclic_graph(g) else "a cycle remains"


@entry("definition", "set_cover.greedy")
def cover(c):
    sets = defaultdict(set)
    for e, s in zip(*c.args):
        sets[s].add(e)
    all_, got = set(c.args[0]), [r["node"] for r in c.rows]
    if len(set(got)) != len(got) or set().union(*(sets[s] for s in got)) != all_:
        return f"no cover: {got}"
    left, n = set(all_), 0
    while left:
        left -= max(sets.values(), key=lambda s: len(s & left))
        n += 1
    best = next(m for m in range(len(sets) + 1) if any(
        set().union(*x) == all_ for x in itertools.combinations(sets.values(), m))) \
        if len(sets) <= 16 else 0
    return None if best <= len(got) <= max(n, best) else c.weaker(
        f"{len(got)} sets, a greedy run {n}, best {best}")


@entry("NetworkX", "gds.elementaryCircuits.stream")
def circuits(c):
    def turn(x):
        x = x[:-1] if len(x) > 1 and x[0] == x[-1] else x
        i = x.index(min(x))
        return tuple(x[i:] + x[:i])
    got = Counter(turn(r["nodeIds"]) for r in c.rows)
    g = c.p.digraph()
    want = Counter(turn(list(x)) for x in nx.simple_cycles(g))
    return None if got == want else f"{got} instead of {want}"


def points(c, nodes):
    return [(c.p.props[v]["lat"], c.p.props[v]["lng"]) for v in nodes]


@entry("definition", "tsp.solve")
def tsp(c):
    a, b = c.rows[0]["sources"], c.rows[0]["destinations"]
    want = c.args[0]
    step = dict(zip(a, b))
    order, v = [], a[0]
    while v not in order:
        order.append(v)
        v = step[v]
    if len(a) != len(b) or sorted(order) != sorted(want):
        return f"no tour: {a} {b}"
    xy = points(c, want)
    costs = [[k.haversine(p, q) for q in xy] for p in xy]
    got = k.tour(costs, [want.index(v) for v in order])
    if len(want) > 9:
        return c.unchecked("a tour of more than 9 points: valid, bound not checked")
    best = k.permutations_best(costs)
    method = c.args[1] if len(c.args) > 1 else "1.5_approx"
    bound = {"1.5_approx": 1.5, "2_approx": 2.0}.get(method, INF)
    return None if got <= bound * best * (1 + 1e-9) else f"{got} over {bound} x {best}"


@entry("definition", "vrp.route")
def vrp(c):
    depot, nodes = c.args[0], set(c.p.nodes)
    after = {r["from"]: r["to"] for r in c.rows if r["from"] != depot}
    visited = []
    for r in c.rows:
        if r["from"] == depot:
            v = r["to"]
            while v != depot:
                visited.append(v)
                if len(visited) > len(nodes):
                    return "a route without an end"
                v = after[v]
    return None if sorted(visited) == sorted(nodes - {depot}) else f"visits {visited}"


@entry("NetworkX", "gds.isIsomorphic.stream", "gds.isIsomorphicSubgraph.stream")
def isomorphic(c):
    undirected = c.cfg["orientation"] == "UNDIRECTED"

    def counted(p):
        g = nx.Graph() if undirected else nx.DiGraph()
        g.add_nodes_from(p.nodes)
        n = Counter()
        for _, s, t, _, _ in p.edges:
            n[tuple(sorted((s, t))) if undirected else (s, t)] += 1
        for (s, t), x in n.items():
            g.add_edge(s, t, n=x)
        return g
    a = counted(c.p)
    b = counted(c.project(c.cfg["otherNodeLabels"], c.cfg["otherRelationshipTypes"],
                          c.cfg["orientation"]))
    cls = nx.isomorphism.GraphMatcher if undirected else nx.isomorphism.DiGraphMatcher
    m = cls(a, b, edge_match=lambda x, y: x["n"] == y["n"])
    # Of two isomorphic graphs each is a subgraph of the other; the search for
    # a proper subgraph can take minutes.
    want = m.is_isomorphic() or ("Subgraph" in c.proc and m.subgraph_is_isomorphic())
    return None if [r["isomorphic"] for r in c.rows] == [want] else f"not {want}"


@entry("NetworkX", "gds.isBipartiteUndirected.stream")
def bipartite(c):
    g = nx.Graph(c.p.undirected())
    want = nx.is_bipartite(g)
    if not want:
        return "rows for a graph that is not bipartite" if c.rows else None
    side = by(c.rows, "nodeId", "side")
    if side.keys() != set(c.p.nodes) or not set(side.values()) <= {0, 1}:
        return f"sides {side}"
    return k.coloring_error(c.p, side)


@entry("NetworkX", "gds.isTournament.stream")
def tournament(c):
    n = Counter((u, v) for u, v, _ in c.p.arcs)
    ok = all(u != v for u, v in n) and all(
        n[u, v] + n[v, u] == 1 for u, v in itertools.combinations(c.p.nodes, 2))
    want = (ok, ok and nx.is_directed_acyclic_graph(c.p.digraph()))
    got = (c.rows[0]["tournament"], c.rows[0]["transitive"])
    return None if got == want else f"{got} instead of {want}"


@entry("NetworkX", "gds.isDegreeSequenceGraphlike.stream")
def graphical(c):
    want = nx.is_graphical(c.cfg["degreeSequence"])
    return None if c.rows[0]["graphlike"] == want else f"not {want}"


@entry("NetworkX", "gds.transitiveClosure.stream")
def closure(c):
    want = Counter(list(nx.transitive_closure_dag(c.p.digraph()).edges))
    got = Counter((r["sourceNode"], r["targetNode"]) for r in c.rows)
    return None if got == want else f"{got} instead of {want}"


@entry("NetworkX", "gds.transitiveReduction.stream")
def reduction(c):
    want = Counter(list(nx.transitive_reduction(c.p.digraph()).edges))
    got = Counter((r["sourceNode"], r["targetNode"]) for r in c.rows)
    if any((r["sourceNode"], r["targetNode"], r["relationshipId"]) not in set(c.p.arcs)
           for r in c.rows):
        return "an arc that does not exist"
    return None if got == want else f"{got} instead of {want}"
