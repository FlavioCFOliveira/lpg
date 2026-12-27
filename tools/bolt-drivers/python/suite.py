"""The scenarios of ../scenarios.json with the official Python driver.

    suite.py --address host:port --user u --password p --dialect cypher|gql|memgraph
             --database name --inputs inputs.json --phase auth|noauth|generated --out file
"""

import argparse
import asyncio
import base64
import json
import logging
import sys
import threading
import time
import traceback
import warnings
from pathlib import Path

import neo4j
from neo4j import (READ_ACCESS, AsyncGraphDatabase, Bookmarks, GraphDatabase,
                   NotificationMinimumSeverity, Query, basic_auth, custom_auth)

from norm import Norm, error, scrub, summary, to_driver

HERE = Path(__file__).resolve().parent.parent
SCENARIOS = {}


def scenario(name):
    def add(f):
        SCENARIOS[name] = f
        return f
    return add


class NotInDialect(Exception):
    pass


class Suite:
    def __init__(self, a):
        self.a = a
        self.queries = json.loads((HERE / "queries.json").read_text())["queries"]
        self.inputs = json.loads(Path(a.inputs).read_text())
        self.auth = None if a.phase == "noauth" else (a.user, a.password)
        self.d = self.driver()
        self.n = Norm()

    def driver(self, scheme="bolt", auth=..., **k):
        return GraphDatabase.driver(
            f"{scheme}://{self.a.address}", auth=self.auth if auth is ... else auth,
            max_transaction_retry_time=20, notifications_min_severity=k.pop("severity", None),
            warn_notification_severity="OFF", **k)

    def q(self, key):
        """The text of a statement in the server's dialect."""
        e = self.queries[key]
        text = e.get(self.a.dialect, e.get("text"))
        if text is None:
            raise NotInDialect(e["why"])
        return text

    def session(self, **k):
        return self.d.session(**k)

    def run(self, key, session=None, **p):
        """Runs one statement to its end: its rows."""
        if session is not None:
            return [[self.n(v) for v in r.values()] for r in session.run(self.q(key), p)]
        with self.session() as s:
            return self.run(key, s, **p)

    def wipe(self):
        """Empties the graph. A transaction that an earlier scenario left
        running may hold its locks: it gets 30 s to end."""
        until = time.monotonic() + 30
        while True:
            try:
                return self.run("wipe")
            except neo4j.exceptions.Neo4jError as e:
                if not e.is_retryable() or time.monotonic() > until:
                    raise
                time.sleep(0.2)

    def k(self, i, session=None):
        return self.run("get_k", session, i=i)[0][0]

    def count(self):
        return int(self.run("count_n")[0][0]["int"])

    def numbers(self, n, start=1):
        self.run("insert_many", l=list(range(start, start + n)))


def attempt(f, *a, **k):
    """The result of f, or the normal form of its error."""
    try:
        return f(*a, **k)
    except NotInDialect:
        raise
    except Exception as e:  # noqa: BLE001: every error is an observation.
        return error(e)


def outcome(f, *a, **k):
    r = attempt(f, *a, **k)
    return r if isinstance(r, dict) and "error" in r else "ok"


# Connection

def info(s, d):
    i = d.get_server_info()
    return {"agent": i.agent, "protocol": list(i.protocol_version),
            "address_is_the_one_given": f"{i.address[0]}:{i.address[1]}" == s.a.address}


@scenario("connect.bolt")
def _(s):
    return info(s, s.d)


@scenario("connect.neo4j")
def _(s):
    with s.driver("neo4j") as d:
        out = info(s, d)
        with d.session() as x:
            out["write"] = x.execute_write(lambda t: t.run(s.q("insert_n_return"), i=1).values())[0][0]
        with d.session(default_access_mode=READ_ACCESS) as x:
            r = x.run(s.q("count_n"))
            out["read"] = r.values()[0][0]
            out["database"] = r.consume().database
        return out


@scenario("connect.neo4j_database")
def _(s):
    with s.driver("neo4j") as d, d.session(database=s.a.database) as x:
        r = x.run(s.q("one"))
        return {"rows": r.values(), "database": r.consume().database}


@scenario("connect.neo4j_unknown_database")
def _(s):
    with s.driver("neo4j") as d, d.session(database="nosuchdb") as x:
        return attempt(lambda: x.run(s.q("one")).values())


@scenario("connect.execute_query")
def _(s):
    r = s.d.execute_query(s.q("insert_n_return"), i=7)
    return {"keys": r.keys, "rows": [s.n(list(x.values())) for x in r.records],
            "summary": summary(r.summary)}


# Authentication

def login(s, auth, scheme="bolt"):
    with s.driver(scheme, auth) as d:
        return attempt(lambda: d.verify_connectivity() or "ok")


@scenario("auth.basic")
def _(s):
    return login(s, (s.a.user, s.a.password))


@scenario("auth.wrong_password")
def _(s):
    return {"bolt": login(s, (s.a.user, "wrong-password"))}


@scenario("auth.unknown_user")
def _(s):
    return {"bolt": login(s, ("nobody", "wrong-password")),
            "neo4j": login(s, ("nobody", "wrong-password"), "neo4j")}


@scenario("auth.none_refused")
def _(s):
    return login(s, None)


@scenario("auth.unknown_scheme")
def _(s):
    return login(s, custom_auth("u", "c", "", "nosuchscheme"))


@scenario("auth.verify")
def _(s):
    return {"right": attempt(s.d.verify_authentication, basic_auth(s.a.user, s.a.password)),
            "wrong": attempt(s.d.verify_authentication, basic_auth("nobody", "wrong-password"))}


@scenario("auth.session")
def _(s):
    with s.driver() as d:
        d.verify_connectivity()
        out = []
        for auth in (basic_auth(s.a.user, s.a.password, "native"), None):
            with d.session(auth=auth) as x:
                out.append(attempt(lambda: x.run(s.q("one")).values()))
        return out


@scenario("auth.session_wrong")
def _(s):
    with s.driver() as d:
        d.verify_connectivity()
        out = []
        for auth in (basic_auth("nobody", "wrong-password"), None):
            with d.session(auth=auth) as x:
                out.append(attempt(lambda: x.run(s.q("one")).values()))
        return out


# Values

@scenario("value.scalar_literals")
def _(s):
    return s.run("scalar_literals")


@scenario("value.temporal_literals")
def _(s):
    return attempt(s.run, "temporal_literals")


@scenario("value.vector_literal")
def _(s):
    return attempt(s.run, "vector_literal")


@scenario("value.uuid_literal")
def _(s):
    return attempt(s.run, "uuid_literal")


@scenario("value.elements")
def _(s):
    return s.run("insert_element_values")


@scenario("value.path")
def _(s):
    s.run("insert_element_values")
    return {k: s.run(k) for k in ("path", "path_reversed", "path_zero")}


@scenario("value.path_undirected")
def _(s):
    s.run("insert_undirected")
    return {k: s.run(k) for k in ("path_undirected", "path_undirected_reversed", "path_undirected_loop")}


@scenario("value.elements_nested")
def _(s):
    s.run("insert_element_values")
    return s.run("elements_nested")


@scenario("value.node_as_parameter")
def _(s):
    with s.session() as x:
        node = x.run(s.q("insert_element_values")).single()[0]
        return attempt(s.run, "echo", x, v=node)


def value_param(typed):
    def f(s):
        return attempt(lambda: s.run("echo", v=to_driver(typed))[0][0])
    return f


# Transactions

@scenario("tx.autocommit")
def _(s):
    s.run("insert_n", i=1)
    return s.run("read_n")


@scenario("tx.autocommit_unconsumed")
def _(s):
    with s.session() as x:
        x.run(s.q("insert_n"), i=1)
    with s.session() as x:
        x.run(s.q("insert_n_return"), i=2)
    return s.run("read_n")


@scenario("tx.commit")
def _(s):
    with s.session() as x, x.begin_transaction() as t:
        t.run(s.q("insert_n"), i=1).consume()
        out = {"inside": s.run("read_n", t), "outside": s.run("read_n")}
        t.commit()
    out["after"] = s.run("read_n")
    return out


@scenario("tx.rollback")
def _(s):
    with s.session() as x, x.begin_transaction() as t:
        t.run(s.q("insert_n"), i=1).consume()
        t.rollback()
    return s.count()


@scenario("tx.close")
def _(s):
    with s.session() as x:
        t = x.begin_transaction()
        t.run(s.q("insert_n"), i=1).consume()
        t.close()
        return {"count": s.count(), "session_goes_on": s.run("one", x)}


@scenario("tx.session_close")
def _(s):
    with s.session() as x:
        x.begin_transaction().run(s.q("insert_n"), i=1)
    return s.count()


@scenario("tx.run_after_commit")
def _(s):
    with s.session() as x:
        t = x.begin_transaction()
        t.commit()
        return {"run": outcome(t.run, s.q("one")), "commit": outcome(t.commit)}


@scenario("tx.second_begin")
def _(s):
    with s.session() as x:
        with x.begin_transaction():
            out = outcome(x.begin_transaction)
        return out


@scenario("tx.repeatable_read")
def _(s):
    s.run("insert_n", i=1)
    s.run("set_n", i=1, k=1)
    with s.session() as x, x.begin_transaction() as t:
        first = s.k(1, t)
        s.run("set_n", i=1, k=2)
        second = s.k(1, t)
        return {"first": first, "second": second, "commit": outcome(t.commit)}


@scenario("tx.gql_statements")
def _(s):
    out = {k: attempt(s.run, k) for k in
           ("gql_start_transaction", "gql_commit", "gql_rollback", "gql_session_set", "gql_session_close")}
    with s.session() as x:
        out["commit_inside_a_transaction"] = attempt(s.run, "gql_commit", x.begin_transaction())
    return out


# Streams

@scenario("stream.small_fetch")
def _(s):
    with s.session(fetch_size=7) as x:
        got = [r[0] for r in x.run(s.q("range"), l=list(range(5000)))]
    return {"rows": len(got), "in_order": got == list(range(5000))}


@scenario("stream.fetch_all")
def _(s):
    with s.session(fetch_size=-1) as x:
        got = [r[0] for r in x.run(s.q("range"), l=list(range(5000)))]
    return {"rows": len(got), "in_order": got == list(range(5000))}


@scenario("stream.partial_consume")
def _(s):
    with s.session(fetch_size=2) as x:
        r = x.run(s.q("range"), l=list(range(5000)))
        got = [next(r)[0] for _ in range(3)]
        return {"read": got, "summary": summary(r.consume()), "next": s.run("one", x)}


@scenario("stream.partial_next_run")
def _(s):
    with s.session(fetch_size=2) as x:
        r = x.run(s.q("range"), l=list(range(5000)))
        got = [next(r)[0] for _ in range(3)]
        second = s.run("one", x)
        # What the first result still gives is the driver's choice.
        return {"read": got, "next": second}


@scenario("stream.several_open")
def _(s):
    with s.session(fetch_size=2) as x, x.begin_transaction() as t:
        open_ = [t.run(s.q("range"), l=[b + i for i in range(7)]) for b in (0, 10, 20)]
        got = [[next(r)[0] for r in open_] for _ in range(7)]
        return {"turns": got, "commit": outcome(t.commit)}


@scenario("stream.empty")
def _(s):
    with s.session() as x:
        r = x.run(s.q("empty"))
        return {"keys": list(r.keys()), "rows": r.values(), "summary": summary(r.consume())}


@scenario("stream.columns")
def _(s):
    with s.session() as x:
        r = x.run(s.q("columns"))
        return {"keys": list(r.keys()), "rows": r.values()}


@scenario("stream.duplicate_columns")
def _(s):
    return attempt(s.run, "duplicate_columns")


@scenario("stream.large_value")
def _(s):
    text = "é0123456789abcde" * 65536
    with s.session() as x:
        got = x.run(s.q("echo"), v=text).single()[0]
    return {"bytes": len(got.encode()), "equal": got == text}


@scenario("stream.many_columns")
def _(s):
    p = {f"p{i}": i for i in range(300)}
    with s.session() as x:
        r = x.run("RETURN " + ", ".join(f"$p{i} AS c{i}" for i in range(300)), p)
        row = r.single()
        return {"keys": len(row.keys()), "equal": list(row.values()) == list(range(300))}


# Summaries

def summarise(s, key, driver=None, **p):
    with (driver or s.d).session() as x:
        return summary(x.run(s.q(key), p).consume())


@scenario("summary.insert")
def _(s):
    return {"node": summarise(s, "insert_n", i=1), "graph": summarise(s, "insert_element_values")}


@scenario("summary.insert_return")
def _(s):
    return summarise(s, "insert_n_return", i=1)


@scenario("summary.set")
def _(s):
    s.numbers(2)
    return {"property": summarise(s, "set_n", i=1, k=5), "no_match": summarise(s, "set_n", i=9, k=5),
            "same_value": summarise(s, "set_n", i=1, k=5), "label": summarise(s, "set_label"),
            "remove": summarise(s, "remove_label_property")}


@scenario("summary.delete")
def _(s):
    s.run("insert_element_values")
    return summarise(s, "detach_delete_n")


@scenario("summary.read")
def _(s):
    return {"no_rows": summarise(s, "empty"), "rows": summarise(s, "one")}


@scenario("summary.schema")
def _(s):
    try:
        return summarise(s, "schema_change")
    finally:
        if s.q("schema_undo"):
            s.run("schema_undo")


@scenario("summary.notification")
def _(s):
    return summarise(s, "unknown_label")


@scenario("summary.warning")
def _(s):
    return summarise(s, "sum_with_null")


@scenario("summary.cartesian")
def _(s):
    s.numbers(2)
    return summarise(s, "cartesian")


@scenario("summary.notifications_off")
def _(s):
    s.numbers(2)
    with s.driver(severity=NotificationMinimumSeverity.OFF) as d:
        return attempt(summarise, s, "unknown_label", d)


@scenario("summary.notifications_severity")
def _(s):
    s.numbers(2)
    with s.driver(severity=NotificationMinimumSeverity.WARNING) as d:
        return {"warning": attempt(summarise, s, "unknown_label", d),
                "information": attempt(summarise, s, "cartesian", d)}


# Errors

for name, key, p in [
        ("syntax", "syntax_error", {}), ("missing_parameter", "missing_parameter", {}),
        ("type", "type_error", {}), ("type_runtime", "type_error_runtime", {"v": True}),
        ("division", "division", {"v": 0}), ("unknown_function", "unknown_function", {}),
        ("unknown_variable", "unknown_variable", {}), ("unknown_procedure", "unknown_procedure", {})]:
    scenario(f"error.{name}")(lambda s, key=key, p=p: attempt(s.run, key, **p))


@scenario("error.mid_stream")
def _(s):
    with s.session(fetch_size=2) as x:
        got, r = [], attempt(x.run, s.q("division_mid_stream"), l=[1] * 10 + [0, 1])
        if isinstance(r, dict):
            return {"at": "run", **r}
        end = attempt(lambda: [got.append(row[0]) for row in r])
        return {"at": "stream", "rows_before": len(got), **end}


@scenario("error.constraint")
def _(s):
    if s.q("constraint_create"):
        s.run("constraint_create")
    s.run("constraint_insert", k=1)
    out = {"autocommit": attempt(s.run, "constraint_insert", k=1)}
    with s.session() as x:
        t = x.begin_transaction()
        out["statement"] = outcome(lambda: t.run(s.q("constraint_insert"), k=1).consume())
        out["commit"] = outcome(t.commit)
    return out


@scenario("error.delete_connected")
def _(s):
    s.run("insert_element_values")
    return attempt(s.run, "delete_n")


@scenario("error.in_schema")
def _(s):
    if s.q("create_schema"):
        s.run("create_schema")
    try:
        return attempt(s.run, "unknown_variable_in_schema")
    finally:
        if s.q("drop_schema"):
            s.run("drop_schema")


@scenario("error.empty_text")
def _(s):
    with s.session() as x:
        return {"empty": attempt(lambda: x.run("").values()), "space": attempt(lambda: x.run(" ").values())}


@scenario("error.connection_after")
def _(s):
    with s.driver(max_connection_pool_size=1) as d, d.session() as x:
        first = outcome(lambda: x.run(s.q("syntax_error")).consume())
        return {"failed": "error" in first, "same_session": x.run(s.q("one")).values(),
                "explicit": x.execute_read(lambda t: t.run(s.q("one")).values())}


@scenario("error.in_transaction")
def _(s):
    with s.session() as x:
        t = x.begin_transaction()
        t.run(s.q("insert_n"), i=1).consume()
        out = {"failure": "error" in outcome(lambda: t.run(s.q("division"), v=0).consume()),
               "next_run": outcome(lambda: t.run(s.q("one")).consume()), "commit": outcome(t.commit)}
        out["session_goes_on"] = s.run("one", x)
    out["stored"] = s.count()
    return out


# Bookmarks

@scenario("bookmark.commit")
def _(s):
    out = {}
    with s.session() as x:
        marks = lambda: x.last_bookmarks().raw_values
        out["new_session"] = len(marks())
        with x.begin_transaction() as t:
            t.run(s.q("insert_n"), i=1)
            t.commit()
        a = marks()
        x.run(s.q("insert_n"), i=2).consume()
        b = marks()
        x.run(s.q("one")).consume()
        c = marks()
        with x.begin_transaction() as t:
            t.run(s.q("insert_n"), i=3)
            t.rollback()
        d = marks()
        attempt(lambda: x.run(s.q("syntax_error")).consume())
        e = marks()
        out |= {"commit": len(a), "autocommit": len(b), "autocommit_new": a != b, "read": len(c),
                "read_new": b != c, "rollback_new": c != d, "failure_new": d != e}
    return out


def marks_of_write(s, i, bookmarks=None):
    with s.session(bookmarks=bookmarks) as x:
        x.run(s.q("insert_n"), i=i).consume()
        return x.last_bookmarks()


@scenario("bookmark.chain")
def _(s):
    b, seen = None, []
    for i in range(1, 6):
        b = marks_of_write(s, i, b)
        with s.session(bookmarks=b) as x:
            seen.append(x.run(s.q("count_n")).single()[0])
    return seen


@scenario("bookmark.several")
def _(s):
    b = marks_of_write(s, 1) + marks_of_write(s, 2)
    with s.session(bookmarks=b) as x:
        return {"given": len(b.raw_values), "count": x.run(s.q("count_n")).single()[0]}


def with_bookmark(s, text):
    """What an auto-commit RUN and a BEGIN answer to a bookmark, and whether
    they took more than a second."""
    out = {}
    for name in ("autocommit", "begin"):
        at = time.monotonic()
        with s.session(bookmarks=Bookmarks.from_raw_values([text])) as x:
            if name == "autocommit":
                out[name] = outcome(lambda: x.run(s.q("one")).consume())
            else:
                out[name] = outcome(lambda: x.begin_transaction().run(s.q("one")).consume())
        out[name + "_waited"] = time.monotonic() - at > 1
    return out


def altered(mark, foreign):
    """Another bookmark in the format of `mark`: of another database, or of a
    commit far in the future. Neo4j (as observed): "FB:" and base64 of
    PackStream: a list with the database's UUID as 16 bytes, the transaction
    identifier, an empty list. Others: "<UUID>:<number>", or a number alone."""
    if mark.startswith("FB:"):
        b = bytearray(base64.b64decode(mark[3:] + "=="))
        if foreign:
            b[5] ^= 0xFF
        else:
            b[19:-1] = b"\xca\x7f\xff\xff\x00"
        return "FB:" + base64.b64encode(bytes(b)).decode()
    head, _, number = mark.rpartition(":")
    if foreign:
        return f"{'0' * 8 if head[:8] != '0' * 8 else '1' * 8}{head[8:]}:{number}" if head else None
    return f"{head}{':' if head else ''}{int(number) + 10**9}"


@scenario("bookmark.malformed")
def _(s):
    return {"word": with_bookmark(s, "garbage"),
            "uuid_and_number": with_bookmark(s, "0190b5c0-0000-7000-8000-000000000000:12"),
            "empty": with_bookmark(s, "")}


def altered_bookmark(s, foreign):
    marks = marks_of_write(s, 1).raw_values
    if not marks:
        return "the server gives no bookmark"
    mark, = marks
    text = altered(mark, foreign)
    return "the server's bookmarks do not name a database" if text is None else with_bookmark(s, text)


scenario("bookmark.foreign")(lambda s: altered_bookmark(s, True))
scenario("bookmark.future")(lambda s: altered_bookmark(s, False))


# Access mode, database, impersonation

@scenario("mode.read")
def _(s):
    with s.session(default_access_mode=READ_ACCESS) as x:
        out = {"write": outcome(lambda: x.run(s.q("insert_n"), i=1).consume()), "read": s.run("one", x)}
    out["stored"] = s.count()
    return out


@scenario("mode.read_transaction")
def _(s):
    with s.session() as x:
        out = {"write": outcome(x.execute_read, lambda t: t.run(s.q("insert_n"), i=1).consume())}
    out["stored"] = s.count()
    return out


def in_database(s, name):
    with s.session(database=name) as x:
        def f():
            r = x.run(s.q("one"))
            return {"rows": r.values(), "database": r.consume().database}
        return attempt(f)


scenario("db.named")(lambda s: in_database(s, s.a.database))
scenario("db.name_case")(lambda s: in_database(s, s.a.database.upper()))
scenario("db.illegal_name")(lambda s: in_database(s, "no such/db!"))


@scenario("db.unknown")
def _(s):
    with s.session(database="nosuchdb") as x:
        return {"autocommit": in_database(s, "nosuchdb"), "begin": outcome(x.begin_transaction)}


def impersonate(s, user):
    with s.session(impersonated_user=user) as x:
        return attempt(lambda: x.run(s.q("one")).values())


scenario("impersonation.self")(lambda s: impersonate(s, s.a.user))
scenario("impersonation.other")(lambda s: impersonate(s, "nobody"))


# Transaction metadata and timeout

def seen_metadata(s, metadata):
    text = s.q("transactions_metadata")
    with s.session() as x:
        out = {"autocommit": attempt(lambda: s.n([r[0] for r in x.run(Query(text, metadata=metadata))]))}
        with x.begin_transaction(metadata=metadata) as t:
            out["begin"] = attempt(lambda: s.n([r[0] for r in t.run(text)]))
    return out


scenario("metadata.visible")(lambda s: seen_metadata(s, {"app": "x"}))
scenario("metadata.types")(lambda s: seen_metadata(s, {"n": 1, "l": [1, "a"], "m": {"k": None}}))


@scenario("timeout.autocommit")
def _(s):
    s.numbers(200)
    with s.session() as x:
        at = time.monotonic()
        out = attempt(lambda: x.run(Query(s.q("long"), timeout=0.5)).values())
        # Neo4j looks for expired transactions every 2 s.
        return {"result": out, "within_10_s": time.monotonic() - at < 10, "session_goes_on": s.run("one", x)}


@scenario("timeout.transaction")
def _(s):
    s.numbers(200)
    with s.session() as x:
        t = x.begin_transaction(timeout=0.5)
        out = {"run": attempt(lambda: t.run(s.q("long")).values()), "commit": outcome(t.commit)}
        return out | {"session_goes_on": s.run("one", x)}


@scenario("timeout.idle")
def _(s):
    with s.session() as x:
        t = x.begin_transaction(timeout=0.5)
        t.run(s.q("insert_n"), i=1).consume()
        time.sleep(3)
        out = {"run": attempt(lambda: t.run(s.q("one")).values()), "commit": outcome(t.commit)}
        out["session_goes_on"] = s.run("one", x)
    return out | {"stored": s.count()}


@scenario("timeout.not_reached")
def _(s):
    with s.session() as x:
        return x.run(Query(s.q("one"), timeout=30)).values()


@scenario("timeout.zero")
def _(s):
    with s.session() as x:
        return attempt(lambda: x.run(Query(s.q("one"), timeout=0)).values())


# Cancellation

@scenario("cancel.running")
def _(s):
    s.numbers(200)

    async def cancelled():
        async with AsyncGraphDatabase.driver(f"bolt://{s.a.address}", auth=s.auth,
                                             warn_notification_severity="OFF") as d, d.session() as x:
            async def work():
                t = await x.begin_transaction()
                await (await t.run(s.q("set_n"), i=1, k=99)).consume()
                await (await t.run(s.q("long"))).consume()
            try:
                await asyncio.wait_for(work(), 1.5)
            except (asyncio.TimeoutError, asyncio.CancelledError):
                return "cancelled"
            return "finished"
    out = {"client": asyncio.run(cancelled())}
    at = time.monotonic()
    out["k_after"] = s.k(1)
    out["lock"] = outcome(s.run, "set_n", i=1, k=1)
    out["free_within_10_s"] = time.monotonic() - at < 10
    return out


@scenario("cancel.stream")
def _(s):
    with s.driver(max_connection_pool_size=1) as d:
        with d.session(fetch_size=2) as x:
            next(x.begin_transaction().run(s.q("range"), l=list(range(5000))))
        with d.session() as x:
            return x.run(s.q("one")).values()


# Concurrency

def together(*fs):
    """Runs each function in a thread: their outcomes."""
    out = [None] * len(fs)

    def one(i, f):
        out[i] = outcome(f)
    ts = [threading.Thread(target=one, args=x) for x in enumerate(fs)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    return out


@scenario("concurrent.sessions")
def _(s):
    def ten(base):
        with s.session() as x:
            for i in range(10):
                x.run(s.q("insert_n"), i=base + i).consume()
    out = together(*[lambda b=b: ten(b * 10) for b in range(8)])
    return {"outcomes": out, "count": s.count()}


@scenario("concurrent.readers_during_write")
def _(s):
    s.numbers(1)
    s.run("set_n", i=1, k=1)
    with s.session() as x, x.begin_transaction() as t:
        t.run(s.q("set_n"), i=1, k=2).consume()
        at = time.monotonic()
        out = {"read": s.k(1), "waited": time.monotonic() - at > 1, "commit": outcome(t.commit)}
    return out | {"after": s.k(1)}


@scenario("concurrent.write_conflict")
def _(s):
    s.numbers(1)
    with s.session() as x, x.begin_transaction() as t:
        t.run(s.q("set_n"), i=1, k=1).consume()
        second, done = [], threading.Event()

        def other():
            second.append(outcome(s.run, "set_n", i=1, k=2))
            done.set()
        th = threading.Thread(target=other)
        th.start()
        waits = not done.wait(1)
        out = {"second_waits": waits, "first_commit": outcome(t.commit)}
        th.join()
    return out | {"second": second[0], "k": s.k(1)}


@scenario("concurrent.deadlock")
def _(s):
    s.numbers(2)
    with s.session() as x, s.session() as y:
        t, u = x.begin_transaction(), y.begin_transaction()
        t.run(s.q("set_n"), i=1, k=1).consume()
        u.run(s.q("set_n"), i=2, k=2).consume()

        def cross(tx, i, k, wait):
            time.sleep(wait)
            tx.run(s.q("set_n"), i=i, k=k).consume()
            tx.commit()
        out = together(lambda: cross(t, 2, 1, 0), lambda: cross(u, 1, 2, 0.5))
        failed = [o for o in out if o != "ok"]
    return {"failed": len(failed), "error": failed[0] if failed else None, "same_winner": s.k(1) == s.k(2)}


@scenario("concurrent.write_skew")
def _(s):
    s.numbers(2)
    with s.session() as x, s.session() as y:
        t, u = x.begin_transaction(), y.begin_transaction()
        out = {}
        for name, tx, read, write in (("first", t, 1, 2), ("second", u, 2, 1)):
            out[name + "_read"] = s.k(read, tx)
        out["first_write"] = outcome(lambda: t.run(s.q("set_n"), i=2, k=1).consume())
        out["second_write"] = outcome(lambda: u.run(s.q("set_n"), i=1, k=1).consume())
        out["first_commit"], out["second_commit"] = outcome(t.commit), outcome(u.commit)
    return out


# Managed transactions

@scenario("retry.managed")
def _(s):
    s.numbers(2)
    attempts, gate = [], threading.Barrier(2)

    def work(a, b, wait):
        first = [True]

        def f(tx):
            attempts.append(a)
            tx.run(s.q("set_n"), i=a, k=a).consume()
            if first[0]:
                first[0] = False
                gate.wait()
                time.sleep(wait)
            tx.run(s.q("set_n"), i=b, k=a).consume()
        with s.session() as x:
            x.execute_write(f)
    out = together(lambda: work(1, 2, 0), lambda: work(2, 1, 0.5))
    return {"outcomes": out, "attempts": len(attempts), "same_winner": s.k(1) == s.k(2)}


@scenario("retry.client_error")
def _(s):
    n = []
    with s.session() as x:
        out = outcome(x.execute_write, lambda t: n.append(1) or t.run(s.q("syntax_error")).consume())
    return {"attempts": len(n), "failed": out != "ok"}


@scenario("retry.unmanaged_error")
def _(s):
    n = []

    def f(t):
        n.append(1)
        t.run(s.q("insert_n"), i=1).consume()
        raise ValueError
    with s.session() as x:
        outcome(x.execute_write, f)
    return {"attempts": len(n), "stored": s.count()}


# The other phases

scenario("noauth.none")(lambda s: login(s, None))
scenario("noauth.basic")(lambda s: login(s, ("anyone", "anything")))


@scenario("generated.values")
def _(s):
    out, changed = [], []
    with s.session() as x:
        for i, v in enumerate(s.inputs["generated_values"]):
            got = attempt(lambda: s.n(x.run(s.q("echo"), v=to_driver(v)).single()[0]))
            out.append(got)
            if got != v and got != Norm()(to_driver(v)):
                changed.append(i)
    return {"values": out, "changed": changed}


@scenario("generated.graph")
def _(s):
    g = s.inputs["generated_graph"]
    with s.session() as x:
        for key in ("nodes", "edges"):
            rows = [{k: to_driver(v) for k, v in r.items()} for r in g[key]]
            x.run(s.q("generated_" + key), rows=rows).consume()
        return {k: s.run("generated_read_" + k, x) for k in ("nodes", "edges", "degree")}


def main():
    a = argparse.ArgumentParser()
    for name in ("address", "user", "password", "dialect", "database", "inputs", "phase", "out"):
        a.add_argument("--" + name, required=True)
    a.add_argument("--only", help="a prefix of the identifiers, for development")
    a = a.parse_args()
    warnings.simplefilter("ignore")
    # The driver prints each notification and each retry; the results hold them.
    logging.getLogger("neo4j").setLevel(logging.CRITICAL)
    catalogue = json.loads((HERE / "scenarios.json").read_text())
    s = Suite(a)
    for name, v in s.inputs["values"].items():
        SCENARIOS[f"value.param.{name}"] = value_param(v)
    named = {k for k in SCENARIOS if not k.startswith("value.param.")}
    if named != set(catalogue["scenarios"]):
        sys.exit(f"python suite and scenarios.json differ: {sorted(named ^ set(catalogue['scenarios']))}")
    results, broken = {}, 0
    for name, f in SCENARIOS.items():
        entry = catalogue["scenarios"].get(name, "")
        phase = entry["phase"] if isinstance(entry, dict) else "auth"
        if phase != a.phase or (a.only and not name.startswith(a.only)):
            continue
        why = catalogue["not_possible"].get(name, {}).get("python")
        if why:
            results[name] = {"not_possible": why}
            continue
        at = time.monotonic()
        try:
            s.n = Norm()
            if phase != "noauth":
                s.wipe()
            results[name] = f(s)
        except NotInDialect as e:
            results[name] = {"not_in_dialect": str(e)}
        except Exception as e:  # noqa: BLE001: a broken scenario is a result too.
            print(f"python: {name} is broken: {type(e).__name__}: {str(e)[:200]!r}", file=sys.stderr)
            if a.only:
                traceback.print_exc()
            broken += 1
            results[name] = {"broken": scrub(f"{type(e).__name__}: {e}")[:600]}
        took = time.monotonic() - at
        if took > 5:
            print(f"python: {name} took {took:.1f} s", file=sys.stderr)
    if a.phase != "noauth":
        s.wipe()
    s.d.close()
    Path(a.out).write_text(json.dumps(results, indent=1, sort_keys=True, ensure_ascii=False) + "\n")
    print(f"python {neo4j.__version__}: {len(results)} scenarios of phase {a.phase}, {broken} broken")


main()
