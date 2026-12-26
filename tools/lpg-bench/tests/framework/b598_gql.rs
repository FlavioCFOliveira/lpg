//! rmp #598: the GQL suite (`algs/gql/`). One smoke round of every file
//! ends without a failed task and with every category checked against its
//! expected result; a planted wrong result fails the run; the synthetic
//! source without `synthetic.props` is what it was before the option.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lpg_bench::Benchmark;
use lpg_bench::feeds::query_maker::{Entry, parse_tasks};
use lpg_bench::stats::Outcome;
use lpg_bench::task::Registry;

use crate::support::{self, Scratch};

fn suite() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("algs/gql")
}

/// The entries of `algs/gql/<area>.tasks`.
fn entries(area: &str) -> Vec<Entry> {
    let file = suite().join(format!("{area}.tasks"));
    parse_tasks(&std::fs::read_to_string(&file).unwrap()).unwrap()
}

fn sets(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// The smoke round of the files' headers.
const SMOKE: [(&str, &str); 4] = [
    ("synthetic.nodes", "300"),
    ("synthetic.edges", "1200"),
    ("task.repeat.count", "2"),
    ("print.props", "false"),
];

fn bench(area: &str, work: &Path, more: &[(&str, &str)]) -> Benchmark {
    let text = std::fs::read_to_string(suite().join(format!("{area}.alg"))).unwrap();
    let mut o = support::opts_in(1, work);
    o.base_dir = suite();
    let mut all = sets(&SMOKE);
    all.extend(sets(more));
    Benchmark::from_text(&text, &all, &Registry::builtin(), o).unwrap()
}

/// Runs the smoke round of `area`: no task fails, and every category of
/// the task file ran.
fn smoke(area: &str) {
    let work = Scratch::ram(&format!("gql-{area}"));
    let mut b = bench(area, work.path(), &[]);
    let done = b.execute();
    let stats = b.run_data().points().task_stats();
    let bad: Vec<String> = stats
        .iter()
        .filter(|s| s.outcome != Outcome::Ok)
        .map(|s| format!("{}: {:?} {:?}", s.name, s.outcome, s.label))
        .collect();
    // A failed statement is not fatal to a run; it often explains the error
    // that is.
    if let Err(e) = done {
        panic!("{area}: {e}; failed tasks: {bad:#?}");
    }
    assert!(bad.is_empty(), "{area}: {bad:#?}");
    let ran: BTreeSet<String> = stats
        .iter()
        .flat_map(|s| {
            let label = s.label.as_ref().map(|l| l.category.clone());
            // `GqlWrite(category=C)` has no label: its name holds C.
            let named = s
                .name
                .strip_prefix("GqlWrite(category=")
                .map(|n| n.trim_end_matches(')').to_owned());
            label.into_iter().chain(named)
        })
        .collect();
    let missing: Vec<String> = entries(area)
        .into_iter()
        .map(|e| e.category)
        .filter(|c| !ran.contains(c))
        .collect();
    assert!(
        missing.is_empty(),
        "{area}: not run: {missing:?} of {ran:?}"
    );
}

#[test]
fn smoke_paths() {
    smoke("paths");
}

#[test]
fn smoke_aggregation() {
    smoke("aggregation");
}

#[test]
fn smoke_composition() {
    smoke("composition");
}

#[test]
fn smoke_expressions() {
    smoke("expressions");
}

#[test]
fn smoke_types() {
    smoke("types");
}

#[test]
fn smoke_catalog() {
    smoke("catalog");
}

#[test]
fn smoke_frontend() {
    smoke("frontend");
}

/// Every file of the suite has its smoke test above, every entry has an
/// expected result, and every category is `<feature code>_<Name>`, once in
/// the suite.
#[test]
fn every_category_has_a_name_and_an_expected_result() {
    let mut areas = BTreeSet::new();
    for e in std::fs::read_dir(suite()).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "alg") {
            areas.insert(p.file_stem().unwrap().to_string_lossy().into_owned());
        }
    }
    let tested = [
        "aggregation",
        "catalog",
        "composition",
        "expressions",
        "frontend",
        "paths",
        "types",
    ];
    assert_eq!(areas, tested.map(str::to_owned).into_iter().collect());
    let mut seen = BTreeSet::new();
    for area in tested {
        for e in entries(area) {
            let at = format!("{area}.tasks line {}: {}", e.line, e.category);
            assert!(e.expected.is_some() || e.same_as.is_some(), "{at}");
            assert!(seen.insert(e.category.clone()), "{at}: twice");
            let (code, name) = e.category.split_once('_').expect("an underscore");
            assert!(
                code.len() == 4
                    && code.starts_with('G')
                    && code
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                    && name.starts_with(|c: char| c.is_ascii_uppercase()),
                "{at}"
            );
        }
    }
}

/// `planted.wrong=true` on the measured task: the run fails, naming the
/// expected and the actual result.
#[test]
fn a_planted_wrong_result_fails_the_run() {
    let work = Scratch::ram("gql-planted");
    let mut b = bench(
        "aggregation",
        work.path(),
        &[("planted.task", "QueryAll"), ("planted.wrong", "true")],
    );
    let e = b.execute().expect_err("a wrong result").to_string();
    assert!(e.contains("expected rows="), "{e}");
}

/// A statement whose rows differ from those of its `# same as:`, one whose
/// reference returns no row, and a `computed` name that does not exist all
/// fail the run.
#[test]
fn a_wrong_reference_fails_the_run() {
    let cases = [
        ("RETURN 1 AS v # same as: RETURN 2 AS v", "expected rows=1"),
        (
            "RETURN 1 AS v # same as: MATCH (n:Absent) RETURN n.id AS v",
            "returned no row",
        ),
        ("RETURN 1 AS v # expected: computed", "no computed result"),
    ];
    for (entry, want) in cases {
        let work = Scratch::ram("gql-reference");
        let dir = Scratch::results("gql-reference");
        std::fs::write(dir.path().join("q.tasks"), format!("G001_Case: {entry}\n")).unwrap();
        let mut text = support::synthetic(20, 40);
        text.push_str(
            "synthetic.props=true\ntasks.file=q.tasks\nResetSystemErase\nCreateDatabase\n\
             BulkImport\nQueryAll\n",
        );
        let mut o = support::opts_in(1, work.path());
        o.base_dir = dir.path().to_path_buf();
        let mut b = Benchmark::from_text(&text, &[], &Registry::builtin(), o).unwrap();
        let e = b.execute().expect_err(entry).to_string();
        assert!(e.contains(want), "{entry}: {e}");
    }
}

/// Without `synthetic.props`, the graph that `BulkImport` loads has the
/// digest recorded at `c362683`, whose generator is that of `8037bce`; with
/// it, the same nodes and edges carry the properties.
#[test]
fn the_synthetic_graph_without_properties_is_unchanged() {
    let digest = |props: &str| {
        let work = Scratch::ram("gql-digest");
        let text = format!(
            "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.nodes=2000\n\
             synthetic.edges=8000\nsynthetic.types=3\nsynthetic.skew=0.8\nbatch.size=1000\n\
             memory.cap=64M\ntasks.static.seed=5EED\n{props}ResetSystemErase\nCreateDatabase\n\
             BulkImport\nCloseDatabase\n"
        );
        let mut b = Benchmark::from_text(
            &text,
            &[],
            &Registry::builtin(),
            support::opts_in(1, work.path()),
        )
        .unwrap();
        b.execute().unwrap();
        let checks = b.run_data().checks();
        assert_eq!(checks.len(), 1, "{checks:?}");
        checks.into_iter().next().unwrap()
    };
    let (name, before) = digest("");
    assert_eq!(
        name,
        "graph digest after loading synthetic nodes=2000 edges=8000 types=3 skew=0.8"
    );
    assert_eq!(
        before,
        "nodes=2000 edges=8000 labels={N:2000} types={T0:2683,T1:2702,T2:2615} digest=cd8f3853f9194b31"
    );
    assert_eq!(digest("synthetic.props=false\n"), (name, before.clone()));
    let (name, with) = digest("synthetic.props=true\n");
    assert!(name.ends_with("skew=0.8 props"), "{name}");
    assert_ne!(with, before);
    // The counts of nodes, edges, labels and types are the same.
    let counts = |t: &str| t.rsplit_once(' ').unwrap().0.to_owned();
    assert_eq!(counts(&with), counts(&before));
}
