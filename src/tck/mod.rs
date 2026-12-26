//! Conformance runner (TS-30 Semantics; rmp #52): the scenarios of
//! `tests/tck/` run through the public API.
//!
//! * **Artefacts** (`tests/tck/README.md`): the opengql/tck and openCypher
//!   TCK feature files that hold a scenario selected by the TS-30 rule,
//!   unmodified, with their `LICENSE` and `NOTICE`; lpg's own scenarios in
//!   `tests/tck/lpg/features/`, among them the gql-compat cases translated
//!   with attribution.
//! * **Selection** (`tests/tck/selection.tsv`): one line per scenario
//!   instance of the vendored files and per gql-compat case, written by
//!   `docs/evidence/lab-sprint-3/tck_manifest.py` from the ANTLR parse of
//!   `GQL.g4` and the rule-to-feature anchors. A `selected` instance must
//!   pass; the others are skipped with the codes that exclude them.
//!   [`EXCEPTIONS`] lists the selected instances that do something else,
//!   with why: an expectation outside GQL, or a divergence the user decided to keep. Each must do exactly what the
//!   list says ([`run::Instead`]).
//! * **Clause or feature code**: every scenario carries a feature-code tag
//!   or a `@clause-N.N` tag, or its file has a clause in
//!   `tests/tck/clauses.tsv`; every clause is a subclause heading of
//!   `GQL.g4`.

mod run;
pub(crate) mod scan;
mod value;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use run::Instead;
use scan::Scenario;

use crate::test_support::graph_base;

fn tck_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tck")
}

/// The artefacts: directory under `tests/tck/` and whether the selection
/// manifest covers it (lpg's own scenarios all run).
const ARTEFACTS: [(&str, bool); 3] = [("opengql-tck", true), ("opencypher", true), ("lpg", false)];

/// The cases of gql-compat @ `9de1991` (`corpus/suite/`), without the
/// `performance`, `scale` and `fault` ones.
const GQL_COMPAT_CASES: usize = 546;

/// Why a scenario does something other than what it expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// What it expects is outside GQL as the cited source defines it.
    NotGql,
    /// A recorded divergence: it contradicts an lpg decision the user kept,
    /// or it is defective upstream (DECISION 386 on rmp #52). What lpg does
    /// instead is pinned; it never counts as passed.
    Divergence,
}

/// A selected scenario that does something else: artefact, file, title,
/// example row, why, what it does instead, and the evidence.
type Exception = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Why,
    Instead,
    &'static str,
);

const CREATE1: &str = "statements/catalog-modifying/create/schemas/Create1.feature";
const DROP1: &str = "statements/catalog-modifying/drop/drop1.feature";
const DIRS: &str = "needs CREATE SCHEMA to create its parent directory; FR-CAT-005 kept (DECISION 386 on rmp #52): directories only through the API";

/// `--` begins a comment in GQL (`GQL.g4` `SIMPLE_COMMENT_MINUS`, GB02), so
/// the pattern `(a)--(b)` ends after `(a)` and `b` is not defined.
const GB02: &str = "`--` begins a comment in GQL (GB02), so the rest of the pattern is not read";
/// ID086 (functional spec BR-GQL-002): gql-compat's case assumes that two
/// path patterns may match one edge.
const DIFFERENT_EDGES: &str = "the default match mode is DIFFERENT EDGES (ID086), so the second path pattern cannot match the edge of the first; the same case with REPEATABLE ELEMENTS is in approved-features.feature";
const RECORDS: &str = "comparing records with different fields raises 22G0U in GQL (ISO conditions insert; gql-compat `condition/22g0u/records-with-different-fields`)";
const EXACT: &str = "`1.5` is an exact number in GQL (GL04), a DECIMAL in lpg (DECISION on rmp #561): it has no NaN, and more than 38 digits are out of range";
const BIG: &str = "integers go beyond INT64 in GQL (GV11, GV13 to GV16)";

/// `+` is numeric or datetime addition in GQL (`GQL.g4` 20.21, 20.26);
/// lists concatenate with `||` (`listConcatenation`, 20.15, GV50).
const LIST_PLUS: &str = "`+` on a list is Cypher, not GQL: GQL concatenates lists with `||` (`GQL.g4` `listConcatenation`)";
const LIST4: &str = "expressions/list/List4.feature";

const GC_SESSION: &str = "gql-compat/13-mandatory-session.feature";
const GC_VALUE: &str = "gql-compat/31-conditions-value.feature";

const EXCEPTIONS: &[Exception] = &[
    (
        "lpg",
        GC_SESSION,
        "Scenario: [mandatory/session/set-schema-at-the-root] A session may be pointed at the root of the catalog",
        "",
        Why::Divergence,
        Instead::Fails("42002"),
        "the root is a directory, not a schema (TS-17), kept by DECISION 386 on rmp #52",
    ),
    (
        "lpg",
        GC_VALUE,
        "Scenario: [condition/22014/incompatible-temporal-units] Adding hours to a date raises incompatible temporal instant unit groups",
        "",
        Why::Divergence,
        Instead::Returns(&["'2024-01-01'"]),
        "a date takes the whole days of the seconds and ignores the rest, as Neo4j (user decision 2026-12-22, rmp #451); gql-compat expects 22G14",
    ),
    (
        "opencypher",
        LIST4,
        "Scenario: [1] Concatenating lists of same type",
        "",
        Why::NotGql,
        Instead::Fails("22G03"),
        LIST_PLUS,
    ),
    (
        "opencypher",
        LIST4,
        "Scenario: [2] Concatenating a list with a scalar of same type",
        "",
        Why::NotGql,
        Instead::Fails("22G03"),
        LIST_PLUS,
    ),
    (
        "opencypher",
        "expressions/list/List6.feature",
        "Scenario: [3] Concatenating and returning the size of literal lists",
        "",
        Why::NotGql,
        Instead::Fails("22G03"),
        LIST_PLUS,
    ),
    (
        "opengql-tck",
        "expressions/aggregation/Aggregation3.feature",
        "Scenario: [1] Sum only non-null values",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        "defective upstream (DECISION 386 on rmp #52): its setup INSERTs give the bound 'p' labels, and its header names n.name, sum(n.num)",
    ),
    (
        "opengql-tck",
        "Debug.feature",
        "Scenario: [4] Raise error condition creating a schema whose name identifies a directory",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        DIRS,
    ),
    (
        "opengql-tck",
        CREATE1,
        "Scenario: [2] Create a schema, in a directory",
        "",
        Why::Divergence,
        Instead::FailsCaused("42000", "42002"),
        DIRS,
    ),
    (
        "opengql-tck",
        CREATE1,
        "Scenario: [4] Raise error condition creating a schema whose name identifies a directory",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        DIRS,
    ),
    (
        "opengql-tck",
        DROP1,
        "Scenario: [3] Raise error condition dropping a schema whose name identifies a directory",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        DIRS,
    ),
    (
        "lpg",
        "gql-compat/40-grammar.feature",
        "Scenario: [grammar/reject-dangling-edge-pattern] An edge pattern with no node after it is not a path pattern",
        "",
        Why::Divergence,
        Instead::Returns(&[]),
        "an edge pattern without a node pattern at an end of the path has an anonymous node there (G047; `GQL.g4` `pathTerm: pathFactor+`)",
    ),
    (
        "lpg",
        "gql-compat/21-optional-pattern.feature",
        "Scenario: [optional/g007/keep-reaches-every-pattern] A KEEP says its prefix for every pattern of the list and not the last one",
        "",
        Why::Divergence,
        Instead::Returns(&["0"]),
        DIFFERENT_EDGES,
    ),
    (
        "lpg",
        "gql-compat/22-optional-value.feature",
        "Scenario: [optional/ga09/comparing-two-paths] Two paths over the same elements compare equal",
        "",
        Why::Divergence,
        Instead::Returns(&[]),
        DIFFERENT_EDGES,
    ),
    (
        "lpg",
        "gql-compat/23-optional-data.feature",
        "Scenario: [optional/gc01/create-schema-under-another-schema] A schema may be created at a path with a directory in it",
        "",
        Why::Divergence,
        Instead::FailsCaused("42000", "42002"),
        DIRS,
    ),
    (
        "opencypher",
        "clauses/return/Return6.feature",
        "Scenario: [19] Handle returned property accesses inside an expression which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return/Return6.feature",
        "Scenario: [20] Fail if not returned variables are used inside an expression which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return/Return6.feature",
        "Scenario: [21] Fail if more complex expressions, even if returned, are used inside expression which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return-orderby/ReturnOrderBy6.feature",
        "Scenario: [2] Handle returned aliases inside an order by item which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return-orderby/ReturnOrderBy6.feature",
        "Scenario: [3] Handle returned property accesses inside an order by item which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return-orderby/ReturnOrderBy6.feature",
        "Scenario: [5] Fail if more complex expressions, even if returned, are used inside an order by item which contains an aggregation expression",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "expressions/existentialSubqueries/ExistentialSubquery2.feature",
        "Scenario: [3] Full existential subquery with update clause should fail",
        "",
        Why::NotGql,
        Instead::Fails("42002"),
        GB02,
    ),
    (
        "opencypher",
        "clauses/return-orderby/ReturnOrderBy2.feature",
        "Scenario: [14] Fail on aggregation in ORDER BY after RETURN",
        "",
        Why::NotGql,
        Instead::Returns(&[]),
        "a sort key may hold an aggregate that the projection does not return (GF20; gql-compat `optional/gf20/aggregate-in-a-sort-key`)",
    ),
    (
        "opencypher",
        "clauses/union/Union3.feature",
        "Scenario: [1] Failing when mixing UNION and UNION ALL",
        "",
        Why::NotGql,
        Instead::Returns(&["1", "2", "3"]),
        "a composite query may join its operands with different set operators (`GQL.g4` 14.2 `compositeQueryExpression`)",
    ),
    (
        "opencypher",
        "clauses/union/Union3.feature",
        "Scenario: [2] Failing when mixing UNION ALL and UNION",
        "",
        Why::NotGql,
        Instead::Returns(&["1", "2", "3"]),
        "a composite query may join its operands with different set operators (`GQL.g4` 14.2 `compositeQueryExpression`)",
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [7] Comparing maps to maps",
        "{} | {k: null} | false",
        Why::NotGql,
        Instead::Fails("22G0U"),
        RECORDS,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [7] Comparing maps to maps",
        "{k: null} | {} | false",
        Why::NotGql,
        Instead::Fails("22G0U"),
        RECORDS,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [7] Comparing maps to maps",
        "{k: 1} | {k: 1, l: null} | false",
        Why::NotGql,
        Instead::Fails("22G0U"),
        RECORDS,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [7] Comparing maps to maps",
        "{k: null, l: 1} | {l: 1} | false",
        Why::NotGql,
        Instead::Fails("22G0U"),
        RECORDS,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [7] Comparing maps to maps",
        "{k: null} | {k: null, l: null} | false",
        Why::NotGql,
        Instead::Fails("22G0U"),
        RECORDS,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [8] Equality and inequality of NaN",
        "0.0 / 0.0 | 1",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [8] Equality and inequality of NaN",
        "0.0 / 0.0 | 1.0",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [8] Equality and inequality of NaN",
        "0.0 / 0.0 | 0.0 / 0.0",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison1.feature",
        "Scenario Outline: [8] Equality and inequality of NaN",
        "0.0 / 0.0 | 'a'",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison2.feature",
        "Scenario Outline: [5] Comparing NaN",
        "0.0 / 0.0 | 1 | false",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison2.feature",
        "Scenario Outline: [5] Comparing NaN",
        "0.0 / 0.0 | 1.0 | false",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison2.feature",
        "Scenario Outline: [5] Comparing NaN",
        "0.0 / 0.0 | 0.0 / 0.0 | false",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/comparison/Comparison2.feature",
        "Scenario Outline: [5] Comparing NaN",
        "0.0 / 0.0 | 'a' | null",
        Why::NotGql,
        Instead::Fails("22012"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/literals/Literals2.feature",
        "Scenario: [9] Fail on a too large integer",
        "",
        Why::NotGql,
        Instead::Returns(&["9223372036854775808"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals2.feature",
        "Scenario: [10] Fail on a too small integer",
        "",
        Why::NotGql,
        Instead::Returns(&["-9223372036854775809"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals3.feature",
        "Scenario: [16] Fail on a too large hexadecimal integer",
        "",
        Why::NotGql,
        Instead::Returns(&["9223372036854775808"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals3.feature",
        "Scenario: [17] Fail on a too small hexadecimal integer",
        "",
        Why::NotGql,
        Instead::Returns(&["-9223372036854775809"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals4.feature",
        "Scenario: [9] Fail on a too large octal integer",
        "",
        Why::NotGql,
        Instead::Returns(&["9223372036854775808"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals4.feature",
        "Scenario: [10] Fail on a too small octal integer",
        "",
        Why::NotGql,
        Instead::Returns(&["-9223372036854775809"]),
        BIG,
    ),
    (
        "opencypher",
        "expressions/literals/Literals5.feature",
        "Scenario: [5] Return a very long positive float",
        "",
        Why::NotGql,
        Instead::Fails("22003"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/literals/Literals5.feature",
        "Scenario: [6] Return a very long positive float without integer digits",
        "",
        Why::NotGql,
        Instead::Fails("22003"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/literals/Literals5.feature",
        "Scenario: [11] Return a very long negative float",
        "",
        Why::NotGql,
        Instead::Fails("22003"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/literals/Literals5.feature",
        "Scenario: [12] Return a very long negative float without integer digits",
        "",
        Why::NotGql,
        Instead::Fails("22003"),
        EXACT,
    ),
    (
        "opencypher",
        "expressions/precedence/Precedence1.feature",
        "Scenario: [1] Exclusive disjunction takes precedence over inclusive disjunction",
        "",
        Why::NotGql,
        Instead::Returns(&["false | true | false"]),
        "`OR` and `XOR` have one precedence and associate to the left in GQL (`GQL.g4` `disjunctiveExprAlt`; ISO BNF insert `<boolean value expression>`)",
    ),
    (
        "opengql-tck",
        "statements/catalog-modifying/create/graphs/Create2.feature",
        "Scenario: [4] Create an closed graph like another graph",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        "creates a graph in the root, which is a directory, not a schema (TS-17), kept by DECISION 386 on rmp #52",
    ),
    (
        "opengql-tck",
        "statements/catalog-modifying/create/schemas/Create1.feature",
        "Scenario: [7] Create a schema, if not exists",
        "",
        Why::Divergence,
        Instead::SetupFails("42000"),
        DIRS,
    ),
];

/// The steps whose docstring is a GQL text the runner executes.
const STATEMENT_STEPS: [&str; 5] = [
    "having executed:",
    "having executed the program:",
    "executing query:",
    "executing the program:",
    "executing control query:",
];

/// Every GQL text of every scenario of `tests/tck/`, selected or not
/// (outlines expanded), and the named-graph scripts: the scenario texts of
/// the parser differential (TS-30 Parser).
pub(crate) fn scenario_texts() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (artefact, _) in ARTEFACTS {
        for s in scenarios(artefact) {
            for st in &s.steps {
                if STATEMENT_STEPS.contains(&st.text.as_str())
                    && let Some(d) = &st.doc
                {
                    out.insert(d.clone());
                }
            }
        }
        let graphs = tck_dir().join(artefact).join("data/graphs");
        if let Ok(entries) = std::fs::read_dir(graphs) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "gql") {
                    out.insert(std::fs::read_to_string(p).expect("a graph script"));
                }
            }
        }
    }
    out
}

/// One line of `selection.tsv`.
struct Selection {
    state: String,
    codes: String,
}

impl Selection {
    /// Whether the instance applies to the engine as it is: the codes decide,
    /// so a feature switched on selects its instances without a new manifest.
    fn selected(&self) -> bool {
        matches!(self.state.as_str(), "selected" | "unsupported") && met(&self.codes)
    }
}

/// `(artefact, file, title, row)` → selection.
fn selection() -> BTreeMap<(String, String, String, String), Selection> {
    let text = std::fs::read_to_string(tck_dir().join("selection.tsv")).expect("selection.tsv");
    text.lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 6, "a selection line: {l}");
            (
                (f[0].into(), f[1].into(), f[2].into(), f[3].into()),
                Selection {
                    state: f[4].into(),
                    codes: f[5].into(),
                },
            )
        })
        .collect()
}

/// Every scenario instance of an artefact.
fn scenarios(artefact: &str) -> Vec<Scenario> {
    scan::scan_tree(&tck_dir().join(artefact).join("features"))
}

/// The key of a scenario in the selection manifest.
fn key(artefact: &str, s: &Scenario) -> (String, String, String, String) {
    (
        artefact.to_string(),
        s.file.clone(),
        s.title.clone(),
        s.row.clone(),
    )
}

/// A scenario's name in reports.
fn name(artefact: &str, s: &Scenario) -> String {
    if s.row.is_empty() {
        format!("{artefact}/{}: {}", s.file, s.title)
    } else {
        format!("{artefact}/{}: {} [{}]", s.file, s.title, s.row)
    }
}

/// What happened to one scenario.
enum Verdict {
    Passed,
    Failed(String),
    /// Not selected: the manifest's state and codes.
    Unselected(String),
    /// Listed in [`EXCEPTIONS`] and did what the list says.
    Excepted(Why, String),
}

/// The exception of the scenario `k`, if any.
fn exception(k: &(String, String, String, String)) -> Option<&'static Exception> {
    EXCEPTIONS
        .iter()
        .find(|e| (e.0, e.1, e.2, e.3) == (k.0.as_str(), k.1.as_str(), k.2.as_str(), k.3.as_str()))
}

/// The key of the gql-compat case that lpg's scenario `s` translates: its
/// suite file, its identifier (`Scenario: [id] …`) and its kind.
fn gql_compat_key(s: &Scenario) -> Option<(String, String, String, String)> {
    let suite = s
        .file
        .strip_prefix("gql-compat/")?
        .strip_suffix(".feature")?;
    let (id, _) = s.title.strip_prefix("Scenario: [")?.split_once(']')?;
    let kind = id.split('/').next()?;
    Some((
        "gql-compat".into(),
        format!("{suite}.yaml"),
        id.into(),
        kind.into(),
    ))
}

/// Whether the engine's supported set meets every item of a selection's
/// codes: `A+B|C` is A with B, or C; `!A` is an engine without A.
fn met(codes: &str) -> bool {
    use crate::query::features::is_supported;
    codes
        .split(',')
        .filter(|i| !i.is_empty())
        .all(|i| match i.strip_prefix('!') {
            Some(code) => !is_supported(code),
            None => i.split('|').any(|c| c.split('+').all(is_supported)),
        })
}

/// The exception of a gql-compat case that `GQL.g4` rejects, and the ISO BNF
/// insert too (`docs/evidence/lab-sprint-3/gqlcompat_translate.py`, `ISO_BNF`).
const REJECTED: Exception = (
    "",
    "",
    "",
    "",
    Why::NotGql,
    Instead::Rejected,
    "outside `GQL.g4` and the ISO BNF insert (BR-GQL-001)",
);

/// Runs every selected scenario of `artefact`; the verdicts by name.
fn run_artefact(artefact: &str, manifest: bool) -> Vec<(String, Verdict)> {
    let sel = selection();
    let all = scenarios(artefact);
    let data = tck_dir().join(artefact).join("data");
    // Name, scenario to run (None: not selected), exception, skip reason.
    let mut work: Vec<(String, Option<&Scenario>, Option<&Exception>, String)> = Vec::new();
    for s in &all {
        let n = name(artefact, s);
        let k = key(artefact, s);
        let ex = exception(&k);
        let k = match gql_compat_key(s) {
            Some(k) => k,
            None if manifest => k,
            None => {
                work.push((n, Some(s), ex, String::new()));
                continue;
            }
        };
        match sel.get(&k) {
            Some(x) if x.selected() => work.push((n, Some(s), ex, String::new())),
            Some(x) if x.state == "not-gql" && k.0 == "gql-compat" => {
                work.push((n, Some(s), Some(&REJECTED), String::new()));
            }
            Some(x) => work.push((n, None, None, format!("{} {}", x.state, x.codes))),
            None => panic!("{n} is not in selection.tsv: rerun tck_manifest.py"),
        }
    }
    let base = graph_base();
    let threads = std::thread::available_parallelism().map_or(4, usize::from);
    let chunk = work.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = work
            .chunks(chunk)
            .map(|part| {
                let data = &data;
                scope.spawn(move || {
                    part.iter()
                        .map(|(n, s, ex, why)| {
                            let verdict = match s {
                                None => Verdict::Unselected(why.clone()),
                                Some(s) => {
                                    let dir = tempfile::tempdir_in(base).expect("a scenario dir");
                                    match (run::run(s, dir.path(), data, ex.map(|e| e.5)), ex) {
                                        (Ok(()), None) => Verdict::Passed,
                                        (Ok(()), Some(e)) => {
                                            Verdict::Excepted(e.4, format!("{:?}: {}", e.5, e.6))
                                        }
                                        (Err(err), None) => Verdict::Failed(err),
                                        (Err(err), Some(e)) => Verdict::Failed(format!(
                                            "listed as {:?} {:?}, but: {err}",
                                            e.4, e.5
                                        )),
                                    }
                                }
                            };
                            (n.clone(), verdict)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("a scenario thread"))
            .collect()
    })
}

/// Counts of one artefact's verdicts.
#[derive(Debug, Default)]
struct Counts {
    passed: usize,
    failed: usize,
    unselected: usize,
    not_gql: usize,
    divergence: usize,
}

/// Prints the verdicts and their counts; `LPG_TCK_REPORT` names a file
/// that receives one line per scenario.
fn report(artefact: &str, verdicts: &[(String, Verdict)]) -> Counts {
    let mut c = Counts::default();
    let mut lines = String::new();
    for (n, v) in verdicts {
        let (tag, why) = match v {
            Verdict::Passed => {
                c.passed += 1;
                ("PASS", "")
            }
            Verdict::Failed(e) => {
                c.failed += 1;
                println!("FAIL {n}\n     {e}");
                ("FAIL", e.as_str())
            }
            Verdict::Unselected(why) => {
                c.unselected += 1;
                ("UNSELECTED", why.as_str())
            }
            Verdict::Excepted(w, why) => {
                match w {
                    Why::NotGql => c.not_gql += 1,
                    Why::Divergence => c.divergence += 1,
                }
                (
                    match w {
                        Why::NotGql => "NOT-GQL",
                        Why::Divergence => "DIVERGENCE",
                    },
                    why.as_str(),
                )
            }
        };
        lines.push_str(&format!("{tag}\t{n}\t{why}\n"));
    }
    println!("{artefact}: {} instances; {c:?}", verdicts.len());
    println!(
        "NFR-PERF-007: {} statements profiled to completion, at most {} operator(s) running at once",
        run::PROFILED.load(std::sync::atomic::Ordering::Relaxed),
        run::MAX_RUNNING.load(std::sync::atomic::Ordering::Relaxed)
    );
    if let Some(path) = std::env::var_os("LPG_TCK_REPORT") {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open LPG_TCK_REPORT");
        file.write_all(lines.as_bytes()).expect("write the report");
    }
    c
}

#[test]
fn opengql_tck_selected_scenarios_pass() {
    let c = report("opengql-tck", &run_artefact("opengql-tck", true));
    assert_eq!(c.failed, 0, "failed scenarios");
    assert!(c.passed > 0);
}

#[test]
fn opencypher_tck_selected_scenarios_pass() {
    let c = report("opencypher", &run_artefact("opencypher", true));
    assert_eq!(c.failed, 0, "failed scenarios");
    assert!(c.passed > 0);
}

#[test]
fn lpg_scenarios_pass() {
    let c = report("lpg", &run_artefact("lpg", false));
    assert_eq!(c.failed, 0, "failed scenarios");
    assert!(c.passed > 0);
}

/// The selection manifest lists exactly the instances of the vendored
/// files, and every selected instance is a vendored one.
#[test]
fn the_selection_manifest_matches_the_vendored_files() {
    let sel = selection();
    let mut scanned = BTreeSet::new();
    // An instance repeated upstream with the same steps is one instance
    // (openCypher TCK @ `677cbaf` `List6.feature` [6] lists the row
    // `(a)-[:REL]->(b)` twice); any other repeated key is a defect.
    let mut steps: BTreeMap<(String, String, String, String), Vec<scan::Step>> = BTreeMap::new();
    for (artefact, manifest) in ARTEFACTS {
        if !manifest {
            continue;
        }
        for s in scenarios(artefact) {
            let k = key(artefact, &s);
            if let Some(seen) = steps.get(&k) {
                assert_eq!(seen, &s.steps, "duplicate instance {}", name(artefact, &s));
                continue;
            }
            steps.insert(k.clone(), s.steps.clone());
            scanned.insert(k);
        }
    }
    // Every gql-compat case is one of lpg's scenarios.
    let own = scenarios("lpg");
    let cases: Vec<_> = own.iter().filter_map(gql_compat_key).collect();
    assert_eq!(cases.len(), GQL_COMPAT_CASES, "the cases of gql-compat");
    for k in cases {
        assert!(scanned.insert(k.clone()), "duplicate case {k:?}");
    }
    let listed: BTreeSet<_> = sel.keys().cloned().collect();
    let missing: Vec<_> = listed.difference(&scanned).collect();
    let extra: Vec<_> = scanned.difference(&listed).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "not scanned {missing:?}; not listed {extra:?}"
    );
    // Every exception names a scenario that exists and, for a vendored
    // artefact, a selected one.
    let own: BTreeMap<_, _> = own
        .iter()
        .map(|s| (key("lpg", s), gql_compat_key(s)))
        .collect();
    for e in EXCEPTIONS {
        let k = (e.0.into(), e.1.into(), e.2.into(), e.3.into());
        let k = match own.get(&k) {
            Some(None) => continue,
            Some(Some(case)) => case.clone(),
            None => k,
        };
        assert!(sel.get(&k).is_some_and(Selection::selected), "{e:?}");
    }
    // A condition case that the grammar refuses names the rule (rmp #593).
    for (k, x) in &sel {
        let refused = x.state == "not-gql" && k.3 == "condition";
        assert!(!refused || !x.codes.is_empty(), "{k:?} names no rule");
    }
}

/// The subclause headings of `GQL.g4`, such as `14.4 <match statement>`.
fn grammar_clauses() -> BTreeSet<String> {
    let g4 = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/gql-oracle/grammar/GQL.g4"),
    )
    .expect("GQL.g4");
    g4.lines()
        .filter_map(|l| l.strip_prefix("// "))
        .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_string)
        .collect()
}

#[test]
fn every_scenario_names_its_clause_or_feature_code() {
    let clauses = grammar_clauses();
    let numbers: BTreeSet<&str> = clauses
        .iter()
        .filter_map(|c| c.split_whitespace().next())
        .collect();
    let codes: BTreeSet<&str> = crate::query::features::features()
        .iter()
        .map(|f| f.code)
        .collect();
    let mapped: BTreeMap<(String, String), String> =
        std::fs::read_to_string(tck_dir().join("clauses.tsv"))
            .expect("clauses.tsv")
            .lines()
            .skip(1)
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                assert_eq!(f.len(), 3, "a clauses.tsv line: {l}");
                assert!(clauses.contains(f[2]), "{} is not a GQL.g4 subclause", f[2]);
                ((f[0].into(), f[1].into()), f[2].into())
            })
            .collect();
    let mut unnamed = Vec::new();
    let mut count = 0;
    for (artefact, _) in ARTEFACTS {
        for s in scenarios(artefact) {
            count += 1;
            let by_code = s.tags.iter().any(|t| codes.contains(t.as_str()));
            let by_tag = s
                .tags
                .iter()
                .filter_map(|t| t.strip_prefix("clause-"))
                .inspect(|n| assert!(numbers.contains(n), "{n} is not a GQL.g4 subclause"))
                .count()
                > 0;
            let by_file = mapped.contains_key(&(artefact.to_string(), s.file.clone()));
            if !(by_code || by_tag || by_file) {
                unnamed.push(name(artefact, &s));
            }
        }
    }
    assert!(count > 0);
    assert!(
        unnamed.is_empty(),
        "scenarios without a clause or code: {unnamed:#?}"
    );
}

/// The runner fails a scenario whose expected rows are wrong, and passes
/// the same scenario with the right rows (a permanent check that it
/// compares rows at all).
#[test]
fn a_wrong_expected_row_fails_the_runner() {
    let scenario = |rows: &str, order: &str| {
        let src = format!(
            "Feature: f\n  Scenario: s\n    Given any graph\n    When executing query:\n      \
             \"\"\"\n      MATCH (n:N) RETURN n.v AS v\n      \"\"\"\n    \
             Then the result should be, {order}:\n      | v |\n{rows}"
        );
        let mut s = scan::scan("self-test.feature", &src).remove(0);
        // Two nodes, v = 1 and v = 2.
        s.steps.insert(
            1,
            scan::Step {
                text: "having executed:".into(),
                doc: Some("INSERT (:N {v: 1}), (:N {v: 2})".into()),
                table: Vec::new(),
            },
        );
        let dir = tempfile::tempdir_in(graph_base()).expect("a scenario dir");
        run::run(&s, dir.path(), dir.path(), None)
    };
    assert!(scenario("      | 1 |\n      | 2 |\n", "in any order").is_ok());
    assert!(scenario("      | 2 |\n      | 1 |\n", "in any order").is_ok());
    for (rows, order) in [
        ("      | 1 |\n      | 3 |\n", "in any order"),
        ("      | 1 |\n", "in any order"),
        ("      | 1 |\n      | 2 |\n      | 2 |\n", "in any order"),
        ("      | '1' |\n      | 2 |\n", "in any order"),
        ("      | 1.0 |\n      | 2 |\n", "in any order"),
    ] {
        assert!(scenario(rows, order).is_err(), "{rows} {order}");
    }
}

/// The runner checks the cause of `X caused by Y`: the right cause passes,
/// a wrong cause or none fails (a permanent check that it compares causes
/// at all).
#[test]
fn a_wrong_expected_cause_fails_the_runner() {
    let scenario = |expected: &str, query: &str| {
        let src = format!(
            "Feature: f\n  Scenario: s\n    Given any graph\n    When executing query:\n      \
             \"\"\"\n      {query}\n      \"\"\"\n    \
             Then an exception condition should be raised: {expected}\n"
        );
        let s = scan::scan("self-test.feature", &src).remove(0);
        let dir = tempfile::tempdir_in(graph_base()).expect("a scenario dir");
        run::run(&s, dir.path(), dir.path(), None)
    };
    let conflict = "MATCH (a)-[k]->(b), (k) RETURN 1 AS x";
    assert!(scenario("42000 caused by 22N27", conflict).is_ok());
    assert!(scenario("42000", conflict).is_ok());
    assert!(scenario("42000 caused by 42002", conflict).is_err());
    assert!(scenario("42002 caused by 22N27", conflict).is_err());
    // 42002 without a cause.
    assert!(scenario("42002 caused by 22N27", "RETURN y AS x").is_err());
}
