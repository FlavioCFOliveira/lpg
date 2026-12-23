#!/usr/bin/env python3
"""Checks the values that the tests of `src/types` state without a statement.

  values.py --bolt HOST[:PORT]

Neo4j computes the distances of `distances_follow_the_ts21_formulas` and the
order of `the_order_has_the_approved_fixed_points`. Python's zone rules check
the table of zone links (`src/types/zone_links.rs`): a link and its target
have the same offset at every instant looked at since 1970.
"""

import argparse
import datetime
import pathlib
import re
import sys
import zoneinfo

import bolt

ROOT = pathlib.Path(__file__).resolve().parents[2]

DISTANCES = [
    ("{x: 0, y: 0}", "{x: 3, y: 4}", 5.0),
    ("{x: 0, y: 0, z: 0}", "{x: 2, y: 3, z: 6}", 7.0),
    ("{x: 0, y: 0}", "{longitude: 0, latitude: 0}", None),
    ("{x: 0, y: 0}", "{x: 0, y: 0, z: 0}", None),
    ("{longitude: -9.1393, latitude: 38.7223}", "{longitude: -8.6291, latitude: 41.1579}", 274602.9095804663),
    ("{longitude: 0, latitude: 0}", "{longitude: 180, latitude: 0}", 20037517.767567202),
    ("{longitude: -9.1393, latitude: 38.7223, height: 100}",
     "{longitude: -8.6291, latitude: 41.1579, height: 600}", 274618.4335739052),
    ("{longitude: 151.2093, latitude: -33.8688, height: -50}",
     "{longitude: -0.1276, latitude: 51.5072, height: 8000}", 17023582.192560054),
]

# Each list is in ascending order. Neo4j has no byte strings, and it puts
# -0.0 below 0.0 (reasons.json, negative-zero).
ORDERS = [
    ["{}", "n", "r", "[]", "p", "point({x: 0, y: 0})", "datetime('2026-01-01T00:00:00[UTC]')",
     "localdatetime('2026-01-01T00:00')", "date('2026-01-01')", "time('00:00Z')", "localtime('00:00')",
     "duration('PT0S')", "''", "false", "-1.0 / 0.0", "null"],
    ["1.0 / 0.0", "0.0 / 0.0"],
    ["9223372036854775807", "9223372036854775808.0"],
    ["9007199254740992.0", "9007199254740993"],
    ["-9007199254740993", "-9007199254740992.0"],
    ["2", "2.5"],
    ["-3", "-2.5"],
    ["'a'", "'a '"],
    ["'z'", "'\\u00e9'"],
    ["datetime('2026-01-01T00:00:00Z')", "datetime('2026-01-01T00:00:00[UTC]')",
     "datetime('2026-01-01T01:00:00+01:00')"],
    ["duration({seconds: 2629746})", "duration({months: 1})"],
    ["duration({seconds: 2592000})", "duration({months: 1})"],
]


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--bolt", default="127.0.0.1:7687")
    host, _, port = a.parse_args().bolt.partition(":")
    db = bolt.Connection(host, int(port or 7687))
    bad = n = 0

    def check(what, got, want):
        nonlocal bad, n
        n += 1
        if got != want:
            bad += 1
            print(f"{what}: Neo4j {got}, the test {want}")

    db.begin()
    db.run("CYPHER 25 CREATE (:Values {id: 0})-[:T]->(:Values {id: 1})")
    for p, q, want in DISTANCES:
        got = db.run(f"CYPHER 25 RETURN point.distance(point({p}), point({q})) AS x")[1][0][0]
        close = got is not None and want is not None and abs(got - want) <= want * 1e-12
        check(f"the distance of {p} and {q}", want if close else got, want)
    for values in ORDERS:
        items = ", ".join(f"{{i: {i}, v: {v}}}" for i, v in enumerate(values))
        for way, want in ("ASC", list(range(len(values)))), ("DESC", list(range(len(values)))[::-1]):
            rows = db.run("CYPHER 25 MATCH p = (n:Values {id: 0})-[r]->() "
                          f"UNWIND [{items}] AS x RETURN x.i AS i ORDER BY x.v {way}")[1]
            check(f"the order of {values}", [r[0] for r in rows], want)
    db.rollback()

    links = re.findall(r'"([\w/+-]+)",\s*"([\w/+-]+)"', (ROOT / "src/types/zone_links.rs").read_text())
    known = zoneinfo.available_timezones()
    start = datetime.datetime(1970, 1, 2, tzinfo=datetime.timezone.utc)
    absent = 0
    for name, target in links:
        if name not in known or target not in known:
            absent += 1
            continue
        a, b = zoneinfo.ZoneInfo(name), zoneinfo.ZoneInfo(target)
        apart = [t for d in range(0, 366 * 57, 9)
                 if (t := start + datetime.timedelta(days=d)).astimezone(a).utcoffset()
                 != t.astimezone(b).utcoffset()]
        check(f"the link {name} to {target}", str(apart[:1]), "[]")
    print(f"{n} values, {bad} differ; {absent} of {len(links)} links absent on this machine")
    return bad > 0


if __name__ == "__main__":
    sys.exit(main())
