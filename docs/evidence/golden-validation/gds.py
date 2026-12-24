"""The Neo4j GDS side of the golden validation (rmp #470): loads the graphs
of a dump into one Neo4j server and runs calls on them.

Every graph of the dump stays in the database under its own labels and
relationship types, in lpg's identifier order, so GDS numbers the nodes of
a projection as lpg does. Neo4j is run, never copied (GPL).
"""
import fcntl
import http.client
import json
import os
import re
import subprocess
import sys
import time
import math
import urllib.error
import urllib.request
from collections import Counter

TYPED = "application/vnd.neo4j.query"
FULL = re.compile("OutOfMemoryError|An unknown error occurred|exceeds current (free|available) memory|"
                  "AvailableMemoryReservationExceeded")


def number(v):
    """A dumped value: `{"f": text}` as a float, a node as its identifier."""
    if isinstance(v, dict):
        if "f" in v:
            return float(v["f"])
        if "node" in v:
            return v["node"]
        if "edge" in v:
            return v["edge"]
        if "path" in v:
            return v["path"]
        if "record" in v:
            return {k: number(x) for k, x in v["record"].items()}
        raise ValueError(f"not a dumped value: {v}")
    if isinstance(v, list):
        return [number(x) for x in v]
    return v


def typed(v):
    """`v` as a value of Neo4j's typed JSON."""
    if v is None:
        return {"$type": "Null", "_value": None}
    if isinstance(v, bool):
        return {"$type": "Boolean", "_value": v}
    if isinstance(v, int):
        return {"$type": "Integer", "_value": str(v)}
    if isinstance(v, float):
        t = "NaN" if math.isnan(v) else repr(v).replace("inf", "Infinity")
        return {"$type": "Float", "_value": t}
    if isinstance(v, str):
        return {"$type": "String", "_value": v}
    if isinstance(v, list):
        return {"$type": "List", "_value": [typed(x) for x in v]}
    return {"$type": "Map", "_value": {k: typed(x) for k, x in v.items()}}


def plain(v):
    """A value of Neo4j's typed JSON as Python's."""
    t, x = v["$type"], v["_value"]
    if t == "Integer":
        return int(x)
    if t == "Float":
        return float(x)
    if t == "List":
        return [plain(y) for y in x]
    if t == "Map":
        return {k: plain(y) for k, y in x.items()}
    return x


class Refused(Exception):
    """A call the server answers with an error."""


class Restarted(Exception):
    """GDS was restarted during a call: the call is to be repeated."""


class Server:
    def __init__(self, url, part=""):
        self.part = part
        self.url = url + "/db/neo4j/query/v2"
        self.graphs = {}
        self.projections = {}
        self.count = 0
        self.full = Counter()  # failures in a row for want of memory

    def run(self, statement, **parameters):
        body = {
            "statement": statement,
            "parameters": {k: typed(v) for k, v in parameters.items()},
        }
        request = urllib.request.Request(
            self.url,
            json.dumps(body).encode(),
            {"Content-Type": TYPED, "Accept": TYPED, "User-Agent": "lpg"},
        )
        try:
            answer = json.load(urllib.request.urlopen(request, timeout=60))
        except urllib.error.HTTPError as e:
            answer = json.load(e)
        except TimeoutError:
            self.restart(f"{statement} {str(parameters)[:300]}")
            raise Refused("GDS does not end within 60 s") from None
        except (OSError, http.client.HTTPException):
            # Another share restarted GDS.
            self.wait()
            raise Restarted from None
        if answer.get("errors"):
            message = answer["errors"][0]["message"]
            if "does not exist on database" in message:
                self.projections = {}
                raise Restarted
            if FULL.search(message) and self.full[statement] < 2:
                # The heap also holds the graphs and calls of other shares, and
                # GDS keeps the reservations of failed calls: once more without
                # this share's graphs, then on a fresh server.
                self.full[statement] += 1
                if self.full[statement] == 1:
                    self.drop()
                    time.sleep(5)
                else:
                    self.restart("GDS has no memory left")
                raise Restarted
            raise Refused(message)
        self.full.pop(statement, None)
        fields = answer["data"]["fields"]
        return [
            dict(zip(fields, [plain(v) for v in row]))
            for row in answer["data"]["values"]
        ]

    def restart(self, why):
        print("restart:", why, file=sys.stderr)
        subprocess.run(["docker", "restart", os.environ["GDS_CONTAINER"]],
                       check=True, capture_output=True)
        self.wait()

    def wait(self):
        """Waits for a restarted server, which has lost the projections."""
        self.projections = {}
        for _ in range(180):
            time.sleep(1)
            try:
                urllib.request.urlopen(self.url.split("/db/")[0], timeout=5).read()
                return
            except (OSError, http.client.HTTPException):
                pass
        raise RuntimeError("GDS does not start again")

    def load(self, name, graph):
        """Stores `graph` once; returns lpg's identifier to Neo4j's."""
        if name in self.graphs:
            return self.graphs[name]
        # One load at a time: concurrent ones share out the identifiers.
        with open(os.environ.get("GDS_LOCK", os.devnull)) as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            return self.store(name, graph)

    def store(self, name, graph):
        def props(ps):
            ps = {k: number(v) for k, v in ps.items()}
            return {k: v for k, v in ps.items() if v is not None}

        nodes = [{"i": i, "l": ls, "p": props(ps)} for i, ls, ps in graph["nodes"]]
        self.run(
            f"UNWIND $nodes AS n CREATE (x:$('{name}'):$([l IN n.l | '{name}_' + l])) "
            "SET x = n.p, x._id = n.i",
            nodes=nodes,
        )
        rows = self.run(f"MATCH (n:`{name}`) RETURN id(n) AS n, n._id AS i")
        ids = {r["i"]: r["n"] for r in rows}
        assert [ids[i] for i in sorted(ids)] == sorted(ids.values()), "node order"
        edges = [
            {"i": i, "s": ids[s], "t": ids[t], "y": f"{name}_{y}", "p": props(ps)}
            for i, s, t, y, ps in graph["edges"]
        ]
        self.run(
            "UNWIND $edges AS e MATCH (a), (b) WHERE id(a) = e.s AND id(b) = e.t "
            "CREATE (a)-[r:$(e.y)]->(b) SET r = e.p, r._id = e.i",
            edges=edges,
        )
        self.graphs[name] = ids
        return ids

    def project(self, name, graph, labels, types, orientation, node_props, edge_props):
        """The name of the native projection of these parts of a graph."""
        key = (name, tuple(labels), tuple(types), orientation,
               tuple(sorted(node_props)), tuple(sorted(edge_props)))
        if key in self.projections:
            return self.projections[key]
        self.load(name, graph)
        all_types = {e[3] for e in graph["edges"]}
        ls = [name if x == "*" else f"{name}_{x}" for x in labels]
        # All types are one projected type, as in lpg: GDS removes parallel
        # edges, where an algorithm asks for it, within one type only. The
        # edges of the other graphs join no projected node.
        ys = ["*"] if types == ["*"] and all_types else [
            f"{name}_{y}" for y in types if y in all_types]
        nodes = {x: {"label": x, "properties": sorted(node_props)} for x in ls}
        rels = {
            y.replace("*", "ALL"): {
                "type": y,
                "orientation": orientation,
                "properties": sorted(edge_props),
            }
            for y in ys
        }
        if len(self.projections) >= 50:
            self.drop()
        self.count += 1
        g = f"p{self.part}_{self.count}"
        if not rels:
            # GDS needs a relationship projection: one that selects nothing.
            self.run("CREATE (a:NONE)-[:NOTHING]->(a)")
            rels = {"NOTHING": {"type": "NOTHING", "orientation": orientation,
                                "properties": []}}
            for p in edge_props:
                rels["NOTHING"]["properties"].append(p)
        self.run("CALL gds.graph.project($g, $nodes, $rels) YIELD graphName "
                 "RETURN graphName", g=g, nodes=nodes, rels=rels)
        self.projections[key] = g
        return g

    def drop(self):
        """Drops this share's projections."""
        graphs, self.projections = list(self.projections.values()), {}
        self.run("UNWIND $gs AS n CALL gds.graph.drop(n, false) YIELD graphName "
                 "RETURN count(graphName)", gs=graphs)

    def call(self, proc, projection, columns, config):
        return self.run(
            f"CALL {proc}($g, $c) YIELD {', '.join(columns)} "
            f"RETURN {', '.join(columns)}",
            g=projection, c=config)
