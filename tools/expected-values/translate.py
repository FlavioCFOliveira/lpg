"""GQL as lpg accepts it, in the form Neo4j (CYPHER 25) accepts.

Only the spelling changes, never the meaning: a construct without a Cypher
form is refused with `NoForm`, and its statement is reported as having no
equivalent.
"""

import re


class NoForm(Exception):
    """The statement has a construct that Cypher does not have."""


TOKEN = re.compile(r"""
    (?P<space>\s+|/\*.*?\*/|//[^\n]*|--[^\n]*)
  | (?P<text>@?'(?:[^'\\]|\\.|'')*'|@?"(?:[^"\\]|\\.|"")*")
  | (?P<name>`(?:[^`]|``)*`)
  | (?P<param>\$\$?\w+)
  | (?P<number>\d[\d_]*(?:\.(?!\.)\d*)?(?:[eE][+-]?\d+)?[fFdDmM]?|\.\d+(?:[eE][+-]?\d+)?[fFdDmM]?)
  | (?P<word>[^\W\d]\w*)
  | (?P<op>\|\||<=|>=|<>|->|<-|=>|\.\.|::|\|\+\||.)
""", re.X | re.S)

# lpg's function names that Neo4j spells in another way.
RENAMED = {
    "element_id": "elementId", "duration_between": "duration_between",
    "local_time": "local_time", "byte_length": None, "octet_length": None,
    "current_date": "date()", "current_time": "time()",
    "current_timestamp": "datetime()", "local_timestamp": "localdatetime()",
    "session_user": None, "log10": "log10", "ln": "ln",
    "stddev_samp": "stDev", "stddev_pop": "stDevP", "all_different": None,
    "same": None, "property_exists": None,
}
OPERATORS = {"mod": "%", "power": "^"}


def tokens(text):
    out = []
    for m in TOKEN.finditer(text):
        out.append([m.lastgroup, m.group()])
    return out


def _close(ts, i):
    """The index of the bracket that closes the one at `i`."""
    depth = 0
    for j in range(i, len(ts)):
        if ts[j][0] == "op":
            depth += {"(": 1, "[": 1, "{": 1, ")": -1, "]": -1, "}": -1}.get(ts[j][1], 0)
            if depth == 0:
                return j
    raise NoForm("unbalanced brackets")


def _next(ts, i):
    """The index of the first token after `i` that is not white space."""
    i += 1
    while i < len(ts) and ts[i][0] == "space":
        i += 1
    return i


def _instant(kind, text):
    """The function that reads the text of a temporal literal."""
    if kind == "DATE":
        return "date"
    if kind == "DURATION":
        return "duration"
    body = text.strip("'\"")
    time = body.partition("T")[2] if "T" in body else body
    zoned = bool(re.search(r"[Zz]|[+\-]\d\d|\[", time))
    if kind == "TIME":
        return "zoned_time" if zoned else "local_time"
    return "zoned_datetime" if zoned else "local_datetime"


def cypher(text):
    """The Cypher form of the GQL `text`."""
    ts = tokens(text)
    for t in ts:
        if t[0] == "space":
            t[1] = " "
        elif t[0] == "text":
            t[1] = _string(t[1])
        elif t[0] == "number":
            t[1] = t[1].rstrip("dDfFmM") if not t[1].startswith("0x") else t[1]
    _field_names(ts)
    i = 0
    while i < len(ts):
        kind, s = ts[i]
        up = s.upper()
        n = _next(ts, i)
        after = ts[n][1] if n < len(ts) else ""
        before = next((t[1] for t in reversed(ts[:i]) if t[0] != "space"), "")
        if kind == "word" and before not in (".", ":", "&", "|", "!") and after != ":":
            low = s.lower()
            if up in ("DATE", "TIME", "DATETIME", "TIMESTAMP", "DURATION") and n < len(ts) \
                    and ts[n][0] == "text":
                f = _instant("DATETIME" if up == "TIMESTAMP" else up, after)
                ts[i:n + 1] = [["word", f], ["op", "("], ["text", after], ["op", ")"]]
            elif up == "RECORD" and after == "{":
                ts[i] = ["space", " "]
            elif up == "PATH" and after == "[":
                raise NoForm("a path constructor")
            elif up in ("LIST", "ARRAY") and after == "[":
                ts[i] = ["space", " "]
            elif up == "VALUE" and after == "{":
                j = _close(ts, n)
                ts[i] = ["word", "COLLECT"]
                ts[j] = ["op", "}[0]"]
            elif up == "X" and n == i + 1 and n < len(ts) and ts[n][0] == "text":
                raise NoForm("byte string literal")
            elif up == "CAST" and after == "(":
                raise NoForm("CAST")
            elif up == "NULLS":
                raise NoForm("NULLS FIRST or LAST")
            elif up in ("SELECT", "USE", "SESSION", "AT", "EXCEPT", "INTERSECT", "OTHERWISE") \
                    and after not in ("(", "."):
                raise NoForm(up)
            elif up == "START" and after.upper() == "TRANSACTION" or \
                    up in ("COMMIT", "ROLLBACK") and after in ("", "WORK"):
                raise NoForm("transaction command")
            elif up in ("CREATE", "DROP") and after.upper() in (
                    "SCHEMA", "GRAPH", "PROPERTY", "OR", "DIRECTORY"):
                raise NoForm("catalog statement")
            elif up == "ORDINALITY" or up == "OFFSET" and before.upper() == "WITH":
                raise NoForm("WITH ORDINALITY or OFFSET")
            elif up == "IS" and _truth(ts, n):
                raise NoForm("IS TRUE, FALSE or UNKNOWN")
            elif low == "sum" and after == "(" and kind == "word":
                # GQL gives NULL for the sum of nothing, Cypher 0. The
                # rewritten text holds no `sum` that this branch sees again.
                j = _close(ts, n)
                args = "".join(t[1] for t in ts[n + 1:j])
                ts[i:j + 1] = [["done", "(CASE WHEN count("], *ts[n + 1:j],
                               ["done", f") > 0 THEN sum({_plain(args)}) END)"]]
            elif low in ("date", "local_datetime") and after == "(" and re.search(
                    r"^\(\s*\{[^{}]*epoch(millis|seconds)\b[^{}]*\}\s*\)$",
                    "".join(t[1] for t in ts[n:_close(ts, n) + 1]), re.I):
                # Neo4j reads the epoch fields only in datetime().
                j = _close(ts, n)
                ts[n], ts[j] = ["op", "(datetime("], ["op", "))"]
            elif low == "elements" and after == "(":
                j = _close(ts, n)
                p = "".join(t[1] for t in ts[n + 1:j]).strip()
                if not re.fullmatch(r"\w+", p):
                    raise NoForm("ELEMENTS of an expression")
                ts[i:j + 1] = [["done", f"CASE WHEN {p} IS NULL THEN NULL ELSE "
                                        f"[i IN range(0, 2 * length({p})) | CASE i % 2 WHEN 0 "
                                        f"THEN nodes({p})[i / 2] ELSE relationships({p})[i / 2] END] END"]]
            elif low in OPERATORS and after == "(":
                j = _close(ts, n)
                comma = _comma(ts, n, j)
                if comma is None:
                    raise NoForm(s)
                ts[i] = ["space", " "]
                ts[n] = ["op", "(("]
                ts[comma] = ["op", f") {OPERATORS[low]} ("]
                ts[j] = ["op", "))"]
            elif low in RENAMED and (after == "(" or low.startswith(("current", "local_times", "session"))):
                if RENAMED[low] is None:
                    raise NoForm(s)
                ts[i] = ["word", RENAMED[low]]
        i += 1
    return "".join(t[1] for t in ts)


def _plain(args):
    """The argument of the second copy of an aggregate, translated."""
    return cypher(args)


def _field_names(ts):
    """The field names of records written as strings: GQL has them, Cypher
    wants a delimited name."""
    before = ""
    for i, (kind, s) in enumerate(ts):
        if kind == "space":
            continue
        n = _next(ts, i)
        if kind == "text" and before in ("{", ",") and n < len(ts) and ts[n][1] == ":":
            ts[i] = ["name", "`" + s[1:-1].replace("`", "``") + "`"]
        before = s


def _comma(ts, a, b):
    depth, found = 0, []
    for j in range(a + 1, b):
        if ts[j][0] == "op":
            depth += {"(": 1, "[": 1, "{": 1, ")": -1, "]": -1, "}": -1}.get(ts[j][1], 0)
            if ts[j][1] == "," and depth == 0:
                found.append(j)
    return found[0] if len(found) == 1 else None


def _truth(ts, n):
    if n < len(ts) and ts[n][1].upper() == "NOT":
        n = _next(ts, n)
    return n < len(ts) and ts[n][1].upper() in ("TRUE", "FALSE", "UNKNOWN", "DIRECTED", "SOURCE",
                                                "DESTINATION")


def _string(s):
    """A GQL string in Cypher: a doubled quote and `@` (no escapes)."""
    raw = s.startswith("@")
    if raw:
        s = s[1:]
    q, body = s[0], s[1:-1]
    if raw:
        body = body.replace("\\", "\\\\")
    else:
        # Neo4j does not read `\U`, which takes six hexadecimal digits in GQL.
        body = re.sub(
            r"(?<!\\)((?:\\\\)*)\\U([0-9A-Fa-f]{6})",
            lambda m: m[1] + chr(int(m[2], 16)),
            body,
        )
    return q + body.replace(q * 2, "\\" + q) + q


def sort_keys(text):
    """The names in the outermost ORDER BY of `text`: rows that agree on
    them may come in any order. `None` without an ORDER BY, and `[]` when a
    key is no plain name."""
    if not ordered(text):
        return None
    ts = [t for t in tokens(text) if t[0] != "space"]
    at = max(i for i, t in enumerate(ts) if t[1].upper() == "ORDER")
    names, fresh = [], True
    for kind, s in ts[at + 2:]:
        up = s.upper()
        if up in ("LIMIT", "OFFSET", "SKIP", "NEXT", "UNION"):
            break
        if s == ",":
            fresh = True
        elif fresh and kind in ("word", "name"):
            names.append(s.strip("`"))
            fresh = False
        elif up not in ("ASC", "ASCENDING", "DESC", "DESCENDING", "NULLS", "FIRST", "LAST"):
            return []
    return names


def free_choice(text):
    """What a statement leaves to the implementation: "ends" when it takes
    any path of each pair of ends, "length" when any of the shortest ones,
    "limit" when it takes some rows of an order that has ties."""
    out = set()
    for m in re.finditer(r"\b(?:ANY\s+SHORTEST|SHORTEST\s+\d+(?!\s*(?:PATHS?\s+)?GROUPS?)|ANY)\b", text, re.I):
        out.add("length" if "SHORTEST" in m[0].upper() else "ends")
    if re.search(r"\b(LIMIT|OFFSET|SKIP)\b", text, re.I):
        out.add("limit")
    return out


def ordered(text):
    """Whether the outermost result of `text` has an ORDER BY."""
    depth, out = 0, False
    for k, s in tokens(text):
        if k == "op":
            depth += {"(": 1, "[": 1, "{": 1, ")": -1, "]": -1, "}": -1}.get(s, 0)
        elif k == "word" and depth == 0:
            up = s.upper()
            if up == "ORDER":
                out = True
            elif up in ("MATCH", "NEXT", "UNION", "FOR", "CALL"):
                out = False
    return out
