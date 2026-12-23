#!/usr/bin/env python3
"""Compares recorded statements of lpg's tests with Neo4j (rmp #470).

    compare.py --bolt HOST[:PORT] --out DIR LOG...

LOG: the files that the tests write with LPG_STATEMENT_LOG
(`src/test_support/record.rs`). Each statement runs on Neo4j on the graph it
ran on in lpg, in a transaction that is rolled back; columns, types, values,
row order, counters, the graph after a write and the condition of an error
are compared. DIR receives `differences.jsonl`, one line per statement that
does not agree, and `summary.tsv`. The server is emptied: never point it at
one that holds data. With `--restart`, publish its port on 127.0.0.1: a
container that restarts may get another address, and its old one another
server.
"""

import argparse
import collections
import json
import math
import pathlib
import re
import struct
import subprocess
import sys
import time

import bolt
import trails
import translate

NANOS = 10**9


class Unrepresentable(Exception):
    """A value or a graph that Neo4j cannot hold."""


# ---- lpg's tagged JSON -> a Bolt parameter ---------------------------------

def clock(text):
    """Nanoseconds since midnight of `hh:mm[:ss[.f]]`."""
    p = text.split(":")
    s, _, f = (p[2] if len(p) > 2 else "0").partition(".")
    return ((int(p[0]) * 60 + int(p[1])) * 60 + int(s)) * NANOS + int((f or "0").ljust(9, "0"))


def param(v, ids, prop=False):
    if v is None or isinstance(v, (bool, str)):
        return v
    if isinstance(v, list):
        items = [param(x, ids) for x in v]
        if prop:
            kinds = {type(x) for x in items}
            if len(kinds) > 1 or kinds & {type(None), list, dict}:
                raise Unrepresentable("a property list of mixed, nested or null items")
        return items
    (tag, x), = v.items()
    if tag == "int":
        return int(x)
    if tag == "float":
        return float(x.replace("Infinity", "inf"))
    if tag == "bytes":
        return bytes.fromhex(x)
    if tag == "record":
        if prop:
            raise Unrepresentable("a record as a property")
        if len({k for k, _ in x}) != len(x):
            raise Unrepresentable("a record with a repeated field")
        return {k: param(y, ids) for k, y in x}
    if tag == "point":
        srid, c = x
        c = [float(y.replace("Infinity", "inf")) for y in c]
        return bolt.Struct(0x58 if len(c) == 2 else 0x59, srid, *c)
    if tag in ("node", "edge", "path"):
        raise Unrepresentable("an element as a parameter")
    raise Temporal(tag, x)


class Temporal(Exception):
    pass


FUNCTIONS = {"date": "date", "localtime": "localtime", "localdatetime": "localdatetime",
             "time": "time", "datetime": "datetime", "duration": "duration"}


class Params:
    """Parameters whose temporal values Neo4j reads from their text."""

    def __init__(self, neo):
        self.neo, self.cache = neo, {}

    def value(self, v, prop=False):
        if isinstance(v, dict):
            (tag, x), = v.items()
            if tag in FUNCTIONS:
                if (tag, x) not in self.cache:
                    try:
                        _, rows, _ = self.neo.run(f"CYPHER 25 RETURN {FUNCTIONS[tag]}($x)", {"x": x})
                    except bolt.Failure as e:
                        raise Unrepresentable(f"{tag} {x}: {e.codes[-1]}") from e
                    self.cache[tag, x] = rows[0][0]
                return self.cache[tag, x]
            if tag == "record" and not prop:
                return {k: self.value(y) for k, y in x}
        if isinstance(v, list):
            items = [self.value(x) for x in v]
            if prop:
                kinds = {(type(x), getattr(x, "tag", 0)) for x in items}
                if len(kinds) > 1 or any(k[0] in (type(None), list, dict) for k in kinds):
                    raise Unrepresentable("a property list of mixed, nested or null items")
            return items
        return param(v, {}, prop)


# ---- both sides -> one canonical, hashable form ----------------------------

def fnum(x):
    if math.isnan(x):
        return ("float", "NaN")
    return ("float", repr(x))


def of_lpg(v, graph, before):
    """The canonical form of an lpg value. An element that the graph before
    the statement holds is its identifier; a new one its content."""
    if v is None or isinstance(v, bool):
        return v
    if isinstance(v, str):
        return ("text", v)
    if isinstance(v, list):
        return ("list", tuple(of_lpg(x, graph, before) for x in v))
    (tag, x), = v.items()
    if tag == "int":
        return int(x)
    if tag == "float":
        return fnum(float(x.replace("Infinity", "inf")))
    if tag == "record":
        return ("map", tuple(sorted(((k, of_lpg(y, graph, before)) for k, y in x), key=repr)))
    if tag == "point":
        return ("point", x[0], tuple(fnum(float(c.replace("Infinity", "inf"))) for c in x[1]))
    if tag == "node":
        return ("node", x) if x in before.nodes else ("new node", graph.node(x))
    if tag == "edge":
        return ("edge", x) if x in before.edges else ("new edge", graph.edge(x))
    if tag == "path":
        return ("path", tuple(of_lpg({"node" if i % 2 == 0 else "edge": y}, graph, before)
                              for i, y in enumerate(x)))
    return (tag, x)


class Graph:
    """A graph of the log."""

    def __init__(self, state):
        self.nodes = {n[0]: n for n in state["nodes"]}
        self.edges = {e[0]: e for e in state["edges"]}
        self.constraints, self.closed = state["constraints"], state["closed"]

    def props(self, p):
        return tuple(sorted(((k, of_lpg(v, self, self)) for k, v in p.items()), key=repr))

    def node(self, i):
        n = self.nodes.get(i)
        return (tuple(n[1]), self.props(n[2])) if n else "deleted"

    def edge(self, i):
        e = self.edges.get(i)
        return (e[3], self.props(e[4])) if e else "deleted"

    def canonical(self, before):
        """Its content, with the elements that `before` holds by identifier."""
        end = lambda i: i if i in before.nodes else self.node(i)
        nodes = collections.Counter((i if i in before.nodes else "new", self.node(i)) for i in self.nodes)
        edges = collections.Counter(
            (i if i in before.edges else "new", self.edge(i), end(e[1]), end(e[2]))
            for i, e in self.edges.items())
        return nodes, edges


def time_text(nanos):
    s, f = divmod(nanos, NANOS)
    out = f"{s // 3600:02}:{s // 60 % 60:02}:{s % 60:02}"
    return out + (f".{f:09}".rstrip("0") if f else "")


def offset_text(s):
    a = abs(s)
    out = f"{'-' if s < 0 else '+'}{a // 3600:02}:{a // 60 % 60:02}"
    return out + (f":{a % 60:02}" if a % 60 else "")


def read_duration(text):
    """The components of lpg's duration text."""
    m = re.fullmatch(r"P(?:(-?\d+)Y)?(?:(-?\d+)M)?(?:(-?\d+)W)?(?:(-?\d+)D)?"
                     r"(?:T(?:(-?\d+)H)?(?:(-?\d+)M)?(?:(-?)(\d+)(?:\.(\d+))?S)?)?", text)
    if not m:
        return ("unread", text)
    y, mo, w, d, h, mi, sg, s, f = m.groups()
    n = lambda x: int(x or 0)
    sub = (n(s) * NANOS + int((f or "0").ljust(9, "0"))) * (-1 if sg else 1)
    total = (n(h) * 3600 + n(mi) * 60) * NANOS + sub
    return (12 * n(y) + n(mo), 7 * n(w) + n(d), total // NANOS, total % NANOS)


def of_neo(v, ids):
    if v is None or isinstance(v, (bool, int)):
        return v
    if isinstance(v, str):
        return ("text", v)
    if isinstance(v, float):
        return fnum(v)
    if isinstance(v, bytes):
        return ("bytes", v.hex())
    if isinstance(v, list):
        return ("list", tuple(of_neo(x, ids) for x in v))
    if isinstance(v, dict):
        return ("map", tuple(sorted(((k, of_neo(x, ids)) for k, x in v.items()), key=repr)))
    t, f = v.tag, v.fields
    if t == 0x4E:
        return ("node", ids[f[3]]) if f[3] in ids else ("new node", content(f[1], f[2], ids))
    if t == 0x52:
        return ("edge", ids[f[5]]) if f[5] in ids else ("new edge", content(f[3], f[4], ids))
    if t == 0x50:
        nodes, rels, seq = f
        out = [of_neo(nodes[0], ids)]
        for i in range(0, len(seq), 2):
            r = rels[abs(seq[i]) - 1]
            out.append(("edge", ids[r.fields[3]]) if r.fields[3] in ids
                       else ("new edge", content(r.fields[1], r.fields[2], ids)))
            out.append(of_neo(nodes[seq[i + 1]], ids))
        return ("path", tuple(out))
    if t == 0x44:
        return ("date", bolt.day(f[0]))
    if t == 0x74:
        return ("localtime", time_text(f[0]))
    if t == 0x54:
        return ("time", time_text(f[0]) + offset_text(f[1]))
    if t == 0x64:
        return ("localdatetime", instant(f[0], f[1]))
    if t == 0x49:
        return ("datetime", instant(f[0] + f[2], f[1]) + offset_text(f[2]))
    if t == 0x69:
        return ("datetime", f"{f[0]}.{f[1]:09}[{f[2]}]")
    if t == 0x45:
        return ("duration", tuple(f))
    if t in (0x58, 0x59):
        return ("point", f[0], tuple(fnum(c) for c in f[1:]))
    return ("struct", t, repr(f))


def instant(s, n):
    d, r = divmod(s, 86400)
    return f"{bolt.day(d)}T{time_text(r * NANOS + n)}"


def content(labels, props, ids):
    labels = labels if isinstance(labels, str) else tuple(sorted(labels))
    return (labels, tuple(sorted(((k, of_neo(v, ids)) for k, v in props.items()), key=repr)))


def zoned_text(text):
    """An lpg date-time in a named zone as the instant and the zone."""
    import datetime as dt
    m = re.fullmatch(r"(\d{4}-\d\d-\d\d)T(\d\d:\d\d:\d\d)(?:\.(\d+))?([+-])(\d\d):(\d\d)(?::(\d\d))?\[(.+)\]", text)
    if not m:
        return text
    d, t, f, sg, h, mi, s, z = m.groups()
    off = (int(h) * 3600 + int(mi) * 60 + int(s or 0)) * (-1 if sg == "-" else 1)
    base = dt.datetime.fromisoformat(f"{d}T{t}") - dt.datetime(1970, 1, 1)
    return f"{base.days * 86400 + base.seconds - off}.{(f or '').ljust(9, '0')}[{z}]"


def short_year(date):
    """`date` with a year of four digits where they are enough: ISO 8601
    writes an expanded year with a sign and as many digits as agreed."""
    m = re.fullmatch(r"([+-]?)(\d+)-(\d\d-\d\d)", date)
    return f"{'-' if m[1] == '-' else ''}{int(m[2]):04}-{m[3]}" if m else date


def normal(v):
    """Texts that differ only in spelling, made equal: seconds of a time,
    the components of a duration, the instant of a named zone."""
    if not isinstance(v, tuple):
        return v
    if v and v[0] == "date" and isinstance(v[1], str):
        return ("date", short_year(v[1]))
    if v and v[0] == "duration" and isinstance(v[1], str):
        return ("duration", read_duration(v[1]))
    if v and v[0] == "datetime" and isinstance(v[1], str) and v[1].endswith("]"):
        return ("datetime", zoned_text(v[1]))
    if v and v[0] in ("localtime", "time", "localdatetime", "datetime") and isinstance(v[1], str):
        head, sep, t = v[1].rpartition("T")
        head = short_year(head)
        t = re.sub(r"^(\d\d:\d\d)(?=$|[+-])", r"\1:00", t)
        t = re.sub(r"(\.\d*?)0+(?=$|[+-])", r"\1", t).replace(".+", "+")
        t = re.sub(r"\.$", "", t)
        if v[0] in ("time", "datetime"):
            t = t.replace("Z", "+00:00")
        return (v[0], head + sep + t)
    return tuple(normal(x) for x in v)


def close(a, b):
    """Whether two canonical values differ only in the last digits of floats."""
    if type(a) is not type(b):
        return False
    if isinstance(a, tuple) and len(a) == 2 and a[0] == b[0] == "float":
        x, y = (float(c[1].replace("Infinity", "inf")) for c in (a, b))
        return a == b or math.isclose(x, y, rel_tol=1e-14, abs_tol=0)
    if isinstance(a, tuple):
        return len(a) == len(b) and all(close(x, y) for x, y in zip(a, b))
    return a == b


# ---- the comparison --------------------------------------------------------

class Neo:
    def __init__(self, host, port):
        self.c = bolt.Connection(host, port)
        self.p = Params(self.c)
        self.constraints = []

    def load(self, g):
        """Empties the server and loads `g`; the identifiers of its elements."""
        self.c.run("CYPHER 25 MATCH (n) DETACH DELETE n")
        for name in self.constraints:
            self.c.run(f"CYPHER 25 DROP CONSTRAINT {name} IF EXISTS")
        self.constraints = []
        props = lambda p: {k: self.p.value(v, True) for k, v in p.items()}
        nodes = [[n[0], n[1], props(n[2])] for n in g.nodes.values()]
        edges = [[e[0], e[1], e[2], e[3], props(e[4])] for e in g.edges.values()]
        ids, at = {}, {}
        try:
            _, rows, _ = self.c.run(
                "CYPHER 25 UNWIND $x AS x CREATE (n:$(x[1])) SET n = x[2] RETURN x[0], elementId(n)",
                {"x": nodes})
            for i, e in rows:
                ids[e], at[i] = i, e
            rels = [[e[0], at[e[1]], at[e[2]], e[3], e[4]] for e in edges]
            _, rows, _ = self.c.run(
                "CYPHER 25 UNWIND $x AS x MATCH (a) WHERE elementId(a) = x[1] MATCH (b) WHERE "
                "elementId(b) = x[2] CREATE (a)-[r:$(x[3])]->(b) SET r = x[4] RETURN x[0], elementId(r)",
                {"x": rels})
            ids.update({e: i for i, e in rows})
        except bolt.Failure as e:
            raise Unrepresentable(str(e)) from e
        for n, c in enumerate(g.constraints):
            kind, entity, rest = c.split(" ", 2)
            if kind != "unique":
                raise Unrepresentable(f"a constraint of the kind {kind}: not in the community edition")
            token, _, keys = rest.partition(") ")
            token = json.loads(token.removeprefix("Some("))
            keys = json.loads(keys)
            quoted = ", ".join(f"x.`{k}`" for k in keys)
            pattern = f"(x:`{token}`)" if entity == "Node" else f"()-[x:`{token}`]-()"
            self.constraints.append(f"c{n}")
            self.c.run(f"CYPHER 25 CREATE CONSTRAINT c{n} FOR {pattern} REQUIRE ({quoted}) IS UNIQUE")
        return ids

    def after(self, ids):
        """The graph as the transaction sees it, as `Graph.canonical`."""
        _, rows, _ = self.c.run("CYPHER 25 MATCH (n) RETURN n")
        nodes, by = collections.Counter(), {}
        for (n,) in rows:
            f = n.fields
            c = content(f[1], f[2], ids)
            by[f[3]] = ids.get(f[3], c)
            nodes[(ids.get(f[3], "new"), c)] += 1
        _, rows, _ = self.c.run("CYPHER 25 MATCH ()-[r]->() RETURN r")
        edges = collections.Counter()
        for (r,) in rows:
            f = r.fields
            edges[(ids.get(f[5], "new"), content(f[3], f[4], ids), by[f[6]], by[f[7]])] += 1
        return nodes, edges


COUNTERS = {"nodes_created": "nodes-created", "nodes_deleted": "nodes-deleted",
            "edges_created": "relationships-created", "edges_deleted": "relationships-deleted",
            "properties_set": "properties-set", "labels_added": "labels-added",
            "labels_removed": "labels-removed"}


def multiset(rows):
    return collections.Counter(map(repr, rows))


def compare(neo, case, g, after, ids):
    """The class of `case`, and what differs."""
    try:
        text = translate.cypher(case["text"])
        params = {k: neo.p.value(v) for k, v in case["params"].items()}
    except (translate.NoForm, Unrepresentable) as e:
        return "no equivalent", {"why": str(e)}
    d = {"cypher": text}
    if re.search(r"feature \w+ \(.*\) is not supported", case.get("message", "")):
        d["why"] = "an optional feature that lpg refuses"
        return "no equivalent", d
    neo.c.begin()
    try:
        try:
            columns, rows, meta = neo.c.run("CYPHER 25 " + text, params)
        except bolt.Failure as e:
            d["neo4j_error"], d["neo4j_message"] = "/".join(e.codes), e.message[:300]
            # An unknown procedure or syntax says nothing of the values.
            other = {"42N08": ("42002", "42N08"), "42I06": ("42",)}.get(e.codes[-1])
            if "error" in case and (not other or case["error"].startswith(other)):
                return "both refuse", d
            if "erminated" in e.message or "imeout" in e.message:
                d["why"] = "Neo4j takes too long"
                return "no equivalent", d
            if e.codes[-1] in ("42I06", "42N08"):
                d["why"] = "Neo4j has no such syntax" if e.codes[-1] == "42I06" else "no such procedure"
                return "no equivalent", d
            return "only Neo4j refuses", d
        rows = [normal(tuple(of_neo(v, ids) for v in r)) for r in rows]
        if "error" in case:
            d["neo4j"] = rows[:20]
            return "only lpg refuses", d
        state = Graph({"nodes": [], "edges": [], "constraints": [], "closed": False})
        # A result without columns is omitted (GQLSTATUS 00001): lpg's API
        # gives no row of it, while its executor counts empty ones.
        rows_of = case["rows"] if case["columns"] else []
        got = [normal(tuple(of_lpg(v, after or g or state, g) for v in r)) for r in rows_of]
        kinds = []
        if case["columns"] != columns:
            kinds.append("columns")
            d["columns"] = columns
        free = translate.free_choice(case["text"])
        if free & {"ends", "length"}:
            got, rows = ([some_path(r, "ends" in free) for r in x] for x in (got, rows))
        if after is None and any(case["counters"].values()):
            got, rows = ([unnamed(r) for r in x] for x in (got, rows))
        keys = translate.sort_keys(case["text"])
        at = [columns.index(k) for k in keys or [] if k in columns]
        same_order = lambda: ([[r[i] for i in at] for r in got] == [[r[i] for i in at] for r in rows]
                              if len(at) == len(keys) and at else got == rows)
        if multiset(got) != multiset(rows) and "limit" in free and len(got) == len(rows) and (
                keys is None or at and same_order()):
            d["why"] = "a LIMIT or OFFSET over ties"
            return "no equivalent", d
        if multiset(got) != multiset(rows):
            key = lambda r: repr(r)
            a, b = (got, rows) if translate.ordered(case["text"]) else (sorted(got, key=key), sorted(rows, key=key))
            near = len(a) == len(b) and all(close(x, y) for x, y in zip(a, b))
            kinds.append("last digits" if near else "rows")
        elif keys is not None and not same_order():
            kinds.append("order")
        if kinds:
            d["lpg"], d["neo4j"] = got[:20], rows[:20]
        stats = meta.get("stats", {})
        c = {k: (case["counters"][k], stats.get(n, 0)) for k, n in COUNTERS.items()}
        wrong = {k: v for k, v in c.items() if v[0] != v[1]}
        if wrong:
            kinds.append("counters")
            d["counters"] = wrong
        if after is not None:
            mine = tuple(normal_counter(x) for x in after.canonical(g))
            theirs = tuple(normal_counter(x) for x in neo.after(ids))
            if mine != theirs:
                kinds.append("stored")
                d["stored"] = [[repr(k) for k in (a - b)][:5] + ["<lpg|neo4j>"] + [repr(k) for k in (b - a)][:5]
                               for a, b in zip(mine, theirs)]
        return ("+".join(kinds) or "agrees"), d
    finally:
        try:
            neo.c.rollback()
        except (bolt.Failure, OSError):
            pass


def some_path(v, any_length):
    """`v` with each path as its ends, and its length if that is fixed."""
    if not isinstance(v, tuple):
        return v
    if len(v) == 2 and v[0] == "path":
        return ("path", v[1][0], v[1][-1], None if any_length else len(v[1]))
    return tuple(some_path(x, any_length) for x in v)


def unnamed(v):
    """`v` with each new element without its content, which is not known
    when the graph after the statement is too large for the log."""
    if not isinstance(v, tuple):
        return v
    if v and v[0] in ("new node", "new edge"):
        return (v[0],)
    return tuple(unnamed(x) for x in v)


def normal_counter(c):
    out = collections.Counter()
    for k, n in c.items():
        out[normal(k)] += n
    return out


FIELDS = ("text", "test", "error", "message", "neo4j_error", "neo4j_message")


def null_in_lpg(d):
    """Whether every value that differs is NULL in lpg."""
    a, b = d.get("lpg") or [], d.get("neo4j") or []
    return len(a) == len(b) < 20 and all(x is None or x == y for r, s in zip(a, b) for x, y in zip(r, s))


CHECKS = {
    "closed trails": lambda d, case, state: trails.closed_are_right(case["text"], state, case["rows"]),
    "null in lpg": lambda d, case, state: null_in_lpg(d),
}


def recorded(reasons, kind, d, case, state):
    """The recorded reason of a difference: the first whose expressions all
    match and whose check, if it names one, finds lpg's answer right."""
    for r in reasons:
        if re.fullmatch(r["class"], kind) and all(
            re.search(r[f], str(d.get(f) or "")) for f in FIELDS if f in r
        ) and ("check" not in r or CHECKS[r["check"]](d, case, state)):
            return r["id"]
    return None


def connect(neo, host, port, restart):
    """A new connection for `neo`, after a statement the server did not survive."""
    if restart:
        subprocess.run(restart, shell=True, check=True, stdout=subprocess.DEVNULL)
    for left in range(30, -1, -1):
        try:
            neo.c = neo.p.neo = bolt.Connection(host, port)
            neo.c.run("RETURN 1")
            return
        except (OSError, struct.error, bolt.Failure):
            if not left:
                raise
            time.sleep(2)


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--bolt", default="127.0.0.1:7687")
    a.add_argument("--out", type=pathlib.Path, required=True)
    a.add_argument("--only", help="only the tests whose name holds this text")
    a.add_argument("--restart", help="a command that restarts the server when it stops answering")
    a.add_argument("--reasons", type=pathlib.Path, default=pathlib.Path(__file__).with_name("reasons.json"))
    a.add_argument("logs", nargs="+", type=pathlib.Path)
    o = a.parse_args()
    reasons = json.loads(o.reasons.read_text())
    host, _, port = o.bolt.partition(":")
    neo = Neo(host, int(port or 7687))
    o.out.mkdir(parents=True, exist_ok=True)
    totals, done, slow = collections.Counter(), {}, collections.Counter()
    with open(o.out / "differences.jsonl", "w", buffering=1) as out:
        for log in o.logs:
            states, by = {}, collections.defaultdict(list)
            for line in open(log):
                try:
                    r = json.loads(line)
                except RecursionError:
                    # A value nested deeper than this program reads.
                    totals["(too deep)", "no equivalent"] += 1
                    continue
                if "id" in r:
                    states[r["id"]] = r["state"]
                elif not o.only or o.only in r["test"]:
                    by[r.get("graph")].append(r)
            for n, cases in by.items():
                g, ids, why = None, {}, None
                key = json.dumps(states.get(n), sort_keys=True)
                for c in cases:
                    module = c["test"]
                    k = (key, c["text"], json.dumps(c["params"], sort_keys=True),
                         json.dumps(c.get("rows")), c.get("error"))
                    if k in done:
                        totals[module, done[k]] += 1
                        continue
                    if g is None and why is None:
                        if n is None:
                            why = "a graph too large for the log"
                        else:
                            g = Graph(states[n])
                            try:
                                ids = neo.load(g)
                            except (Unrepresentable, bolt.Failure) as e:
                                why = f"the graph: {e}"
                            except (OSError, struct.error) as e:
                                connect(neo, host, int(port or 7687), o.restart)
                                why = f"the graph: {e}"
                    began = time.monotonic()
                    limit = "a limit of lpg" if str(c.get("error")).startswith("51N") else None
                    if c.get("error") == "G2000":
                        limit = "a closed graph type"
                    # The tests of deep plans: Neo4j needs minutes for one.
                    long = len(c["text"]) > 2000 or c["text"].count("-[") > 20
                    if long and (c["text"].count("INSERT") != 1 or "MATCH" in c["text"]):
                        limit = "a text of more than 2000 characters or 20 edges"
                    if slow[module] > 1:
                        limit = "Neo4j takes too long for the statements of this test"
                    if why or limit:
                        kind, d = "no equivalent", {"why": why or limit}
                    else:
                        after = states.get(c.get("after"))
                        try:
                            kind, d = compare(neo, c, g, Graph(after) if after else None, ids)
                        except RecursionError:
                            kind, d = "no equivalent", {"why": "a value nested too deep"}
                        except (OSError, struct.error) as e:
                            # A statement that the server does not survive.
                            kind, d = "no equivalent", {"why": f"the connection: {e}"}
                            connect(neo, host, int(port or 7687), o.restart)
                            ids = neo.load(g)
                        if "Java heap space" in str(d.get("neo4j_message")):
                            kind, d = "no equivalent", {"why": "Neo4j has too little memory"}
                    said = {x: c.get(x) for x in ("test", "text", "params", "error", "message", "columns")}
                    d = {**said, **d}
                    found, why_not = kind, None
                    if kind not in ("agrees", "no equivalent", "both refuse"):
                        why_not = recorded(reasons, kind, d, c, states[n])
                        kind = "recorded reason" if why_not else kind
                    slow[module] += time.monotonic() - began > 10
                    done[k] = kind
                    totals[module, kind] += 1
                    if kind != "agrees":
                        out.write(json.dumps({"class": kind, "found": found, "reason": why_not, **d},
                                             ensure_ascii=False, default=repr) + "\n")
    with open(o.out / "summary.tsv", "w") as out:
        for (test, kind), n in sorted(totals.items()):
            out.write(f"{test}\t{kind}\t{n}\n")
    all_ = collections.Counter()
    for (_, kind), n in totals.items():
        all_[kind] += n
    for kind, n in all_.most_common():
        print(f"{n:7} {kind}")


if __name__ == "__main__":
    sys.exit(main())
