//! Tests of value query expressions (rmp #198, GQ18) and of a `DELETE`
//! item that is one (GD03).

use super::tests::support::{error, rows, session};
use super::{Params, collect, explain, profile};
use crate::query::plan::{Description, SUBPLAN};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

fn int(i: i64) -> Value {
    Value::Int(i)
}

/// Every `SubPlan` node of `d`: its details and its profile.
fn subplans(d: &Description, out: &mut Vec<(String, Option<u64>, Option<u64>)>) {
    if d.name == SUBPLAN {
        out.push((
            d.details.clone(),
            d.profile.as_ref().map(|p| p.calls),
            d.profile.as_ref().map(|p| p.rows),
        ));
    }
    d.children.iter().for_each(|c| subplans(c, out));
}

fn graph(e: &Engine) {
    rows(
        e,
        "INSERT (a:L {k: 1})-[:R]->(:M {k: 10}), (a)-[:R]->(:M {k: 11}), \
         (b:L {k: 2})-[:R]->(:M {k: 20}), (:L {k: 3})",
    );
}

/// rmp #198 AC 1: an uncorrelated value query returns its one value; a
/// correlated one returns each row's value or NULL when it has no row; a
/// value query with two rows fails with 22000; one with two columns or a
/// write fails with 42000 when bound.
#[test]
fn value_queries_return_one_value_or_null() {
    let (_d, e) = db();
    graph(&e);
    assert_eq!(
        rows(&e, "RETURN VALUE { MATCH (n:L) RETURN count(n) } AS c"),
        vec![vec![int(3)]]
    );
    assert_eq!(
        rows(
            &e,
            "MATCH (a:L) RETURN a.k AS k, \
             VALUE { MATCH (a)-[:R]->(b) RETURN b.k AS x ORDER BY x LIMIT 1 } AS v ORDER BY k"
        ),
        vec![
            vec![int(1), int(10)],
            vec![int(2), int(20)],
            vec![int(3), Value::Null]
        ]
    );
    // In a WHERE clause, read per row.
    assert_eq!(
        rows(
            &e,
            "MATCH (a:L) WHERE VALUE { MATCH (a)-[:R]->(b) RETURN count(b) AS c } = 2 RETURN a.k AS k"
        ),
        vec![vec![int(1)]]
    );
    assert_eq!(
        error(
            &e,
            "MATCH (a:L {k: 1}) RETURN VALUE { MATCH (a)-[:R]->(b) RETURN b.k AS x } AS v"
        )
        .code(),
        "22000"
    );
    assert_eq!(
        error(
            &e,
            "RETURN VALUE { MATCH (n:L) RETURN n.k AS a, n.k AS b } AS v"
        )
        .code(),
        "42000"
    );
    assert_eq!(
        error(&e, "RETURN VALUE { INSERT (:Z) RETURN 1 AS x } AS v").code(),
        "42000"
    );
    assert_eq!(
        error(
            &e,
            "RETURN VALUE { MATCH (n:L) SET n.k = 0 RETURN 1 AS x } AS v"
        )
        .code(),
        "42000"
    );
}

/// rmp #198 AC 2 (GD03): `DELETE VALUE { … }` deletes the element the
/// subquery returns for each row; a NULL value deletes nothing; a node
/// value deletes the node.
#[test]
fn a_delete_item_may_be_a_value_query() {
    let (_d, e) = db();
    graph(&e);
    rows(
        &e,
        "MATCH (a:L) DELETE VALUE { MATCH (a)-[r]->() RETURN r ORDER BY r LIMIT 1 }",
    );
    assert_eq!(
        rows(
            &e,
            "MATCH (a:L) RETURN a.k AS k, VALUE { MATCH (a)-[r]->() RETURN count(r) AS c } AS n ORDER BY k"
        ),
        vec![
            vec![int(1), int(1)],
            vec![int(2), int(0)],
            vec![int(3), int(0)]
        ]
    );
    assert_eq!(
        rows(&e, "MATCH (:M) RETURN count(*) AS c"),
        vec![vec![int(3)]],
        "endpoints stay"
    );
    rows(&e, "DELETE VALUE { MATCH (n:L {k: 3}) RETURN n }");
    assert_eq!(
        rows(&e, "MATCH (n:L) RETURN count(n) AS c"),
        vec![vec![int(2)]]
    );
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{p:?}");
}

/// rmp #198 AC 4: EXPLAIN and PROFILE show the value subplan as a
/// `SubPlan` with details `Value(i)` under the operator that evaluates it;
/// PROFILE counts one call per evaluation and a row per evaluation that
/// returned one.
#[test]
fn explain_and_profile_show_the_value_subplan() {
    let (_d, e) = db();
    graph(&e);
    let text = "MATCH (a:L) RETURN a.k AS k, \
                VALUE { MATCH (a)-[:R]->(b) RETURN b.k AS x ORDER BY x LIMIT 1 } AS v";
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
    let mut s = Vec::new();
    subplans(&d, &mut s);
    assert_eq!(s, vec![("Value(0)".to_string(), None, None)], "{d:?}");
    let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
    assert_eq!(collect(&mut c, &mut tx).unwrap().len(), 3);
    let mut s = Vec::new();
    subplans(&c.profile().unwrap(), &mut s);
    assert_eq!(s, vec![("Value(0)".to_string(), Some(3), Some(2))]);
    let subs = c.sub_profiles().unwrap();
    assert_eq!(subs.len(), 1);
    tx.abort();
}
