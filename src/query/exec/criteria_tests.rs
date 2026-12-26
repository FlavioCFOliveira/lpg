//! Cases of the acceptance criteria of rmp #544, #547, #552, #553 and #579 that
//! [`super::feature_tests`] does not hold: the columns of `RETURN *`, the order
//! that a statement hands on, set operators whose rows leave memory, and a
//! block of `MATCH` statements that ends half way.

use super::bounds_tests::{bounded, isolated};
use super::feature_tests::check;
use super::spill_ops_tests::support_spill::{MEMORY, quota, try_run_in};
use super::tests::support::{rows, rows_in, session};
use super::{Params, run};
use crate::query::binder::bind;
use crate::query::parser::parse_program;
use crate::storage::engine::Engine;
use crate::test_support::child;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

fn columns(e: &Engine, text: &str) -> Vec<String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let c = run(text, &mut tx, &session(), &Params::new()).unwrap();
    c.columns().iter().map(ToString::to_string).collect()
}

/// rmp #544 and #553: `*` has neither a temporary variable nor one that
/// `YIELD` leaves out; `NO BINDINGS` has no column.
#[test]
fn a_hidden_variable_is_no_column() {
    let (_d, e) = db();
    rows(&e, "INSERT (:P)-[:R]->(:P)");
    let none: [&str; 0] = [];
    let of = |text: &str| columns(&e, text);
    assert_eq!(of("MATCH (a)-[e]->(b) RETURN *"), ["a", "e", "b"]);
    assert_eq!(of("MATCH (TEMP a)-[e]->(b) RETURN *"), ["e", "b"]);
    assert_eq!(of("MATCH (a)-[e]->(b) YIELD a RETURN *"), ["a"]);
    assert_eq!(of("MATCH (n) RETURN NO BINDINGS"), none);
}

/// rmp #547: `RETURN` without a sort key keeps the order of the `ORDER BY`
/// statement before it, over several batches and when the sort leaves memory;
/// the sort key may be a property that is not returned.
#[test]
fn a_projection_keeps_the_order_of_the_statement_before_it() {
    let (_d, e) = db();
    // 9 001 people of 71 ages in an order of their own, one in 50 without an
    // age. 4 507 and 9 001 have no common factor, so each name comes once.
    let mut want: Vec<(Option<i64>, String)> = (0..9_001i64)
        .map(|i| (i * 4_507) % 9_001)
        .map(|n| {
            (
                (n % 50 != 0).then_some(n % 71),
                format!("name {n:05} {}", "x".repeat(80)),
            )
        })
        .collect();
    let people = want.iter().map(|(age, name)| {
        let field = |k: &str, v| (crate::sync::Arc::from(k), v);
        let age = age.map_or(Value::Null, Value::Int);
        Value::Record(vec![field("age", age), field("name", Value::string(name))].into())
    });
    let params = Params::from([("l".to_owned(), Value::List(people.collect()))]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let text = "FOR p IN $l INSERT (:Person {name: p.name, age: p.age})";
    rows_in(&mut tx, text, &params).unwrap();
    tx.commit().unwrap();
    let names = |w: &[(Option<i64>, String)]| -> Vec<Vec<Value>> {
        w.iter().map(|(_, n)| vec![Value::string(n)]).collect()
    };
    // Null is the greatest value (IS001).
    want.sort_by_key(|(age, name)| (age.is_none(), *age, name.clone()));
    let up = names(&want);
    want.sort_by_key(|(age, name)| (age.is_none(), age.map(|a| -a), name.clone()));
    let down = names(&want);
    for (text, want) in [
        (
            "MATCH (p:Person) ORDER BY p.age, p.name RETURN p.name AS name",
            &up,
        ),
        (
            "MATCH (p:Person) RETURN p.name AS n ORDER BY p.age, p.name",
            &up,
        ),
        (
            "MATCH (p:Person) RETURN p.name AS n ORDER BY p.age DESC NULLS LAST, p.name",
            &down,
        ),
    ] {
        for mode in [MEMORY, quota(0)] {
            let (got, spied) = try_run_in(&e, text, mode);
            assert!(got.unwrap() == *want, "{text} {mode:?}");
            assert_eq!(
                spied.runs > 0,
                mode.quota == 0,
                "{text} {mode:?}: {spied:?}"
            );
        }
    }
}

/// How often a set operator gives the row of a number.
type Times<'a> = &'a dyn Fn(i64) -> i64;

/// rmp #552: each set operator that keeps rows completes by writing them to
/// spill files, with the multiplicities of its definition.
#[test]
fn set_operators_write_what_memory_does_not_hold() {
    const N: i64 = 6_000;
    let (_d, e) = db();
    let text = |from: i64, copies: &str| {
        format!(
            "MATCH (v:V) WHERE v.k >= {from} AND v.k < {} FOR c IN [{copies}] RETURN v.t AS t",
            from + N
        )
    };
    let word = |k: i64| format!("{k:06} {}", "y".repeat(90));
    let all: Vec<Value> = (0..N * 3 / 2)
        .map(|k| {
            let field = |n: &str, v| (crate::sync::Arc::from(n), v);
            Value::Record(
                vec![
                    field("k", Value::Int(k)),
                    field("t", Value::string(&word(k))),
                ]
                .into(),
            )
        })
        .collect();
    let params = Params::from([("l".to_owned(), Value::List(all.into()))]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut tx, "FOR r IN $l INSERT (:V {k: r.k, t: r.t})", &params).unwrap();
    tx.commit().unwrap();
    // The left side has 0..N twice, the right one N/2..3N/2 once.
    let (left, right) = (text(0, "1, 2"), text(N / 2, "1"));
    let l = |k: i64| if k < N { 2 } else { 0 };
    let r = |k: i64| i64::from(k >= N / 2);
    let ops: [(&str, bool, Times<'_>); 7] = [
        ("UNION", true, &|_| 1),
        ("UNION ALL", false, &|k| l(k) + r(k)),
        ("EXCEPT", true, &|k| i64::from(l(k) > 0 && r(k) == 0)),
        ("EXCEPT ALL", true, &|k| (l(k) - r(k)).max(0)),
        ("INTERSECT", true, &|k| l(k).min(r(k)).min(1)),
        ("INTERSECT ALL", true, &|k| l(k).min(r(k))),
        ("OTHERWISE", false, &l),
    ];
    for (op, keeps, times) in ops {
        let want: Vec<Value> = (0..N * 3 / 2)
            .flat_map(|k| (0..times(k)).map(move |_| Value::string(&word(k))))
            .collect();
        for mode in [MEMORY, quota(0)] {
            let (got, spied) = try_run_in(&e, &format!("{left} {op} {right}"), mode);
            let mut got: Vec<Value> = got.unwrap().into_iter().map(|mut r| r.remove(0)).collect();
            got.sort_by_key(|v| match v {
                Value::String(s) => s.to_string(),
                v => panic!("{v:?}"),
            });
            assert!(
                got == want,
                "{op} {mode:?}: {} rows, not {}",
                got.len(),
                want.len()
            );
            let wrote = keeps && mode.quota == 0;
            assert_eq!(spied.runs > 0, wrote, "{op} {mode:?}: {spied:?}");
        }
    }
}

/// rmp #552: 1 000 operands of each operator run on the stack of a request,
/// and their heap stays within the memory limit of the transaction.
#[test]
fn a_thousand_operands_stay_within_the_memory_limit() {
    let test = child::test_path(
        module_path!(),
        "a_thousand_operands_stay_within_the_memory_limit",
    );
    isolated(&test, || {
        let (_d, e) = db();
        let many = Value::List((0..40).map(Value::Int).collect());
        let params = Params::from([("many".to_owned(), many)]);
        for (op, want) in [
            ("UNION", 40),
            ("UNION ALL", 40_000),
            ("EXCEPT", 0),
            ("EXCEPT ALL", 0),
            ("INTERSECT", 40),
            ("INTERSECT ALL", 40),
            ("OTHERWISE", 40),
        ] {
            let text = vec!["FOR x IN $many RETURN x"; 1_000].join(&format!(" {op} "));
            assert_eq!(bounded(&e, op, &text, &params).unwrap(), want, "{op}");
        }
    });
}

/// rmp #553: a block that finds a friend and then no home gives one row, with
/// the friend null too, as one that finds no friend.
#[test]
fn an_optional_block_gives_all_or_nothing() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:P {x: 1}), (:P {x: 2})-[:KNOWS]->(:F {x: 20}), \
         (:P {x: 3})-[:KNOWS]->(:F {x: 30})-[:LIVES]->(:C {x: 300}), \
         (:P {x: 4})-[:KNOWS]->(:F {x: 40})<-[:LIVES]-(:C {x: 400})",
    );
    check(
        &e,
        &[
            (
                "MATCH (p:P) OPTIONAL { MATCH (p)-[:KNOWS]->(f) MATCH (f)-[:LIVES]->(c) } \
                 RETURN p.x AS p, f.x AS f, c.x AS c",
                "1, NULL, NULL; 2, NULL, NULL; 3, 30, 300; 4, NULL, NULL",
            ),
            // Two statements keep the friend.
            (
                "MATCH (p:P) OPTIONAL MATCH (p)-[:KNOWS]->(f) OPTIONAL MATCH (f)-[:LIVES]->(c) \
                 RETURN p.x AS p, f.x AS f, c.x AS c",
                "1, NULL, NULL; 2, 20, NULL; 3, 30, 300; 4, 40, NULL",
            ),
        ],
    );
}

/// rmp #579: every form without brackets, in each of the seven directions and
/// with each override inside each of them, is bound as its full form.
#[test]
fn a_short_path_pattern_is_bound_as_its_full_form() {
    // Before and after the brackets, the abbreviation, and the override.
    const WAYS: [(&str, &str, &str, &str, &str); 7] = [
        ("<-", "-", "<-", "<", ""),
        ("~", "~", "~", "~", ""),
        ("-", "->", "->", "", ">"),
        ("<~", "~", "<~", "<~", ""),
        ("~", "~>", "~>", "~", ">"),
        ("<-", "->", "<->", "<", ">"),
        ("-", "-", "-", "-", ""),
    ];
    let (_d, e) = db();
    rows(&e, "INSERT (:N)-[:K]->(:N)-[:L]->(:N)-[:M]->(:N)");
    let bound = |path: &str| {
        let text = format!("MATCH p = (a){path}(b) RETURN p");
        let ast = parse_program(&text).unwrap_or_else(|err| panic!("{text}: {err}"));
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        bind(&text, &ast, &mut tx, &session(), &Params::new())
            .unwrap_or_else(|err| panic!("{text}: {err}"))
    };
    let mut wrong = Vec::new();
    let mut patterns = std::collections::BTreeSet::new();
    let mut same = |short: &str, full: &str| {
        let (x, y) = (bound(short), bound(full));
        if x != y {
            wrong.push(format!("{short} and {full}:\n{x:#?}\n{y:#?}"));
        }
        patterns.insert(format!("{x:?}"));
    };
    let mut forms = 0;
    for (open, close, short, _, _) in WAYS {
        let edge = |of: &str| format!("{open}[{of}]{close}");
        let [k, l, m] = [":K", ":L", ":M"].map(edge);
        same(short, &edge(""));
        for (inside, full) in [
            ("K".to_owned(), k.clone()),
            ("!K".to_owned(), edge(":!K")),
            ("K&!L".to_owned(), edge(":K&!L")),
            ("K L".to_owned(), format!("({k}{l})")),
            // One edge has either label once: no union of two paths.
            ("K|L".to_owned(), edge(":K|L")),
            ("K|+|L".to_owned(), format!("({k} |+| {l})")),
            ("K?".to_owned(), format!("({k})?")),
            ("K*".to_owned(), format!("({k})*")),
            ("K+".to_owned(), format!("({k})+")),
            ("K{2}".to_owned(), format!("({k}){{2}}")),
            ("K{1,2}|L".to_owned(), format!("(({k}){{1,2}} | {l})")),
            ("(K L)+ M".to_owned(), format!("(({k}{l})+{m})")),
        ] {
            same(&format!("{open}/{inside}/{close}"), &full);
            forms += 1;
        }
        for (o, c, _, before, after) in WAYS {
            same(
                &format!("{open}/{before}K{after} L/{close}"),
                &format!("({o}[:K]{c}{l})"),
            );
            forms += 1;
        }
    }
    assert_eq!(forms, 7 * (12 + 7));
    // With the seven abbreviations; an override by the direction that it
    // stands in changes nothing, so that seven are the form `K L`.
    assert_eq!(patterns.len(), forms + 7 - 7, "the forms differ");
    let first: String = wrong.iter().take(2).cloned().collect();
    assert!(wrong.is_empty(), "{} differ, first {first}", wrong.len());
}
