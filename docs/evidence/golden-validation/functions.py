"""The GDS functions (ALG-107, ALG-112 to ALG-117) against GDS (rmp #470)."""
import json
import math
import os
from collections import defaultdict

from checks import close
from gds import Refused, number

EXPECTED = os.path.join(os.path.dirname(__file__), "../../../src/algo/testdata/expected")


def similarity(server, graphs, run):
    vectors = [number(a) for a in run["args"]]
    return compare(run, lambda: server.run(
        f"RETURN {run['proc']}($a, $b) AS x", a=vectors[0], b=vectors[1]))


def common(graph, proc, a, b, config):
    """The common neighbours of `a` and `b`, neither of which counts, as
    NetworkX's `common_neighbors`; their weights are 1, or by degree."""
    way = str(config.get("direction") or "BOTH").upper()
    kind = config.get("relationshipQuery")

    def ends(v):
        for i, s, t, y, _ in graph["edges"]:
            if kind in (None, y):
                if s == v and way != "INCOMING":
                    yield t, i
                if t == v and way != "OUTGOING":
                    yield s, i
    both = ({x for x, _ in ends(a)} & {x for x, _ in ends(b)}) - {a, b}
    degrees = [len({i for _, i in ends(x)}) for x in both]
    weight = {"adamicAdar": lambda d: 1 / math.log(d) if d > 1 else 0.0,
              "commonNeighbors": lambda d: 1.0,
              "resourceAllocation": lambda d: 1 / d if d else 0.0}[proc.split(".")[-1]]
    return math.fsum(map(weight, degrees))


def link(server, graphs, run):
    name, graph = "g" + run["graph"], graphs(run["graph"])
    ids = server.load(name, graph)
    a, b, last = ([number(x) for x in run["args"]] + [{}])[:3]
    given = last if isinstance(last, dict) else {}
    if isinstance(last, dict) and "relationshipQuery" in last:
        last = dict(last, relationshipQuery=f"{name}_{last['relationshipQuery']}")
    e = compare(run, lambda: server.run(
        "MATCH (a), (b) WHERE id(a) = $a AND id(b) = $b "
        f"RETURN {run['proc']}(a, b, $c) AS x", a=ids[a], b=ids[b], c=last))
    if e and not run["error"] and run["proc"].split(".")[-1] in (
            "adamicAdar", "commonNeighbors", "resourceAllocation"):
        want = common(graphs(run["graph"]), run["proc"], a, b, given)
        if close(number(run["rows"][0][0]), want):
            return f"{e}; lpg's is the value without the two nodes"
    return e


def compare(run, call):
    try:
        want = call()[0]["x"]
    except Refused as e:
        return None if run["error"] else f"{run['rows']}, GDS refuses: {e}"
    if run["error"]:
        return f"lpg refuses with {run['error']}, GDS gives {want}"
    got = number(run["rows"][0][0])
    if got is None or want is None:
        return None if got is want else f"{got} instead of {want}"
    return None if close(float(got), float(want)) else f"{got} instead of {want}"


def tree(server, graphs, run):
    """The nodes that GDS's write mode, the only one, marks with one value."""
    name, graph = "g" + run["graph"], graphs(run["graph"])
    ids, config = server.load(name, graph), number(run["config"])
    g = server.project(name, graph, ["*"], ["*"], "UNDIRECTED", set(), {"weight"})
    config = dict(config, sourceNode=ids[config["sourceNode"]], concurrency=1)
    server.run("CALL gds.kSpanningTree.write($g, $c) YIELD effectiveNodeCount "
               "RETURN effectiveNodeCount", g=g, c=config)
    marks = defaultdict(list)
    for row in server.run(f"MATCH (n:`{name}`) RETURN n._id AS i, n.kst AS x"):
        marks[row["x"]].append(row["i"])
    server.run(f"MATCH (n:`{name}`) REMOVE n.kst RETURN count(n) AS n")
    got = sorted(run["rows"])
    return None if got in [sorted(m) for m in marks.values()] else f"{got}, GDS {dict(marks)}"


FUNCTIONS = {f"gds.similarity.{f}": similarity for f in
             "cosine pearson euclideanDistance euclidean jaccard overlap".split()}
FUNCTIONS["gds.kSpanningTree.write"] = tree
FUNCTIONS |= {f"gds.linkprediction.{f}": link for f in
              ("adamicAdar commonNeighbors preferentialAttachment resourceAllocation "
               "sameCommunity totalNeighbors").split()}


def trace(name):
    with open(os.path.join(EXPECTED, f"trace_{name}.json")) as f:
        return json.load(f)


def trace_runs():
    """The cases of the trace files that are not in the dump, as (run, graph):
    the functions of pass B and the write mode of ALG-149 in pass C. The tests
    hold lpg to these rows."""
    def run(letter, name, c, **parts):
        return {"key": name, "proc": c["proc"], "graph": f"trace_{letter}_{c['graph']}",
                "error": None, "test": f"algo::tests_trace_{letter}::reference_traces",
                "case": f"trace_{letter} {name}", "recorded": True, **parts}

    def edges(spec):
        return [[spec["n"] + i, s, t, y, {} if w is None else {"weight": w}]
                for i, (s, t, y, w) in enumerate(spec["edges"])]

    b, c = trace("b"), trace("c")
    for name, case in b["cases"].items():
        if not case.get("function"):
            continue
        spec = b["graphs"][case["graph"]]
        # A node is written ":N {community: 0,".
        props = [{"community": int(x.split("community:")[1].strip(" ,}"))}
                 for x in spec.get("nodes", [])] or [{}] * spec["n"]
        graph = {"nodes": [[i, ["N"], x] for i, x in enumerate(props)], "edges": edges(spec)}
        config = [{"record": case["config"]}] if case["config"] else []
        yield run("b", name, case, args=case["args"] + config, rows=case["rows"],
                  config=None), graph
    for name, case in c["cases"].items():
        if case["proc"] == "gds.kSpanningTree.write":
            spec = c["graphs"][case["graph"]]
            graph = {"nodes": [[i, ["N"], {}] for i in range(spec["n"])], "edges": edges(spec)}
            yield run("c", name, case, args=[], rows=case["tree"],
                      config={"record": case["config"]}), graph
