"""The closed trails of a small graph, by enumeration: whether lpg's answer
to a path selector is right where Neo4j's differs."""

import collections
import re

FORM = re.compile(r"MATCH p = (?P<sel>ALL|ANY(?: \d+)?|ANY SHORTEST|ALL SHORTEST|SHORTEST \d+(?P<groups> GROUPS)?) "
                  r"\(a:S(?: \{k: (?P<k>\d)\})?\)-\[:R\]-(?P<to>>?)\{(?P<lo>\d),(?P<hi>\d?)\}"
                  r"\((?:a|b:S \{k: (?P<b>\d)\})\) RETURN p")


def trails(adjacent, start, lo, hi):
    """The trails of `lo` to `hi` edges from `start` back to it, as
    (node, edge, node, …)."""
    out = []

    def walk(p, used):
        if len(used) >= lo and p[-1] == start:
            out.append(tuple(p))
        if hi is None or len(used) < hi:
            for e, other in adjacent[p[-1]]:
                if e not in used:
                    walk(p + [e, other], used | {e})

    walk([start], frozenset())
    return out


def closed_are_right(text, state, rows):
    """Whether `rows` answer `text`, a selector over closed trails, on the
    logged graph `state`; False for any other statement."""
    m = FORM.fullmatch(text)
    if not m or m["b"] != m["k"]:
        return False
    adjacent = collections.defaultdict(list)
    for e, a, b, label, _ in state["edges"]:
        if label == "R":
            adjacent[a].append((e, b))
            if not m["to"] and a != b:
                adjacent[b].append((e, a))
    k = {n[0]: int(n[2]["k"]["int"]) for n in state["nodes"] if "S" in n[1]}
    if len(set(k.values())) != len(k):
        return False
    got = [tuple(r[0]["path"]) for r in rows]
    n = int((re.findall(r"\d+", m["sel"]) or [1])[0])
    starts = [n for n in k if m["k"] is None or k[n] == int(m["k"])]
    if len(got) != len(set(got)) or {p[0] for p in got} - set(starts):
        return False
    for s in starts:
        mine = [p for p in got if p[0] == s]
        every = sorted(trails(adjacent, s, int(m["lo"]), int(m["hi"]) if m["hi"] else None), key=len)
        if not set(mine) <= set(every):
            return False
        if m["sel"] == "ALL":
            right = len(mine) == len(every)
        elif m["groups"] or m["sel"] == "ALL SHORTEST":
            lengths = sorted({len(t) for t in every})[:n]
            right = len(mine) == sum(len(t) in lengths for t in every) and all(len(p) in lengths for p in mine)
        elif "SHORTEST" in m["sel"]:
            right = sorted(map(len, mine)) == [len(t) for t in every[:n]]
        else:
            right = len(mine) == min(n, len(every))
        if not right:
            return False
    return True
