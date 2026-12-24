"""Independent checks of lpg's algorithm rows (rmp #470).

The projection of a run is built here from the stored graph and the
configuration, and every definition is computed from it with NetworkX or by
the direct text of the definition: nothing here comes from lpg's code. A
check returns None when the rows hold, or a text that says what is wrong.
"""
import heapq
import itertools
import math
from collections import Counter, defaultdict, deque
from fractions import Fraction

import networkx as nx
import numpy as np
from sklearn.cluster import HDBSCAN, SpectralClustering

from gds import number

INF = math.inf
TOL = 1e-9


def close(a, b, t=TOL):
    if a is None or b is None:
        return a is b
    if a == b or (math.isnan(a) and math.isnan(b)):
        return True
    return abs(a - b) <= t * max(1.0, abs(b))


class Projection:
    """The nodes and arcs a run sees: `arcs` holds (source, target, edge)."""

    def __init__(self, graph, labels, types, orientation):
        self.labels = {
            i: set(ls) for i, ls, _ in graph["nodes"]
            if labels == ["*"] or set(ls) & set(labels)
        }
        self.nodes = sorted(self.labels)
        self.props = {i: {k: number(v) for k, v in ps.items()}
                      for i, _, ps in graph["nodes"] if i in self.labels}
        self.edges = [
            (i, s, t, y, {k: number(v) for k, v in ps.items()})
            for i, s, t, y, ps in graph["edges"]
            if s in self.labels and t in self.labels
            and (types == ["*"] or y in types)
        ]
        self.edge = {e[0]: e for e in self.edges}
        self.orientation = orientation
        self.arcs = []
        for i, s, t, _, _ in self.edges:
            if orientation != "REVERSE":
                self.arcs.append((s, t, i))
            if orientation != "NATURAL":
                self.arcs.append((t, s, i))
        self.out = defaultdict(list)
        for s, t, i in self.arcs:
            self.out[s].append((t, i))

    def weight(self, i, name, default=math.nan):
        """Edge `i`'s property as a number, `default` when it has none."""
        if name is None:
            return 1.0
        v = self.edge[i][4].get(name)
        return float(v) if isinstance(v, (int, float)) else default

    def weights(self, name):
        return [self.weight(e[0], name) for e in self.edges]

    def reach(self, s):
        seen, queue = {s: 0}, deque([s])
        while queue:
            u = queue.popleft()
            for v, _ in self.out[u]:
                if v not in seen:
                    seen[v] = seen[u] + 1
                    queue.append(v)
        return seen

    def distances(self, s, name):
        """Bellman-Ford distances, or None when a negative cycle is
        reachable."""
        d = {s: 0.0}
        for _ in range(len(self.nodes) + 1):
            changed = False
            for u, v, i in self.arcs:
                if u in d:
                    x = d[u] + self.weight(i, name)
                    if x < d.get(v, INF) - 1e-12 * max(1.0, abs(x)):
                        d[v], changed = x, True
            if not changed:
                return d
        return None

    def digraph(self, multi=False):
        g = nx.MultiDiGraph() if multi else nx.DiGraph()
        g.add_nodes_from(self.nodes)
        g.add_edges_from((s, t) for s, t, _ in self.arcs)
        return g

    def simple(self):
        """The undirected simple graph, without self-loops."""
        g = nx.Graph()
        g.add_nodes_from(self.nodes)
        g.add_edges_from((s, t) for s, t, _ in self.arcs if s != t)
        return g

    def undirected(self):
        g = nx.MultiGraph()
        g.add_nodes_from(self.nodes)
        for i, s, t, _, _ in self.edges:
            g.add_edge(s, t, key=i)
        return g


# Paths ------------------------------------------------------------------


def path_error(p, name, r):
    """Whether row `r` is a path of the projection with its costs."""
    ids, costs = r["nodeIds"], r["costs"]
    if ids[0] != r["sourceNode"] or ids[-1] != r["targetNode"]:
        return f"ends of {r}"
    if len(ids) != len(costs) or costs[0] != 0.0 or not close(costs[-1], r["totalCost"]):
        return f"costs of {r}"
    for a, b, x, y in zip(ids, ids[1:], costs, costs[1:]):
        ws = [p.weight(i, name) for v, i in p.out[a] if v == b]
        if not any(close(x + w, y) for w in ws):
            return f"step {a}->{b} of {r}: {ws}"
    return None


def tree_paths(p, name, rows, s, targets=None, distance=None):
    """One shortest path to each reached node (or to `targets`)."""
    d = distance if distance is not None else p.distances(s, name)
    if d is None:
        return "a negative cycle and rows"
    want = {t: x for t, x in d.items() if targets is None or t in targets}
    got = {r["targetNode"]: r["totalCost"] for r in rows}
    if len(got) != len(rows) or got.keys() != want.keys():
        return f"targets {sorted(got)} instead of {sorted(want)}"
    for t, x in want.items():
        if not close(got[t], x):
            return f"cost to {t}: {got[t]} instead of {x}"
    return next(filter(None, (path_error(p, name, r) for r in rows)), None)


def walks(p, name, s, k):
    """The k least costs of walks from `s` to every node (k visits each)."""
    found, heap = defaultdict(list), [(0.0, s)]
    while heap:
        x, u = heapq.heappop(heap)
        if len(found[u]) == k:
            continue
        found[u].append(x)
        for v, i in p.out[u]:
            heapq.heappush(heap, (x + p.weight(i, name), v))
    return found


def simple_paths(p, name, s, t):
    """The simple paths from `s` to `t` as (cost, nodes), the cheapest
    first; parallel arcs make distinct paths. A best-first search under the
    exact distances to `t`, so a caller may stop at any path. Of equal bounds
    the longest prefix goes first: the shortest would hold every prefix of
    equal cost, 2^30 and more on a ladder of 60 layers."""
    into, left, near = defaultdict(list), {t: 0.0}, [(0.0, t)]
    for u, v, i in p.arcs:
        into[v].append((u, p.weight(i, name)))
    # Label-correcting, so that negative weights are right too.
    while near:
        x, v = heapq.heappop(near)
        if x > left[v]:
            continue
        for u, w in into[v]:
            if w + x < left.get(u, INF):
                left[u] = w + x
                heapq.heappush(near, (w + x, u))
    if s not in left:
        return
    heap = [(left[s], 0.0, (s,))]
    while heap:
        _, x, path = heapq.heappop(heap)
        x = -x
        if path[-1] == t:
            yield x, path
            continue
        for v, i in p.out[path[-1]]:
            if v in left and v not in path and p.weight(i, name) < INF:
                y = x + p.weight(i, name)
                heapq.heappush(heap, (y + left[v], -y, (*path, v)))


def eigenvector(p, name, sources, updates, tolerance):
    """The power iteration of entry 040 (`src/algo/pagerank.rs`): the
    updates GDS makes, but a node without positive outgoing weight sends
    nothing."""
    starts = set(sources or p.nodes)
    sent = {v: 1 / len(starts) if v in starts else 0.0 for v in p.nodes}
    share = {v: sum(max(0.0, p.weight(i, name)) for _, i in p.out[v]) if name else 1.0
             for v in p.nodes}

    def unit(x):
        norm = math.sqrt(sum(a * a for a in x.values()))
        return {v: 0.0 if norm < 1e-15 else a / norm for v, a in x.items()}
    rank = unit(sent)
    for _ in range(1, updates):
        new = dict(rank)
        for u, v, i in p.arcs:
            if share[u] > 0:
                new[v] += sent[u] / share[u] * p.weight(i, name)
        old, sent, rank = rank, new, unit(new)
        if all(abs(rank[v] - old[v]) <= tolerance for v in rank):
            break
    return rank


def betweenness(p, name):
    """Brandes's betweenness over the edges of finite, positive weight,
    parallel ones as distinct paths, in exact arithmetic."""
    arcs = [(u, v, Fraction(p.weight(i, name))) for u, v, i in p.arcs
            if p.weight(i, name) < INF]
    score = dict.fromkeys(p.nodes, Fraction(0))
    for s in p.nodes:
        dist = {s: Fraction(0)}
        for _ in p.nodes:
            for u, v, w in arcs:
                if u in dist and (v not in dist or dist[u] + w < dist[v]):
                    dist[v] = dist[u] + w
        order = sorted(dist, key=dist.get)
        paths, share = Counter({s: 1}), Counter()
        tight = defaultdict(list)
        for u, v, w in arcs:
            if u in dist and dist[u] + w == dist[v]:
                tight[v].append(u)
        for v in order:
            for u in tight[v]:
                paths[v] += paths[u]
        for v in reversed(order):
            for u in tight[v]:
                share[u] += Fraction(paths[u], paths[v]) * (1 + share[v])
            if v != s:
                score[v] += share[v]
    half = 2 if p.orientation == "UNDIRECTED" else 1
    return {v: float(x / half) for v, x in score.items()}


def similarities(p, name, metric):
    """Node similarity by its definition: each node's distinct neighbours
    but itself, each with the weight of its edge of lowest identifier."""
    vectors = {v: {} for v in p.nodes}
    for u, v, i in sorted(p.arcs, key=lambda a: a[2]):
        if u != v:
            vectors[u].setdefault(v, p.weight(i, name))
    out = {}
    for u, a in vectors.items():
        for v, b in vectors.items():
            both = a.keys() & b.keys()
            if u == v or not both:
                continue
            if metric == "COSINE":
                x = sum(a[k] * b[k] for k in both)
                y = math.sqrt(sum(w * w for w in a.values()) * sum(w * w for w in b.values()))
            else:
                x = sum(min(a[k], b[k]) for k in both)
                y = (min(sum(a.values()), sum(b.values())) if metric == "OVERLAP" else
                     sum(max(a.get(k, 0.0), b.get(k, 0.0)) for k in a.keys() | b.keys()))
            out[u, v] = x / y if y else math.nan
    return out


def dfs_preorder(p, ids):
    """Whether `ids` is a depth-first preorder of the projection."""
    if len(set(ids)) != len(ids):
        return "a node twice"
    stack, seen = [ids[0]], {ids[0]}
    for v in ids[1:]:
        while stack and all(x in seen for x, _ in p.out[stack[-1]]):
            stack.pop()
        if not stack or v not in {x for x, _ in p.out[stack[-1]]}:
            return f"{v} does not follow {stack[-1:]}"
        seen.add(v)
        stack.append(v)
    return None


# Partitions and communities ---------------------------------------------


def same_partition(a, b):
    """Whether two maps of nodes to identifiers are one partition."""
    if a.keys() != b.keys():
        return False
    f, g = {}, {}
    return all(f.setdefault(a[n], b[n]) == b[n] and g.setdefault(b[n], a[n]) == a[n]
               for n in a)


def partition_of(components):
    return {v: k for k, c in enumerate(components) for v in c}


def modularity(p, name, community):
    """Newman's modularity of the projection's arcs."""
    total, inside, out, into = 0.0, 0.0, Counter(), Counter()
    for u, v, i in p.arcs:
        w = p.weight(i, name)
        total += w
        out[community[u]] += w
        into[community[v]] += w
        if community[u] == community[v]:
            inside += w
    if not 0 < total < INF:
        return math.nan
    return inside / total - sum(out[c] / total * (into[c] / total) for c in out)


def conductance(p, name, key):
    """Per community of at least 0: the weight of the arcs that leave it over
    that of all arcs of its nodes; none where this is no number."""
    own = {v: x for v, ps in p.props.items() if isinstance(x := ps.get(key), int) and x >= 0}
    leaving, inside = Counter(), Counter()
    for u, v, i in p.arcs:
        if u in own:
            (inside if own.get(v) == own[u] else leaving)[own[u]] += p.weight(i, name)
    out = {}
    for x in leaving.keys() | inside.keys():
        whole = leaving[x] + inside[x]
        if whole and leaving[x] / whole == leaving[x] / whole:
            out[x] = leaving[x] / whole
    return out


def cut(p, name, side):
    return sum(p.weight(i, name) for u, v, i in p.arcs if side[u] != side[v])


def undirected_weights(p):
    """The symmetric matrix of the edges, parallel ones added up."""
    at = {v: i for i, v in enumerate(p.nodes)}
    a = np.zeros((len(at), len(at)))
    for _, s, t, _, _ in p.edges:
        if s != t:
            a[at[s], at[t]] += 1
            a[at[t], at[s]] += 1
    return a


def spectral(p, clusters):
    labels = SpectralClustering(clusters, affinity="precomputed", random_state=0,
                                n_init=10).fit(undirected_weights(p)).labels_
    return dict(zip(p.nodes, labels.tolist()))


def cut_value(p, label, by_size):
    """The sum over the clusters of the edges that leave each, over its
    number of nodes (`by_size`) or its degree."""
    a = undirected_weights(p)
    x = np.array([label[v] for v in p.nodes])
    total = 0.0
    for c in set(label.values()):
        inside = x == c
        leaving = a[inside][:, ~inside].sum()
        total += leaving / (inside.sum() if by_size else max(a[inside].sum(), 1e-300))
    return float(total)


def hdbscan(points, smallest, samples):
    x = np.array([v for _, v in points], float)
    labels = HDBSCAN(min_cluster_size=smallest, min_samples=samples, algorithm="brute",
                     copy=True).fit(x).labels_
    return dict(zip((v for v, _ in points), labels.tolist()))


# Flows -------------------------------------------------------------------


def longest_paths(p, name):
    """The cost of the longest path to each node, in topological order, keyed
    as `costs_of` keys a path's row. A node on a cycle has the paths that
    reach it from outside, and those behind it have none, as in GDS."""
    left = Counter(v for _, v, _ in p.arcs)
    best, queue = {}, deque(v for v in p.nodes if not left[v])
    came = defaultdict(lambda: (-math.inf, None))
    while queue:
        u = queue.popleft()
        d, s = came[u] if u in came else (0.0, u)
        best[u] = (d, s)
        for v, i in p.out[u]:
            came[v] = max(came[v], (d + p.weight(i, name), s), key=lambda x: x[0])
            left[v] -= 1
            if not left[v]:
                queue.append(v)
    return {v: d for v, (d, _) in {**came, **best}.items()}


def flow_error(p, capacity, sources, sinks, rows):
    """Conservation and capacities of `rows`; returns (error, value)."""
    cap, balance = Counter(), Counter()
    for u, v, i in p.arcs:
        w = p.weight(i, capacity)
        cap[u, v] += max(0.0, w) if w == w else 0.0
    seen = Counter()
    for r in rows:
        u, v, f = r["source"], r["target"], r["flow"]
        if not f > 0:
            return f"flow {r}", None
        seen[u, v] += f
        balance[u] -= f
        balance[v] += f
    for (u, v), f in seen.items():
        if f > cap[u, v] * (1 + TOL) + TOL:
            return f"{f} over capacity {cap[u, v]} on {u}->{v}", None
    for n, x in balance.items():
        if n not in sources and n not in sinks and abs(x) > 1e-6:
            return f"node {n} keeps {x}", None
    return None, sum(x for n, x in balance.items() if n in sinks and n not in sources)


def flow_cost(p, capacity, cost, rows):
    """The cost of `rows`, and whether its residual graph has a cycle of
    negative cost: a flow has the least cost of its value exactly when it
    has none (Klein 1967). A row's flow takes the cheapest parallel edges."""
    arcs, total, residual = defaultdict(list), 0.0, []
    for u, v, i in p.arcs:
        if u != v:
            arcs[u, v].append((p.weight(i, cost), p.weight(i, capacity)))
    flow = Counter()
    for r in rows:
        flow[r["source"], r["target"]] += r["flow"]
    for (u, v), edges in arcs.items():
        left = flow[u, v]
        for w, cap in sorted(edges):
            f = min(left, cap)
            left -= f
            total += w * f
            if cap - f > 1e-9 * max(1.0, cap):
                residual.append((u, v, w))
            if f > 1e-9 * max(1.0, cap):
                residual.append((v, u, -w))
    slack = 1e-9 * max([abs(w) for _, _, w in residual], default=0.0)
    d = Counter()
    for _ in range(len(p.nodes) + 1):
        moved = False
        for u, v, w in residual:
            if d[u] + w < d[v] - slack:
                d[v], moved = d[u] + w, True
        if not moved:
            return total, False
    return total, True


def max_flow(p, capacity, sources, sinks):
    """The value of a maximum flow (NetworkX)."""
    g = nx.DiGraph()
    g.add_nodes_from(["s", "t"])
    for u, v, i in p.arcs:
        w = p.weight(i, capacity)
        if w > 0 and u != v:
            old = g[u][v]["capacity"] if g.has_edge(u, v) else 0.0
            g.add_edge(u, v, capacity=old + w)
    for s in sources:
        g.add_edge("s", s)
    for t in sinks:
        g.add_edge(t, "t")
    try:
        return nx.maximum_flow_value(g, "s", "t")
    except nx.NetworkXUnbounded:
        return INF


# Trees -------------------------------------------------------------------


def tree_error(p, name, rows, root):
    """Whether `rows` (nodeId, parentId, weight) is a tree of the
    projection under `root`; returns (error, weight)."""
    parent = {r["nodeId"]: r["parentId"] for r in rows}
    if len(parent) != len(rows):
        return "a node twice", None
    total = 0.0
    for r in rows:
        v, u = r["nodeId"], r["parentId"]
        if v == root and u in (root, -1):
            continue
        ws = [p.weight(i, name) for x, i in p.out[u] if x == v]
        if not any(close(w, r["weight"]) for w in ws):
            return f"edge of {r}: {ws}", None
        total += r["weight"]
        seen = {v}
        while v != root:
            v = parent.get(v)
            if v is None or v in seen:
                return f"{r} does not lead to the root", None
            seen.add(v)
    return None, total


def spanning_trees(p, root):
    """The number of spanning trees whose arcs lead to `root` (ALG-151), by
    the determinant of the reduced Laplacian over the rationals."""
    nodes = [v for v in p.nodes if v != root]
    if not p.nodes:
        return None
    at = {v: k for k, v in enumerate(nodes)}
    m = [[Fraction(0)] * len(nodes) for _ in nodes]
    for u, v, _ in p.arcs:
        if u != v and u in at:
            m[at[u]][at[u]] += 1
            if v in at:
                m[at[u]][at[v]] -= 1
    det = Fraction(1)
    for c in range(len(m)):
        pivot = next((r for r in range(c, len(m)) if m[r][c]), None)
        if pivot is None:
            return 0
        if pivot != c:
            m[c], m[pivot] = m[pivot], m[c]
            det = -det
        det *= m[c][c]
        for r in range(c + 1, len(m)):
            f = m[r][c] / m[c][c]
            if f:
                m[r] = [a - f * b for a, b in zip(m[r], m[c])]
    return int(det)


def tour(costs, order):
    return sum(costs[a][b] for a, b in zip(order, order[1:] + order[:1]))


def haversine(a, b):
    """Great-circle distance; the callers compare ratios only."""
    la, lo, lb, lp = map(math.radians, (*a, *b))
    h = (math.sin((lb - la) / 2) ** 2
         + math.cos(la) * math.cos(lb) * math.sin((lp - lo) / 2) ** 2)
    return 2 * 6371000.0 * math.asin(math.sqrt(h))


def coloring_error(p, color):
    if color.keys() != set(p.nodes):
        return "nodes without a colour"
    bad = [(u, v) for u, v, _ in p.arcs if u != v and color[u] == color[v]]
    return f"adjacent nodes of one colour: {bad[:3]}" if bad else None


def girth(p, directed):
    """The length of a shortest cycle: a self-loop is one of length 1;
    parallel edges count once, as in NetworkX's simple graphs."""
    g = p.digraph() if directed else p.simple()
    if any(s == t for _, s, t, _, _ in p.edges):
        return 1.0
    if not directed:
        return float(nx.girth(g))
    # A cycle through `u` is an arc u -> v and a shortest path back.
    far = dict(nx.all_pairs_shortest_path_length(g))
    return float(min((far[v][u] + 1 for u, v in g.edges if u in far[v]), default=INF))


def permutations_best(costs):
    n = len(costs)
    return min(tour(costs, [0, *q]) for q in itertools.permutations(range(1, n)))
