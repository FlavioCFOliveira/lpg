//! Drift test of the feature table and checks of the gates (rmp #43).
//!
//! The generator is ported from zu @ `a821319` (Apache-2.0)
//! `crates/zu-cli/tests/statement.rs`: it reads every `<feature>` of the
//! insert, folds the whitespace of its description and renders the table.

use super::*;
use crate::gqlstatus::tests::{check_generated, rustfmt};

fn insert() -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs/standards/iso-iec-39075/ed-1/ISO_IEC_39075(en)-features.xml"),
    )
    .expect("the features insert, which `.config/standards.sh` downloads")
}

/// The text of each `<tag>` element of `body`, in order.
fn elements(body: &str, tag: &str) -> Vec<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(&open) {
        let after = &rest[at + open.len()..];
        let end = after.find(&close).expect("the element closes");
        out.push(after[..end].to_string());
        rest = &after[end..];
    }
    out
}

/// `(code, description)` of every feature, descriptions with `<squote/>`
/// as `'` and whitespace folded, in code order.
fn rows() -> Vec<(String, String)> {
    let xml = insert();
    let body = &xml[xml.find("<features>").expect("the features element")..];
    let mut rows: Vec<(String, String)> = elements(body, "feature")
        .iter()
        .map(|f| {
            let code = elements(f, "code").remove(0).trim().to_string();
            let d = elements(f, "description").remove(0);
            let d = d.replace("<squote/>", "'").replace("<squote />", "'");
            (code, d.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .collect();
    rows.sort();
    rows
}

fn render(rows: &[(String, String)]) -> String {
    let mut out = String::from(
        "//! Generated from `docs/standards/iso-iec-39075/ed-1/ISO_IEC_39075(en)-features.xml`.\n\
         //! Do not edit by hand: run the drift test in `tests.rs` with\n\
         //! `LPG_UPDATE_FEATURES=1`.\n\n\
         use super::Feature;\n\n\
         /// Every optional feature of ISO/IEC 39075:2024, in code order.\n\
         pub(super) static FEATURES: &[Feature] = &[\n",
    );
    for (code, d) in rows {
        let d = d.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!(
            "    Feature {{ code: \"{code}\", description: \"{d}\" }},\n"
        ));
    }
    out.push_str("];\n");
    out
}

#[test]
fn generated_table_matches_the_insert() {
    let rows = rows();
    assert_eq!(rows.len(), 228, "the insert lists 228 features");
    check_generated(
        "src/query/features/generated.rs",
        &rustfmt(&render(&rows)),
        "LPG_UPDATE_FEATURES",
    );
}

#[test]
fn every_code_is_supported_or_a_gate_and_the_supported_codes_exist() {
    let all = features();
    assert_eq!(all.len(), 228);
    for &code in SUPPORTED {
        assert!(
            all.iter().any(|f| f.code == code),
            "{code} is in the insert"
        );
    }
    for f in all {
        match gate(f.code) {
            Ok(()) => assert!(is_supported(f.code)),
            Err(e) => {
                assert_eq!(e.code(), "42001");
                let cause = e.cause().expect("a cause");
                assert_eq!(cause.code(), "51N26");
                assert!(cause.message().contains(f.code), "{}", cause.message());
            }
        }
    }
    // Full GQL support, the user's goal of 2026-12-25 (sprint 14).
    assert_eq!(SUPPORTED.len(), 228);
}

/// The published list of supported feature identifiers (FR-GQL-002),
/// rendered from the gate table: [`SUPPORTED`] with the insert's
/// descriptions, and the count of the codes that fail with 42001 + 51N26.
fn render_feature_list() -> String {
    let mut out = String::from(
        "---\n\
         title: Supported GQL features\n\
         status: generated\n\
         related:\n  \
         - functional-spec/functional-requirements.md\n  \
         - technical-spec/query-engine.md\n\
         ---\n\n\
         # Supported GQL features\n\n\
         <!-- Generated from src/query/features/ by the test\n     \
         `query::features::tests::published_feature_list_matches_the_gate_table`.\n     \
         Do not edit by hand: rerun it with LPG_UPDATE_FEATURE_LIST=1. -->\n\n\
         The crate supports the mandatory surface of GQL (ISO/IEC 39075:2024) and the \
         optional features below, by their identifiers in the ISO features insert. The \
         mandatory surface is every construct of the opengql/grammar `GQL.g4` that no \
         feature identifier covers; this placement rule and the list are provisional \
         ([FR-GQL-002](functional-spec/functional-requirements.md#gql), OQ-005).\n\n\
         | Feature | Description |\n|---|---|\n",
    );
    for &code in SUPPORTED {
        let d = features()
            .iter()
            .find(|f| f.code == code)
            .map_or("", |f| f.description);
        out.push_str(&format!("| {code} | {d} |\n"));
    }
    let gates = features().len() - SUPPORTED.len();
    if gates == 0 {
        out.push_str("\nThese are all the optional features of the insert.\n");
        return out;
    }
    out.push_str(&format!(
        "\nThe other {gates} optional features of the insert are not supported. A request that \
         uses one fails with GQLSTATUS 42001, whose cause 51N26 names the feature \
         identifier.\n"
    ));
    out
}

#[test]
fn published_feature_list_matches_the_gate_table() {
    let list = render_feature_list();
    // The list holds exactly the supported codes, each once.
    for f in features() {
        let row = format!("| {} |", f.code);
        assert_eq!(
            list.matches(&row).count(),
            usize::from(is_supported(f.code)),
            "{}",
            f.code
        );
    }
    check_generated(
        "docs/supported-features.md",
        &list,
        "LPG_UPDATE_FEATURE_LIST",
    );
}

/// Whether the function that `path` names (`module::function`) is in the
/// sources.
fn function_exists(path: &str) -> bool {
    let Some((module, name)) = path.rsplit_once("::") else {
        return false;
    };
    let base = format!(
        "{}/src/{}",
        env!("CARGO_MANIFEST_DIR"),
        module.replace("::", "/")
    );
    [format!("{base}.rs"), format!("{base}/mod.rs")]
        .iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .any(|text| text.contains(&format!("fn {name}(")) || text.contains(&format!("fn {name}<")))
}

/// What is wrong with the coverage table `table` (rmp #597; TS-30), given
/// the lines of `tests/tck/selection.tsv`.
fn coverage_faults(table: &str, selection: &str, tasks: &str) -> Vec<String> {
    // The codes of each selected scenario, by its name in the table.
    let mut selected = std::collections::HashMap::<String, String>::new();
    for line in selection.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.get(4) == Some(&"selected") {
            let name = match f[0] {
                "gql-compat" => format!("gql-compat:{}", f[2]),
                artefact => format!("{artefact}:{}:{}", f[1], f[2]),
            };
            let codes = selected.entry(name).or_default();
            *codes += " ";
            *codes += f.get(5).unwrap_or(&"");
        }
    }
    let mut faults = Vec::new();
    let mut lines = table.lines();
    if lines.next() != Some("code\tscenarios\ttest framework\tbenchmark") {
        faults.push("the first line does not name the columns".to_string());
    }
    let mut codes = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        let &[code, scenarios, framework, benchmark] = &f[..] else {
            faults.push(format!("{line}: not four columns"));
            continue;
        };
        codes.push(code);
        for (column, cell) in [
            ("scenarios", scenarios),
            ("test framework", framework),
            ("benchmark", benchmark),
        ] {
            if cell == "pending" && is_supported(code) {
                faults.push(format!(
                    "{code}: the column {column} of a supported feature is pending"
                ));
            } else if cell.is_empty() || cell == "-" {
                faults.push(format!(
                    "{code}: the column {column} has neither a name nor a reason"
                ));
            }
        }
        for s in scenarios.split("; ").filter(|s| *s != "pending") {
            match s.strip_prefix("test:") {
                Some(path) if function_exists(path) => {}
                Some(path) => faults.push(format!("{code}: no test {path}")),
                None => match selected.get(s) {
                    None => faults.push(format!("{code}: no selected scenario {s}")),
                    Some(of) if of.split([' ', ',']).any(|c| c == code) => {}
                    Some(_) => faults.push(format!("{code}: the scenario {s} does not need it")),
                },
            }
        }
        if framework != "pending" && !framework.starts_with("- ") && !function_exists(framework) {
            faults.push(format!("{code}: no function {framework}"));
        }
        // The categories of the feature, which the table names whole.
        let prefix = format!("{code}_");
        let mut named: Vec<&str> = tasks
            .lines()
            .filter(|l| l.starts_with(&prefix))
            .filter_map(|l| l.split_once(':'))
            .map(|(name, _)| name)
            .collect();
        named.sort_unstable();
        named.dedup();
        let in_table = !benchmark.starts_with("- ") && benchmark != "pending";
        if (in_table || !named.is_empty()) && named.join(", ") != benchmark {
            faults.push(format!("{code}: its benchmark categories are {named:?}"));
        }
    }
    let all: Vec<&str> = features().iter().map(|f| f.code).collect();
    if codes != all {
        faults.push("the codes are not those of the insert, once each and in order".to_string());
    }
    faults
}

/// rmp #597: every supported feature names the scenarios that run it, and
/// the function of the test framework that generates or judges it, or the
/// reason why there is none.
#[test]
fn the_coverage_table_names_the_tests_of_every_feature() {
    let read = |file: &str| {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file))
            .unwrap_or_else(|e| panic!("{file}: {e}"))
    };
    let table = read("tests/features/coverage.tsv");
    let selection = read("tests/tck/selection.tsv");
    let suites = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/lpg-bench/algs/gql");
    let tasks: String = std::fs::read_dir(suites)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|f| f.extension().is_some_and(|e| e == "tasks"))
        .map(|f| std::fs::read_to_string(f).unwrap() + "\n")
        .collect();
    let faults = coverage_faults(&table, &selection, &tasks);
    assert!(faults.is_empty(), "{faults:#?}");

    // Each way in which the table can be wrong is found.
    let line = |code: &str| {
        let start = table.find(&format!("\n{code}\t")).unwrap() + 1;
        let end = start + table[start..].find('\n').unwrap() + 1;
        &table[start..end]
    };
    let ga05 = line("GA05");
    let cells: Vec<&str> = ga05.trim_end().split('\t').collect();
    for (wrong, fault) in [
        (String::new(), "once each"),
        (ga05.repeat(2), "once each"),
        (
            "GA05\tpending\tpending\tpending\n".to_string(),
            "is pending",
        ),
        (
            ga05.replacen("gql-compat:", "gql-compat:x", 1),
            "no selected scenario",
        ),
        (
            ga05.replace(cells[2], &format!("{}x", cells[2])),
            "no function",
        ),
        (ga05.replace(cells[2], "-"), "nor a reason"),
        (ga05.replace("GA05_", "GA05_x"), "benchmark categories"),
        (
            ga05.replace(cells[1], line("GF01").split('\t').nth(1).unwrap()),
            "does not need it",
        ),
    ] {
        let faults = coverage_faults(&table.replace(ga05, &wrong), &selection, &tasks);
        assert!(
            faults.iter().any(|f| f.contains(fault)),
            "{wrong}: {faults:?}"
        );
    }
}
