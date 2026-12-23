#!/usr/bin/env python3
"""Validates the rows behind lpg's recorded algorithm results (rmp #470).

Usage: validate.py DUMP REPORT [PROCEDURE...]

DUMP is a directory that a test run wrote with LPG_ALGO_ORACLE_DUMP
(`src/algo/oracle.rs`). GDS answers at the URL in the variable GDS_URL
(`run.sh` starts the container); the file in the variable MAGE_ROWS holds
MAGE's answers (`mage_run.py`). REPORT gets one JSON line per run whose
rows are not simply equal to the reference's; the totals go to standard
output (`totals.py` prints them). PART=i/n takes the i-th of n shares.
Exit status 1 when a run differs without a reason in `REASONS`.

Memory: the runs are read one at a time by their place in the dump, and one
graph is held at a time. `run.sh` limits the data of the process; a check that
needs more is reported as "not validated".
"""
import glob
import json
import math
import os
import re
import resource
import signal
import sys
import time
import traceback
import zlib
from collections import Counter, defaultdict

from checks import Projection
from entries import CHECKS, COLUMNS, SOURCE
from functions import FUNCTIONS, trace_runs
from gds import Refused, Restarted, Server, number
from reasons import reason

NODE_PROPS = ("seedProperty communityProperty nodeWeightProperty nodeProperty "
              "prizeProperty latitudeProperty longitudeProperty nodeProperties "
              "triangleCountProperty").split()
EDGE_PROPS = "relationshipWeightProperty capacityProperty costProperty".split()
NODE_KEYS = ("sourceNode targetNode sourceNodes targetNodes sourceNodeFilter "
             "targetNodeFilter").split()
NODE_COLUMNS = ("nodeId sourceNode targetNode sourceNodeId targetNodeId nodeIds node1 "
                "node2 parentId source target nodeA nodeB nodeC from to").split()
ABSENT = 1 << 40
# Keys that lpg adds to GDS's, or that select the projection.
OWN_KEYS = {"nodeLabels", "relationshipTypes", "orientation", "concurrency",
            "readConcurrency", "semantics"}
# Bounds of loops that end by themselves on the graphs of the dump: GDS
# computes with larger settings in 32 bits, or runs every round of them.
LOOPS = {"maxIterations": 100_000, "numberOfRestarts": 1_000, "randomJoins": 2_000}
# GDS keeps every integer setting but the seed in 32 bits, lpg in 64. A value
# above them means "no limit" on these graphs, and so does this one, for which
# GDS reserves less memory. `degreeCutoff` is a lower limit: GDS refuses it.
NO_LIMIT = 100_000


class Weaker(str):
    """A verdict: the rows satisfy the definition but are not GDS's."""


class Unchecked(str):
    """A verdict: what no program here checks."""


class Call:
    def __init__(self, server, graphs, run):
        self.server, self.run, self.proc = server, run, run["proc"]
        self.name, self.graph = "g" + run["graph"], graphs(run["graph"])
        self.cfg = number(run["config"]) if run["config"] else {}
        self.args = [number(a) for a in run["args"]]
        self.columns = COLUMNS[self.proc]
        self.p = self.project(self.cfg["nodeLabels"], self.cfg["relationshipTypes"],
                              self.cfg["orientation"])
        self.rows = None if run["rows"] is None else [
            dict(zip(self.columns, [number(v) for v in r])) for r in run["rows"]]
        self.quality = None

    def project(self, labels=("*",), types=("*",), orientation="NATURAL"):
        return Projection(self.graph, list(labels), list(types), orientation)

    def weaker(self, text, got=None, want=None):
        self.quality = (got, want)
        return Weaker(text)

    def unchecked(self, text):
        return Unchecked(text)

    def mage(self):
        """MAGE's answer to this run, None when it was not asked."""
        at = self.server.mage.get((self.run["key"], self.run["graph"]))
        if at is None:
            return None
        with open(os.environ["MAGE_ROWS"], "rb") as f:
            f.seek(at)
            return json.loads(f.readline())

    def gds(self):
        cost = self.cfg.get("costProperty")
        if cost and not all(math.isfinite(self.p.weight(i, cost)) for _, _, i in self.p.arcs):
            raise Refused("GDS does not end on a cost that is no finite number (measured)")
        ids = self.server.load(self.name, self.graph)
        node_props, config, labels = set(), {}, list(self.cfg["nodeLabels"])
        for key, v in self.cfg.items():
            # lpg's record shows the default `[]`, for GDS no key.
            if v is None or key in OWN_KEYS or (key == "sourceNodes" and v == []):
                continue
            if key in NODE_PROPS:
                node_props |= set(v if isinstance(v, (dict, list)) else [v])
            if key == "randomSeed" and "sllpa" in self.proc:
                continue
            if key == "nodeProperties":
                v = {n: m or "DEFAULT" for n, m in v.items()}
            if key.endswith("NodeFilter") and isinstance(v, str):
                labels.append(v)
                v = f"{self.name}_{v}"
            elif key in NODE_KEYS:
                # A node outside the graph has no identifier in Neo4j either.
                v = [ids.get(x, ABSENT) for x in v] if isinstance(v, list) \
                    else ids.get(v, ABSENT)
            if isinstance(v, int) and key in LOOPS:
                v = min(v, LOOPS[key])
            if type(v) is int and v >= 1 << 31 and key not in ("randomSeed", "degreeCutoff") \
                    and key not in NODE_KEYS:
                v = NO_LIMIT
            if key == "alpha":
                v = int(v)
            config[key] = v
        edge_props = {self.cfg[x] for x in EDGE_PROPS if self.cfg.get(x)}
        g = self.server.project(self.name, self.graph, labels,
                                self.cfg["relationshipTypes"], self.cfg["orientation"],
                                node_props, edge_props)
        # At `concurrency` 1 this one ignores `targetNodeFilter` (measured).
        if config.pop("noSourceNodes", False):  # an empty list given (oracle.rs)
            config["sourceNodes"] = []
        config["concurrency"] = 4 if "nodeSimilarity.filtered" in self.proc else 1
        columns = [x for x in self.columns if x not in ("path", "route")]
        back = {n: i for i, n in ids.items()}

        def ours(key, v):
            if key not in NODE_COLUMNS:
                return v
            return [back.get(x, x) for x in v] if isinstance(v, list) else back.get(v, v)
        return [{x: ours(x, v) for x, v in r.items()}
                for r in self.server.call(self.proc, g, columns, config)]


def verdict(server, graphs, run):
    """(class, detail, quality) of one run."""
    if run["proc"] in FUNCTIONS:
        out = FUNCTIONS[run["proc"]](server, graphs, run)
        return ("equal" if out is None else "different"), out, None
    c = Call(server, graphs, run)
    if c.rows is None:
        if SOURCE[c.proc] != "GDS":
            return "refused", f"lpg refuses with {run['error']}", None
        name = c.cfg.get("relationshipWeightProperty")
        if name and c.proc == "gds.allShortestPaths.stream" and not all(
                math.isfinite(w) and w >= 0 for w in c.p.weights(name)):
            return "refused", (f"lpg refuses with {run['error']}; GDS is not asked: on some "
                               "such weights it does not end (measured)"), None
        try:
            rows = c.gds()
        except Refused as e:
            return "both refuse", str(e), None
        return "refused", f"lpg refuses with {run['error']}, GDS gives {len(rows)} rows", None
    try:
        out = CHECKS[c.proc](c)
    except Refused as e:
        return "gds refuses", f"{len(c.rows)} rows, GDS: {e}", None
    if out is None:
        return "equal", None, None
    if isinstance(out, Weaker):
        return "weaker", out, c.quality
    if isinstance(out, Unchecked):
        return "unchecked", out, None
    return "different", out, None


def again(f, *args):
    """`f`, repeated while another share restarts GDS under it."""
    for _ in range(4):
        try:
            return f(*args)
        except Restarted:
            pass
    return f(*args)


def peak():
    """The largest resident memory of this process so far, in MiB."""
    return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // 1024


def too_slow(*_):
    raise TimeoutError("the check takes more than 180 s")


def main():
    dump, report, *only = sys.argv[1:]
    signal.signal(signal.SIGALRM, too_slow)
    part, parts = map(int, os.environ.get("PART", "0/1").split("/"))
    server = Server(os.environ.get("GDS_URL", "http://127.0.0.1:17475"), part)
    server.mage = {}
    if os.environ.get("MAGE_ROWS"):
        # The places of the answers: some hold thousands of paths.
        with open(os.environ["MAGE_ROWS"], "rb") as f:
            at = 0
            for line in f:
                answer = json.loads(line)
                server.mage[answer["key"], answer["graph"]] = at
                at += len(line)
    given, held = {}, (None, None)

    def graphs(name):
        nonlocal held
        if name in given:
            return given[name]
        if held[0] != name:
            held = (None, None)
            with open(f"{dump}/graph-{name}.json") as f:
                held = (name, json.load(f))
        return held[1]

    # Per run its graph, procedure and key, its place in the dump, and every
    # case name; one run per key.
    runs = {}
    for path in sorted(glob.glob(f"{dump}/runs-*.jsonl")):
        with open(path, "rb") as f:
            at = 0
            for line in f:
                run, place = json.loads(line), (path, at)
                at += len(line)
                if run["proc"].startswith("t."):
                    continue  # a procedure that a test registers
                name = run["graph"], run["proc"], run["key"]
                runs.setdefault(name, (place, set()))[1].add(run["case"])
    for run, graph in trace_runs():
        given[run["graph"]] = graph
        runs[run["graph"], run["proc"], run["key"]] = run, {run["case"]}

    def read(place):
        if isinstance(place, dict):
            return place
        with open(place[0], "rb") as f:
            f.seek(place[1])
            return json.loads(f.readline())
    totals, table, open_ = Counter(), defaultdict(Counter), 0
    with open(report, "w") as out:
        for (graph, proc, _), (place, cases) in sorted(runs.items(), key=lambda r: r[0]):
            if zlib.crc32(graph.encode()) % parts != part or (only and proc not in only):
                continue
            run = read(place)
            quality, start = None, time.monotonic()
            if run["graph"] in ("large", "unread"):
                kind, detail = "large", run["test"]
            else:
                signal.alarm(180)
                try:
                    kind, detail, quality = again(verdict, server, graphs, run)
                except MemoryError:
                    kind, detail = "not validated", "the check needs more memory than its limit"
                except TimeoutError as e:
                    kind, detail = "not validated", str(e)
                except Exception:  # a fault of the check itself is a finding too
                    kind, detail = "fault", traceback.format_exc(limit=-3)
                signal.alarm(0)
            why = None
            if kind != "equal":
                why = reason(kind, run, str(detail))
                if kind in ("different", "refused", "gds refuses", "fault",
                            "not validated") and not why:
                    open_ += 1
                json.dump({"kind": kind, "why": why, "detail": str(detail)[:600],
                           "quality": quality, "key": run["key"], "proc": run["proc"],
                           "graph": run["graph"], "test": run["test"],
                           "cases": sorted(cases), "recorded": run["recorded"],
                           "seconds": round(time.monotonic() - start, 1),
                           "peak_mib": peak()}, out)
                out.write("\n")
                out.flush()
            label = f"{kind} ({why})" if why else kind
            totals[label] += 1
            table[run["proc"]][label] += 1
    json.dump({"open": open_, "table": table}, sys.stdout)
    sys.exit(1 if open_ else 0)


if __name__ == "__main__":
    main()
