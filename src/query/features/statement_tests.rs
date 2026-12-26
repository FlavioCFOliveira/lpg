//! Checks of the conformance statement, `docs/gql-conformance.md` (rmp
//! #595): its features are those of the coverage table, its items are those
//! of the two inserts, and what it names as evidence exists.

use super::tests::{elements, function_exists};
use super::*;
use crate::gqlstatus::tests::check_generated;

const STATEMENT: &str = "docs/gql-conformance.md";
const UPDATE: &str = "LPG_UPDATE_STATEMENT";
const BEGIN: &str = "<!-- features -->\n";
const END: &str = "<!-- /features -->\n";

fn read(file: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file))
        .unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// The table of the features, from the coverage table `coverage`.
fn feature_table(coverage: &str) -> String {
    let mut out =
        String::from("| Feature | Description | Tests | Benchmark |\n|---|---|---|---|\n");
    let names = |cell: &str, by: &str| {
        cell.split(by)
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    for line in coverage.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        let &[code, scenarios, _, benchmark] = &f[..] else {
            panic!("{line}: not four columns");
        };
        let description = features()
            .iter()
            .find(|f| f.code == code)
            .map_or("", |f| f.description);
        let benchmark = match benchmark.strip_prefix("- ") {
            Some(reason) => format!("None: {reason}"),
            None => names(benchmark, ", "),
        };
        out += &format!(
            "| {code} | {description} | {} | {} |\n",
            names(scenarios, "; ").replace('|', "\\|"),
            benchmark.replace('|', "\\|")
        );
    }
    out
}

#[test]
fn the_features_are_those_of_the_coverage_table() {
    let text = read(STATEMENT);
    let begin = text.find(BEGIN).expect("the mark before the table") + BEGIN.len();
    let end = text.find(END).expect("the mark after the table");
    let table = feature_table(&read("tests/features/coverage.tsv"));
    for f in features() {
        let row = format!("\n| {} | {} | `", f.code, f.description);
        assert_eq!(table.matches(&row).count(), 1, "{}", f.code);
    }
    let want = format!("{}{table}{}", &text[..begin], &text[end..]);
    check_generated(STATEMENT, &want, UPDATE);
}

/// The code, subject, behaviour and evidence of each item of the statement
/// whose code starts with `letter`.
fn items(text: &str, letter: char) -> Vec<[String; 4]> {
    text.lines()
        .filter_map(|l| l.strip_prefix("| ")?.strip_suffix(" |"))
        .map(|l| l.split(" | ").collect::<Vec<_>>())
        .filter(|f| {
            let code = f[0].as_bytes();
            code.len() == 5 && f[0].starts_with(letter) && code[2..].iter().all(u8::is_ascii_digit)
        })
        .map(|f| {
            let &[code, subject, behaviour, evidence] = &f[..] else {
                panic!("{f:?}: not four columns");
            };
            [code, subject, behaviour, evidence].map(str::to_owned)
        })
        .collect()
}

/// What is wrong with the evidence `cell`: each part names a test, or a file
/// of `src/` and a text in it, or says that there is no code to show.
fn evidence_fault(cell: &str) -> Option<String> {
    for part in cell.split("; ") {
        if part.starts_with("No code: ") {
            continue;
        }
        let named = part.strip_prefix('`').and_then(|p| p.strip_suffix('`'));
        let Some(named) = named else {
            return Some(format!("{part}: no name"));
        };
        let found = match named.split_once("` `") {
            Some((file, text)) => file.starts_with("src/") && read(file).contains(text),
            None => function_exists(named),
        };
        if !found {
            return Some(format!("{part}: not in the sources"));
        }
    }
    None
}

#[test]
fn every_item_has_a_behaviour_and_evidence() {
    let text = read(STATEMENT);
    let mut wrong = Vec::new();
    for (letter, count) in [('I', 117), ('U', 20)] {
        let items = items(&text, letter);
        assert_eq!(items.len(), count, "items {letter}");
        for [code, subject, behaviour, evidence] in &items {
            let open = ["not decided", "open question", "to be"];
            if subject.is_empty()
                || behaviour.is_empty()
                || open.iter().any(|o| behaviour.to_lowercase().contains(o))
            {
                wrong.push(format!("{code}: {behaviour}"));
            }
            wrong.extend(evidence_fault(evidence).map(|f| format!("{code}: {f}")));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // Evidence that does not exist is found.
    for cell in [
        "`query::features::statement_tests::no_such_test`",
        "`src/query/features/mod.rs` `no such text`",
        "a test",
    ] {
        assert!(evidence_fault(cell).is_some(), "{cell}");
    }
}

/// The codes of the statement are those of the two inserts, which
/// `.config/standards.sh` downloads.
#[test]
fn the_items_are_those_of_the_inserts() {
    let text = read(STATEMENT);
    for (insert, tag, letter) in [
        ("implementation-defined", "impDef", 'I'),
        ("implementation-dependent", "unDef", 'U'),
    ] {
        let file = format!("docs/standards/iso-iec-39075/ed-1/ISO_IEC_39075(en)-{insert}.xml");
        let xml = read(&file);
        let want: Vec<String> = elements(&xml, tag)
            .iter()
            .map(|e| elements(e, "code").remove(0).trim().to_owned())
            .collect();
        assert!(!want.is_empty(), "{file}: no item");
        let got: Vec<String> = items(&text, letter)
            .into_iter()
            .map(|[code, ..]| code)
            .collect();
        assert_eq!(got, want, "{insert}");
    }
}
