#!/usr/bin/env python3
"""Writes the grid of rmp #470: every function, operator and constructor
that lpg supports, with edge arguments, one JSON object a line, for the test
`record_the_statements_of_a_file` (`src/test_support/record.rs`).

    grid.py FILE [STATED.rs]

STATED.rs: `src/types/tests.rs`, whose table of temporal texts joins the
grid.
"""

import itertools
import json
import re
import sys

MAX = "9223372036854775807"
NAN = {"nan": "NaN", "inf": "Infinity", "ninf": "-Infinity"}

NUMBERS = ["0", "1", "-1", "2", "3", "7", "-7", "10", MAX, f"-{MAX}", f"(-{MAX} - 1)",
           "9007199254740993", "0e0", "-0e0", "1e0", "1.5e0", "-2.5e0", "3e0", "0.1e0", "1e308", "5e-324",
           "9.007199254740992e15", "9.223372036854775807e18", "$nan", "$inf", "$ninf"]
POINTS = {"pa": [7203, ["1.0", "2.0"]], "pb": [7203, ["1.0", "3.0"]], "pc": [7203, ["2.0", "1.0"]],
          "pz": [7203, ["-0.0", "0.0"]], "p3": [9157, ["1.0", "2.0", "3.0"]], "pg": [4326, ["1.0", "2.0"]],
          "ph": [4979, ["1.0", "2.0", "3.0"]]}
PARAMS = {**{k: {"float": v} for k, v in NAN.items()}, **{k: {"point": v} for k, v in POINTS.items()}}
TEMPORAL = ["DATE '2020-02-29'", "DATE '2020-03-01'", "TIME '10:00'", "TIME '10:00:00.000000001'",
            "TIME '10:00+01:00'", "TIME '09:00Z'", "TIME '23:59:59.999999999-18:00'",
            "DATETIME '2020-02-29T10:00'", "DATETIME '2020-02-29T00:00'",
            "DATETIME '2020-02-29T10:00+01:00'", "DATETIME '2020-02-29T09:00Z'",
            "DATETIME '2020-02-29T10:00[Europe/Berlin]'", "DATETIME '2020-07-01T10:00[Europe/Lisbon]'",
            "DATETIME '1969-12-31T23:59:59.5Z'"]
DURATIONS = ["DURATION 'PT0S'", "DURATION 'P1D'", "DURATION 'PT24H'", "DURATION 'P1M'", "DURATION 'P30D'",
             "DURATION 'P12M'", "DURATION 'P-1M'", "DURATION 'PT-0.5S'", "DURATION 'P1Y2M3DT4H5M6.789S'",
             "DURATION 'P-1DT1H'"]
OTHER = ["NULL", "TRUE", "FALSE", "''", "'a'", "'A'", "'ab'", "'\\u00e9'", "'e\\u0301'", "'1'",
         "'\\uFFFF'", "'\\U01F600'",
         "[]", "[1]", "[1, 2]", "[2]", "[NULL]", "[1, NULL]", "[1e0]", "['a']", "[$nan]", "[[1], []]",
         "{a: 1}", "{a: 1e0}", "{a: NULL}", "{b: 1}", "{a: 1, b: 2}", "{b: 2, a: 1}"]
STRINGS = ["''", "' '", "'  a b  '", "'abc'", "'ABC'", "'a\\u03BBb'", "'\\u00DF'", "'\\u0130'", "'\\u01C5'",
           "'\\u03A3\\u03A3'", "'\\u1E9E'", "'\\uFB01'", "'\\u00e9'", "'e\\u0301'", "'\\U01F600x'",
           "'\\t a\\n'", "'\\u00A0a\\u00A0'", "'\\u3000a'", "'\\u212B'", "'\\u0149'", "'i'", "'I'",
           "'\\uAC00'", "'\\u0000'", "'a''b'", "NULL"]


def cases(stated):
    def one(x, **more):
        yield {"text": f"RETURN {x} AS x", **more}

    for a, b in itertools.product(NUMBERS, NUMBERS):
        for op in "+-*/":
            yield from one(f"{a} {op} {b}")
    every = NUMBERS[:1] + ["1", "1e0", "2", "0.5e0", "-0e0", "$nan", "$inf", "9007199254740993",
                           "9.007199254740992e15"] + TEMPORAL + DURATIONS + OTHER
    points = [f"${p}" for p in POINTS] + ["[$pa]", "[$pb]", "{a: $pa}"]
    for a, b in itertools.chain(itertools.product(every, every), itertools.product(points, points),
                                itertools.product(points, ["1", "'a'", "[1]", "NULL", "$nan"])):
        yield {"text": f"LET a = {a}, b = {b} RETURN a = b AS eq, a <> b AS ne, a < b AS lt, a <= b AS le, "
                       "a > b AS gt, a >= b AS ge"}
        yield {"text": f"FOR x IN [{a}, {b}] RETURN x ORDER BY x"}
        yield {"text": f"FOR x IN [{a}, {b}] RETURN DISTINCT x AS x"}
        yield {"text": f"FOR x IN [{a}, {b}] RETURN min(x) AS lo, max(x) AS hi, count(x) AS n, "
                       "count(DISTINCT x) AS d"}
    for a in points:
        for form in ("{} IS NULL", "SIZE({})", "ABS({})", "{} + 1", "{} || 'z'", "NULLIF({}, $pa)", "[{}, {}]",
                     "{}.x", "{}.y", "{}.z", "{}.longitude", "{}.latitude", "{}.height", "{}.srid", "{}.crs",
                     "{}.foo"):
            yield from one(form.format(*[a] * form.count("{}")))
        for f in ("sum", "avg", "min", "max", "collect_list"):
            yield {"text": f"FOR x IN [{a}, $pa, NULL] RETURN {f}(x) AS r"}
    setup = ["INSERT (:A {k: 1})-[:R {k: 1}]->(:A {k: 2})-[:R {k: 2}]->(:A {k: 3})"]
    graph = ["n", "m", "e", "f", "p", "q", "[n]", "[m]", "[p]", "{a: n}"]
    for a, b in itertools.chain(itertools.product(graph, graph), itertools.product(graph, ["1", "'a'", "NULL"])):
        yield {"text": f"MATCH p = (n)-[e]->(m)-[f]->() MATCH q = (n)-[e]->(m) LET a = {a}, b = {b} RETURN a = b "
                       "AS eq, a <> b AS ne, a < b AS lt, a <= b AS le, a > b AS gt, a >= b AS ge", "setup": setup}
        yield {"text": f"MATCH p = (n)-[e]->(m)-[f]->() MATCH q = (n)-[e]->(m) FOR x IN [{a}, {b}] RETURN DISTINCT "
                       "x AS x", "setup": setup}
        yield {"text": f"MATCH p = (n)-[e]->(m)-[f]->() MATCH q = (n)-[e]->(m) FOR x IN [{a}, {b}] RETURN x "
                       "ORDER BY x", "setup": setup}
    match = "MATCH p = (n)-[e]->(m)-[f]->(o) MATCH q = (n)-[e]->(m) MATCH r = (m)-[f]->(o) "
    for a in ["n", "e", "p", "q", "[n]", "NULL"]:
        for form in ("PATH_LENGTH({})", "ELEMENTS({})", "SIZE(ELEMENTS({}))", "CARDINALITY({})", "SIZE({})", "{}.k",
                     "{}.nothing", "{} IS NULL", "{} IS NOT NULL", "{} IS LABELED A", "{} IS LABELED B", "{} + 1",
                     "{} || {}", "ABS({})", "UPPER({})", "CAST({} AS STRING)", "NULLIF({}, n)", "COALESCE(NULL, {})",
                     "PROPERTY_EXISTS({}, k)", "PROPERTY_EXISTS({}, z)", "{} IS DIRECTED", "n IS SOURCE OF {}",
                     "m IS SOURCE OF {}", "m IS DESTINATION OF {}", "SAME({}, n)", "ALL_DIFFERENT({}, n)"):
            yield {"text": match + f"RETURN {form.format(*[a] * form.count('{}'))} AS x", "setup": setup}
        for f in ("count", "min", "max", "sum", "avg", "collect_list"):
            yield {"text": match + f"FOR x IN [{a}, {a}, NULL] RETURN {f}(x) AS r", "setup": setup}
    for a, b in itertools.product("pqr", "pqr"):
        yield {"text": match + f"RETURN {a} || {b} AS x", "setup": setup}
    for items in ("n", "n, e, m", "m, e, n", "n, e, m, f, o", "m, f, o", "n, f, m", "n, e", "e", "n, e, NULL"):
        yield {"text": match + f"RETURN PATH [{items}] AS x", "setup": setup}
    truth = ["TRUE", "FALSE", "NULL"]
    for a, b in itertools.product(truth, truth):
        yield from one(f"{a} AND {b}")
        yield from one(f"{a} OR {b}")
        yield from one(f"{a} XOR {b}")
    for a in every:
        for form in ("NOT {}", "{} IS NULL", "{} IS NOT NULL", "-{}", "+{}", "CHAR_LENGTH({})", "UPPER({})",
                     "TRIM({})", "SIZE({})", "CARDINALITY({})", "ABS({})", "COALESCE(NULL, {})", "{} || 'z'",
                     "'z' || {}", "{} || [1]", "NULLIF({}, 1)", "CASE {} WHEN 1 THEN 'one' WHEN NULL THEN "
                     "'null' ELSE 'else' END", "CASE WHEN {} THEN 1 ELSE 2 END", "{} + 1", "{} + 'z'",
                     "{} * 2", "{} / 2", "{} AND TRUE", "[{}, {}]", "{{k: {}}}"):
            yield from one(form.format(*[a] * form.count("{}")))
        for t in ("BOOLEAN", "STRING", "INTEGER", "INT64", "FLOAT", "FLOAT64", "DATE", "LOCAL TIME", "ZONED TIME",
                  "LOCAL DATETIME", "ZONED DATETIME", "DURATION", "LIST<INTEGER>", "LIST<ANY>", "ANY", "NULL",
                  "NOTHING", "INTEGER NOT NULL", "LIST<INTEGER NOT NULL>", "INTEGER | STRING", "RECORD"):
            yield from one(f"{a} IS TYPED {t}")
            yield from one(f"{a} IS NOT TYPED {t}")
    for s in STRINGS:
        for f in ("CHAR_LENGTH({})", "CHARACTER_LENGTH({})", "UPPER({})", "LOWER({})", "TRIM({})", "BTRIM({})",
                  "TRIM(LEADING ' ' FROM {})", "TRIM(TRAILING ' ' FROM {})", "TRIM(BOTH 'a' FROM {})",
                  "LTRIM({})", "RTRIM({})", "BTRIM({}, 'a ')", "NORMALIZE({})", "NORMALIZE({}, NFC)",
                  "NORMALIZE({}, NFD)", "NORMALIZE({}, NFKC)", "NORMALIZE({}, NFKD)", "{} IS NORMALIZED",
                  "{} IS NFD NORMALIZED", "{} IS NOT NFKC NORMALIZED", "BYTE_LENGTH({})", "OCTET_LENGTH({})"):
            yield from one(f.format(s))
        for n in ("0", "1", "2", "100", "-1", "NULL", "1e0", "'1'", MAX):
            yield from one(f"LEFT({s}, {n})")
            yield from one(f"RIGHT({s}, {n})")
        for t in STRINGS[:9]:
            yield from one(f"{s} || {t}")
    for lit in ("0x1F", "0xff", "0o17", "0b101", "1_000", "1__0", "_1", "012", "0", "00", "1.0", "1.", ".5", "1e3",
                "1E3", "1e+3", "1e-400", "1e400", "1.5f", "1.5d", "1.5M", "1m", "1f", "1.7976931348623157e308",
                "4.9e-324", "2.4703282292062327e-324", "2.4703282292062328e-324", "9223372036854775808",
                "-9223372036854775808", "-9223372036854775809", "0x7fffffffffffffff", "0x8000000000000000",
                "0.1e0 + 0.2e0", "1e22", "123456789012345678e0", "1e-7", "1e21", "'\\x41'", "'\\u12'", "'\\b\\f'",
                "'\\\\'", "'\\''", "'\\\"'", "'\\`'", "'a\\/b'", "\"d'q\"", "'\\uD83D\\uDE00'", "'\\uD83D'",
                "1 + 2 * 3", "(1 + 2) * 3", "7 / 2 * 2", "7 - 2 - 1", "-7 / 2", "2 * 7 / 3", "8 / 4 / 2", "- - 1",
                "-(-1)", "NOT TRUE OR TRUE", "TRUE OR FALSE AND FALSE", "NOT NULL", "1 < 2 AND 2 < 3", "1 = 1 = TRUE",
                "1 < 2 < 3", "'a' || 'b' = 'ab'", "1 + 2 || 'x'", "TRUE XOR TRUE XOR TRUE", "NOT 1 = 2",
                "[1, 2] || [3]", "[1] || NULL", "[] || []", "[1, 2, 3][0]", "[1, 2, 3][-1]", "[1, 2, 3][5]",
                "[1, 2, 3][NULL]", "[1, 2, 3][0..2]", "2 IN [1, 2]", "NULL IN [1]", "1 IN [NULL]", "1 IN []",
                "{a: 1}.a", "{a: 1}.b", "{a: 1, a: 2}", "{a: {b: 2}}.a.b", "TRIM([1, 2, 3], 1)", "TRIM([1, 2, 3], 5)",
                "TRIM([1], -1)", "SIZE([1, [2, 3]])", "SIZE('abc')", "CARDINALITY([NULL])", "NULLIF(1, 1e0)",
                "NULLIF(NULL, 1)", "NULLIF(1, NULL)", "COALESCE(NULL, NULL)", "COALESCE(1, 1 / 0)",
                "CASE WHEN FALSE THEN 1 END", "CASE 1 WHEN 1e0 THEN 'y' END", "CASE WHEN NULL THEN 1 ELSE 2 END"):
        yield from one(lit)
    fields = ["year", "quarter", "month", "week", "weekYear", "day", "ordinalDay", "weekDay", "dayOfWeek",
              "dayOfQuarter", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond", "timezone",
              "offset", "offsetMinutes", "offsetSeconds", "epochSeconds", "epochMillis", "years", "quarters", "months",
              "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "nanoseconds", "monthsOfYear",
              "minutesOfHour", "nanosecondsOfSecond"]
    for v, f in itertools.product(TEMPORAL + DURATIONS, fields):
        yield {"text": f"LET v = {v} RETURN v.{f} AS x"}
    for v, d in itertools.product(TEMPORAL + ["DATE '2020-01-31'", "DATE '9999-12-31'", "DATE '0001-01-01'",
                                              "DATETIME '2020-10-25T02:30+02:00[Europe/Berlin]'",
                                              "DATETIME '2020-03-28T02:30[Europe/Berlin]'"], DURATIONS):
        yield from one(f"{v} + {d}")
        yield from one(f"{v} - {d}")
        yield from one(f"{d} + {v}")
    for a, b in itertools.product(DURATIONS, DURATIONS):
        yield from one(f"{a} + {b}")
        yield from one(f"{a} - {b}")
    for d, n in itertools.product(DURATIONS, ("0", "2", "-3", "0.5e0", "1e0", "NULL", "'2'")):
        yield from one(f"{d} * {n}")
        yield from one(f"{n} * {d}")
        yield from one(f"{d} / {n}")
    for a, b in itertools.product(TEMPORAL, TEMPORAL):
        yield from one(f"DURATION_BETWEEN({a}, {b})")
        yield from one(f"{a} - {b}")
    records = {
        "DATE": ["{year: 2020}", "{year: 2020, month: 2}", "{year: 2020, month: 2, day: 30}", "{year: 2020, month: 13}",
                 "{year: 2020, week: 1}", "{year: 2020, week: 53, dayOfWeek: 5}", "{year: 2019, week: 53}",
                 "{year: 2020, quarter: 3}", "{year: 2020, quarter: 3, dayOfQuarter: 45}", "{year: 2020, ordinalDay: 366}",
                 "{year: 2019, ordinalDay: 366}", "{month: 2}", "{}", "{year: NULL}", "{year: 2020e0}", "{year: '2020'}",
                 "{year: 0}", "{year: -1}", "{year: 10000}", "{year: 2020, month: 0}", "{year: 2020, foo: 1}"],
        "LOCAL_TIME": ["{hour: 23}", "{hour: 24}", "{hour: 1, minute: 60}", "{hour: 1, minute: 2, second: 3, millisecond: 4}",
                       "{hour: 1, minute: 2, second: 3, millisecond: 4, microsecond: 5, nanosecond: 6}",
                       "{hour: 1, minute: 2, second: 3, microsecond: 999999}", "{hour: 1, minute: 2, second: 3, nanosecond: 999999999}",
                       "{hour: 1, minute: 2, second: 3, nanosecond: 1000000000}", "{hour: 1, minute: 2, second: 3, "
                       "millisecond: 1000}", "{hour: -1}", "{}", "{hour: 1, timezone: '+01:00'}"],
        "ZONED_TIME": ["{hour: 1}", "{hour: 1, timezone: '+01:00'}", "{hour: 1, timezone: 'Z'}", "{hour: 1, timezone: "
                       "'-18:00'}", "{hour: 1, timezone: '+19:00'}", "{hour: 1, timezone: 'Nowhere/X'}"],
        "LOCAL_DATETIME": ["{year: 2020}", "{year: 2020, month: 2, day: 3, hour: 4}", "{year: 2020, week: 2, dayOfWeek: 3, "
                           "hour: 4, minute: 5}", "{year: 2020, month: 1, day: 1, hour: 1, second: 2}"],
        "ZONED_DATETIME": ["{year: 2020}", "{year: 2020, month: 7, day: 1, hour: 4, timezone: 'Europe/Berlin'}",
                           "{year: 2020, month: 3, day: 29, hour: 2, minute: 30, timezone: 'Europe/Berlin'}",
                           "{year: 2020, month: 10, day: 25, hour: 2, minute: 30, timezone: 'Europe/Berlin'}",
                           "{year: 2020, timezone: '+01:30'}", "{epochSeconds: 1}", "{epochMillis: -1}",
                           "{epochSeconds: 1, nanosecond: 5}"],
        "DURATION": ["{}", "{days: 1}", "{years: 1, months: 14}", "{weeks: 2}", "{quarters: 1}", "{hours: 25, minutes: 61}",
                     "{seconds: -1, nanoseconds: 1}", "{milliseconds: 1500}", "{microseconds: 1}", "{days: 1.5e0}",
                     "{months: 0.5e0}", "{seconds: 0.1e0}", "{hours: 0.0001e0}", "{days: NULL}", "{days: '1'}", "{day: 1}",
                     "{years: 0.3e0}", "{weeks: 0.7e0}", "{minutes: 1e-9}"],
    }
    for f, rs in records.items():
        for r in rs:
            yield from one(f"{f}({r})")
        for x in ("NULL", "1", "TRUE", "''", "[]"):
            yield from one(f"{f}({x})")
        for v in TEMPORAL:
            yield from one(f"{f}({v})")
    lists = ["[]", "[NULL]", "[1]", "[1, 2]", "[1, NULL, 3]", "[1, 1e0, 2]", "[1, 1, 1]", "[1, 2.5e0]", f"[{MAX}, 1]",
             f"[{MAX}, {MAX}]", f"[-{MAX}, -2]", f"[{MAX}, 1, -1]", "[1e308, 1e308]", "[1e308, 1e308, -1e308]",
             "[$nan, 1]", "[1, $nan]", "[$inf, $ninf]", "[$inf, 1]", "[0.1e0, 0.2e0, 0.3e0]", "[1e16, 1e0, -1e16]", "[0e0, -0e0]",
             "[-0e0]", "[0, -0e0]", "['a', 'b', 'a']", "['a', 1]", "[1, 'a']", "[TRUE, FALSE]", "[[1], [1, 2], [1]]",
             "[DATE '2020-01-01', DATE '2019-01-01']", "[DURATION 'P1M', DURATION 'P30D']",
             "[DURATION 'P1D', 1]", "[2, 4, 4, 4, 5, 5, 7, 9]", "[5, 5]", "[3]"]
    for xs in lists:
        for f in ("count", "sum", "avg", "min", "max", "stddev_samp", "stddev_pop", "collect_list"):
            yield {"text": f"FOR x IN {xs} RETURN {f}(x) AS r"}
            yield {"text": f"FOR x IN {xs} RETURN {f}(DISTINCT x) AS r"}
        yield {"text": f"FOR x IN {xs} RETURN x ORDER BY x DESC"}
        yield {"text": f"FOR x IN {xs} RETURN x AS k, count(*) AS n GROUP BY k"}
    for lit, text in stated:
        yield from one(f"{lit} '{text}'")
        for f in {"DATE": ["DATE"], "TIME": ["LOCAL_TIME", "ZONED_TIME"],
                  "DATETIME": ["LOCAL_DATETIME", "ZONED_DATETIME"], "DURATION": ["DURATION"]}[lit]:
            yield from one(f"{f}('{text}')")


def main():
    stated = []
    if len(sys.argv) > 2:
        source = open(sys.argv[2]).read()
        table = source[source.index("STATED: &["):source.index("fn stated_types")]
        stated = re.findall(r'\(\s*"([A-Z]+)",\s*"([^"]*)",', table)
    seen, n = set(), 0
    with open(sys.argv[1], "w") as out:
        for c in cases(stated):
            if c["text"] in seen:
                continue
            seen.add(c["text"])
            used = {k: v for k, v in PARAMS.items() if f"${k}" in c["text"]}
            out.write(json.dumps({**c, **({"params": used} if used else {})}) + "\n")
            n += 1
    print(n, "statements,", len(stated), "stated texts")


if __name__ == "__main__":
    main()
