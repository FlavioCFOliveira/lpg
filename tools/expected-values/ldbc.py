"""Compares lpg's GQL translations of the LDBC SNB Interactive reads
(`src/suites/ldbc_snb/*.gql`) with the published Cypher queries.

    ldbc.py --bolt HOST[:PORT] --queries DIR [--graphs N] [--seed N] [--statements FILE]

DIR is `cypher/queries` of ldbc/ldbc_snb_interactive_v1_impls @ 11db98c. Both
texts run on Neo4j over small random graphs of the LDBC schema, dense enough
that ties, empty results, both ends of every window and more rows than the
limits occur, which the validation set of the benchmark does not guarantee.
The published query reads one KNOWS edge per friendship, lpg's the reciprocal
pair that the converter stores.

--statements writes the same graphs and reads as statements for the ignored
test `record_the_statements_of_a_file`; `compare.py` then compares what lpg
gives with Neo4j.

The database is emptied. Exit status 1 when anything differs.
"""

import argparse
import collections
import json
import pathlib
import random
import re
import sys

import bolt
import translate

GQL = pathlib.Path(__file__).resolve().parents[2] / "src/suites/ldbc_snb"
DAY = 86_400_000
START = 1_275_350_400_000  # 2010-06-01, inside the period of the benchmark
UNORDERED = {"interactive-complex-14"}  # the order of equal weights is free


def graph(rng):
    """The nodes {key: (labels, properties)} and edges [(from, type, to, properties)]."""
    nodes, edges = {}, []
    time = lambda: START + rng.randrange(0, 60) * DAY // 2 + rng.choice((0, 0, 1, 999, 59_999, 60_000))
    some = lambda keys, n: rng.sample(keys, min(n, len(keys)))

    def add(kind, i, labels, **props):
        nodes[kind, i] = (labels, {"id": i, **props})
        return kind, i

    countries = [add("place", i, ["Country"], name=f"country{i}") for i in range(3)]
    cities = [add("place", 10 + i, ["City"], name=f"city{i}") for i in range(5)]
    # Every country has a city, as in the benchmark: the published IC3 gives
    # no row at all when neither of its two countries has one.
    edges += [(c, "IS_PART_OF", countries[i % 3], {}) for i, c in enumerate(cities)]
    universities = [add("org", i, ["Organisation", "University"], name=f"uni{i}") for i in range(3)]
    edges += [(u, "IS_LOCATED_IN", rng.choice(cities), {}) for u in universities]
    companies = [add("org", 10 + i, ["Organisation", "Company"], name=f"company{i}") for i in range(4)]
    edges += [(c, "IS_LOCATED_IN", rng.choice(countries), {}) for c in companies]
    classes = [add("class", i, ["TagClass"], name=f"class{i}") for i in range(4)]
    edges += [(classes[i], "IS_SUBCLASS_OF", classes[rng.randrange(i)], {}) for i in range(1, 4)]
    tags = [add("tag", i, ["Tag"], name=f"tag{i}") for i in range(6)]
    edges += [(t, "HAS_TYPE", rng.choice(classes), {}) for t in tags]
    persons = []
    for i in range(rng.choice((6, 14, 26))):
        month, day = rng.randrange(1, 13), rng.choice((1, 20, 21, 22, 28))
        born = bolt.date(1985, month, day) - bolt.date(1970, 1, 1)
        p = add(
            "person", 100 + i, ["Person"], firstName=rng.choice(("Jose", "Ana", "Li")),
            lastName=rng.choice(("Silva", "Yang")), gender=rng.choice(("male", "female")),
            birthday=born.days * DAY, creationDate=time(), locationIP="1.2.3.4",
            browserUsed="Firefox", email=[f"a{i}@example.org"], speaks=["pt", "en"][: rng.randrange(1, 3)],
        )
        persons.append(p)
        edges.append((p, "IS_LOCATED_IN", rng.choice(cities), {}))
        edges += [(p, "HAS_INTEREST", t, {}) for t in some(tags, rng.randrange(4))]
        edges += [(p, "STUDY_AT", u, {"classYear": rng.randrange(2000, 2005)})
                  for u in some(universities, rng.randrange(3))]
        edges += [(p, "WORK_AT", c, {"workFrom": rng.randrange(2003, 2007)})
                  for c in some(companies, rng.randrange(3))]
    pairs = [(a, b) for i, a in enumerate(persons) for b in persons[i + 1:]]
    density = rng.choice((1, 2, 4)) * len(persons) // 2
    edges += [(a, "KNOWS", b, {"creationDate": time()}) for a, b in some(pairs, density)]
    forums = []
    for i in range(4):
        f = add("forum", 200 + i, ["Forum"], title=f"forum{i % 3}", creationDate=time())
        forums.append(f)
        edges.append((f, "HAS_MODERATOR", rng.choice(persons), {}))
        edges += [(f, "HAS_MEMBER", p, {"joinDate": time()}) for p in some(persons, rng.randrange(8))]
    messages = []
    for i in range(rng.choice((10, 40, 90))):
        post = not messages or rng.random() < 0.5
        content = {"imageFile": f"image{i}"} if post and rng.random() < 0.3 else {"content": f"text{i}"}
        m = add("message", 300 + i, ["Message", "Post" if post else "Comment"], creationDate=time(),
                locationIP="1.2.3.4", browserUsed="Safari", length=i, **content)
        edges.append((m, "HAS_CREATOR", rng.choice(persons), {}))
        edges.append((m, "IS_LOCATED_IN", rng.choice(countries), {}))
        edges += [(m, "HAS_TAG", t, {}) for t in some(tags, rng.randrange(4))]
        if post:
            edges.append((rng.choice(forums), "CONTAINER_OF", m, {}))
        else:
            edges.append((m, "REPLY_OF", rng.choice(messages), {}))
        messages.append(m)
        edges += [(p, "LIKES", m, {"creationDate": time()}) for p in some(persons, rng.randrange(4))]
    return nodes, edges


def reads(rng, nodes):
    """One set of arguments for each read."""
    ids = lambda kind: [i for k, i in nodes if k == kind]
    person = lambda: rng.choice(ids("person") + [999] * (rng.random() < 0.1))
    name = lambda kind, n: f"{kind}{rng.randrange(n)}"
    a, b = rng.sample(ids("person"), 2)
    start = START + rng.randrange(0, 20) * DAY
    end = start + rng.choice((1, 10, 28)) * DAY
    x, y = rng.sample(range(3), 2)
    complex_ = {
        1: {"firstName": rng.choice(("Jose", "Ana", "None"))},
        2: {"maxDate": start},
        3: {"countryXName": f"country{x}", "countryYName": f"country{y}", "startDate": start, "endDate": end},
        4: {"startDate": start, "endDate": end},
        5: {"minDate": start},
        6: {"tagName": name("tag", 6)},
        7: {}, 8: {},
        9: {"maxDate": start},
        10: {"month": rng.randrange(1, 13)},
        11: {"countryName": name("country", 3), "workFromYear": rng.randrange(2003, 2008)},
        12: {"tagClassName": rng.choice((name("class", 4), name("tag", 6)))},
    }
    for n, params in complex_.items():
        yield f"interactive-complex-{n}", {"personId": person(), **params}
    for n in (13, 14):
        yield f"interactive-complex-{n}", {"person1Id": a, "person2Id": b}
    for n in (1, 2, 3):
        yield f"interactive-short-{n}", {"personId": person()}
    for n in (4, 5, 6, 7):
        yield f"interactive-short-{n}", {"messageId": rng.choice(ids("message"))}


def reciprocal(edges):
    return edges + [(b, t, a, p) for a, t, b, p in edges if t == "KNOWS"]


def load(db, nodes, edges):
    db.run("MATCH (n) DETACH DELETE n")
    db.run("CYPHER 25 UNWIND $x AS x CREATE (n:$(x[1])) SET n = x[2], n.key = x[0]",
           {"x": [[f"{k}{i}", labels, p] for (k, i), (labels, p) in nodes.items()]})
    db.run("CYPHER 25 UNWIND $x AS x MATCH (a {key: x[0]}) MATCH (b {key: x[2]}) "
           "CREATE (a)-[r:$(x[1])]->(b) SET r = x[3]",
           {"x": [[f"{a[0]}{a[1]}", t, f"{b[0]}{b[1]}", p] for a, t, b, p in edges]})


def literal(v):
    if isinstance(v, str):
        return f"'{v}'"
    if isinstance(v, list):
        return "[" + ", ".join(map(literal, v)) + "]"
    return str(v)


def insert(nodes, edges):
    """One INSERT of the whole graph."""
    record = lambda p: "{" + ", ".join(f"`{k}`: {literal(v)}" for k, v in p.items()) + "}" if p else ""
    name = {key: f"n{i}" for i, key in enumerate(nodes)}
    parts = [f"({name[key]}:{'&'.join(labels)} {record(p)})" for key, (labels, p) in nodes.items()]
    parts += [f"({name[a]})-[:{t} {record(p)}]->({name[b]})" for a, t, b, p in edges]
    return "INSERT " + ", ".join(parts)


def same(name, columns, rows, wide, published):
    """Whether the published `rows` are those of lpg's text, `wide`, which may
    have more columns (its sort keys)."""
    at = [wide[0].index(c) for c in columns]
    # The driver compares the lists of a row as sets. The published IC1 gives
    # `[[null, null, null]]` for a friend without university or company (its
    # CASE compares with NULL), where the validation set has `[]`.
    plain = lambda v: (
        sorted(repr(x) for x in v if x != [None] * 3) if isinstance(v, list) and "14" not in name else v
    )
    ours = [repr([plain(r[i]) for i in at]) for r in wide[1]]
    theirs = [repr([plain(v) for v in r]) for r in published]
    if name in UNORDERED:
        weights = [r[columns.index("pathWeight")] for r in wide[1]]
        assert weights == sorted(weights, reverse=True)
        return collections.Counter(ours) == collections.Counter(theirs)
    return ours == theirs


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bolt", required=True)
    parser.add_argument("--queries", type=pathlib.Path, required=True)
    parser.add_argument("--graphs", type=int, default=40)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--statements", type=pathlib.Path)
    args = parser.parse_args()
    host, _, port = args.bolt.partition(":")
    db = bolt.Connection(host, int(port or 7687))
    rng = random.Random(args.seed)
    out = open(args.statements, "w") if args.statements else None
    runs, full, differ = collections.Counter(), collections.Counter(), collections.Counter()
    for n in range(args.graphs):
        nodes, edges = graph(rng)
        both = reciprocal(edges)
        cases = [case for _ in range(3) for case in reads(rng, nodes)]
        load(db, nodes, edges)
        published = []
        for name, params in cases:
            text = (args.queries / f"{name}.cypher").read_text()
            text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
            # IS7 compares an edge with NULL in a simple CASE, which Neo4j
            # 2026.09.0 never takes for equal: it answers true even when the
            # two persons do not know each other. The LDBC specification and
            # the validation set want false.
            text = re.sub(r"CASE r\s+WHEN null THEN false\s+ELSE true\s+END", "r IS NOT NULL", text)
            published.append(db.run("CYPHER 5 " + text, params)[:2])
        load(db, nodes, both)
        setup = insert(nodes, both)
        for (name, params), (columns, rows) in zip(cases, published):
            text = (GQL / f"{name}.gql").read_text()
            text = re.sub(r"/\*.*?\*/", "", text, flags=re.S).strip()
            wide = db.run("CYPHER 25 " + translate.cypher(text), params)[:2]
            runs[name] += 1
            full[name] += bool(rows)
            if not same(name, columns, rows, wide, rows):
                differ[name] += 1
                if differ[name] == 1:
                    print(f"graph {n} {name} {params}\n  published {rows}\n  lpg's text {wide}")
            if out:
                stated = re.sub(r"\$(\w+)", lambda m: literal(params[m[1]]), text)
                out.write(json.dumps({"setup": [setup], "text": stated}) + "\n")
    db.run("MATCH (n) DETACH DELETE n")
    print("query\truns\twith rows\tdiffer")
    for name in runs:
        print(f"{name}\t{runs[name]}\t{full[name]}\t{differ[name]}")
    sys.exit(bool(differ))


if __name__ == "__main__":
    main()
