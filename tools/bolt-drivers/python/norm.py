"""Typed JSON (values.json) to driver values and back, and the normal form
of errors and summaries. The Go suite has the same rules in norm.go."""

import math
import re
from uuid import UUID

import pytz
from neo4j.exceptions import GqlError, Neo4jError
from neo4j.graph import Node, Path, Relationship
from neo4j.spatial import CartesianPoint, Point, WGS84Point
from neo4j.time import Date, DateTime, Duration, Time
from neo4j.types import UnsupportedType
from neo4j.vector import Vector

VECTOR = {"INTEGER8": "i8", "INTEGER16": "i16", "INTEGER32": "i32",
          "INTEGER64": "i64", "FLOAT32": "f32", "FLOAT64": "f64"}
VECTOR_NAME = {v: k for k, v in VECTOR.items()}


def _clock(text):
    m = re.fullmatch(r"(\d\d):(\d\d):(\d\d)(?:\.(\d+))?(?:([+-])(\d\d):(\d\d))?", text)
    h, mi, s, f, sign, oh, om = m.groups()
    parts = int(h), int(mi), int(s), int((f or "").ljust(9, "0"))
    minutes = None if sign is None else (int(oh) * 60 + int(om)) * (-1 if sign == "-" else 1)
    return parts, minutes


def _zone(minutes):
    return pytz.UTC if minutes == 0 else pytz.FixedOffset(minutes)


def to_driver(v):
    if isinstance(v, list):
        return [to_driver(x) for x in v]
    if not isinstance(v, dict):
        return v
    (kind, x), = v.items()
    if kind == "int":
        return int(x)
    if kind == "float":
        return float(x)
    if kind == "bytes":
        return bytes.fromhex(x)
    if kind == "map":
        return {k: to_driver(y) for k, y in x.items()}
    if kind == "date":
        return Date(*map(int, x.split("-")))
    if kind in ("time", "local_time"):
        parts, minutes = _clock(x)
        return Time(*parts, tzinfo=None if minutes is None else _zone(minutes))
    if kind in ("datetime", "local_datetime"):
        text, _, zone = x.partition("[")
        day, clock = text.split("T")
        parts, minutes = _clock(clock)
        d = DateTime(*map(int, day.split("-")), *parts)
        if minutes is None:
            return d
        d = _zone(minutes).localize(d)
        return d.astimezone(pytz.timezone(zone[:-1])) if zone else d
    if kind == "duration":
        return Duration(months=x[0], days=x[1], seconds=x[2], nanoseconds=x[3])
    if kind == "point":
        c = [float(y) for y in x[1:]]
        cls = WGS84Point if x[0] in (4326, 4979) else CartesianPoint
        return cls(c)
    if kind == "vector":
        read = float if x["type"].startswith("FLOAT") else int
        return Vector([read(e) for e in x["elements"]], VECTOR[x["type"]])
    if kind == "uuid":
        return UUID(x)
    raise ValueError(kind)


def _float(f):
    if math.isnan(f):
        return "NaN"
    return repr(f).replace("inf", "Infinity")


def _nanos(n):
    return f".{n:09}".rstrip("0") if n else ""


def _offset(t):
    s = int(t.utcoffset().total_seconds())
    m, sec = divmod(abs(s), 60)
    return f"{'-' if s < 0 else '+'}{m // 60:02}:{m % 60:02}" + (f":{sec:02}" if sec else "")


def _time(t):
    return f"{t.hour:02}:{t.minute:02}:{int(t.second):02}{_nanos(t.nanosecond)}"


class Norm:
    """The normal form of the values of one scenario. Element identifiers
    differ between runs, so each becomes e0, e1, … in order of appearance."""

    def __init__(self):
        self.ids = {}

    def id(self, element_id):
        return self.ids.setdefault(element_id, f"e{len(self.ids)}")

    def __call__(self, v):
        if v is None or isinstance(v, (bool, str)):
            return v
        if isinstance(v, int):
            return {"int": str(v)}
        if isinstance(v, float):
            return {"float": _float(v)}
        if isinstance(v, (bytes, bytearray)):
            return {"bytes": bytes(v).hex()}
        if isinstance(v, Node):
            return {"node": {"id": self.id(v.element_id), "labels": sorted(v.labels),
                             "properties": {k: self(v[k]) for k in sorted(v)}}}
        if isinstance(v, Relationship):
            return {"relationship": {"id": self.id(v.element_id), "type": v.type,
                                     "start": self.id(v.start_node.element_id),
                                     "end": self.id(v.end_node.element_id),
                                     "properties": {k: self(v[k]) for k in sorted(v)}}}
        if isinstance(v, Path):
            return {"path": {"nodes": [self(n) for n in v.nodes],
                             "relationships": [self(r) for r in v.relationships]}}
        if isinstance(v, Duration):
            return {"duration": [v.months, v.days, v.seconds, v.nanoseconds]}
        if isinstance(v, Point):
            return {"point": [v.srid, *map(_float, v)]}
        if isinstance(v, (list, tuple)):
            return [self(x) for x in v]
        if isinstance(v, dict):
            return {"map": {k: self(v[k]) for k in sorted(v)}}
        if isinstance(v, DateTime):
            text = f"{v.year:04}-{v.month:02}-{v.day:02}T{_time(v)}"
            if v.tzinfo is None:
                return {"local_datetime": text}
            zone = getattr(v.tzinfo, "zone", None)
            named = zone is not None and v.tzinfo is not pytz.UTC
            return {"datetime": text + _offset(v) + (f"[{zone}]" if named else "")}
        if isinstance(v, Date):
            return {"date": f"{v.year:04}-{v.month:02}-{v.day:02}"}
        if isinstance(v, Time):
            if v.tzinfo is None:
                return {"local_time": _time(v)}
            return {"time": _time(v) + _offset(v)}
        if isinstance(v, Vector):
            elements = [_float(e) if isinstance(e, float) else str(e) for e in v.to_native()]
            return {"vector": {"type": VECTOR_NAME[v.dtype.value], "elements": elements}}
        if isinstance(v, UUID):
            return {"uuid": str(v)}
        if isinstance(v, UnsupportedType):
            return {"unsupported": {"name": v.name, "message": v.message,
                                    "minimum": list(v.minimum_protocol_version)}}
        raise TypeError(f"no normal form of {type(v)}")


UUIDS = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
SCRUB = [
    (re.compile(rf"\b\d+:{UUIDS}:\d+"), "<element_id>"),
    (re.compile(UUIDS), "<uuid>"),
    (re.compile(r"(127\.0\.0\.1|localhost):\d+"), "<address>"),
    (re.compile(r"\b(transaction|query|bolt|Node|NODE|Relationship|RELATIONSHIP|node|relationship|tx)([-(: ])\d+"), r"\1\2<n>"),
    (re.compile(r"(latest transaction ID is '|Latest database version is )\d+"), r"\1<n>"),
    (re.compile(r"node<\d+>"), "node<n>"),
    (re.compile(r"\[B@[0-9a-f]+"), "[B@<hash>"),
    (re.compile(r"\b(transactionId|clientId)=\d+"), r"\1=<n>"),
]


def scrub(text):
    """A text without what differs between two runs."""
    for pattern, by in SCRUB:
        text = pattern.sub(by, text)
    return text


def plain(v):
    """A diagnostic record as JSON."""
    if isinstance(v, dict):
        return {k: plain(v[k]) for k in sorted(v)}
    if isinstance(v, (list, tuple)):
        return [plain(x) for x in v]
    return scrub(v) if isinstance(v, str) else v


def error(e):
    """The normal form of an exception: what the server sent, or, for an
    error of the driver itself, its class."""
    if isinstance(e, Neo4jError):
        causes, c = [], e.__cause__
        while isinstance(c, GqlError):
            causes.append({"gql_status": c.gql_status,
                           "description": scrub(c.gql_status_description),
                           "classification": c.gql_raw_classification,
                           "message": scrub(c.message)})
            c = c.__cause__
        return {"error": {
            "from": "server", "code": e.code, "message": scrub(e.message),
            "gql_status": e.gql_status, "description": scrub(e.gql_status_description),
            "classification": e.gql_raw_classification,
            "diagnostic_record": plain(dict(e.diagnostic_record)),
            "causes": causes, "retryable": e.is_retryable()}}
    return {"error": {"from": "driver", "class": type(e).__name__}}


COUNTERS = ["nodes_created", "nodes_deleted", "relationships_created", "relationships_deleted",
            "properties_set", "labels_added", "labels_removed", "indexes_added",
            "indexes_removed", "constraints_added", "constraints_removed", "system_updates",
            "contains_updates", "contains_system_updates"]


def summary(s):
    p = lambda x: None if x is None else [x.line, x.column, x.offset]
    counters = {n: getattr(s.counters, n) for n in COUNTERS}
    return {
        "query_type": s.query_type, "database": s.database,
        "counters": {k: v for k, v in counters.items() if v},
        "times": all(isinstance(t, int) and t >= 0 for t in
                     (s.result_available_after, s.result_consumed_after)),
        "gql": [{"gql_status": g.gql_status, "description": scrub(g.status_description),
                 "classification": g.raw_classification, "severity": g.raw_severity,
                 "position": p(g.position), "diagnostic_record": plain(dict(g.diagnostic_record))}
                for g in s.gql_status_objects],
        "notifications": [{"code": n.code, "title": n.title, "description": scrub(n.description),
                           "severity": n.raw_severity_level, "category": n.raw_category,
                           "position": p(n.position)}
                          for n in s.summary_notifications],
    }
