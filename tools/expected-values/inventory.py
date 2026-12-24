#!/usr/bin/env python3
"""The table of tests and what validates their expected values.

  inventory.py SUMMARY.tsv > table.md

SUMMARY.tsv is `compare.py`'s, over the statements that the tests ran. Each
source file with tests gets a row: its tests, those whose statements ran on
Neo4j too, and the statements by outcome. A test without a row in SUMMARY.tsv
runs no statement.
"""

import collections
import pathlib
import re
import sys

SRC = pathlib.Path(__file__).resolve().parents[2] / "src"
CLASSES = ["agrees", "both refuse", "recorded reason", "no equivalent"]


def tests():
    """The path and the names of the tests of each file."""
    for f in sorted(SRC.rglob("*.rs")):
        text = f.read_text()
        names = re.findall(r"#\[test\](?:\s*(?:#\[.*\]|//.*))*\s*(?:async )?fn (\w+)", text)
        names += re.findall(r"^ *fn (\w+)\(ctx\)", text, re.M)
        if names:
            yield f, names


def main():
    by = collections.defaultdict(collections.Counter)
    for line in open(sys.argv[1]):
        test, kind, n = line.rstrip("\n").split("\t")
        by[test.rsplit("::", 1)[-1]][kind] += int(n)
    print("| File | Tests | With statements | Agree | Refused by both | Recorded reason | No equivalent | Other |")
    print("|---|---|---|---|---|---|---|---|")
    total = collections.Counter()
    for f, names in tests():
        ran = [n for n in names if n in by]
        if not ran:
            continue
        c = sum((by[n] for n in ran), collections.Counter())
        other = sum(n for k, n in c.items() if k not in CLASSES)
        row = [len(names), len(ran), *(c[k] for k in CLASSES), other]
        total.update(dict(enumerate(row)))
        print(f"| `{f.relative_to(SRC.parent)}` | " + " | ".join(map(str, row)) + " |")
    print("| **Total** | " + " | ".join(str(total[i]) for i in range(7)) + " |")


if __name__ == "__main__":
    main()
