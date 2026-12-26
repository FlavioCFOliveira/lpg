//! The shrunk statements of the defects that the statement oracles found
//! (rmp #594; TS-30, "Statement oracles").

use super::tests::support::rows;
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
