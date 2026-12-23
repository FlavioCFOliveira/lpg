#!/usr/bin/env python3
"""Adds up the totals of `validate.py`'s shares: one line per procedure."""
import json
import sys
from collections import Counter, defaultdict

from entries import SOURCE

table, open_ = defaultdict(Counter), 0
for path in sys.argv[1:]:
    with open(path) as f:
        part = json.load(f)
    open_ += part["open"]
    for proc, counts in part["table"].items():
        table[proc].update(counts)
for proc in sorted(table):
    print(proc, SOURCE.get(proc, "GDS"), dict(table[proc]))
totals = sum(table.values(), Counter())
print("TOTAL", sum(totals.values()), dict(totals), "without a reason:", open_)
