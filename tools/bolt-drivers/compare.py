"""Records and compares the results of the suites. Every leaf of the results
is compared; a difference is either allowed by a rule, and printed with the
rule's identifier, or it fails the run.

    compare.py record --runs DIR DIR --out DIR --meta key=value …
        Writes a record from two runs of one server. A leaf that differs
        between them is written as "<unstable>", and listed. The suites of a
        record that did not run stay as they are.
    compare.py check --record DIR --results DIR --allowed FILE
        The results of a server against a record, for the suites that ran.
    compare.py drivers --results DIR --record DIR
        The Python results against those of each other driver, with
        driver-differences.json. When Python did not run, its record is taken.
    compare.py same --results DIR DIR
        The generated scenarios of two servers, with --allowed.

A directory holds <suite>.json, where <suite> is raw or the directory of a
driver, and <driver>@<version>.json for a forced Bolt version. In a record the
latter holds only the scenarios that differ from <driver>.json; a scenario it
lacks is the one of <driver>.json."""

import argparse
import json
import sys
from fnmatch import fnmatchcase
from pathlib import Path

UNSTABLE = "<unstable>"
ABSENT = "<absent>"


def load(path):
    return json.loads(Path(path).read_text())


def suites(folder):
    return sorted(p.stem for p in Path(folder).glob("*.json") if p.stem != "record")


def results(folder, suite):
    out = load(Path(folder) / f"{suite}.json")
    base = suite.partition("@")[0]
    if (Path(folder) / "record.json").exists() and base != suite:
        out = load(Path(folder) / f"{base}.json") | out
        # Only what a forced version runs.
        out = {k: v for k, v in out.items() if k not in PHASES}
    return out


PHASES = {k for k, v in load(Path(__file__).parent / "scenarios.json")["scenarios"].items() if isinstance(v, dict)}


def leaves(v, at=""):
    if isinstance(v, dict) and v:
        for k, x in v.items():
            yield from leaves(x, f"{at}/{k}")
    elif isinstance(v, list) and v:
        for i, x in enumerate(v):
            yield from leaves(x, f"{at}/{i}")
    else:
        yield at, v


def same_leaf(a, b):
    # 1, 1.0 and true are equal in Python and different here.
    return type(a) is type(b) and a == b


def is_error(leaves_, want):
    """Whether a part of a result is a failure and holds no row: the FAILURE
    message of the raw client, or the error of a driver. `want` is "<error>",
    or "<error A|B>" with the codes or GQLSTATUS of which it must hold one."""
    failed = any(v == "FAILURE" or "/error/" in p for p, v in leaves_.items())
    codes = [c for c in want[1:-1].removeprefix("error").strip().split("|") if c]
    return (failed and "RECORD" not in map(str, leaves_.values())
            and (not codes or any(v in codes for v in leaves_.values() if isinstance(v, str))))


def differences(expected, got):
    """(path, expected, got) for each leaf that differs."""
    e, g = dict(leaves(expected)), dict(leaves(got))
    for at, want in list(e.items()):
        # Only a rule of allowed differences puts this in an expectation.
        if isinstance(want, str) and want.startswith("<error") and want.endswith(">"):
            part = {p: v for p, v in g.items() if p == at or p.startswith(at + "/")}
            if is_error(part, want):
                del e[at]
                g = {p: v for p, v in g.items() if p not in part}
    unstable = [p for p, v in e.items() if v == UNSTABLE]
    for path in sorted(e.keys() | g.keys()):
        if any(path == u or path.startswith(u + "/") for u in unstable):
            continue
        a, b = e.get(path, ABSENT), g.get(path, ABSENT)
        if not same_leaf(a, b):
            yield path, a, b


class Rules:
    """A file of allowed differences: for the scenarios, suites and paths that
    match (shell patterns), and, with `got` or `like`, only when the server
    under test gives that value, or a text of that pattern, there. A rule with `expect` allows nothing: it replaces
    the record, so the server must give that value, and Neo4j's fails, also where
    `paths` of another rule match; see is_error for the value "<error>". "<database>" is the database's name."""

    def __init__(self, path, database=""):
        text = Path(path).read_text() if path else '{"rules": []}'
        self.rules = json.loads(text.replace('"<database>"', json.dumps(database)))["rules"]
        self.used = {r["id"]: 0 for r in self.rules}
        if len(self.used) != len(self.rules):
            sys.exit(f"{path}: two rules have one identifier")

    @staticmethod
    def applies(rule, suite, scenario):
        return (any(fnmatchcase(suite, p) for p in rule.get("suites", ["*"]))
                and any(fnmatchcase(scenario, p) for p in rule["scenarios"]))

    def expected(self, suite, scenario, value):
        """The record's result with the values that lpg must give instead."""
        for r in self.rules:
            if "expect" in r and self.applies(r, suite, scenario):
                changed = {p: v for p, v in r["expect"].items()}
                value = replaced(value, "", changed)
                if changed:
                    sys.exit(f"rule {r['id']}: {suite} {scenario} has no {sorted(changed)}")
                self.used[r["id"]] += 1
        return value

    def allow(self, suite, scenario, path, got):
        if any("expect" in r and self.applies(r, suite, scenario)
               and any(path == p or path.startswith(p + "/") for p in r["expect"]) for r in self.rules):
            return False
        for r in self.rules:
            if ("paths" in r and self.applies(r, suite, scenario)
                    and any(fnmatchcase(path, p) for p in r["paths"])
                    and ("got" not in r or same_leaf(r["got"], got))
                    and ("like" not in r or fnmatchcase(str(got), r["like"]))):
                self.used[r["id"]] += 1
                return True
        return False


def replaced(v, at, changed):
    """`v` with the parts whose path is in `changed` replaced; each path found
    is removed from `changed`."""
    if at in changed:
        return changed.pop(at)
    if isinstance(v, dict):
        return {k: replaced(x, f"{at}/{k}", changed) for k, x in v.items()}
    if isinstance(v, list):
        return [replaced(x, f"{at}/{i}", changed) for i, x in enumerate(v)]
    return v


def judge(pairs, rules, names):
    """Prints and counts what no rule allows. `pairs` gives (suite, scenario,
    expected, got), with ABSENT for a scenario that a side lacks."""
    failed, compared, equal, allowed = 0, 0, 0, 0
    for suite, scenario, expected, got in pairs:
        compared += 1
        if ABSENT in (expected, got):
            failed += 1
            print(f"FAIL {suite} {scenario}: only in {names[0] if got == ABSENT else names[1]}")
            continue
        bad, any_ = [], False
        for path, a, b in differences(rules.expected(suite, scenario, expected), got):
            any_ = True
            if not rules.allow(suite, scenario, path, b):
                bad.append((path, a, b))
        equal += not any_
        allowed += any_ and not bad
        if bad:
            failed += 1
            print(f"FAIL {suite} {scenario}: {len(bad)} differences")
            for path, a, b in bad[:8]:
                print(f"    {path}: {names[0]} {json.dumps(a, ensure_ascii=False)[:160]}"
                      f" | {names[1]} {json.dumps(b, ensure_ascii=False)[:160]}")
    for r in rules.rules:
        n, what = rules.used[r["id"]], "expectations replaced" if "expect" in r else "differences allowed"
        print(f"rule {r['id']}: {n} {what}" + ("" if n else " (unused in this run)"))
    print(f"compared {compared}: {equal} equal, {allowed} with allowed differences only, {failed} failed")
    return 1 if failed or not compared else 0


def paired(suite, a, b):
    for k in sorted(a.keys() | b.keys()):
        yield suite, k, a.get(k, ABSENT), b.get(k, ABSENT)


def check(a):
    have, need = suites(a.results), suites(a.record)
    print("not run:", " ".join(s for s in need if s not in have) or "nothing")
    unknown = [s for s in have if s not in need]
    if unknown:
        print(f"FAIL suites: not recorded {unknown}")
        return 1

    def pairs():
        for s in have:
            got = results(a.results, s)
            expected = {k: v for k, v in results(a.record, s).items()}
            yield from paired(s, expected, {k: v for k, v in got.items() if not k.startswith("generated.")})
    return judge(pairs(), Rules(a.allowed, a.database), ("record", "server"))


def drivers(a):
    skipped = []

    def pairs():
        for s in suites(a.results):
            driver, _, version = s.partition("@")
            if driver in ("python", "raw"):
                continue
            python = "python" + ("@" + version if version else "")
            ran = (Path(a.results) / f"{python}.json").exists()
            x, y = results(a.results if ran else a.record, python), results(a.results, s)
            for k in [k for k, v in y.items() if isinstance(v, dict) and "not_possible" in v]:
                skipped.append(f"{s} {k}")
                x.pop(k, None), y.pop(k)
            if not ran:
                y = {k: v for k, v in y.items() if not k.startswith("generated.")}
            yield from paired(s, x, y)
    code = judge(pairs(), Rules(Path(__file__).parent / "driver-differences.json"), ("python", "driver"))
    print(f"not possible with a driver: {len(skipped)}")
    return code


def same(a):
    def pairs():
        for s in suites(a.results[0]):
            x, y = ({k: v for k, v in results(d, s).items() if k.startswith("generated.")} for d in a.results)
            yield from paired(s, x, y)
    return judge(pairs(), Rules(a.allowed, a.database), ("reference", "server"))


def broken(folder):
    n = 0
    for s in suites(folder):
        for k, v in results(folder, s).items():
            if any(p.endswith("/broken") for p, _ in leaves(v)):
                n += 1
                print(f"FAIL {s} {k}: the scenario did not run to its end")
    return n


def masked(first, second, at, unstable):
    """`first`, with "<unstable>" where the two runs differ."""
    if isinstance(first, dict) and isinstance(second, dict) and first.keys() == second.keys():
        return {k: masked(first[k], second[k], f"{at}/{k}", unstable) for k in first}
    if isinstance(first, list) and isinstance(second, list) and len(first) == len(second):
        return [masked(x, y, f"{at}/{i}", unstable) for i, (x, y) in enumerate(zip(first, second))]
    if same_leaf(first, second):
        return first
    unstable.append(at)
    return UNSTABLE


def write(path, v):
    path.write_text(json.dumps(v, indent=1, sort_keys=True, ensure_ascii=False) + "\n")


def record(a):
    one, two = a.runs
    if suites(one) != suites(two) or (broken(one) + broken(two) and not a.allow_broken):
        print("FAIL: the two runs have different suites or broken scenarios")
        return 1
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    meta = dict(m.split("=", 1) for m in a.meta)
    bases = {s.partition("@")[0] for s in suites(one)}
    kept = [s for s in suites(out) if s.partition("@")[0] not in bases]
    old = load(out / "record.json") if kept else {"scenarios": {}, "unstable": []}
    if kept and old["digest"] != meta["digest"]:
        print("FAIL: the other suites of this record ran on another image; record all of them")
        return 1
    for s in suites(out):
        if s not in kept:
            (out / f"{s}.json").unlink()
    unstable, made, counts = [], {}, {}
    for s in suites(one):
        x, y = ({k: v for k, v in results(d, s).items() if not k.startswith("generated.")} for d in (one, two))
        if x.keys() != y.keys():
            print(f"FAIL {s}: the two runs have different scenarios")
            return 1
        made[s] = {k: masked(x[k], y[k], f"{s} {k} ", unstable) for k in x}
        counts[s] = len(x)
    for s, v in made.items():
        base = s.partition("@")[0]
        if base != s:
            v = {k: x for k, x in v.items() if json.dumps(x, sort_keys=True) != json.dumps(made[base].get(k), sort_keys=True)}
        write(out / f"{s}.json", v)
    counts |= {s: old["scenarios"][s] for s in kept}
    write(out / "record.json", old | meta | {
        "scenarios": counts, "unstable": [u for u in old["unstable"] if u.split()[0] in kept] + unstable})
    for u in unstable:
        print("unstable:", u)
    print(f"recorded {' '.join(sorted(made))} in {out}, {len(unstable)} unstable leaves")
    return 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="do", required=True)
    q = sub.add_parser("record")
    q.add_argument("--runs", nargs=2, required=True)
    q.add_argument("--out", required=True)
    q.add_argument("--meta", nargs="*", default=[])
    q.add_argument("--allow-broken", action="store_true",
                   help="for the second reference, on which some scenarios cannot run to their end")
    q = sub.add_parser("check")
    q.add_argument("--record", required=True)
    q.add_argument("--results", required=True)
    q.add_argument("--allowed")
    q.add_argument("--database", default="")
    q = sub.add_parser("drivers")
    q.add_argument("--results", required=True)
    q.add_argument("--record", required=True)
    q = sub.add_parser("same")
    q.add_argument("--results", nargs=2, required=True)
    q.add_argument("--allowed")
    q.add_argument("--database", default="")
    a = p.parse_args()
    code = {"record": record, "check": check, "drivers": drivers, "same": same}[a.do](a)
    sys.exit(code)


main()
