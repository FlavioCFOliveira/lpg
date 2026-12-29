"""Write the selection manifest of the vendored conformance scenarios (rmp #52, #543).

Applies the TS-30 selection rule of round S (`../planning/round-s/tck_select.py`, same
verdict logic, same probe) and writes one line per scenario instance:

  artefact <TAB> feature file <TAB> scenario line <TAB> example row <TAB> state <TAB> codes

* artefact: `opengql-tck` or `opencypher`;
* feature file: path under the artefact's `features/` directory;
* scenario line: the trimmed `Scenario:` or `Scenario Outline:` line; the case id for gql-compat;
* example row: the cells of the `Examples` row joined by ` | ` (empty for a plain scenario); the
  kind of case for gql-compat;
* state: `selected`, `unsupported` (needs an unsupported code), `not-gql` (rejected by GQL.g4),
  `tag` (excluded by a non-feature tag), `limit` (its condition cannot arise under lpg's value of
  an implementation-defined item);
* codes: for `selected` and `unsupported`, every optional feature the instance needs, joined by
  `,`; an item `A+B|C` is met by A with B, or by C, and `!A` by an engine without A. The tags for
  `tag`, the item for `limit`, the rule of GQL.g4 for `not-gql` where one is recorded
  (`gqlcompat_translate.py`, `NOT_GQL_RULE`).

The runner (`src/tck/mod.rs`) reads the codes of `selected` and `unsupported` against its own
supported set, so switching a feature on selects its instances without a new manifest.

Only the instances of the feature files to vendor are written, and every gql-compat case except
the `performance`, `scale` and `fault` ones: a fault needs a transport, and lpg's API is
in-process.
It also prints, per artefact, the counts over the whole artefact, the feature files that hold
at least one selected instance and the named graphs those instances use: the files to vendor.

Usage:
  python3 -I -B tck_manifest.py GQL.g4 FEATURES_XML ANCHORS_TSV ANTLR_JAR WORK_DIR \
      OPENGQL_TCK_DIR OPENCYPHER_DIR GQL_COMPAT_DIR OUT_TSV
Own code (MIT, lpg project). Standard library only, plus the round-S modules.
"""
import os
import re
import sys
from collections import Counter

ROUND_S = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "planning", "round-s")
sys.path.insert(0, ROUND_S)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import feature_map as fm  # noqa: E402
import gqlcompat_translate as gt  # noqa: E402
import tck_select as ts  # noqa: E402

FEATURES_RS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..",
                           "src", "query", "features", "mod.rs")


def supported():
    """The engine's supported optional features: the codes of `SUPPORTED` in
    `src/query/features/mod.rs` (TS-30 selection rule 2 reads the supported set)."""
    text = open(FEATURES_RS, encoding="utf-8").read()
    body = re.search(r"pub\(crate\) const SUPPORTED: &\[&str\] = &\[(.*?)\];", text, re.S)
    return set(re.findall(r'"(\w+)"', body.group(1)))


# The selection follows the engine's current supported set, not the round-S set of 2026-10-08.
fm.APPROVED = supported()
# IL003: a node type has one to 63 key labels (DECISION on rmp #575).
ts.CAPABILITY["MaxNodeTypeKeyLabelsGTOne"] = True


def instances(path, graph_text):
    """(scenario line, row cells, tags, texts, graphs) per instance of one .feature file.

    Same scan as tck_select.scenarios, keeping the row cells and the named graphs.
    """
    lines = open(path, encoding="utf-8").read().split("\n")
    feature_tags, pending, background, bg_graphs = set(), set(), [], []
    cur, i = None, 0
    out = []

    def close():
        if cur is None:
            return
        if cur["outline"]:
            for row in cur["examples"]:
                texts = [re.sub(r"<(\w+)>", lambda m: row.get(m.group(1), m.group(0)), t)
                         for t in cur["texts"]]
                out.append((cur["name"], " | ".join(row.values()), cur["tags"],
                            background + texts, bg_graphs + cur["graphs"]))
        else:
            out.append((cur["name"], "", cur["tags"], background + cur["texts"],
                        bg_graphs + cur["graphs"]))

    in_background, header, ex_tags = False, None, set()
    while i < len(lines):
        s = lines[i].strip()
        if s.startswith("@"):
            pending |= set(re.findall(r"@(\w+)", s))
            i += 1
            continue
        if s.startswith("Feature:"):
            feature_tags, pending = pending, set()
        elif s.startswith("Background:"):
            in_background = True
        elif s.startswith("Scenario"):
            close()
            in_background = False
            cur = {"name": s, "tags": feature_tags | pending, "texts": [], "graphs": [],
                   "outline": s.startswith("Scenario Outline"), "examples": []}
            pending, header = set(), None
        elif s.startswith("Examples"):
            header, ex_tags, pending = None, pending, set()
        elif s.startswith("|") and cur is not None and cur["outline"]:
            cells = [c.strip() for c in s.strip("|").split("|")]
            if header is None and lines[i - 1].strip().startswith("Examples"):
                header = cells
            elif header is not None:
                if not (ex_tags & ts.EXCLUDE_TAGS):
                    cur["examples"].append(dict(zip(header, cells)))
        else:
            m = re.match(r"(Given|And) the (\S+) graph$", s)
            if m and m.group(2) not in ("omitted", "empty"):
                (background if in_background else cur["texts"]).append(graph_text(m.group(2)))
                (bg_graphs if in_background else cur["graphs"]).append(m.group(2))
            if any(s.endswith(q) for q in ts.QUERY_STEPS):
                text, i = ts.docstring(lines, i)
                if text is not None:
                    (background if in_background else cur["texts"]).append(text)
                continue
        i += 1
    close()
    return out


def main():
    gpath, fpath, apath, jar, work, gqltck, ocdir, gcdir, out_tsv = sys.argv[1:10]
    rules, order, feats, tree, whole, alt_anchor, elem_anchor, partial = fm.load(
        gpath, fpath, apath, gcdir)
    labels = {r: {lab: n for n, lab in enumerate(rules[r]["labels"], 1) if lab} for r in order}
    token_set = {r for r in order
                 if all(len(a) == 1 and a[0][0] != "ident" or
                        (len(a) == 1 and a[0][1] not in rules) for a in rules[r]["alts"])}

    def needs(items):
        used = []
        for it in items:
            if it.startswith("ambig:"):
                continue
            if "/" in it:
                r, a = it.split("/", 1)
                if r in token_set:
                    continue
                n = labels[r].get(a[1:]) if a.startswith("#") else int(a)
                c = alt_anchor.get((r, n))
                if c:
                    used.append(c)
            elif ":" in it:
                r, el = it.split(":", 1)
                c = elem_anchor.get((r, el))
                if c:
                    used.append(c)
            else:
                c = whole.get(it)
                if c:
                    used.append(c)
        return used

    def items_of(parsed, codes):
        """The items of the codes column: the feature codes and those of the constructs."""
        out = set(codes)
        for items in parsed:
            for c in needs(items or ()):
                out.add("|".join(sorted("+".join(sorted(clause)) for clause in c)))
        return sorted(out)

    def met(item):
        if item.startswith("!"):
            return item[1:] not in fm.APPROVED
        return any(set(clause.split("+")) <= fm.APPROVED for clause in item.split("|"))

    def verdict(items):
        return "selected" if all(met(i) for i in items) else "unsupported"

    cls = ts.build(jar, work, gpath)
    rows = []

    def run(name, root, graph_text):
        feats_root = os.path.join(root, "features")
        insts = []
        for dp, _, fs in os.walk(feats_root):
            for f in sorted(fs):
                if f.endswith(".feature"):
                    p = os.path.join(dp, f)
                    rel = os.path.relpath(p, feats_root)
                    insts += [(rel,) + x for x in instances(p, graph_text)]
        flat = [t for *_, texts, _ in insts for t in texts]
        parsed = iter(ts.probe(jar, cls, work, flat))
        counts, files, graphs = Counter(), set(), set()
        for rel, scen, row, tags, texts, gs in insts:
            results = [next(parsed) for _ in texts]
            code_tags = {t for t in tags if t in feats}
            other = tags - set(feats) - ts.NON_FEATURE_TAGS
            codes = ""
            if not texts:
                state = "no-text"
            elif any(r is None for r in results):
                state = "not-gql"
            elif other & ts.EXCLUDE_TAGS or any(not ts.CAPABILITY.get(t, True) for t in other):
                state = "tag"
                codes = ",".join(sorted(other))
            else:
                items = items_of(results, code_tags)
                state, codes = verdict(items), ",".join(items)
            if state == "selected":
                files.add(rel)
                graphs |= set(gs)
            counts[state] += 1
            rows.append((name, rel, scen, row, state, codes))
        print(f"{name}: {len(insts)} instances; " +
              "; ".join(f"{k} {v}" for k, v in sorted(counts.items())))
        print(f"  files with a selected instance ({len(files)}): " + " ".join(sorted(files)))
        print(f"  named graphs of selected instances: " + " ".join(sorted(graphs)))

    def oc_graph(g):
        return open(os.path.join(ocdir, "tck", "graphs", g, g + ".cypher"), encoding="utf-8").read()

    def gql_graph(g):
        return open(os.path.join(gqltck, "data", "graphs", g + "-creator.gql"), encoding="utf-8").read()

    run("opengql-tck", gqltck, gql_graph)
    run("opencypher", os.path.join(ocdir, "tck"), oc_graph)

    # gql-compat: the codes a case names (`features`, `requires`) and those of its fixture,
    # setup and query texts. The file column holds the suite file, the scenario column the
    # case id. A case that expects the parser to refuse its query keeps its state when
    # GQL.g4 does.
    fixtures, cases = gt.load(gcdir)
    gc = []
    for fn, c in cases:
        fx = gt.fixture_insert(fixtures[c["fixture"]]) if c.get("fixture") else None
        gc.append((fn, c, [fx] if fx else [], list(c.get("setup") or []) + [c["query"]]))
    parsed = iter(ts.probe(jar, cls, work, [t for *_, fx, texts in gc for t in fx + texts]))
    counts = Counter()
    for fn, c, fx, texts in gc:
        results = [next(parsed) for _ in fx + texts]
        e = c["expect"]
        refused = e["kind"] == "reject" or e.get("gqlstatus") == "42001"
        codes = set(c.get("features") or []) | set(c.get("requires") or [])
        if c.get("unless"):
            codes.add("!" + c["unless"])
        if (c.get("limit"), c["id"]) in gt.UNREACHABLE_LIMIT:
            state, codes = "limit", c["limit"]
        elif c["id"] not in gt.ISO_BNF and any(
                r is None for r in (results[:-1] if refused else results)):
            state, codes = "not-gql", gt.NOT_GQL_RULE.get(c["id"], "")
        else:
            items = items_of(results, codes)
            state, codes = verdict(items), ",".join(items)
        counts[(c["kind"], state)] += 1
        rows.append(("gql-compat", fn, c["id"], c["kind"], state, codes))
    print("gql-compat: " + "; ".join(f"{k[0]} {k[1]} {v}" for k, v in sorted(counts.items())))
    # Only the vendored TCK files (those with a selected instance) and every gql-compat case.
    vendored = {(r[0], r[1]) for r in rows if r[4] == "selected"}
    with open(out_tsv, "w", encoding="utf-8") as f:
        f.write("artefact\tfile\tscenario\trow\tstate\tcodes\n")
        for r in rows:
            if r[0] == "gql-compat" or (r[0], r[1]) in vendored:
                f.write("\t".join(r) + "\n")


if __name__ == "__main__":
    main()
