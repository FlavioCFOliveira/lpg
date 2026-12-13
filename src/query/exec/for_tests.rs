//! Tests of `FOR` over a list (rmp #172, GQ10; TS-20 Unwind) and of the
//! record field reference it is used with.

use rand::RngExt;

use super::tests::support::{rows, rows_in, session};
use super::{Params, explain};
use crate::error::Error;
use crate::test_support::r#gen::values::random_value;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

fn list(vs: Vec<Value>) -> Value {
    Value::List(vs.into())
}

fn record(fields: &[(&str, Value)]) -> Value {
    Value::Record(
        fields
            .iter()
            .map(|(n, v)| (crate::sync::Arc::from(*n), v.clone()))
            .collect::<Vec<_>>()
            .into(),
    )
}

fn run_with(
    e: &crate::storage::engine::Engine,
    text: &str,
    params: &[(&str, Value)],
) -> Result<Vec<Vec<Value>>, Error> {
    let p: Params = params
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = rows_in(&mut tx, text, &p);
    if r.is_ok() {
        tx.commit().unwrap();
    }
    r
}

lpg_test! {
    /// rmp #172, AC 1: `FOR x IN $list` returns one row per element, in
    /// list order, for seeded random lists of every value type (lists
    /// and records nested), the empty list, and NULL (no row).
    fn for_returns_one_row_per_element_in_order(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("lists");
        for _ in 0..40 {
            let n = rng.random_range(0..60);
            let vs: Vec<Value> = (0..n).map(|_| random_value(&mut rng, 2)).collect();
            let got = run_with(&e, "FOR x IN $l RETURN x", &[("l", list(vs.clone()))]).unwrap();
            let want: Vec<Vec<Value>> = vs.into_iter().map(|v| vec![v]).collect();
            assert_eq!(got.len(), want.len());
            let enc = |r: &[Vec<Value>]| -> Vec<Vec<u8>> {
                r.iter()
                    .map(|row| {
                        let mut b = Vec::new();
                        crate::types::record::encode_row(row, &mut b).unwrap();
                        b
                    })
                    .collect()
            };
            assert_eq!(enc(&got), enc(&want));
        }
        assert!(run_with(&e, "FOR x IN $l RETURN x", &[("l", list(Vec::new()))]).unwrap().is_empty());
        assert!(run_with(&e, "FOR x IN $l RETURN x", &[("l", Value::Null)]).unwrap().is_empty());
        let nested = list(vec![
            list(vec![Value::Int(1), Value::Int(2)]),
            list(vec![Value::Int(3)]),
        ]);
        assert_eq!(
            run_with(&e, "FOR x IN $l RETURN x", &[("l", nested)]).unwrap(),
            vec![
                vec![list(vec![Value::Int(1), Value::Int(2)])],
                vec![list(vec![Value::Int(3)])],
            ]
        );
    }
}

/// rmp #172, AC 1: a large list (more rows than a batch) keeps its order;
/// a list per row of an outer `MATCH` (the source reads the row); a
/// `MATCH` per element through an index; an `INSERT` per element.
#[test]
fn for_combines_with_match_and_insert() {
    let (_d, e) = db();
    let big: Vec<Value> = (0..5_000).map(Value::Int).collect();
    let got = run_with(&e, "FOR x IN $l RETURN x", &[("l", list(big.clone()))]).unwrap();
    assert_eq!(got, big.iter().map(|v| vec![v.clone()]).collect::<Vec<_>>());

    let ks: Vec<Value> = (0..300).map(Value::Int).collect();
    run_with(&e, "FOR k IN $ks INSERT (:N {k: k})", &[("ks", list(ks))]).unwrap();
    assert_eq!(rows(&e, "MATCH (n:N) RETURN n.k AS k").len(), 300);
    rows(&e, "INSERT (:O {k: 1}), (:O {k: 2})");
    let got = run_with(
        &e,
        "MATCH (o:O) FOR x IN $l RETURN o.k AS k, x",
        &[("l", list(vec![Value::Int(7), Value::Int(8), Value::Int(9)]))],
    )
    .unwrap();
    assert_eq!(got.len(), 6);
    // A MATCH per element: the elements that name a node find it.
    let want = [3i64, 299, 1000, 42];
    let got = run_with(
        &e,
        "FOR i IN $ids MATCH (n:N {k: i}) RETURN n.k AS k",
        &[("ids", list(want.iter().map(|&i| Value::Int(i)).collect()))],
    )
    .unwrap();
    assert_eq!(
        got,
        vec![
            vec![Value::Int(3)],
            vec![Value::Int(299)],
            vec![Value::Int(42)]
        ]
    );
    // EXPLAIN names the operator.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let d = explain(
        "FOR x IN $l RETURN x",
        &mut tx,
        &session(),
        &Params::from([("l".to_owned(), list(vec![Value::Int(1)]))]),
    )
    .unwrap();
    fn names(d: &crate::query::plan::Description, out: &mut Vec<String>) {
        out.push(d.name.clone());
        d.children.iter().for_each(|c| names(c, out));
    }
    let mut n = Vec::new();
    names(&d, &mut n);
    assert!(n.iter().any(|x| x == "Unwind"), "{n:?}");
}

/// rmp #172: the refusals: a source that is not a list (22G03), `WITH
/// ORDINALITY` (GQ11) and `WITH OFFSET` (GQ24), an alias already bound
/// (42000).
#[test]
fn for_refusals() {
    let (_d, e) = db();
    let err = run_with(&e, "FOR x IN $l RETURN x", &[("l", Value::Int(5))]).unwrap_err();
    assert_eq!(err.code(), "22G03", "{err}");
    for (text, code) in [
        ("FOR x IN $l WITH ORDINALITY i RETURN x", "GQ11"),
        ("FOR x IN $l WITH OFFSET i RETURN x", "GQ24"),
    ] {
        let err = run_with(&e, text, &[("l", list(Vec::new()))]).unwrap_err();
        assert_eq!(err.code(), "42001", "{text}: {err}");
        assert!(
            err.cause().is_some_and(|c| c.message().contains(code)),
            "{text}: {err}"
        );
    }
    let err = run_with(
        &e,
        "MATCH (x) FOR x IN $l RETURN x",
        &[("l", list(Vec::new()))],
    )
    .unwrap_err();
    assert_eq!(err.code(), "42000", "{err}");
}

/// rmp #172: a property reference on a record reads the field (ISO BNF
/// `<property source>` includes `<record expression>`): an existing field,
/// a missing field (NULL), a NULL record (NULL), and a value that is
/// neither an element nor a record (22G03).
#[test]
fn a_property_reference_on_a_record_reads_its_field() {
    let (_d, e) = db();
    let rs = list(vec![
        record(&[("a", Value::Int(1)), ("b", Value::string("x"))]),
        Value::Null,
    ]);
    let got = run_with(
        &e,
        "FOR r IN $rs RETURN r.a AS a, r.b AS b, r.c AS c",
        &[("rs", rs)],
    )
    .unwrap();
    assert_eq!(
        got,
        vec![
            vec![Value::Int(1), Value::string("x"), Value::Null],
            vec![Value::Null, Value::Null, Value::Null],
        ]
    );
    let err = run_with(
        &e,
        "FOR r IN $rs RETURN r.a AS a",
        &[("rs", list(vec![Value::Int(3)]))],
    )
    .unwrap_err();
    assert_eq!(err.code(), "22G03", "{err}");
}
