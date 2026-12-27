//! An expression that fails and that nobody reads (rmp #523, #626): it fails
//! the statement, unless its row is outside the page that follows its
//! projection. That holds for every function and operator.

use super::tests::support::{rows_in, session};
use super::{Params, explain};
use crate::tx::Isolation;
use crate::tx::tests::db;

/// Expressions that fail on every row.
const FAILING: &[&str] = &[
    "1 / 0",
    "1 / x",
    "9223372036854775807 + 1 + x",
    "'a' || x",
    "-('a' || x)",
    "NOT x",
    "x AND TRUE",
    "COALESCE(1 / 0, 1)",
    "NULLIF(1 / 0, 1)",
    "CASE WHEN 1 / 0 = 1 THEN 1 ELSE 2 END",
    "CAST('x' AS INT)",
    "CAST(1000 AS INT8)",
    "[1 / 0]",
    "RECORD {a: 1 / 0}",
    "x.a",
    "VALUE { FOR i IN [1, 2] RETURN i }",
    "EXISTS { FOR i IN [1 / 0] RETURN i }",
    "CHAR_LENGTH(x)",
    "BYTE_LENGTH(x)",
    "UPPER(x)",
    "LOWER(x)",
    "LEFT('a', -1)",
    "RIGHT('a', -1)",
    "LEFT(x, 1)",
    "TRIM(x)",
    "TRIM('ab' FROM 'a')",
    "TRIM(BOTH x FROM 'a')",
    "BTRIM(x)",
    "LTRIM(x)",
    "RTRIM('a', x)",
    "TRIM(1, 1)",
    "TRIM([], -1)",
    "TRIM([1], 'a')",
    "CARDINALITY(TRIM([], (-1)))",
    "NORMALIZE(x)",
    "ABS('a')",
    "MOD(1, 0)",
    "FLOOR('a')",
    "CEIL('a')",
    "SQRT(-1)",
    "LN(0)",
    "LOG(1, 2)",
    "LOG10(0)",
    "EXP('a')",
    "POWER(0, -1)",
    "SIN('a')",
    "ACOS('a')",
    "DEGREES('a')",
    "DATE('x')",
    "ZONED_TIME('x')",
    "LOCAL_TIME('x')",
    "ZONED_DATETIME('x')",
    "LOCAL_DATETIME('x')",
    "DURATION('x')",
    "DURATION_BETWEEN(DATE('2020-01-01'), x)",
    "CARDINALITY(x)",
    "SIZE(x)",
    "PATH_LENGTH(x)",
    "ELEMENTS(x)",
    "ELEMENT_ID(x)",
    "PATH[x]",
];

#[test]
fn an_unread_expression_fails_the_statement_unless_its_row_is_off_the_page() {
    let (_d, e) = db();
    let ask = |text: &str| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let r = rows_in(&mut tx, text, &Params::new());
        r.map(|r| r.len()).map_err(|e| e.code().to_owned())
    };
    let mut wrong = Vec::new();
    for x in FAILING {
        let head = "FOR x IN [0] ";
        let alone = format!("{head}RETURN {x} AS y");
        // It is no error of the statement's text, which no row decides.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        if let Err(err) = explain(&alone, &mut tx, &session(), &Params::new()) {
            wrong.push(format!("{alone}: refused, {err}"));
            continue;
        }
        let Err(code) = ask(&alone) else {
            wrong.push(format!("{alone}: no error"));
            continue;
        };
        for tail in [
            "RETURN 1 AS a",
            "RETURN COUNT(*) AS a",
            "FILTER TRUE RETURN 1 AS a",
            "LIMIT 1 RETURN 1 AS a",
            "ORDER BY x LIMIT 4 RETURN 1 AS a",
            "OFFSET 0 LIMIT 4 RETURN 1 AS a",
            // Only the projection before the page waits for it.
            "LET z = 2 OFFSET 3 RETURN z",
            "RETURN y OFFSET 1 NEXT RETURN 1 AS a",
            "RETURN y NEXT RETURN 1 AS a",
        ] {
            let text = format!("{head}LET y = {x} {tail}");
            let got = ask(&text);
            if got.as_ref() != Err(&code) {
                wrong.push(format!("{text}: {got:?}, not {code}"));
            }
        }
        for tail in [
            "OFFSET 3 LIMIT 4 RETURN 1 AS a",
            "OFFSET 1 RETURN y",
            "LIMIT 0 RETURN 1 AS a",
            "ORDER BY x OFFSET 3 LIMIT 4 RETURN 1 AS a",
        ] {
            // Every definition of the `LET` waits for the page (rmp #653).
            for made in [
                format!("y = {x}"),
                format!("y = {x}, z = 2"),
                format!("z = 2, y = {x}"),
            ] {
                let text = format!("{head}LET {made} {tail}");
                let got = ask(&text);
                if got != Ok(0) {
                    wrong.push(format!("{text}: {got:?}, not no rows"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
