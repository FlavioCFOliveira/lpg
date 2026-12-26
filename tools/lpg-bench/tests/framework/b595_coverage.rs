//! rmp #595: the coverage table of the GQL features
//! (`tests/features/coverage.tsv`) and the categories of the GQL suite
//! (`algs/gql/`) name each other: every feature has its categories or a
//! reason for none, and every category is in the table.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use lpg_bench::feeds::query_maker::parse_tasks;

/// The optional features of GQL: the codes of the insert that ISO publishes.
const FEATURES: usize = 228;

/// The names of the categories of every `algs/gql/*.tasks`.
fn categories() -> Vec<String> {
    let suite = Path::new(env!("CARGO_MANIFEST_DIR")).join("algs/gql");
    let mut names = Vec::new();
    for file in std::fs::read_dir(suite).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|e| e == "tasks") {
            let text = std::fs::read_to_string(&path).unwrap();
            let entries = parse_tasks(&text).unwrap();
            names.extend(entries.into_iter().map(|e| e.category));
        }
    }
    names
}

/// What is wrong between `table` and the categories `names`.
fn faults(table: &str, names: &[String]) -> Vec<String> {
    let mut faults = Vec::new();
    // The categories that the table gives each code.
    let mut of = BTreeMap::new();
    for line in table.lines().skip(1) {
        let mut columns = line.split('\t');
        let code = columns.next().unwrap_or_default();
        let cell = columns.nth(2).unwrap_or_default();
        let given: BTreeSet<&str> = match cell.strip_prefix("- ") {
            Some(reason) if !reason.trim().is_empty() => BTreeSet::new(),
            _ => cell.split(", ").collect(),
        };
        for name in &given {
            if !names.iter().any(|n| n == name) {
                faults.push(format!("{code}: no category {name:?}"));
            }
        }
        if of.insert(code, given).is_some() {
            faults.push(format!("{code}: twice in the table"));
        }
    }
    if of.len() != FEATURES {
        faults.push(format!("{} features, and not {FEATURES}", of.len()));
    }
    for name in names {
        let code = name.split_once('_').map_or(name.as_str(), |(code, _)| code);
        if !of.get(code).is_some_and(|given| given.contains(&**name)) {
            faults.push(format!("{name}: not in the table"));
        }
    }
    faults
}

fn table() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/features/coverage.tsv");
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn the_coverage_table_and_the_gql_suite_name_each_other() {
    let names = categories();
    assert!(!names.is_empty());
    assert_eq!(faults(&table(), &names), [""; 0]);
}

/// The check finds what it is for.
#[test]
fn a_wrong_coverage_table_is_found() {
    let (table, names) = (table(), categories());
    // A line whose benchmark is one category.
    let (line, name) = table
        .lines()
        .find_map(|l| {
            let cell = l.rsplit('\t').next()?;
            names.iter().find(|n| *n == cell).map(|n| (l, n))
        })
        .unwrap();
    let code = name.split_once('_').unwrap().0;
    // A category that is not in the suite, and one that is not in the table.
    let other = table.replace(line, &line.replace(&**name, "G000_Other"));
    let found = faults(&other, &names);
    assert_eq!(
        found,
        [
            format!("{code}: no category \"G000_Other\""),
            format!("{name}: not in the table")
        ]
    );
    // A cell without a name or a reason.
    let empty = table.replace(line, &format!("{code}\ta\tb\t"));
    let found = faults(&empty, &names);
    assert_eq!(found[0], format!("{code}: no category \"\""));
    // A line less.
    let less = table.replace(&format!("{line}\n"), "");
    let found = faults(&less, &names);
    assert_eq!(found[0], "227 features, and not 228");
}
