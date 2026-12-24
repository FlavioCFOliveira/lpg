#!/usr/bin/env python3
"""Computes the expected results of the LDBC SNB BI suite on Neo4j (rmp #515).

Runs the reference's Cypher (cypher/, copied from ldbc/ldbc_snb_bi @ 47dd38b,
Apache-2.0) on Neo4j 2026.09.0 with APOC and Graph Data Science, in a
container, and writes one JSON object per line:

    {"phase": "initial" | "batch", "variant": "2a", "row": 0,
     "params": ["2012-06-01", ...], "columns": [...], "rows": [[...], ...]}

`params` holds the fields of the parameter file as they are. A date-time in a
row is an ISO 8601 text in UTC. src/suites/ldbc_bi/ reads the file.

    python3 -I expected.py --data DIR --params DIR --out FILE [--rows N]
    python3 -I expected.py --fixture ../../../../src/suites/ldbc_bi/fixture.txt --out FILE

--data    the directory that holds initial_snapshot/, inserts/ and deletes/
          (composite-projected-fk, with quotes, without headers)
--params  the directory that holds bi-1.csv, bi-2a.csv, ...
--fixture a file of the form of fixture.txt, instead of --data and --params
--rows    rows of each parameter file to run (default 10; a run of the
          reference uses 30). When none of them has a result, the rows after
          them run too, and the first three with a result are written: at SF1
          the first row of bi-16a.csv with a result is row 30
--batch   the batch applied between the two phases (default 2012-11-29, the
          one the reference validates)
--work    the parent of the database directory (default: the directory of
          --out); it needs persistent storage for SF1
--memory  the memory limit of the containers (default 12g): half is heap, a
          third is page cache

The steps are those of the reference: scripts/import.sh (neo4j-admin import),
ddl/indices.cypher, the projections of BI19 and BI20, the queries, the batch
(benchmark.py: inserted nodes, inserted edges, deleted nodes, deleted edges),
the projections and the queries again. BI15 is run too: lpg cannot express it,
and the suite does not read its lines. A query without the projection of its
precomputation uses the one of the same phase.

The queries go through Neo4j's HTTP Query API with typed JSON, so that
integers, floats and date-times keep their types. Only the port of the host's
loopback address is opened. The container and the database are removed at the
end, and after an error.

Needs Python 3.11, its standard library only, and docker with the image
neo4j:2026.09.0-community; both plugins are inside that image.
"""

import argparse
import csv
import datetime
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

IMAGE = "neo4j:2026.09.0-community"
HERE = pathlib.Path(__file__).resolve().parent
CYPHER = HERE / "cypher"
MEDIA = "application/vnd.neo4j.query.v1.2"

VARIANTS = [
    "1", "2a", "2b", "3", "4", "5", "6", "7", "8a", "8b", "9", "10a", "10b",
    "11", "12", "13", "14a", "14b", "15a", "15b", "16a", "16b", "17", "18",
    "19a", "19b", "20a", "20b",
]

# neo4j/headers/{static,dynamic}/*.csv of the reference.
C = "creationDate:DATETIME"
NODES = [
    ("Place", "static/Place", "id:ID(Place)|name:STRING|url:STRING|:LABEL"),
    ("Organisation", "static/Organisation", "id:ID(Organisation)|:LABEL|name:STRING|url:STRING"),
    ("TagClass", "static/TagClass", "id:ID(TagClass)|name:STRING|url:STRING"),
    ("Tag", "static/Tag", "id:ID(Tag)|name:STRING|url:STRING"),
    ("Forum", "dynamic/Forum", f"{C}|id:ID(Forum)|title:STRING"),
    ("Person", "dynamic/Person",
     f"{C}|id:ID(Person)|firstName:STRING|lastName:STRING|gender:STRING|birthday:DATE"
     "|locationIP:STRING|browserUsed:STRING|speaks:STRING[]|email:STRING[]"),
    ("Message:Comment", "dynamic/Comment",
     f"{C}|id:ID(Comment)|locationIP:STRING|browserUsed:STRING|content:STRING|length:LONG"),
    ("Message:Post", "dynamic/Post",
     f"{C}|id:ID(Post)|imageFile:STRING|locationIP:STRING|browserUsed:STRING|language:STRING"
     "|content:STRING|length:LONG"),
]

# scripts/import.sh: type, directory, start and end ID space, property.
EDGES = [
    ("IS_PART_OF", "static/Place_isPartOf_Place", "Place", "Place", None),
    ("IS_SUBCLASS_OF", "static/TagClass_isSubclassOf_TagClass", "TagClass", "TagClass", None),
    ("IS_LOCATED_IN", "static/Organisation_isLocatedIn_Place", "Organisation", "Place", None),
    ("HAS_TYPE", "static/Tag_hasType_TagClass", "Tag", "TagClass", None),
    ("HAS_CREATOR", "dynamic/Comment_hasCreator_Person", "Comment", "Person", None),
    ("HAS_TAG", "dynamic/Comment_hasTag_Tag", "Comment", "Tag", None),
    ("IS_LOCATED_IN", "dynamic/Comment_isLocatedIn_Country", "Comment", "Place", None),
    ("REPLY_OF", "dynamic/Comment_replyOf_Comment", "Comment", "Comment", None),
    ("REPLY_OF", "dynamic/Comment_replyOf_Post", "Comment", "Post", None),
    ("CONTAINER_OF", "dynamic/Forum_containerOf_Post", "Forum", "Post", None),
    ("HAS_MEMBER", "dynamic/Forum_hasMember_Person", "Forum", "Person", None),
    ("HAS_MODERATOR", "dynamic/Forum_hasModerator_Person", "Forum", "Person", None),
    ("HAS_TAG", "dynamic/Forum_hasTag_Tag", "Forum", "Tag", None),
    ("HAS_INTEREST", "dynamic/Person_hasInterest_Tag", "Person", "Tag", None),
    ("IS_LOCATED_IN", "dynamic/Person_isLocatedIn_City", "Person", "Place", None),
    ("KNOWS", "dynamic/Person_knows_Person", "Person", "Person", None),
    ("LIKES", "dynamic/Person_likes_Comment", "Person", "Comment", None),
    ("LIKES", "dynamic/Person_likes_Post", "Person", "Post", None),
    ("STUDY_AT", "dynamic/Person_studyAt_University", "Person", "Organisation", "classYear"),
    ("WORK_AT", "dynamic/Person_workAt_Company", "Person", "Organisation", "workFrom"),
    ("HAS_CREATOR", "dynamic/Post_hasCreator_Person", "Post", "Person", None),
    ("HAS_TAG", "dynamic/Post_hasTag_Tag", "Post", "Tag", None),
    ("IS_LOCATED_IN", "dynamic/Post_isLocatedIn_Country", "Post", "Place", None),
]

# benchmark.py: the order of a batch.
INSERT_NODES = ["Comment", "Forum", "Person", "Post"]
INSERTS = INSERT_NODES + sorted(e[1].split("/")[1] for e in EDGES if e[1].startswith("dynamic/"))
DELETES = [
    "Comment", "Post", "Forum", "Person",
    "Forum_hasMember_Person", "Person_knows_Person", "Person_likes_Comment", "Person_likes_Post",
]


def note(text):
    print(time.strftime("%H:%M:%S"), text, file=sys.stderr, flush=True)


def parts(directory):
    """The CSV files of a directory, sorted; none if it does not exist."""
    if not directory.is_dir():
        return []
    return sorted(p.name for p in directory.iterdir() if p.name.endswith((".csv", ".csv.gz")))


def write_fixture(source, target):
    """Writes the files of `source` under `target`, as the lpg suite does."""
    out = None
    for line in source.read_text().splitlines():
        if line.startswith("== "):
            path = target / line[3:]
            if not path.suffix:
                path = path / "part-00000.csv"
            path.parent.mkdir(parents=True, exist_ok=True)
            out = path
            out.write_text("")
        elif out is not None:
            with out.open("a") as f:
                f.write(line + "\n")


def typed(value, kind):
    """A parameter as typed JSON: neo4j/queries.py cast_parameter_to_driver_input."""
    if kind in ("ID", "INT", "INT32", "INT64"):
        return {"$type": "Integer", "_value": str(int(value))}
    if kind == "STRING":
        return {"$type": "String", "_value": value}
    if kind == "STRING[]":
        return {"$type": "List", "_value": [typed(v, "STRING") for v in value.split(";")]}
    if kind == "DATE":
        return {"$type": "OffsetDateTime", "_value": f"{value}T00:00:00Z"}
    if kind == "DATETIME":
        return {"$type": "OffsetDateTime", "_value": value}
    raise ValueError(f"parameter type {kind}")


def plain(cell):
    """A typed JSON value as plain JSON; a date-time becomes a text in UTC."""
    kind, value = cell["$type"], cell.get("_value")
    if kind == "Null":
        return None
    if kind == "Integer":
        return int(value)
    if kind == "Float":
        return float(value)
    if kind in ("String", "Boolean"):
        return value
    if kind == "List":
        return [plain(v) for v in value]
    if kind == "Map":
        return {k: plain(v) for k, v in value.items()}
    if kind in ("OffsetDateTime", "ZonedDateTime"):
        at = datetime.datetime.fromisoformat(value.split("[")[0])
        return at.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
    raise ValueError(f"result type {kind}")


class Neo4j:
    """A Neo4j container on an imported database."""

    def __init__(self, data, work, memory):
        self.data, self.work, self.memory = data, work, memory
        self.name = f"lpg-ldbc-bi-{os.getpid()}"
        self.url = None

    def docker(self, *args, **kwargs):
        return subprocess.run(["docker", *args], check=True, text=True, **kwargs)

    def common(self):
        return [
            f"--user={os.getuid()}:{os.getgid()}",
            f"--memory={self.memory}",
            f"--memory-swap={self.memory}",
            f"--volume={self.work / 'data'}:/data",
            f"--volume={self.data}:/import:ro",
        ]

    def load(self):
        headers = self.work / "headers"
        headers.mkdir()
        (self.work / "data").mkdir()
        args = []
        files = [("--nodes", label, path, header) for label, path, header in NODES]
        for ty, path, start, end, prop in EDGES:
            header = f":START_ID({start})|:END_ID({end})"
            if path.startswith("dynamic/"):
                header = f"{C}|{header}"
            if prop:
                header += f"|{prop}:LONG"
            files.append(("--relationships", ty, path, header))
        for option, name, path, header in files:
            entity = path.replace("/", "-")
            (headers / f"{entity}.csv").write_text(header + "\n")
            found = parts(self.data / "initial_snapshot" / path)
            if not found:
                raise SystemExit(f"no file in {self.data / 'initial_snapshot' / path}")
            listed = [f"/headers/{entity}.csv"]
            listed += [f"/import/initial_snapshot/{path}/{f}" for f in found]
            args.append(f"{option}={name}={','.join(listed)}")
        self.docker(
            "run", "--rm", f"--name={self.name}-import", *self.common(),
            f"--volume={headers}:/headers:ro", IMAGE,
            "neo4j-admin", "database", "import", "full", "neo4j",
            "--id-type=INTEGER", "--ignore-empty-strings=true", "--bad-tolerance=0",
            "--delimiter=|", "--report-file=/data/import.report", *args,
            stdout=sys.stderr,
        )

    def start(self):
        amount, unit = int(self.memory[:-1]), self.memory[-1].lower()
        megabytes = amount * {"g": 1024, "m": 1}[unit]
        (self.work / "plugins").mkdir()
        self.docker(
            "run", "--detach", f"--name={self.name}", *self.common(),
            "--publish=127.0.0.1::7474",
            f"--volume={self.work / 'plugins'}:/plugins",
            "--env=NEO4J_AUTH=none",
            '--env=NEO4J_PLUGINS=["apoc", "graph-data-science"]',
            "--env=NEO4J_dbms_security_procedures_unrestricted=gds.*,apoc.*",
            f"--env=NEO4J_server_memory_heap_initial__size={megabytes // 2}m",
            f"--env=NEO4J_server_memory_heap_max__size={megabytes // 2}m",
            f"--env=NEO4J_server_memory_pagecache_size={megabytes // 3}m",
            IMAGE, stdout=subprocess.DEVNULL,
        )
        port = self.docker(
            "port", self.name, "7474/tcp", stdout=subprocess.PIPE
        ).stdout.splitlines()[0].rsplit(":", 1)[1]
        self.url = f"http://127.0.0.1:{port}/db/neo4j/query/v2"
        deadline = time.monotonic() + 300
        while True:
            try:
                self.run("RETURN 1 AS one")
                break
            except (OSError, urllib.error.URLError):
                if time.monotonic() > deadline:
                    raise
                time.sleep(2)
        versions = self.run(
            "CALL dbms.components() YIELD name, versions "
            "RETURN name, versions[0] AS version, gds.version() AS gds, apoc.version() AS apoc"
        )
        note(f"Neo4j is ready: {versions[1]}")

    def run(self, statement, parameters=None):
        """The columns and rows of a statement, run in its own transaction."""
        body = {"statement": statement, "parameters": parameters or {}}
        request = urllib.request.Request(
            self.url, json.dumps(body).encode(),
            {"Content-Type": MEDIA, "Accept": MEDIA},
        )
        try:
            with urllib.request.urlopen(request) as response:
                answer = json.load(response)
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"HTTP {e.code}: {e.read().decode(errors='replace')}") from None
        if answer.get("errors"):
            raise RuntimeError(json.dumps(answer["errors"]))
        data = answer["data"]
        return data["fields"], [[plain(c) for c in row] for row in data["values"]]

    def collect(self):
        """Collects the garbage of the server. Graph Data Science refuses a
        run whose estimate is above the free heap, and garbage is not free."""
        self.docker(
            "exec", self.name, "sh", "-c",
            "for p in $(jcmd -l | grep -v JCmd | cut -d' ' -f1); do jcmd $p GC.run || exit 1; done",
            stdout=subprocess.DEVNULL,
        )

    def stop(self):
        for name in (self.name, f"{self.name}-import"):
            subprocess.run(
                ["docker", "rm", "--force", "--volumes", name],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False,
            )


def cypher(name):
    return (CYPHER / name).read_text()


def without_comments(text):
    """The text without its `//` comment lines, split at `;`."""
    lines = [l for l in text.splitlines() if not l.lstrip().startswith("//")]
    return [s.strip() for s in "\n".join(lines).split(";") if s.strip()]


def precompute(db):
    db.collect()
    for n in (19, 20):
        db.run(cypher(f"precompute/BI{n}-drop.cypher"))
        db.run(cypher(f"precompute/BI{n}-create.cypher"))


def apply_batch(db, data, date):
    for kind, prefix, entities in (("inserts", "ins", INSERTS), ("deletes", "del", DELETES)):
        for entity in entities:
            statement = cypher(f"updates/{prefix}-{entity}.cypher")
            for file in parts(data / kind / "dynamic" / entity / f"batch_id={date}"):
                db.run(statement, {
                    "batch": typed(f"batch_id={date}", "STRING"),
                    "csv_file": typed(file, "STRING"),
                })


def queries(db, phase, params, limit, out):
    for variant in VARIANTS:
        path = params / f"bi-{variant}.csv"
        if not path.is_file():
            note(f"BI{variant}: no parameter file, left out")
            continue
        statement = cypher(f"BI{variant.rstrip('ab')}.cypher")
        with path.open(newline="") as f:
            table = csv.reader(f, delimiter="|")
            header = [h.split(":", 1) for h in next(table)]
            rows = list(table)
        if "gds." in statement:
            db.collect()
        started, count, empty = time.monotonic(), 0, 0
        for i, row in enumerate(rows):
            # The rows after the limit only look for results.
            if i >= limit and count - empty >= (3 if empty >= limit else 1):
                break
            values = {name: typed(v, kind) for (name, kind), v in zip(header, row, strict=True)}
            try:
                columns, result = db.run(statement, values)
            except RuntimeError as e:
                raise SystemExit(f"BI{variant} row {i} {row}: {e}") from None
            if i >= limit and not result:
                continue
            count += 1
            empty += not result
            line = {"phase": phase, "variant": variant, "row": i, "params": row,
                    "columns": columns, "rows": result}
            out.write(json.dumps(line, ensure_ascii=False) + "\n")
        note(f"{phase} BI{variant}: {count} results, {empty} empty, "
             f"{time.monotonic() - started:.1f} s")


def main():
    parser = argparse.ArgumentParser(usage=__doc__)
    parser.add_argument("--data", type=pathlib.Path)
    parser.add_argument("--params", type=pathlib.Path)
    parser.add_argument("--fixture", type=pathlib.Path)
    parser.add_argument("--out", type=pathlib.Path, required=True)
    parser.add_argument("--rows", type=int, default=10)
    parser.add_argument("--batch", default="2012-11-29")
    parser.add_argument("--work", type=pathlib.Path)
    parser.add_argument("--memory", default="12g")
    args = parser.parse_args()
    if bool(args.fixture) == bool(args.data and args.params):
        parser.error("give --fixture, or --data and --params")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    parent = (args.work or args.out.parent).resolve()
    work = pathlib.Path(tempfile.mkdtemp(prefix="ldbc-bi-neo4j-", dir=parent))
    db = None
    try:
        data, params = args.data, args.params
        if args.fixture:
            data = work / "fixture"
            write_fixture(args.fixture, data)
            params = data / "parameters"
        data = data.resolve()
        db = Neo4j(data, work, args.memory)
        note("importing the initial snapshot")
        db.load()
        db.start()
        for statement in without_comments(cypher("indices.cypher")):
            db.run(statement)
        db.run("CALL db.awaitIndexes(3600)")
        note("indexes online")
        partial = args.out.with_name(args.out.name + ".part")
        with partial.open("w") as out:
            precompute(db)
            queries(db, "initial", params, args.rows, out)
            apply_batch(db, data, args.batch)
            note(f"batch {args.batch} applied")
            precompute(db)
            queries(db, "batch", params, args.rows, out)
        partial.replace(args.out)
        note(f"written: {args.out}")
    finally:
        if db is not None:
            db.stop()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
