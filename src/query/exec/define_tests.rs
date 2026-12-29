//! Definitions below a page that reads none of its input (rmp #626): each
//! statement gives what it gives with the value written in the place of the
//! name.

use super::Params;
use super::tests::support::{error, rows, rows_in};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

/// The rows of `text`, or the text of the error.
fn ask(e: &Engine, text: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut tx, text, &Params::new()).map_err(|err| err.to_string())
}

/// What stands between a definition and the clauses that read it: clauses
/// that leave rows, and clauses that leave none, some without reading any.
const CUTS: [&str; 13] = [
    "",
    "LIMIT 1",
    "LIMIT 0",
    "ORDER BY 1 LIMIT 0",
    "OFFSET 5",
    "OFFSET 5 LIMIT 0",
    "FILTER FALSE",
    "MATCH (z:None)",
    "FOR z IN []",
    "RETURN 1 AS z LIMIT 0 NEXT",
    "RETURN 1 AS z ORDER BY z LIMIT 0 NEXT",
    "FOR z IN [2, 1] RETURN z ORDER BY z LIMIT 0 NEXT",
    "LIMIT 0 RETURN 1 AS z NEXT LIMIT 0",
];

/// The kinds of definition, each with the clauses that read it and the same
/// clauses without it.
const READS: [(&str, &[(&str, &str)]); 3] = [
    (
        "VALUE v = 7",
        &[
            ("RETURN v AS a", "RETURN 7 AS a"),
            ("RETURN COUNT(*) + v AS a", "RETURN COUNT(*) + 7 AS a"),
            (
                "RETURN COUNT(*) AS a ORDER BY a + v",
                "RETURN COUNT(*) AS a ORDER BY a + 7",
            ),
            (
                "RETURN COUNT(*) AS a NEXT RETURN a, v",
                "RETURN COUNT(*) AS a NEXT RETURN a, 7 AS v",
            ),
            (
                "RETURN COUNT(*) AS a NEXT FOR r IN [v] RETURN a, r",
                "RETURN COUNT(*) AS a NEXT FOR r IN [7] RETURN a, r",
            ),
            (
                "OPTIONAL { MATCH () } NEXT LET x = v RETURN x",
                "OPTIONAL { MATCH () } NEXT LET x = 7 RETURN x",
            ),
            (
                "RETURN COUNT(*) AS a NEXT RETURN a, VALUE { RETURN v AS w } AS b",
                "RETURN COUNT(*) AS a NEXT RETURN a, VALUE { RETURN 7 AS w } AS b",
            ),
        ],
    ),
    (
        "TABLE v = { RETURN 7 AS x }",
        &[
            (
                "FOR r IN TABLE v RETURN r.x AS a",
                "FOR r IN [7] RETURN r AS a",
            ),
            (
                "RETURN COUNT(*) AS a NEXT FOR r IN TABLE v RETURN a, r.x AS b",
                "RETURN COUNT(*) AS a NEXT FOR r IN [7] RETURN a, r AS b",
            ),
        ],
    ),
    (
        "GRAPH v = lpg",
        &[
            (
                "RETURN COUNT(*) AS a NEXT RETURN a, v IS NOT NULL AS b",
                "RETURN COUNT(*) AS a NEXT RETURN a, TRUE AS b",
            ),
            (
                "RETURN COUNT(*) AS a NEXT USE v MATCH (p:P) RETURN a, p.x AS b",
                "RETURN COUNT(*) AS a NEXT USE lpg MATCH (p:P) RETURN a, p.x AS b",
            ),
        ],
    ),
];

/// The bodies that hold a definition.
fn bodies(q: &str) -> [String; 5] {
    [
        q.to_owned(),
        format!("CALL {{ {q} }} RETURN COUNT(*) AS n"),
        format!("FOR i IN [1, 2] CALL {{ {q} }} RETURN i, COUNT(*) AS n GROUP BY i ORDER BY i"),
        format!("FOR i IN [1, 2] RETURN i, EXISTS {{ {q} }} AS n ORDER BY i"),
        format!("FOR i IN [1, 2] RETURN i NEXT {{ {q} }}"),
    ]
}

#[test]
fn a_definition_has_its_value_above_a_page_of_no_rows() {
    let (_d, e) = db();
    rows(&e, "INSERT (:P {x: 1})");
    let mut wrong = Vec::new();
    for (def, reads) in READS {
        for cut in CUTS {
            for (with, without) in reads {
                let with = bodies(&format!("{def} {cut} {with}"));
                let without = bodies(&format!("{cut} {without}"));
                for (with, without) in with.iter().zip(&without) {
                    let want = ask(&e, without).unwrap_or_else(|err| panic!("{without}: {err}"));
                    let got = ask(&e, with);
                    if got.as_ref() != Ok(&want) {
                        wrong.push(format!("{with}: {got:?}, not {want:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn definitions_below_a_page_of_no_rows_are_evaluated_in_order() {
    let (_d, e) = db();
    let int = Value::Int;
    for (q, want) in [
        // A statement without a result hands on one row.
        (
            "VALUE v = NULL LIMIT 0 NEXT RETURN v AS a",
            vec![vec![Value::Null]],
        ),
        (
            "VALUE v = NULL RETURN NULL AS a LIMIT 0 NEXT OPTIONAL { MATCH () } NEXT \
             LET x = v RETURN x",
            vec![vec![Value::Null]],
        ),
        // Without a result, the row has no column, with a definition or not.
        (
            "VALUE v = NULL RETURN NULL AS a LIMIT 0 NEXT OPTIONAL { MATCH () } NEXT LET x = v",
            vec![vec![]],
        ),
        (
            "RETURN NULL AS a LIMIT 0 NEXT OPTIONAL { MATCH () } NEXT LET x = NULL",
            vec![vec![]],
        ),
        (
            "VALUE v = 3 VALUE w = v + 4 LIMIT 0 RETURN COUNT(*) + w AS a",
            vec![vec![int(7)]],
        ),
        (
            "VALUE v = 3 { VALUE w = v + 4 LIMIT 0 RETURN COUNT(*) + w AS a }",
            vec![vec![int(7)]],
        ),
        // The definition reads the row that its body runs for.
        (
            "FOR i IN [1, 2] CALL (i) { VALUE v = i LIMIT 0 RETURN COUNT(*) + v AS a } \
             RETURN a ORDER BY a",
            vec![vec![int(1)], vec![int(2)]],
        ),
        // The rows of a composite query, below the page.
        (
            "VALUE v = 7 RETURN 1 AS x UNION ALL RETURN 2 AS x NEXT LIMIT 0 \
             RETURN COUNT(*) + v AS a",
            vec![vec![int(7)]],
        ),
        // A page above a write reads its input.
        (
            "VALUE v = 7 INSERT (:Q) RETURN 1 AS x LIMIT 0 NEXT RETURN COUNT(*) AS c NEXT \
             MATCH (q:Q) RETURN COUNT(q) + v AS a",
            vec![vec![int(8)]],
        ),
    ] {
        assert_eq!(ask(&e, q), Ok(want), "{q}");
    }
}

#[test]
fn an_error_of_a_definition_is_raised_below_a_page_of_no_rows() {
    let (_d, e) = db();
    for q in [
        "VALUE v = 1 / 0 LIMIT 0 RETURN 1 AS a",
        "VALUE v = 1 / 0 RETURN 1 AS a LIMIT 0",
        "VALUE v = 1 / 0 RETURN 1 AS a ORDER BY a LIMIT 0",
        "CALL { VALUE v = 1 / 0 RETURN 1 AS a LIMIT 0 } RETURN a",
    ] {
        assert_eq!(error(&e, q).code(), "22012", "{q}");
    }
    // The rows of the statement are not read.
    let q = "VALUE v = 7 FOR x IN [0] RETURN 1 / x AS a LIMIT 0";
    assert_eq!(ask(&e, q), Ok(Vec::new()), "{q}");
}
