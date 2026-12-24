"""Why a result may differ from the reference (rmp #470): the documented
rules, each with its source. A difference without one is a finding."""
import re

NOTES = "algorithm-entries.md, Entry notes, "
SIGNATURES = "algorithm-entries.md, Signatures, "
# (class, procedure, pattern of the detail, reason)
REASONS = [
    # GDS cannot answer.
    ("gds refuses", ".*", r"^0 rows, .*labels not found: 'g[0-9a-f]+",
     "GDS projects no graph without a node (" + SIGNATURES + "Empty projection)"),
    # Unusable weights: lpg refuses, GDS computes with them.
    ("refused", r"gds\.(shortestPath|allShortestPaths|bidirectional|kShortest|unweighted"
     r"|spfa|johnson|floydWarshall|bellmanFord|findNegative|dag\.longestPath|eccentricity"
     r"|steinerTree|betweenness|randomWalk).*",
     r"weights (of a betweenness run )?must be numbers|relationship weight is not a number",
     "a weight that a path cannot add or compare is refused ("
     + SIGNATURES + "Weights without a value)"),
    ("refused", r"gds\.(spfa|johnson|floydWarshall)\.stream", "negative cycle",
     "distances do not exist with a negative cycle (src/algo/paths.rs, Costs)"),
    ("refused", r"gds\.(transitiveClosure|transitiveReduction)\.stream", "cycle",
     "defined for acyclic graphs (petgraph `tred`)"),
    ("refused", r"gds\.maxFlow.*", "capacit|cost|finite",
     "missing, negative and infinite capacities and costs (" + NOTES + "155)"),
    ("refused", r"gds\.eccentricity\.stream", "negative cycle",
     "distances do not exist with a negative cycle (src/algo/measures.rs)"),
    ("refused", r"gds\.(spanningTree|prizeSteinerTree)\.stream", "relationship weight is not",
     "a weight that a path cannot add or compare is refused ("
     + SIGNATURES + "Weights without a value)"),
    ("refused", ".*", "is not (in the projection|a node)$",
     "the argument names no node of the projection (" + SIGNATURES + "Arguments)"),
    ("refused", ".*", "22G03: .* must be an? ",
     "the test gives a value of a wrong type (" + SIGNATURES + "Arguments)"),
    ("refused", r"gds\.countSpanningTrees\.stream", "needs the key rootNode",
     "a directed graph has a count per root (src/algo/trees.rs, ALG-151)"),
    ("refused", r"cugraph\..*", "num_clusters must be more than",
     "the number of clusters has no meaning outside this range (" + SIGNATURES + "Arguments)"),
    ("refused", r"gds\.hits\.stream", "must not contain whitespace",
     "lpg takes no whitespace in a property name (" + SIGNATURES + "045), GDS none at its ends"),
    ("refused", r"gds\.kmeans\.stream", "must hold a list of numbers per node, not a number",
     "lpg takes lists only (" + NOTES + "080), GDS also a number per node"),
    ("refused", ".*", "25N14|51N7[23]",
     "the call passes a time or memory limit that the test sets"),
    ("refused", r"vrp\.route", "number_of_vehicles must be greater than 0",
     "no route exists without a vehicle (" + SIGNATURES + "Arguments)"),
    ("refused", r"graph_coloring\.color_graph", "strategy",
     "MAGE takes any parameter and any strategy; lpg only those it has (" + SIGNATURES
     + "Arguments)"),
    ("refused", r"gds\.pageRank\.stream", "semantics GRAPHALYTICS takes neither",
     "Graphalytics' PageRank is unweighted and has no source nodes (src/algo/pagerank.rs)"),
    ("refused", r"gds\.countSpanningTrees\.stream", "exceeds the INTEGER range",
     "NetworkX gives the count as a rounded float (src/algo/trees.rs, ALG-151)"),
    ("refused", r"gds\.maxkcut\.stream", "need more nodes",
     "k communities of minCommunitySize nodes do not exist in the graph (src/algo/community.rs)"),
    ("refused", r"gds\.hdbscan\.stream", "samples must be at most",
     "scikit-learn refuses min_samples above the number of points too"),
    ("gds refuses", ".*", "^0 rows, .*An empty node projection was given",
     "no label selects no node, for lpg an empty projection (" + SIGNATURES
     + "Empty projection)"),
    ("gds refuses", ".*", "properties not found: 'marker-7f3a'",
     "the name is in the test's database, without an element that has it, and not in this copy"),
    ("refused", r"gds\.randomWalk\.stream", "must be numbers of at least 0",
     "a step has no probability with such a weight (" + NOTES + "006)"),
    ("refused", r"gds\.hdbscan\.stream", "every node needs the property",
     "a node without coordinates has no distance (" + SIGNATURES + "081)"),
    ("refused", r"vrp\.route|tsp\.solve", "every point needs a numeric lat and lng",
     "a point without coordinates has no distance (" + SIGNATURES + "187)"),
    ("gds refuses", r"gds\.prizeSteinerTree\.stream", r"value type \[LONG\]",
     "GDS takes prizes of type DOUBLE only"),
    ("refused", r"gds\.shortestPath\.astar\.stream", "numeric latitude and longitude",
     "without coordinates the heuristic is not defined (src/algo/paths.rs, ALG-018)"),
    ("gds refuses", r"gds\.shortestPath\.dijkstra\.stream", "cannot be both specified",
     "lpg gives the paths to targetNode and to every one of targetNodes"),
    # Documented differences in the rows.
    ("different", r"gds\.kSpanningTree\.write", r"^\[1, 2, 4, 5\]",
     "GDS queues a replaced root again and marks 2 nodes for k = 4 (" + NOTES + "149)"),
    ("different", r"gds\.linkprediction\.(adamicAdar|commonNeighbors|resourceAllocation)",
     "value without the two nodes",
     "GDS counts node2 as a common neighbour through its self-loop, lpg and NetworkX do "
     "not (" + NOTES + "112)"),
    ("different", r"gds\.modularity\.stream", r"keys \[-1",
     "GDS leaves the row of community -1 out (" + NOTES + "082)"),
]


def reason(kind, run, detail):
    for k, proc, pattern, why in REASONS:
        if k == kind and re.fullmatch(proc, run["proc"]) and re.search(pattern, detail):
            return why
    return None
