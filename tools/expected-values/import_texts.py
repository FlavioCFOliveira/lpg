#!/usr/bin/env python3
"""What `neo4j-admin database import` makes of the texts of a CSV column.

  import_texts.py --image neo4j:2026.09.0-community --name lpg-expect-import

Imports each text of `src/ops/bulk/tests/import-texts.tsv` alone, in a
container of its own, reads the stored value back from the server and
writes the third column of the table: the value in the lexical form of
TS-21, `-` for no value or `refused`. The fourth column is the project's:
the value lpg gives where it differs, and why. The test
`ops::bulk::tests::robust::import_texts_give_the_values_of_neo4j` holds lpg
to the table. Exits 1 when a value in the table was not Neo4j's.
"""

import argparse
import json
import pathlib
import re
import subprocess
import sys
import time

import bolt

TABLE = pathlib.Path(__file__).resolve().parents[2] / "src/ops/bulk/tests/import-texts.tsv"


def lexical(v, inside=False):
    """A value of the driver as TS-21 writes it; an instant or a duration
    comes as `(type, toString(value))`."""
    if isinstance(v, list):
        return "[" + ", ".join(lexical(x, True) for x in v) + "]"
    if isinstance(v, tuple):
        kind, x = v
        if kind != "DURATION":
            x = re.sub(r"(^|T)(\d\d:\d\d)(?=[Z+[-]|$)", r"\1\2:00", x)
            x = re.sub(r"Z(?=\[|$)", "+00:00", x)
        return f"{kind} '{x}'" if inside else x
    if isinstance(v, bool):
        return str(v).upper()
    if isinstance(v, float):
        if v != v or v in (float("inf"), float("-inf")):
            return {"nan": "NaN", "inf": "Infinity", "-inf": "-Infinity"}[repr(v)]
        return re.sub(r"e([+-])0*", lambda m: "e" + m[1].strip("+"), repr(v))
    if isinstance(v, str):
        return "'" + v.replace("\\", "\\\\").replace("'", "\\'") + "'"
    return str(v)


TEMPORAL = {"date": "DATE", "time": "ZONED TIME", "localtime": "LOCAL TIME", "duration": "DURATION",
            "datetime": "ZONED DATETIME", "localdatetime": "LOCAL DATETIME"}


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--image", default="neo4j:2026.09.0-community")
    a.add_argument("--name", default="lpg-expect-import")
    o = a.parse_args()
    rows = [l.split("\t") for l in TABLE.read_text().splitlines() if l and not l.startswith("#")]
    rows = [(r + [""] * 4)[:4] for r in rows]

    def docker(*args, **more):
        return subprocess.run(["docker", *args], capture_output=True, text=True, **more)

    docker("run", "-d", "--name", o.name, "--memory", "2500m", "--entrypoint", "sleep", "--user", "neo4j",
           "-e", "HEAP_SIZE=400m", o.image, "3600", check=True)
    try:
        def load(name, header, fields, database):
            """Whether an import of one file is accepted."""
            text = header + "\n" + "".join(f + "\n" for f in fields)
            docker("exec", "-i", o.name, "tee", f"/tmp/{name}", input=text, check=True)
            r = docker("exec", o.name, "neo4j-admin", "database", "import", "full", database,
                       "--overwrite-destination", f"--nodes=/tmp/{name}", "--report-file=/tmp/report")
            return r.returncode == 0

        quoted = lambda t: '"' + t.replace('"', '""') + '"'
        good = []
        for i, (t, text, *_) in enumerate(rows):
            if load("one.csv", f":ID,v:{t}", [f"{i},{quoted(json.loads(text))}"], "one"):
                good.append(i)
        # The accepted texts in one database, a column for each.
        header = ":ID," + ",".join(f"c{i}:{rows[i][0]}" for i in good)
        assert load("all.csv", header, ["0," + ",".join(quoted(json.loads(rows[i][1])) for i in good)], "neo4j")
        docker("exec", "-e", "NEO4J_server_default__listen__address=0.0.0.0", o.name, "bash", "-c",
               "echo dbms.security.auth_enabled=false >> conf/neo4j.conf; "
               "echo server.default_listen_address=0.0.0.0 >> conf/neo4j.conf; "
               "echo server.memory.heap.max_size=800m >> conf/neo4j.conf; neo4j start", check=True)
        ip = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", o.name).stdout.strip()
        for _ in range(60):
            try:
                db = bolt.Connection(ip, 7687)
                break
            except OSError:
                time.sleep(1)
        db.begin()
        got = ["refused"] * len(rows)
        for i in good:
            kind = TEMPORAL.get(rows[i][0].removesuffix("[]"))
            shown = "[x IN n.c | toString(x)]" if "[" in rows[i][0] else "toString(n.c)"
            v = db.run("CYPHER 25 MATCH (n) RETURN " + (shown if kind else "n.c").replace("n.c", f"n.c{i}"))[1][0][0]
            if kind and v is not None:
                v = [(kind, x) for x in v] if isinstance(v, list) else (kind, v)
            got[i] = "-" if v is None else lexical(v)
        db.rollback()
    finally:
        docker("rm", "-f", o.name)
    wrong = 0
    out = [l for l in TABLE.read_text().splitlines() if l.startswith("#")]
    for (t, text, was, ours), now in zip(rows, got):
        if was != now:
            wrong += 1
            print(f"{t} {text}: the table {was!r}, Neo4j {now!r}")
        out.append("\t".join([t, text, now] + ([ours] if ours else [])))
    TABLE.write_text("\n".join(out) + "\n")
    print(f"{len(rows)} texts, {wrong} of the table were not Neo4j's")
    return wrong > 0


if __name__ == "__main__":
    sys.exit(main())
