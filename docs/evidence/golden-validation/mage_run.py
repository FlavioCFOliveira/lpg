"""Runs the dump's calls of MAGE's entries inside the MAGE container
(rmp #470); `run.sh` copies it there. Usage: mage_run.py DUMP OUT.

Each graph is stored with the run's orientation, label and type filters
applied, since MAGE has no such keys; for an `UNDIRECTED` run the arrows of
the relationship filters are dropped, which is what lpg documents. One JSON
line per run: the key, the graph and MAGE's rows, nodes and relationships by
lpg's identifiers, or its error.
"""
import glob
import json
import sys
import time

import mgclient

CALLS = {
    "neighbors.at_hop": ("neighbors.at_hop($s, $a1, $a2)", "nodes"),
    "neighbors.by_hop": ("neighbors.by_hop($s, $a1, $a2)", "nodes"),
    "gds.pathExpand.stream":
        ("path.expand(start, $relationships, $labels, $minHops, $maxHops)", "result"),
    "gds.pathSubgraphNodes.stream": ("path.subgraph_nodes(start, $c)", "nodes"),
    "gds.pathSubgraphAll.stream": ("path.subgraph_all(start, $c)", "nodes, rels"),
    "algo.all_simple_paths": ("algo.all_simple_paths($s, $t, $a2, $a3)", "path"),
    "katz_centrality.get": ("katz_centrality.get($a0, $a1)", "node, rank"),
    "cycles.get": ("cycles.get()", "cycle_id, node"),
}


def number(v):
    if isinstance(v, dict):
        if "f" in v:
            return float(v["f"])
        if "record" in v:
            return {k: number(x) for k, x in v["record"].items()}
        return next(iter(v.values()))
    return [number(x) for x in v] if isinstance(v, list) else v


def plain(v):
    if isinstance(v, (mgclient.Node, mgclient.Relationship)):
        return v.properties["_id"]
    if isinstance(v, mgclient.Path):
        out = [plain(v.nodes[0])]
        for r, n in zip(v.relationships, v.nodes[1:]):
            out += [plain(r), plain(n)]
        return out
    return [plain(x) for x in v] if isinstance(v, (list, tuple)) else v


def both(types):
    """Relationship filters without arrows; an arrow alone is every type."""
    types = [x.strip("<>") for x in types]
    return [] if "" in types else types


def connect():
    for _ in range(120):
        try:
            c = mgclient.connect(host="127.0.0.1", port=7687)
            c.autocommit = True
            return c.cursor()
        except Exception:
            time.sleep(0.5)
    sys.exit("Memgraph did not start")


def load(db, graph, cfg):
    db.execute("MATCH (n) DETACH DELETE n")
    # The collector runs every 30 s only: the graphs before would add up.
    db.execute("FREE MEMORY")
    kept = set()
    for i, labels, _ in graph["nodes"]:
        if cfg["nodeLabels"] == ["*"] or set(labels) & set(cfg["nodeLabels"]):
            kept.add(i)
            db.execute(f"CREATE (n{''.join(f':`{x}`' for x in labels)} {{_id: $i}})", {"i": i})
    for i, s, t, y, _ in graph["edges"]:
        if s in kept and t in kept and cfg["relationshipTypes"] in (["*"], [y]):
            if cfg["orientation"] == "REVERSE":
                s, t = t, s
            db.execute("MATCH (a {_id: $s}) MATCH (b {_id: $t}) "
                       f"CREATE (a)-[:`{y}` {{_id: $i}}]->(b)", {"s": s, "t": t, "i": i})


def main(dump, out):
    runs = {}
    for path in sorted(glob.glob(dump + "/runs-*.jsonl")):
        with open(path) as f:
            for line in f:
                if any(f'"proc":"{p}"' in line for p in CALLS):
                    r = json.loads(line)
                    runs[r["key"], r["graph"]] = r
    db, last = connect(), None
    with open(out, "w") as f:
        for r in sorted(runs.values(), key=lambda r: r["graph"]):
            cfg, args = number(r["config"]), [number(a) for a in r["args"]]
            # A run lpg stops for its memory limit would stop here too.
            if r["graph"] in ("large", "unread") or (r["error"] or "")[:5] in ("25N14", "51N73"):
                continue
            if cfg["orientation"] == "UNDIRECTED":
                for key in ("relationships", "relationshipFilter"):
                    if cfg.get(key):
                        cfg[key] = both(cfg[key])
                if r["proc"][:9] in ("neighbors", "algo.all_") and isinstance(args[-2], list):
                    args[-2] = both(args[-2])
            with open(f"{dump}/graph-{r['graph']}.json") as g:
                graph = json.load(g)
            if len(graph["nodes"]) > 400:
                continue
            spec = (r["graph"], str([cfg[k] for k in
                                     ("nodeLabels", "relationshipTypes", "orientation")]))
            if spec != last:
                load(db, graph, cfg)
                last = spec
            call, columns = CALLS[r["proc"]]
            ps = {f"a{i}": a for i, a in enumerate(args)}
            match = ""
            if args and "$s" in call:
                match, ps["i"] = "MATCH (s {_id: $i}) ", args[0]
                if "$t" in call:
                    match, ps["j"] = match + "MATCH (t {_id: $j}) ", args[1]
                call = call.replace("$s", "s").replace("$t", "t")
            if r["proc"].startswith("katz") and isinstance(args[0], int):
                ps["a0"] = float(args[0])
            # MAGE walks every level up to a bound, however large; a walk
            # that repeats no relationship is never longer than their number.
            most = len(graph["edges"]) + 1
            if r["proc"].startswith("neighbors") and isinstance(args[2], int):
                ps["a2"] = min(args[2], max(most, 64))
            if isinstance(cfg.get("maxHops"), int):
                cfg["maxHops"] = min(cfg["maxHops"], most)
            starts = cfg.get("start") or cfg.get("startNode")
            if starts:
                match, ps["i"] = "MATCH (start {_id: $i}) ", starts[0]
                ps.update({k: cfg.get(k) for k in "relationships labels minHops maxHops".split()})
                ps["c"] = {k: v for k, v in cfg.items() if v is not None and k in (
                    "minHops maxHops relationshipFilter labelFilter filterStartNode "
                    "beginSequenceAtStart bfs").split()}
            answer = {"key": r["key"], "graph": r["graph"]}
            try:
                db.execute(f"{match}CALL {call} YIELD {columns} RETURN {columns} LIMIT 60000", ps)
                answer["rows"] = [plain(row) for row in db.fetchall()]
            except mgclient.DatabaseError as e:
                answer["error"] = str(e)[:300]
            f.write(json.dumps(answer) + "\n")


main(*sys.argv[1:])
