//! The shrunk statements of the defects that the statement oracles found
//! (rmp #594; TS-30, "Statement oracles").

use super::tests::support::{error, rows};
use crate::tx::tests::db;
use crate::types::Value;

/// A list of `YIELD` goes on after a comma whatever clause follows its last
/// name: only among the matches of a `SELECT` is that name a graph.
#[test]
fn a_yield_of_several_names_before_another_match() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A)-[:R]->(:B)");
    for next in ["MATCH (c)", "OPTIONAL MATCH (c)"] {
        let q = format!("MATCH (a)-[]->(b) YIELD a, b {next} RETURN COUNT(*) AS n");
        assert_eq!(rows(&e, &q), [[Value::Int(2)]], "{q}");
    }
    let q = "OPTIONAL { MATCH (a)-[]->(b) YIELD a, b MATCH (a)-[]->(c) } RETURN COUNT(c) AS n";
    assert_eq!(rows(&e, q), [[Value::Int(1)]]);
}

/// A result groups by a variable that a definition of the statement binds.
#[test]
fn a_definition_is_a_grouping_variable() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A), (:A)");
    let q = "VALUE v = 'x' MATCH (n:A) RETURN v AS v, COUNT(*) AS n GROUP BY v";
    assert_eq!(rows(&e, q), [[Value::string("x"), Value::Int(2)]]);
    let q = "VALUE v = 'x' MATCH (n:A) RETURN v || 'y' AS w, COUNT(*) AS n GROUP BY v";
    assert_eq!(rows(&e, q), [[Value::string("xy"), Value::Int(2)]]);
    // No row, so no group: without the clause there is one.
    let q = "VALUE v = 'x' MATCH (n:B) RETURN COUNT(*) AS n GROUP BY v";
    assert_eq!(rows(&e, q), Vec::<Vec<Value>>::new());
}

/// The `GROUP` of a `GROUP BY` is no part of the path prefix before it.
#[test]
fn a_group_by_follows_a_kept_path_prefix() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A {k: 1})-[:R]->(:B), (:A {k: 1})-[:R]->(:B)");
    for kept in [
        "SHORTEST 1",
        "SHORTEST 1 PATHS",
        "SHORTEST 1 GROUP",
        "SHORTEST GROUPS",
    ] {
        let q = format!(
            "SELECT a.k AS k, COUNT(*) AS n FROM CURRENT_GRAPH \
             MATCH (a)-[]->(b) KEEP {kept} GROUP BY a"
        );
        let one = vec![Value::Int(1), Value::Int(1)];
        assert_eq!(rows(&e, &q), [one.clone(), one], "{q}");
    }
}

/// An aggregate of a subquery may read a variable of the `LET` expression
/// around the subquery; one of the same query may not.
#[test]
fn an_aggregate_of_a_subquery_reads_a_let_variable_outside_it() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A {k: 1}), (:A {k: 2})");
    let q = "MATCH (a:A) \
             RETURN LET y = a.k * 10 IN VALUE { MATCH (b:A) RETURN MAX(y + b.k) AS m } END AS r \
             ORDER BY r";
    assert_eq!(rows(&e, q), [[Value::Int(12)], [Value::Int(22)]]);
    for q in [
        "MATCH (a:A) RETURN LET y = a.k IN SUM(y) END AS r",
        "MATCH (a:A) RETURN LET y = a.k IN SUM(VALUE { RETURN y AS m }) END AS r",
    ] {
        assert_eq!(error(&e, q).code(), "42000", "{q}");
    }
}

/// `||` beside a list by its form joins the values of a group variable to it.
#[test]
fn the_values_of_a_group_join_any_list_by_its_form() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A)-[:R {w: 7}]->(:B)-[:R {w: 8}]->(:C)");
    let of = |l: &[i64]| Value::List(l.iter().map(|i| Value::Int(*i)).collect::<Vec<_>>().into());
    for (list, want) in [
        ("[1, 2]", &[1, 2, 7, 8][..]),
        ("TRIM([1, 2], 1)", &[1, 7, 8]),
        ("([1] || TRIM([2, 3], 1))", &[1, 2, 7, 8]),
    ] {
        let q = format!("MATCH (:A)-[g]->{{2}}(:C) RETURN {list} || g.w AS l");
        assert_eq!(rows(&e, &q), [[of(want)]], "{q}");
    }
}
