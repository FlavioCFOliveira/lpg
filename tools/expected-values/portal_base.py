"""Recomputes the figures of the Portal BASE oracle, with no code of lpg.

    portal_base.py [--figures FILE] [--bolt HOST[:PORT]] [--first N] SOURCE...

SOURCE... are the publisher's files (contratos<year>.zip, anuncios<year>.json,
modcontrats<year>.json, entidades.json). The mapping is that of rmp #109
DECISION 1207; prices are exact decimals. The script uses the Python standard
library only.

--figures compares with the file that the ignored test
`write_the_figures_of_the_oracle` writes from the same files.
--bolt loads the first N contracts of the first contracts file into an empty
Neo4j database (which it empties again), runs the queries of the suite there
and compares them with the figures of this script for the same contracts.

Exit status 1 when anything differs.
"""

import argparse
import codecs
import json
import os
import sys
import zipfile
from collections import Counter, defaultdict
from decimal import Decimal, getcontext

getcontext().prec = 60
DAMPING, ITERATIONS = 0.85, 20


def records(path):
    """The records of the JSON array in `path`, one at a time."""
    if path.endswith(".zip"):
        archive = zipfile.ZipFile(path)
        stream = archive.open(archive.namelist()[0])
    else:
        stream = open(path, "rb")
    decode = json.JSONDecoder(parse_float=Decimal, parse_int=Decimal).raw_decode
    text = codecs.getincrementaldecoder("utf-8-sig")()
    buffer, at, started = "", 0, False
    while True:
        chunk = stream.read(1 << 22)
        buffer, at = buffer[at:] + text.decode(chunk, not chunk), 0
        while True:
            while at < len(buffer) and (buffer[at].isspace() or buffer[at] == ","):
                at += 1
            if at == len(buffer):
                break
            if not started:
                assert buffer[at] == "[", path
                started, at = True, at + 1
                continue
            if buffer[at] == "]":
                return
            try:
                record, at = decode(buffer, at)
            except json.JSONDecodeError:
                if not chunk:
                    raise
                break
            yield record
        if not chunk:
            raise ValueError(f"{path}: the array does not end")


def text_of(value):
    return (value.strip() or None) if isinstance(value, str) else None


def entity(record, nif, name, country):
    key = text_of(record.get(nif))
    if key and key != "-":
        return key
    return f"~{text_of(record.get(country)) or ''}~{text_of(record.get(name)) or ''}"


def price_of(record):
    value = record.get("precoContratual")
    if isinstance(value, str):
        value = Decimal(value.strip()) if value.strip() else None
    return value


def entities(record, field, *names):
    return sorted({entity(e, *names) for e in record.get(field) or []})


def contract(record):
    """What the mapping takes from one contract."""
    contracting = ("nifEntContrato", "descEntContrato", "codPaisEntContrato")
    kind = record.get("tipoprocedimento")
    return {
        "id": record["idcontrato"].strip(),
        "price": price_of(record),
        "year": int(record["Ano"]),
        "procedure": text_of(record.get("idprocedimento")),
        "kind": kind if text_of(kind) else None,
        "announcement": text_of(record.get("IDAnuncio")),
        "CONTRACTS": entities(record, "adjudicante", *contracting),
        "AWARDED_TO": entities(record, "adjudicatarios", *contracting),
        "INVITED_TO": entities(
            record, "entidadesConvidadas", "NIPCEntidade", "Entidade", "AliasPais"
        ),
        "HAS_CPV": sorted(
            {c for c in (text_of(v.get("cpvID")) for v in record.get("CPV") or []) if c}
        ),
        "IN_NUTS": sorted(
            {n.split(" - ")[0].strip() for n in map(text_of, record.get("NUTs") or []) if n}
        ),
        "EXECUTED_AT": sorted(
            {p for p in map(text_of, record.get("localExecucao") or []) if p}
        ),
    }


def plain(value):
    """The canonical decimal text: no exponent, no trailing zero."""
    text = format(value, "f")
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return "0" if text in ("-0", "") else text


class Tallies:
    """Contracts and the sum of their prices, by key."""

    def __init__(self):
        self.n, self.sum = Counter(), defaultdict(Decimal)

    def add(self, key, price):
        self.n[key] += 1
        self.sum[key] += price or 0

    def table(self):
        return {k: [n, plain(self.sum[k])] for k, n in self.n.items()}


def figures(contracts, announcements=(), modified=(), listed=()):
    everything = Tallies()
    sides = {"CONTRACTS": Tallies(), "AWARDED_TO": Tallies(), "IN_NUTS": Tallies()}
    division, division_contracts = Tallies(), Counter()
    labels = defaultdict(set)
    types, years, cited, pairs = Counter(), Counter(), set(), []
    for c in contracts:
        assert c["id"] not in labels["Contract"], c["id"]
        labels["Contract"].add(c["id"])
        everything.add("", c["price"])
        for side, tallies in sides.items():
            for key in c[side]:
                tallies.add(key, c["price"])
        for name in ("CONTRACTS", "AWARDED_TO", "INVITED_TO"):
            labels["Entity"].update(c[name])
        labels["CPV"].update(c["HAS_CPV"])
        labels["NUTS"].update(c["IN_NUTS"])
        labels["Location"].update(c["EXECUTED_AT"])
        for name in (*sides, "INVITED_TO", "HAS_CPV", "EXECUTED_AT"):
            types[name] += len(c[name])
        if c["procedure"]:
            labels["Procedure"].add(c["procedure"])
            types["OF_PROCEDURE"] += 1
            years[(c["kind"], c["year"])] += 1
            if c["announcement"]:
                cited.add((c["announcement"], c["procedure"]))
        for code in c["HAS_CPV"]:
            division.add(code[:2], c["price"])
        division_contracts.update({code[:2] for code in c["HAS_CPV"]})
        awarded = c["AWARDED_TO"]
        pairs += [(a, b) for i, a in enumerate(awarded) for b in awarded[i + 1 :]]
    labels["Entity"].update(listed)
    labels["Announcement"].update(announcements)
    types["ANNOUNCES"] = sum(a in labels["Announcement"] for a, _ in cited)
    types["MODIFIES"] = sum(m in labels["Contract"] for m in modified)
    counts = {k: len(v) for k, v in labels.items()} | {"Modification": len(modified)}
    awardees = sides["AWARDED_TO"].table()
    return {
        "contracts": [everything.n[""], plain(everything.sum[""])],
        "labels": {k: v for k, v in counts.items() if v},
        "types": {k: v for k, v in types.items() if v},
        "contracting": sides["CONTRACTS"].table(),
        "awardees": awardees,
        "divisions": {
            k: [n, division_contracts[k], s] for k, (n, s) in division.table().items()
        },
        "nuts": sides["IN_NUTS"].table(),
        "procedure_years": sorted(
            ([k, y, n] for (k, y), n in years.items()), key=lambda r: (r[0] or "", r[1])
        ),
        "awardee_degrees": {
            str(d): n for d, n in Counter(n for n, _ in awardees.values()).items()
        },
        "coaward": coaward(sorted(awardees), pairs),
    }


def coaward(nodes, pairs):
    """Components by union-find; PageRank by its series, 20 terms."""
    parent = {n: n for n in nodes}

    def find(n):
        while parent[n] != n:
            parent[n] = n = parent[parent[n]]
        return n

    degree, links = Counter(), Counter()
    for a, b in pairs:
        degree[a] += 1
        degree[b] += 1
        links[(a, b)] += 1
        links[(b, a)] += 1
        low, high = sorted((find(a), find(b)))
        parent[high] = low
    # rank = (1 - d) * sum over k of (d * M)^k * 1, where M spreads a node's
    # value over its edges (Brin and Page 1998, not normalised).
    term = dict.fromkeys(nodes, 1.0 - DAMPING)
    rank = dict(term)
    for _ in range(1, ITERATIONS):
        following = dict.fromkeys(nodes, 0.0)
        for (a, b), n in links.items():
            following[b] += DAMPING * n * term[a] / degree[a]
        term = following
        for n in nodes:
            rank[n] += term[n]
    return {
        "edges": len(pairs),
        "nodes": {n: [find(n), degree[n], rank[n]] for n in nodes},
    }


def difference(name, want, got, out):
    """Appends what differs between two figures; ranks may differ by 1e-6."""
    if isinstance(want, dict) and isinstance(got, dict):
        for key in sorted(want.keys() | got.keys()):
            difference(f"{name}/{key}", want.get(key), got.get(key), out)
    elif isinstance(want, float) and isinstance(got, float):
        if abs(want - got) > 1e-6:
            out.append((name, want, got))
    elif isinstance(want, list) and isinstance(got, list) and len(want) == len(got):
        for i, (a, b) in enumerate(zip(want, got)):
            difference(f"{name}[{i}]", a, b, out)
    elif want != got:
        out.append((name, want, got))


SUM = "count(*) AS n, sum(c.cents) AS cents"
QUERIES = {
    "contracting": f"MATCH (e:Entity)-[:CONTRACTS]->(c:Contract) RETURN e.key AS k, {SUM}",
    "awardees": f"MATCH (c:Contract)-[:AWARDED_TO]->(e:Entity) RETURN e.key AS k, {SUM}",
    "nuts": f"MATCH (c:Contract)-[:IN_NUTS]->(u:NUTS) RETURN u.key AS k, {SUM}",
    "divisions": "MATCH (c:Contract)-[:HAS_CPV]->(v:CPV) RETURN left(v.key, 2) AS k, "
    "count(*) AS n, count(DISTINCT c.key) AS m, sum(c.cents) AS cents",
}
LABELS = ("Contract", "Entity", "CPV", "NUTS", "Location", "Procedure")
FAR = {
    "CONTRACTS": "Entity",
    "AWARDED_TO": "Entity",
    "INVITED_TO": "Entity",
    "HAS_CPV": "CPV",
    "IN_NUTS": "NUTS",
    "EXECUTED_AT": "Location",
}


def neo4j(address, contracts):
    """The figures of `contracts` as Neo4j's queries give them."""
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import bolt

    host, _, port = address.partition(":")
    db = bolt.Connection(host, int(port or 7687))
    run = lambda text, **params: db.run(text, params)[1]
    assert run("MATCH (n) RETURN count(n)") == [[0]], "the database is not empty"
    try:
        for label in LABELS:
            run(f"CREATE INDEX k_{label} FOR (n:{label}) ON (n.key)")
        rows = [
            [c["id"], int((c["price"] or 0) * 100), c["year"], c["procedure"], c["kind"]]
            for c in contracts
        ]
        assert all(Decimal(r[1]) == (c["price"] or 0) * 100 for r, c in zip(rows, contracts))
        run("UNWIND $rows AS r CREATE (:Contract {key: r[0], cents: r[1], year: r[2]})", rows=rows)
        run(
            "UNWIND $rows AS r WITH r WHERE r[3] IS NOT NULL "
            "MATCH (c:Contract {key: r[0]}) MERGE (p:Procedure {key: r[3]}) "
            "SET p.kind = r[4] CREATE (c)-[:OF_PROCEDURE]->(p)",
            rows=rows,
        )
        for name, label in FAR.items():
            run(
                f"UNWIND $rows AS r MATCH (c:Contract {{key: r[0]}}) "
                f"MERGE (x:{label} {{key: r[1]}}) "
                + ("CREATE (x)-" if name in ("CONTRACTS", "INVITED_TO") else "CREATE (c)-")
                + f"[:{name}]->"
                + ("(c)" if name in ("CONTRACTS", "INVITED_TO") else "(x)"),
                rows=[[c["id"], key] for c in contracts for key in c[name]],
            )
        money = lambda cents: plain(Decimal(cents) / 100)
        out = {
            name: {r[0]: [*r[1:-1], money(r[-1])] for r in run(text)}
            for name, text in QUERIES.items()
        }
        out["contracts"] = [
            [n, money(cents)]
            for n, cents in run("MATCH (c:Contract) RETURN count(*), sum(c.cents)")
        ][0]
        out["labels"] = dict(run("MATCH (n) RETURN labels(n)[0], count(*)"))
        out["types"] = dict(run("MATCH ()-[e]->() RETURN type(e), count(*)"))
        out["procedure_years"] = sorted(
            run(
                "MATCH (c:Contract)-[:OF_PROCEDURE]->(p:Procedure) "
                "RETURN p.kind, c.year, count(*)"
            ),
            key=lambda r: (r[0] or "", r[1]),
        )
        out["awardee_degrees"] = {
            str(d): n
            for d, n in run(
                "MATCH (:Contract)-[:AWARDED_TO]->(e:Entity) WITH e, count(*) AS d "
                "RETURN d, count(*)"
            )
        }
        out["coaward edges"] = run(
            "MATCH (a:Entity)<-[:AWARDED_TO]-(:Contract)-[:AWARDED_TO]->(b:Entity) "
            "WHERE a.key < b.key RETURN count(*)"
        )[0][0]
        return out
    finally:
        run("MATCH (n) DETACH DELETE n")
        for label in LABELS:
            run(f"DROP INDEX k_{label} IF EXISTS")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--figures")
    parser.add_argument("--bolt")
    parser.add_argument("--first", type=int, default=5000)
    parser.add_argument("source", nargs="+")
    args = parser.parse_args()
    named = lambda start: sorted(
        s for s in args.source if os.path.basename(s).startswith(start)
    )
    failed = False

    def report(what, want, got):
        nonlocal failed
        out = []
        difference("", want, got, out)
        leaves = sum(len(v) if isinstance(v, (dict, list)) else 1 for v in want.values())
        print(f"{what}: {leaves} values, {len(out)} differ")
        for row in out[:20]:
            print("  ", *row)
        failed |= bool(out)

    if args.bolt:
        first = []
        for record in records(named("contratos")[0]):
            first.append(contract(record))
            if len(first) == args.first:
                break
        want = figures(first)
        want["coaward edges"] = want.pop("coaward")["edges"]
        report("Neo4j", want, neo4j(args.bolt, first))
    if args.figures:
        announced = {
            r["IDAnuncio"].strip() for s in named("anuncios") for r in records(s)
        }
        modified = [r["idcontrato"].strip() for s in named("modcontrats") for r in records(s)]
        listed = {
            entity(r, "nifEntidade", "desigEntidade", "AliasPais")
            for s in named("entidades")
            for r in records(s)
        }
        contracts = (contract(r) for s in named("contratos") for r in records(s))
        want = figures(contracts, announced, modified, listed)
        with open(args.figures, encoding="utf-8") as f:
            got = json.load(f)
        pagerank = want["coaward"]["nodes"]
        want["coaward nodes"], got["coaward nodes"] = pagerank, got["coaward"].pop("nodes")
        del want["coaward"]["nodes"]
        report("the oracle", want, got)
    sys.exit(failed)


if __name__ == "__main__":
    main()
