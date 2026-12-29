"""Translate the gql-compat cases into lpg's own scenarios (rmp #52, #543).

User decision 2026-10-08 (rmp #37, "Como input, traduzido"): gql-compat's cases feed lpg's own
scenarios, translated and attributed. This script reads every case except the `performance`,
`scale` and `fault` ones and writes one `.feature` file per gql-compat suite file under
`tests/tck/lpg/features/gql-compat/`, in the step vocabulary of lpg's conformance runner
(`src/tck/run.rs`). Which of them run is `tests/tck/selection.tsv`'s (`tck_manifest.py`):

* the case's fixture (data, `corpus/suite/00-fixtures.yaml`) becomes one `INSERT` statement in
  a `having executed:` step; `params` becomes `parameters are:`; each `setup` statement becomes
  a `having executed:` step;
* the query becomes `executing query:`;
* `expect` becomes `the result should be, in any order:` (`unordered: true`) or `in order:`,
  `the result should be empty`, `the statement succeeds`, or `an exception condition should
  be raised:` with the case's code and its `also_gqlstatus` codes joined by ` or `; `reject`
  is 42001, invalid syntax; `diagnostic` becomes `the diagnostic record should hold:`;
* the tags name the case's features, its ISO subclauses that are `GQL.g4` subclause headings,
  and the headings of its `productions`, as `@clause-N.N`.

A case whose condition lpg reports differently by a recorded user decision (`DECIDED`) gets
lpg's expectation instead, and its attribution comment states the change and the decision.

Usage:
  python3 -I -B gqlcompat_translate.py GQL_COMPAT_DIR GQL_G4 OUT_DIR
Own code (MIT, lpg project); PyYAML for the case files.
"""
import datetime
import os
import re
import sys

import yaml

COMMIT = "9de1991"


class Loader(yaml.SafeLoader):
    """YAML 1.2 booleans: only `true` and `false` (PyYAML follows YAML 1.1, where `yes` and
    `no` are booleans; gql-compat's expected cells use `yes` as a string)."""


Loader.yaml_implicit_resolvers = {
    k: [(tag, rx) for tag, rx in v if tag != "tag:yaml.org,2002:bool"]
    for k, v in yaml.SafeLoader.yaml_implicit_resolvers.items()}
Loader.add_implicit_resolver("tag:yaml.org,2002:bool", re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"),
                             list("tTfF"))

# Cases whose expected condition lpg changes by a recorded user decision: case id ->
# (lpg's `an exception condition should be raised:` value, the change note).
DECIDED = {
    "condition/42001/diagnostic-record-points-at-the-place": (
        "42001",
        "a new session of lpg works in its home schema, `/public` (FR-SES-001), not in the root"),
    "condition/42002/diagnostic-record-names-the-subject": (
        "42002",
        "lpg's diagnostic record has the fields of the standard, OPERATION, OPERATION_CODE and "
        "CURRENT_SCHEMA, and a position (rmp #591); the subject is what the text holds at that "
        "position"),
    "condition/42002/redeclared-variable": (
        "42000 caused by 22N27",
        "expects 42000 with the cause 22N27 (invalid entity type) instead of 42002: a variable "
        "bound twice is 42000 (DECISION 326 on rmp #43), with a detailed cause (user decision "
        "2026-10-11, DECISION 386 on rmp #52)"),
}

# Columns whose whole numbers lpg returns as floats, by case: YAML writes them as integers, and
# gql-compat compares the two by value (`rows/rows.go`, `StrictTypes`). lpg's scenarios pin the type.
FLOATS = {
    "optional/gl08/approximate-number-scientific-with-suffix": [0],
    "optional/gf01/floor-ceiling-absolute": [0, 1, 2],
    "optional/gf01/power-square-root-modulus": [0, 1, 3],
    "optional/gf02/trigonometric-functions": [0, 1],
    "optional/gf03/logarithmic-functions": [0, 1, 2],
}

# Implementation-defined items whose approved value makes a `limit` case unreachable
# (functional spec BR-GQL-002): IL001, no minimum label-set cardinality for a node, applies only
# to the node case; IW014, two identifiers are confusable only if equal, so 42004 never arises;
# IL015, a list or path holds up to 2^32 - 1 elements (TS-21 Sizes), so a five-element path never
# raises 22G10.
UNREACHABLE_LIMIT = {("IL001", "condition/22g0n/node-with-no-labels"),
                     ("IW014", "condition/42004/two-identifiers-that-look-the-same"),
                     ("IL015", "condition/22g10/path-longer-than-the-implementation-holds")}

# Cases that GQL.g4 rejects and the ISO BNF insert allows, with the production (rmp #544, #590):
# they are selected. Every other rejected case was compared with the insert on 2026-12-25 and is
# outside it too: `LOCAL DATETIME '...'` and the like as a literal, a reserved word as a name
# (`nothing`, `year`, `city = p.city` as a grouping element), `$$p` as a value, a graph or
# binding table value without `GRAPH` or `TABLE`, a negative `LIMIT`, `BINDING TABLE` without its
# field types.
ISO_BNF = {
    "optional/gl12/sql-interval-year-to-month": "<SQL-interval literal>",
    "optional/gl12/sql-interval-day-to-second": "<SQL-interval literal>",
    "optional/gq19/graph-pattern-yield-no-bindings": "<graph pattern yield item list>",
}

# The rule of GQL.g4 that refuses a case (rmp #583, #593), written in the last column of
# `selection.tsv`; `src/tck/mod.rs` asks one of each condition case that is `not-gql`.
_FIELD = "fieldName: YEAR, MONTH and DAY are reserved words, so a field of these names is delimited"
_INTEGER = "nonNegativeIntegerSpecification: an unsigned integer or a parameter, without a sign"
_REFERENCE = "valueExpression: `$$name` is a referenceParameterSpecification, which is no value"
NOT_GQL_RULE = {
    "optional/gs02/session-set-binding-table-from-a-subquery": _REFERENCE,
    "optional/gs11/session-set-value-from-a-subquery":
        "valueInitializer: a value; a subquery is one as `VALUE {...}`",
    "optional/gs13/session-set-binding-table-from-a-reference": _REFERENCE,
    "condition/42002/unbound-variable": "bindingVariable: NOTHING is a reserved word",
    "condition/22g02/negative-limit": _INTEGER,
    "condition/22g02/negative-offset": _INTEGER,
    "condition/22g05/datetime-field-that-is-not-a-field": _FIELD,
    "condition/22g06/datetime-field-out-of-range": _FIELD,
}


def gql_value(v):
    """A property value of a fixture, written in GQL."""
    if v is None:
        return "NULL"
    if isinstance(v, bool):
        return "TRUE" if v else "FALSE"
    if isinstance(v, int):
        return str(v)
    if isinstance(v, float):
        # The exponent form is approximate, a float; `1.5` is a decimal.
        return repr(v) + "e0"
    if isinstance(v, str):
        return "'" + v.replace("\\", "\\\\").replace("'", "\\'") + "'"
    if isinstance(v, list):
        return "[" + ", ".join(gql_value(x) for x in v) + "]"
    if isinstance(v, dict) and len(v) == 1:
        # A temporal value: `{date: "2024-01-15"}`.
        (kind, text), = v.items()
        return f"{kind.upper()} {gql_value(text)}"
    raise SystemExit(f"fixture value {v!r} has no GQL form")


def props(p):
    if not p:
        return ""
    return " {" + ", ".join(f"{k}: {gql_value(v)}" for k, v in p.items()) + "}"


def fixture_insert(fx):
    """One INSERT statement for a fixture, or None for an empty one."""
    items = []
    for n in fx.get("nodes") or []:
        labels = ":" + "&".join(n["labels"]) if n.get("labels") else ""
        items.append(f"({n['key']}{labels}{props(n.get('props'))})")
    for e in fx.get("edges") or []:
        left, right = ("~[", "]~") if e.get("undirected") else ("-[", "]->")
        items.append(f"({e['from']}){left}:{e['type']}{props(e.get('props'))}{right}({e['to']})")
    if not items:
        return None
    return "INSERT " + ",\n       ".join(items)


def cell(v):
    """A value of an expected row, in the TCK table notation."""
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (int, float)):
        return repr(v)
    if isinstance(v, (datetime.date, datetime.datetime)):
        return "'" + v.isoformat() + "'"
    if isinstance(v, str):
        # The value literal escapes `\` and `'`; the Gherkin table cell then escapes `\`
        # and `|` again.
        lit = "'" + v.replace("\\", "\\\\").replace("'", "\\'") + "'"
        return lit.replace("\\", "\\\\").replace("|", "\\|")
    if isinstance(v, list):
        return "[" + ", ".join(cell(x) for x in v) + "]"
    if isinstance(v, dict):
        # A reference (gql-compat `corpus/corpus.go`, `Case.Params`), or a record.
        if "$graph" in v:
            return "GRAPH " + cell(v["$graph"])
        if "$table" in v:
            return "TABLE " + cell(v["$table"])
        return "{" + ", ".join(f"{k}: {cell(x)}" for k, x in v.items()) + "}"
    raise SystemExit(f"expected value {v!r} has no table form")


def load(gcdir):
    """The fixtures by name, and `(suite file, case)` of every case to translate, its `kind`
    and `fixture` completed from the file's defaults."""
    suite = os.path.join(gcdir, "corpus", "suite")
    fixtures, cases = {}, []
    for fn in sorted(os.listdir(suite)):
        d = yaml.load(open(os.path.join(suite, fn), encoding="utf-8"), Loader=Loader)
        fixtures.update((f["name"], f) for f in d.get("fixtures") or [])
        defaults = d.get("defaults") or {}
        for c in d.get("cases") or []:
            for k in ("kind", "fixture"):
                if not c.get(k) and defaults.get(k):
                    c[k] = defaults[k]
            if c["kind"] != "performance" and not c.get("scale") and not c.get("fault"):
                cases.append((fn, c))
    return fixtures, cases


def docstring(text, indent="      "):
    body = "\n".join(indent + line if line else "" for line in text.rstrip("\n").split("\n"))
    return f'{indent}"""\n{body}\n{indent}"""\n'


def table(rows, indent="      "):
    widths = [max(len(r[i]) for r in rows) for i in range(len(rows[0]))]
    return "".join(indent + "| " + " | ".join(c.ljust(w) for c, w in zip(r, widths)) + " |\n"
                   for r in rows)


def main():
    gcdir, g4_path, out = sys.argv[1:4]
    headings = {}
    for line in open(g4_path, encoding="utf-8"):
        m = re.match(r"// (\d+(?:\.\d+)*) (.*)$", line.rstrip("\n"))
        if m:
            headings[m.group(1)] = m.group(2)
    fixtures, cases = load(gcdir)
    os.makedirs(out, exist_ok=True)
    for old in os.listdir(out):
        if old.endswith(".feature"):
            os.remove(os.path.join(out, old))
    written = 0
    for fn in sorted({fn for fn, _ in cases}):
        scenarios = []
        for c in (c for f, c in cases if f == fn):
            clauses = [s for s in c.get("subclauses", []) if s in headings]
            for p in c.get("productions", []):
                clauses += [n for n, h in headings.items() if f"<{p}>" in h]
            clauses = sorted(set(clauses), key=lambda s: [int(x) for x in s.split(".")])
            tags = [f"@{f}" for f in c.get("features", [])] + [f"@clause-{n}" for n in clauses]
            if not tags:
                raise SystemExit(f"{c['id']}: no feature and no GQL.g4 subclause")
            s = f"  # gql-compat @ {COMMIT}, corpus/suite/{fn}, case {c['id']}"
            if c.get("subclauses"):
                s += f" (ISO subclauses {', '.join(c['subclauses'])})"
            s += "\n"
            if c["id"] in DECIDED:
                s += f"  # Changed by lpg: {DECIDED[c['id']][1]}.\n"
            s += "  " + " ".join(tags) + "\n"
            s += f"  Scenario: [{c['id']}] {' '.join(c['name'].split())}\n"
            s += "    Given an empty graph\n"
            if c.get("fixture"):
                ins = fixture_insert(fixtures[c["fixture"]])
                if ins:
                    s += "    And having executed:\n" + docstring(ins)
            if c.get("params"):
                s += "    And parameters are:\n"
                s += table([[k, cell(v)] for k, v in c["params"].items()])
            for st in c.get("setup") or []:
                s += "    And having executed:\n" + docstring(st)
            s += "    When executing query:\n" + docstring(c["query"])
            e = c["expect"]
            kind = e["kind"]
            if kind == "rows":
                order = "in any order" if e.get("unordered") else "in order"
                fl = FLOATS.get(c["id"], [])
                rows = [list(e["columns"])] + [
                    [cell(float(v) if i in fl else v) for i, v in enumerate(r)]
                    for r in e.get("rows") or []]
                s += f"    Then the result should be, {order}:\n" + table(rows)
            elif kind == "empty":
                s += "    Then the result should be empty\n"
            elif kind == "accept":
                s += "    Then the statement succeeds\n"
            elif kind == "error":
                codes = [e["gqlstatus"]] + list(e.get("also_gqlstatus") or [])
                want = DECIDED[c["id"]][0] if c["id"] in DECIDED else " or ".join(codes)
                s += f"    Then an exception condition should be raised: {want}\n"
                record = e.get("diagnostic")
                if record:
                    s += "    And the diagnostic record should hold:\n"
                    if "schema" in record:
                        record["schema"] = "/public"
                    s += table([[k, str(v).lower() if v is True else str(v)] for k, v in record.items()])
            elif kind == "reject":
                s += "    Then an exception condition should be raised: 42001\n"
            else:
                raise SystemExit(f"{c['id']}: unknown expectation {kind}")
            scenarios.append(s)
        stem = fn[:-len(".yaml")]
        with open(os.path.join(out, stem + ".feature"), "w", encoding="utf-8") as f:
            f.write(f"# Translated from gql-compat @ {COMMIT} (https://github.com/tamnd/gql-compat),\n"
                    f"# corpus/suite/{fn}, licensed Apache-2.0 (LICENSE-gql-compat in this\n"
                    f"# directory; gql-compat states no copyright notice and has no NOTICE file).\n"
                    f"# Changed: the cases are rewritten as scenarios of lpg's conformance runner,\n"
                    f"# with their fixtures as INSERT statements, by\n"
                    f"# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.\n\n")
            f.write(f"Feature: gql-compat {stem}\n\n")
            f.write("\n".join(scenarios))
        written += len(scenarios)
    print(f"translated {written} cases")


if __name__ == "__main__":
    main()
