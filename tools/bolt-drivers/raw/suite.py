"""What the drivers hide, on the wire: handshakes, every version by itself,
messages in the wrong state, streams, and malformed input. The arguments are
those of ../python/suite.py; the phase is always `auth`."""

import argparse
import json
import sys
import threading
import time
import traceback
from pathlib import Path

from wire import Norm, Raw, Struct, Wire, chunked, encode

from norm import scrub

HERE = Path(__file__).resolve().parent.parent
VERSIONS = [(5, 0), (5, 1), (5, 2), (5, 3), (5, 4), (5, 6), (5, 7), (5, 8), (6, 0), (6, 1)]
REFUSED = [(3, 0), (4, 0), (4, 1), (4, 2), (4, 3), (4, 4), (5, 5), (5, 9), (6, 2), (7, 0)]
SCENARIOS = {}
AGENT = {"user_agent": "lpg-bolt-drivers/1", "bolt_agent": {"product": "lpg-bolt-drivers/1"}}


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
        self.auth = {"scheme": "basic", "principal": a.user, "credentials": a.password}

    def q(self, key):
        e = self.queries[key]
        text = e.get(self.a.dialect, e.get("text"))
        if text is None:
            raise NotInDialect(e["why"])
        return text

    def wire(self, *version, **k):
        """A connection with one version negotiated by itself."""
        w = Wire(self.a.address, **k)
        if version:
            got = w.handshake((*version, 0))
            if got != f"00 00 {version[1]:02x} {version[0]:02x}":
                w.s.close()
                raise NoVersion(got)
        return w

    def ready(self, *version, **k):
        """An authenticated connection, of 5.8 unless told otherwise, or of
        the highest version the server has below it."""
        for v in [version] if version else [(5, 8), (5, 7), (5, 4), (5, 2)]:
            try:
                w = self.wire(*v, **k)
            except NoVersion:
                continue
            w.version = v
            for answer in self.login(w, v):
                if answer[0][0] != "SUCCESS":
                    raise RuntimeError(f"no login: {answer}")
            return w
        raise NoVersion("none")

    def login(self, w, version, auth=None):
        auth = auth or self.auth
        if version == (5, 0):
            return [w.call("HELLO", {"user_agent": AGENT["user_agent"], **auth})]
        return [w.call("HELLO", AGENT), w.call("LOGON", auth)]

    def do(self, key, w=None, **p):
        """Runs one statement to its end: its rows."""
        if w is None:
            with self.ready() as w:
                return self.do(key, w, **p)
        w.send("RUN", self.q(key), p, {})
        head = w.until_summary()
        rows = w.call("PULL", {"n": -1})
        if head[0][0] != "SUCCESS" or rows[-1][0] != "SUCCESS":
            raise RuntimeError(f"{key}: {head} {rows}")
        return [r[1] for r in rows[:-1]]


    def wipe(self):
        """As in ../python/suite.py: a transaction left running gets 30 s to end."""
        until = time.monotonic() + 30
        while True:
            try:
                return self.do("wipe")
            except RuntimeError:
                if time.monotonic() > until:
                    raise
                time.sleep(0.2)


class NoVersion(Exception):
    pass


# Handshake

for v in REFUSED + VERSIONS:
    def f(s, v=v):
        with s.wire() as w:
            return w.handshake((*v, 0))
    scenario(f"handshake.only.{v[0]}.{v[1]}")(f)

HANDSHAKES = {
    "range_5.8_to_5.0": [(5, 8, 8)],
    "range_5.6_to_5.4": [(5, 6, 2)],
    "range_5.5_to_5.5_then_5.0": [(5, 5, 0), (5, 0, 0)],
    "range_6.1_to_6.0": [(6, 1, 1)],
    "range_beyond_the_highest": [(6, 9, 9)],
    "first_of_two_is_lower": [(5, 1, 0), (5, 8, 0)],
    "last_of_four": [(9, 0, 0), (8, 0, 0), (7, 0, 0), (5, 4, 0)],
    "drivers_offer": [(255, 1, 0), (5, 8, 8), (4, 4, 2), (3, 0, 0)],
    "manifest_after_a_version": [(5, 4, 0), (255, 1, 0)],
    "manifest_unknown_version": [(255, 9, 0), (5, 4, 0)],
    "none": [],
}
for name, offers in HANDSHAKES.items():
    def f(s, offers=offers):
        with s.wire() as w:
            return w.handshake(*offers)
    scenario(f"handshake.{name}")(f)


@scenario("handshake.bad_magic")
def _(s):
    with s.wire(timeout=5) as w:
        w.s.sendall(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        return w.answer(4)


def manifest(w):
    """The server's manifest: its versions and capabilities."""
    first = w.handshake((255, 1, 0))
    if first != "00 00 01 ff":
        return {"answer": first}
    n = w.varint()
    return {"answer": first, "versions": [w.exactly(4).hex(" ") for _ in range(n)], "capabilities": w.varint()}


@scenario("manifest.offer")
def _(s):
    with s.wire() as w:
        return manifest(w)


CHOICES = {"6.1": "00 00 01 06 00", "5.0": "00 00 00 05 00", "5.5_not_offered": "00 00 05 05 00",
           "4.4": "00 00 04 04 00", "7.0_not_offered": "00 00 00 07 00", "none": "00 00 00 00 00",
           "with_a_range": "00 02 08 05 00", "unknown_capability": "00 00 08 05 01",
           "long_capability": "00 00 08 05 80 01"}
for name, choice in CHOICES.items():
    def f(s, choice=choice):
        with s.wire(timeout=5) as w:
            if manifest(w)["answer"] != "00 00 01 ff":
                return "no manifest"
            w.s.sendall(bytes.fromhex(choice))
            return w.call("HELLO", AGENT)
    scenario(f"manifest.choice.{name}")(f)


# Each version by itself

for v in VERSIONS:
    def f(s, v=v):
        """The answers of one session: what each message carries."""
        with s.wire(*v) as w:
            out = {"login": s.login(w, v)}
            out["begin"] = w.call("BEGIN", {})
            out["run"] = w.call("RUN", s.q("insert_element_values"), {}, {})
            out["pull"] = w.call("PULL", {"n": -1})
            out["path"] = [w.call("RUN", s.q("path"), {}, {}), w.call("PULL", {"n": -1})]
            out["commit"] = w.call("COMMIT")
            out["write"] = [w.call("RUN", s.q("insert_n"), {"i": 1}, {}), w.call("PULL", {"n": -1})]
            out["notification"] = [w.call("RUN", s.q("unknown_label"), {}, {}), w.call("PULL", {"n": -1})]
            out["temporal"] = [w.call("RUN", s.q("temporal_literals"), {}, {}), w.call("PULL", {"n": -1})]
            w.call("RESET")
            out["failure"] = w.call("RUN", s.q("division"), {"v": 0}, {}) + w.call("PULL", {"n": -1})
            out["reset"] = w.call("RESET")
            out["failure_syntax"] = w.call("RUN", s.q("syntax_error"), {}, {})
            out["ignored"] = w.call("PULL", {"n": -1})
            # Neo4j closes the connection, and at times sends SUCCESS {} before.
            answer = w.call("GOODBYE")
            out["goodbye"] = [a for a in [*answer, w.message()] if a != ["SUCCESS", {}]][:1]
            return out
    scenario(f"version.{v[0]}.{v[1]}.session")(f)

    def f(s, v=v):
        """LOGON, LOGOFF, TELEMETRY and new values, where they exist and where not."""
        out = {}
        for name, message in {"logoff": ("LOGOFF",), "telemetry": ("TELEMETRY", 0),
                              "route": ("ROUTE", {}, [], {})}.items():
            with s.ready(*v) as w:
                out[name] = w.call(*message)
        for key in ("vector_literal", "uuid_literal"):
            try:
                text = s.q(key)
            except NotInDialect:
                out[key] = "not in the dialect"
                continue
            with s.ready(*v) as w:
                out[key] = w.call("RUN", text, {}, {}) + w.call("PULL", {"n": -1})
        return out
    scenario(f"version.{v[0]}.{v[1]}.messages")(f)


# Authentication

def on(name, version=(5, 8), login=False):
    """A scenario on a connection of its own that sends messages in turn and
    keeps every answer."""
    def add(f):
        def g(s):
            with (s.ready(timeout=5) if login else s.wire(*version, timeout=5)) as w:
                return f(s, w)
        SCENARIOS[name] = g
        return g
    return add


@on("auth.logon_wrong")
def _(s, w):
    wrong = {"scheme": "basic", "principal": "nobody", "credentials": "x"}
    return [w.call("HELLO", AGENT), w.call("LOGON", wrong), w.call("LOGON", s.auth), w.call("RESET")]


@on("auth.hello_with_credentials_5.8")
def _(s, w):
    return [w.call("HELLO", {**AGENT, **s.auth}), w.call("RUN", s.q("one"), {}, {})]


@on("auth.hello_wrong_credentials_5.0", (5, 0))
def _(s, w):
    return [w.call("HELLO", {"user_agent": "x", "scheme": "basic", "principal": "nobody", "credentials": "x"}),
            w.call("RESET")]


@on("auth.hello_without_user_agent")
def _(s, w):
    return [w.call("HELLO", {})]


@on("auth.hello_without_bolt_agent")
def _(s, w):
    return [w.call("HELLO", {"user_agent": "x"}), w.call("LOGON", s.auth)]


@on("auth.hello_twice")
def _(s, w):
    return [w.call("HELLO", AGENT), w.call("HELLO", AGENT), w.message()]


@on("auth.run_before_hello")
def _(s, w):
    return [w.call("RUN", s.q("one"), {}, {}), w.message()]


@on("auth.run_before_logon")
def _(s, w):
    return [w.call("HELLO", AGENT), w.call("RUN", s.q("one"), {}, {}), w.message()]


@on("auth.reset_before_logon")
def _(s, w):
    return [w.call("HELLO", AGENT), w.call("RESET"), w.message()]


@on("auth.logon_without_scheme")
def _(s, w):
    return [w.call("HELLO", AGENT), w.call("LOGON", {}), w.message()]


@on("auth.logon_credentials_not_text")
def _(s, w):
    return [w.call("HELLO", AGENT), w.call("LOGON", {**s.auth, "credentials": 1}), w.message()]


@on("auth.hello_routing_context")
def _(s, w):
    hello = {**AGENT, "routing": {"address": "db.example:7687", "region": "x"}}
    return [w.call("HELLO", hello), w.call("LOGON", s.auth),
            w.call("ROUTE", {"address": "db.example:7687"}, [], {})]


@on("auth.logoff_logon", login=True)
def _(s, w):
    return [w.call("LOGOFF"), w.call("LOGON", s.auth), w.call("RUN", s.q("one"), {}, {}), w.call("PULL", {"n": -1})]


@on("auth.logoff_then_run", login=True)
def _(s, w):
    return [w.call("LOGOFF"), w.call("RUN", s.q("one"), {}, {}), w.message()]


@on("auth.logoff_logon_wrong", login=True)
def _(s, w):
    return [w.call("LOGOFF"), w.call("LOGON", {**s.auth, "principal": "nobody"}), w.message()]


@on("auth.logoff_in_transaction", login=True)
def _(s, w):
    return [w.call("BEGIN", {}), w.call("LOGOFF"), w.message()]


@on("auth.logon_twice", login=True)
def _(s, w):
    return [w.call("LOGON", s.auth), w.message()]


# Messages in the wrong state. The server may close the connection: `closed`.

ONE = ("RUN", "one")
WRONG = {
    "pull_in_ready": [("PULL", {"n": -1})],
    "discard_in_ready": [("DISCARD", {"n": -1})],
    "commit_in_ready": [("COMMIT",)],
    "rollback_in_ready": [("ROLLBACK",)],
    "begin_in_transaction": [("BEGIN", {}), ("BEGIN", {})],
    "pull_in_transaction": [("BEGIN", {}), ("PULL", {"n": -1})],
    "route_in_transaction": [("BEGIN", {}), ("ROUTE", {}, [], {})],
    "telemetry_in_transaction": [("BEGIN", {}), ("TELEMETRY", 1)],
    "run_in_streaming": [ONE, ONE],
    "begin_in_streaming": [ONE, ("BEGIN", {})],
    "commit_in_transaction_streaming": [("BEGIN", {}), ONE, ("COMMIT",)],
    "rollback_in_transaction_streaming": [("BEGIN", {}), ONE, ("ROLLBACK",)],
    "hello_in_ready": [("HELLO", AGENT)],
    "unknown_message": [(0x55,)],
    "response_message": [(0x70, {})],
    "commit_after_failure": [("BEGIN", {}), ("RUN", "syntax_error"), ("COMMIT",)],
    "rollback_after_failure": [("BEGIN", {}), ("RUN", "syntax_error"), ("ROLLBACK",)],
}
for name, messages in WRONG.items():
    def f(s, messages=messages):
        with s.ready(timeout=5) as w:
            out = []
            for m in messages:
                m = ("RUN", s.q(m[1]), {}, {}) if m[0] == "RUN" else m
                out.append(w.call(*m))
                if out[-1][-1][0] in ("closed", "silence"):
                    return out
            # Is the connection still usable, and does RESET repair it?
            out.append({"then_run": w.call("RUN", s.q("one"), {}, {}), "then_reset": w.call("RESET"),
                        "after_reset": w.call("RUN", s.q("one"), {}, {})})
            return out
    scenario(f"state.{name}")(f)


@on("state.failed_ignores_until_reset", login=True)
def _(s, w):
    run = "RUN", s.q("one"), {}, {}
    return [w.call("RUN", s.q("syntax_error"), {}, {}), w.call(*run), w.call("PULL", {"n": -1}),
            w.call(*run), w.call("DISCARD", {"n": -1}), w.call("RESET"), w.call(*run), w.call("PULL", {"n": -1})]


AFTER_FAILURE = {"run": ONE, "pull": ("PULL", {"n": -1}), "discard": ("DISCARD", {"n": -1}), "begin": ("BEGIN", {}),
                 "commit": ("COMMIT",), "rollback": ("ROLLBACK",), "route": ("ROUTE", {}, [], {}),
                 "telemetry": ("TELEMETRY", 0), "logon": ("LOGON", {}), "logoff": ("LOGOFF",)}
for name, message in AFTER_FAILURE.items():
    def f(s, message=message):
        """One message after a failure: of an auto-commit RUN, of its PULL, and in a transaction."""
        out = {}
        message = ("RUN", s.q(message[1]), {}, {}) if message[0] == "RUN" else message
        for where in ("run", "pull", "transaction"):
            with s.ready(timeout=5) as w:
                if where == "transaction":
                    w.call("BEGIN", {})
                if where == "pull":
                    w.call("RUN", s.q("division_mid_stream"), {"l": [1, 0]}, {})
                    failed = w.call("PULL", {"n": -1})
                else:
                    failed = w.call("RUN", s.q("syntax_error"), {}, {})
                out[where] = {"failed": failed[-1][0] == "FAILURE", "answer": w.call(*message), "reset": w.call("RESET")}
        return out
    scenario(f"failed.{name}")(f)


@on("state.pipelined_after_failure", login=True)
def _(s, w):
    """Four messages at once, of which the second fails; RESET once they are
    answered, since a RESET that is already waiting changes the answers."""
    w.send("BEGIN", {})
    w.send("RUN", s.q("syntax_error"), {}, {})
    w.send("PULL", {"n": -1})
    w.send("COMMIT")
    return [w.message() for _ in range(4)] + [w.call("RESET"), w.call("RUN", s.q("one"), {}, {})]


@on("state.logoff_after_failure", login=True)
def _(s, w):
    return [w.call("RUN", s.q("syntax_error"), {}, {}), w.call("LOGOFF"), w.message()]


# RESET

@on("reset.in_ready", login=True)
def _(s, w):
    return [w.call("RESET"), w.call("RESET"), w.call("RUN", s.q("one"), {}, {})]


@on("reset.in_transaction", login=True)
def _(s, w):
    out = [w.call("BEGIN", {}), w.call("RUN", s.q("insert_n"), {"i": 1}, {}), w.call("PULL", {"n": -1}), w.call("RESET")]
    return out + [{"stored": s.do("count_n")}, w.call("COMMIT")]


@on("reset.in_streaming", login=True)
def _(s, w):
    out = [w.call("RUN", s.q("range"), {"l": list(range(100))}, {}), w.call("PULL", {"n": 2}), w.call("RESET")]
    return out + [w.call("PULL", {"n": 2})]


@on("reset.autocommit_write_not_pulled", login=True)
def _(s, w):
    out = [w.call("RUN", s.q("insert_n"), {"i": 1}, {}), w.call("RESET")]
    return out + [{"stored": s.do("count_n")}]


@on("reset.while_running", login=True)
def _(s, w):
    """RESET while PULL runs a long statement: what the PULL gets."""
    s.do("insert_many", l=list(range(200)))
    out = [w.call("RUN", s.q("long"), {}, {})]
    w.send("PULL", {"n": -1})
    time.sleep(1)
    at = time.monotonic()
    w.send("RESET")
    out += [w.until_summary(), w.until_summary(), {"within_5_s": time.monotonic() - at < 5}]
    return out + [w.call("RUN", s.q("one"), {}, {})]


@on("reset.while_waiting_for_a_lock", login=True)
def _(s, w):
    s.do("insert_n", i=1)
    with s.ready() as other:
        other.call("BEGIN", {})
        other.call("RUN", s.q("set_n"), {"i": 1, "k": 1}, {})
        other.call("PULL", {"n": -1})
        w.send("RUN", s.q("set_n"), {"i": 1, "k": 2}, {})
        w.send("PULL", {"n": -1})
        time.sleep(1)
        at = time.monotonic()
        w.send("RESET")
        out = [w.until_summary(), w.until_summary(), w.until_summary()]
        return out + [{"within_5_s": time.monotonic() - at < 5}, other.call("COMMIT")]


@on("reset.discards_queued", login=True)
def _(s, w):
    """RUN, PULL and RESET sent together. RESET overtakes: whether RUN and PULL
    give SUCCESS, FAILURE 25N14 or IGNORED depends on timing, so only the last
    answer is kept, and that there are three."""
    w.send("RUN", s.q("one"), {}, {})
    w.send("PULL", {"n": -1})
    w.send("RESET")
    answers = [w.until_summary() for _ in range(3)]
    return {"last": answers[-1], "next": w.call("RUN", s.q("one"), {}, {})}


# Streams

def stream(s, w, key="range", extra=None, **p):
    return w.call("RUN", s.q(key), p, extra or {})


FIVE = [1, 2, 3, 4, 5]


@on("pull.in_parts", login=True)
def _(s, w):
    return [stream(s, w, l=FIVE), w.call("PULL", {"n": 2}), w.call("PULL", {"n": 2}), w.call("PULL", {"n": 2}),
            w.call("RUN", s.q("one"), {}, {})]


@on("pull.exact_size", login=True)
def _(s, w):
    return [stream(s, w, l=FIVE), w.call("PULL", {"n": 5}), w.call("PULL", {"n": 5})]


@on("pull.discard", login=True)
def _(s, w):
    return [stream(s, w, l=FIVE), w.call("DISCARD", {"n": 2}), w.call("PULL", {"n": 1}), w.call("DISCARD", {"n": -1})]


for name, extra in {"zero": {"n": 0}, "minus_two": {"n": -2}, "without_n": {}, "n_text": {"n": "1"},
                    "n_null": {"n": None}, "unknown_field": {"n": 1, "x": 1}, "no_map": None}.items():
    def f(s, extra=extra):
        with s.ready(timeout=5) as w:
            out = [stream(s, w, l=FIVE), w.call("PULL", *([] if extra is None else [extra]))]
            return out if out[-1][-1][0] == "closed" else out + [w.call("RESET")]
    scenario(f"pull.{name}")(f)


@on("pull.qid", login=True)
def _(s, w):
    """Two results open in one transaction."""
    out = [w.call("BEGIN", {}), stream(s, w, l=FIVE), stream(s, w, l=[10, 20, 30])]
    out += [w.call("PULL", {"n": 1, "qid": 0}), w.call("PULL", {"n": 1, "qid": 1}), w.call("PULL", {"n": 1}),
            w.call("PULL", {"n": 1, "qid": -1}), w.call("DISCARD", {"n": -1, "qid": 0}), stream(s, w, "one"),
            w.call("PULL", {"n": -1, "qid": 2}), w.call("COMMIT")]
    return out


@on("pull.qid_unknown", login=True)
def _(s, w):
    return [w.call("BEGIN", {}), stream(s, w, l=FIVE), w.call("PULL", {"n": 1, "qid": 7}), w.call("RESET")]


@on("pull.qid_finished", login=True)
def _(s, w):
    return [w.call("BEGIN", {}), stream(s, w, "one"), w.call("PULL", {"n": -1, "qid": 0}),
            w.call("PULL", {"n": -1, "qid": 0}), w.call("RESET")]


@on("pull.qid_in_autocommit", login=True)
def _(s, w):
    return [stream(s, w, l=FIVE), w.call("PULL", {"n": 1, "qid": 0}), w.call("RESET")]


for name, key, pull in (("write_not_pulled", "insert_n", None), ("write_with_rows_not_pulled", "insert_n_return", None),
                        ("write_discarded", "insert_n_return", ("DISCARD", {"n": -1})),
                        ("write_partly_pulled", "insert_many_return", ("PULL", {"n": 1}))):
    def f(s, key=key, pull=pull):
        """COMMIT with a result that is not read to its end: is the write stored?"""
        with s.ready() as w:
            out = [w.call("BEGIN", {}), stream(s, w, key, i=1, l=[1, 2, 3])]
            out += [w.call(*pull)] if pull else []
            out.append(w.call("COMMIT"))
        return out + [{"stored": s.do("count_n")}]
    scenario(f"commit.{name}")(f)


@on("pull.error_mid_stream", login=True)
def _(s, w):
    return [stream(s, w, "division_mid_stream", l=[1, 1, 0]), w.call("PULL", {"n": 1}), w.call("PULL", {"n": 1}),
            w.call("PULL", {"n": 1}), w.call("PULL", {"n": 1}), w.call("RESET")]


# Fields of BEGIN and RUN

EXTRAS = {
    "mode_r": {"mode": "r"}, "mode_w": {"mode": "w"}, "mode_x": {"mode": "x"}, "mode_int": {"mode": 1},
    "mode_null": {"mode": None}, "db_null": {"db": None}, "db_empty": {"db": ""}, "db_int": {"db": 1},
    "db_unknown": {"db": "nosuchdb"}, "timeout_null": {"tx_timeout": None}, "timeout_zero": {"tx_timeout": 0},
    "timeout_negative": {"tx_timeout": -1}, "timeout_text": {"tx_timeout": "1"},
    "metadata_null": {"tx_metadata": None}, "metadata_list": {"tx_metadata": []},
    "bookmarks_null": {"bookmarks": None}, "bookmarks_empty": {"bookmarks": []},
    "bookmarks_text": {"bookmarks": "x"}, "bookmarks_int": {"bookmarks": [1]},
    "bookmarks_malformed": {"bookmarks": ["x"]}, "imp_user_null": {"imp_user": None},
    "imp_user_empty": {"imp_user": ""}, "imp_user": {"imp_user": "nobody"},
    "notifications_unknown_severity": {"notifications_minimum_severity": "LOUD"},
    "notifications_disabled_classifications": {"notifications_disabled_classifications": ["PERFORMANCE"]},
    "unknown_field": {"x": 1},
}
for name, extra in EXTRAS.items():
    def f(s, extra=extra):
        out = {}
        for message in ("BEGIN", "RUN"):
            with s.ready(timeout=10) as w:
                fields = [extra] if message == "BEGIN" else [s.q("one"), {}, extra]
                out[message] = w.call(message, *fields)
                if out[message][0][0] == "SUCCESS":
                    # Some fields are only looked at here.
                    if message == "BEGIN":
                        out["RUN in BEGIN"] = w.call("RUN", s.q("one"), {}, {})
                    out["PULL of " + message] = w.call("PULL", {"n": -1})
        return out
    scenario(f"extra.{name}")(f)


@on("extra.run_in_transaction_with_fields", login=True)
def _(s, w):
    """RUN inside a transaction that names another database, a mode and a timeout."""
    return [w.call("BEGIN", {"mode": "w"}), stream(s, w, "one", {"db": "nosuchdb", "mode": "r", "tx_timeout": 1})]


@on("extra.run_without_extra", login=True)
def _(s, w):
    return [w.call("RUN", s.q("one"), {}), w.message()]


@on("extra.run_text_not_text", login=True)
def _(s, w):
    return [w.call("RUN", 1, {}, {}), w.call("RESET")]


@on("extra.run_parameters_null", login=True)
def _(s, w):
    return [w.call("RUN", s.q("one"), None, {}), w.call("RESET")]


# ROUTE and TELEMETRY

for name, fields in {
        "empty": ({}, [], {}), "database": ({}, [], {"db": "<database>"}), "database_null": ({}, [], {"db": None}),
        "address": ({"address": "db.example:1234"}, [], {}), "unknown_database": ({}, [], {"db": "nosuchdb"}),
        "bookmark_malformed": ({}, ["x"], {}), "imp_user": ({}, [], {"imp_user": "nobody"}),
        "old_form": ({}, [], "neo4j"), "no_extra": ({}, [])}.items():
    def f(s, fields=fields):
        fields = [{k: s.a.database if v == "<database>" else v for k, v in x.items()}
                  if isinstance(x, dict) else x for x in fields]
        with s.ready(timeout=5) as w:
            return [w.call("ROUTE", *fields), w.call("RESET")]
    scenario(f"route.{name}")(f)


for name, field in {"0": 0, "3": 3, "9": 9, "text": "x"}.items():
    def f(s, field=field):
        with s.ready(timeout=5) as w:
            return [w.call("TELEMETRY", field), w.call("RUN", s.q("one"), {}, {}), w.call("RESET")]
    scenario(f"telemetry.{name}")(f)


# Values

VALUES = {
    "node_as_parameter": Struct(0x4E, 0, ["N"], {}, "0"),
    "unknown_structure": Struct(0x7A, 1),
    "date": Struct(0x44, 0),
    "date_far_future": Struct(0x44, 365_000_000_000),
    "date_text": Struct(0x44, "x"),
    "date_too_many_fields": Struct(0x44, 1, 2),
    "date_year_minus_1": Struct(0x44, -719_893),
    "legacy_datetime": Struct(0x46, 0, 0, 3600),
    "legacy_datetime_zone": Struct(0x66, 0, 0, "Europe/Lisbon"),
    "datetime_unknown_zone": Struct(0x69, 0, 0, "Mars/Olympus"),
    "datetime_zone_utc": Struct(0x69, 0, 0, "UTC"),
    "datetime_zone_z": Struct(0x69, 0, 0, "Z"),
    "datetime_offset_seconds": Struct(0x49, 0, 0, 3601),
    "datetime_offset_too_large": Struct(0x49, 0, 0, 100_000),
    "datetime_nanoseconds_too_many": Struct(0x49, 0, 1_000_000_000, 0),
    "local_time_24h": Struct(0x74, 86_400_000_000_000),
    "time_offset_seconds": Struct(0x54, 0, 3601),
    "duration_mixed_signs": Struct(0x45, 1, -1, 1, -1),
    "duration_max": Struct(0x45, 2**63 - 1, 0, 0, 0),
    "duration_nanoseconds_over": Struct(0x45, 0, 0, 0, 3_000_000_000),
    "point_unknown_srid": Struct(0x58, 1, 0.0, 0.0),
    "point_3d_with_2d_srid": Struct(0x59, 7203, 0.0, 0.0, 0.0),
    "point_nan": Struct(0x58, 7203, float("nan"), 0.0),
    "point_longitude_181": Struct(0x58, 4326, 181.0, 0.0),
    "float_nan_payload": Raw(b"\xc1\x7f\xf8\x00\x00\x00\x00\x00\x01"),
    "map_key_twice": Raw(b"\xa2\x81a\x01\x81a\x02"),
    "map_key_int": Raw(b"\xa1\x01\x01"),
    "string_not_utf8": Raw(b"\x82\xff\xfe"),
    "string_surrogate": Raw(b"\x83\xed\xa0\x80"),
    "string_marker_reserved": Raw(b"\xc4"),
    "list_longer_than_message": Raw(b"\xd6\x7f\xff\xff\xff"),
    "string_longer_than_message": Raw(b"\xd2\x7f\xff\xff\xff"),
    "nested_100": Raw(b"\x91" * 100 + b"\x01"),
    "vector_int8": Struct(0x56, b"\xc8", b"\x01\x02"),
    "vector_wrong_length": Struct(0x56, b"\xc9", b"\x01\x02\x03"),
    "vector_unknown_type": Struct(0x56, b"\xc0", b"\x01"),
    "vector_empty": Struct(0x56, b"\xc8", b""),
    "unsupported_type": Struct(0x3F, "X", 9, 0, {}),
    "uuid": Raw(b"\xe0" + bytes(range(16))),
}
for name, v in VALUES.items():
    def f(s, v=v):
        out = {}
        versions = [(6, 1), (6, 0), (5, 8)] if name_is_new(v) else [(5, 8)]
        for version in versions:
            try:
                w = s.ready(*version, timeout=5) if len(versions) > 1 else s.ready(timeout=5)
            except NoVersion:
                out[f"{version[0]}.{version[1]}"] = "no such version"
                continue
            with w:
                r = w.call("RUN", s.q("echo"), {"v": v}, {})
                if r[-1][0] == "SUCCESS":
                    r += w.call("PULL", {"n": -1})
                r += w.call("RESET")
                out["{}.{}".format(*version)] = r
        return out
    scenario(f"value.{name}")(f)


def name_is_new(v):
    return isinstance(v, Struct) and v.tag in (0x56, 0x3F) or isinstance(v, Raw) and v[:1] == b"\xe0"


# Framing

@on("frame.noop_chunks", login=True)
def _(s, w):
    """Empty chunks before a message, which are keep-alives."""
    w.s.sendall(b"\0\0" * 3)
    return stream(s, w, "one")


@on("frame.one_byte_chunks", login=True)
def _(s, w):
    w.s.sendall(chunked(encode(Struct(0x10, s.q("one"), {}, {})), 1))
    return w.until_summary()


@on("frame.bytes_after_the_message", login=True)
def _(s, w):
    w.s.sendall(chunked(encode(Struct(0x10, s.q("one"), {}, {})) + b"\x01"))
    return [w.until_summary(), w.call("RESET")]


@on("frame.not_a_structure", login=True)
def _(s, w):
    w.s.sendall(chunked(b"\x01"))
    return [w.until_summary(), w.message()]


@on("frame.reset_with_a_field", login=True)
def _(s, w):
    return [w.call("RESET", {}), w.message()]


@on("frame.half_message_then_close", login=True)
def _(s, w):
    """A message cut in the middle by the client: the server goes on."""
    w.s.sendall(b"\x00\x20\xb3\x10")
    w.s.close()
    return s.do("one")


# The connection is lost

@scenario("lost.in_transaction")
def _(s):
    s.do("insert_n", i=1)
    w = s.ready()
    w.call("BEGIN", {})
    w.call("RUN", s.q("set_n"), {"i": 1, "k": 9}, {})
    w.call("PULL", {"n": -1})
    w.s.close()
    at = time.monotonic()
    s.do("set_n", i=1, k=1)
    return {"lock_free_within_5_s": time.monotonic() - at < 5, "k": s.do("get_k", i=1)}


@scenario("lost.while_running")
def _(s):
    """The client leaves while its write transaction runs a long statement."""
    s.do("insert_many", l=list(range(1, 201)))
    w = s.ready()
    w.call("BEGIN", {})
    w.call("RUN", s.q("set_n"), {"i": 1, "k": 9}, {})
    w.call("PULL", {"n": -1})
    w.call("RUN", s.q("long"), {}, {})
    w.send("PULL", {"n": -1})
    time.sleep(0.5)
    w.s.close()
    took, done = [], threading.Event()

    def write():
        at = time.monotonic()
        s.do("set_n", i=1, k=1)
        took.append(time.monotonic() - at)
        done.set()
    threading.Thread(target=write, daemon=True).start()
    done.wait(19)
    return {"lock_free_within_19_s": bool(took)}


# Scenarios that end the process of the second reference (3.15.0, observed
# 2026-12-24): they are recorded with this text and not run there.
STOPS = {"memgraph": {
    "pull.qid_in_autocommit": "not run: it ends the server's process (exit 134)",
    "value.list_longer_than_message": "not run: the server allocates the length it reads and is killed at its memory limit",
}}


def main():
    a = argparse.ArgumentParser()
    for name in ("address", "user", "password", "dialect", "database", "out"):
        a.add_argument("--" + name, required=True)
    a.add_argument("--only", help="a prefix of the identifiers, for development")
    a = a.parse_args()
    s = Suite(a)
    results, broken = {}, 0
    for name, f in SCENARIOS.items():
        if a.only and not name.startswith(a.only):
            continue
        if name in STOPS.get(a.dialect, {}):
            results[name] = STOPS[a.dialect][name]
            continue
        at = time.monotonic()
        try:
            s.wipe()
            results[name] = Norm(scrub)(f(s))
        except NotInDialect as e:
            results[name] = {"not_in_dialect": str(e)}
        except NoVersion as e:
            results[name] = {"version_refused": str(e)}
        except Exception as e:  # noqa: BLE001: a broken scenario is a result too.
            print(f"raw: {name} is broken: {type(e).__name__}: {str(e)[:200]!r}", file=sys.stderr)
            if a.only:
                traceback.print_exc()
            broken += 1
            results[name] = {"broken": scrub(f"{type(e).__name__}: {e}")[:600]}
        took = time.monotonic() - at
        if took > 5:
            print(f"raw: {name} took {took:.1f} s", file=sys.stderr)
    s.wipe()
    Path(a.out).write_text(json.dumps(results, indent=1, sort_keys=True, ensure_ascii=False) + "\n")
    print(f"raw: {len(results)} scenarios, {broken} broken")


main()
