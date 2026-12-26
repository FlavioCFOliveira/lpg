"""Writes task files that time each statement of algs/gql beside the statement
of the same meaning that checks it (`# same as:`), which the suite itself runs
but does not time (rmp #601).

    python3 pairs.py <lpg-bench>/algs/gql <output directory>

For each <name>.alg with such statements it writes <name>-pairs.alg and
<name>-pairs.tasks: category X and, as X_Pair, its reference statement, in one
run on one database. Both take the same parameters: the sample is cut to the
number of tasks for each category, so that every row of it is used.
catalog.alg is left out: its reference statements are constants or need the
session state of the statement before them.
"""

import pathlib
import re
import sys

src, out = map(pathlib.Path, sys.argv[1:])
out.mkdir(parents=True, exist_ok=True)
for alg in sorted(src.glob("*.alg")):
    if alg.stem == "catalog":
        continue
    tasks = []
    for line in alg.with_suffix(".tasks").read_text().splitlines():
        if line.startswith("#") or " # same as: " not in line:
            continue
        entry, reference = line.split(" # same as: ")
        category = entry.split(":", 1)[0]
        tasks += [line, f"{category}_Pair: {reference}"]
    if not tasks:
        continue
    text = alg.read_text()
    per_category = re.search(r"^tasks\.per\.category=(\d+)$", text, re.M)
    if per_category:
        text, n = re.subn(
            r"^(tasks\.sample=.* LIMIT )\d+$", rf"\g<1>{per_category[1]}", text, flags=re.M
        )
        assert n == 1, alg
    text, n = re.subn(r"^tasks\.file=.*$", f"tasks.file={alg.stem}-pairs.tasks", text, flags=re.M)
    assert n == 1, alg
    # Only the measured pass: no PROFILE, no EXPLAIN.
    text, n = re.subn(r'^ResetInputs\n\{ "\w+" (Profile|Explain) \} : \*\n', "", text, flags=re.M)
    assert n >= 1, alg
    (out / f"{alg.stem}-pairs.tasks").write_text("\n".join(tasks) + "\n")
    (out / f"{alg.stem}-pairs.alg").write_text(text)
    print(f"{alg.stem}: {len(tasks) // 2} pairs")
