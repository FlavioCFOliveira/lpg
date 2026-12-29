//! Tests of the errors of a row (rmp #523; TS-20 Errors of a row): a
//! statement returns the rows before the first failing one, then the error,
//! and a consumer that needs no more rows never meets it.
//!
//! The input is a list of distinct integers with one 0, at which `1 / x`
//! fails with 22012. The expected rows are computed here from the position of
//! the 0. Batches of 1, 7 and [`BATCH`] rows must give the same outcome: a
//! batch of one row is the row-at-a-time order that the rule describes.

use super::charge::Ledger;
use super::deferred::Deferred;
use super::ops::spy;
use super::spill_tests::state;
use super::tests::support::{rows, session};
use super::{BATCH, Cursor, Cx, Params, run};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::engine::Engine;
use crate::storage::error::Error as StorageError;
use crate::tx::tests::db;
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

/// `$l`: 1, 2, … with a 0 at each of the positions `zeros`.
fn list(n: usize, zeros: &[usize]) -> Vec<i64> {
    (0..n)
        .map(|i| if zeros.contains(&i) { 0 } else { i as i64 + 1 })
        .collect()
}

fn params(l: &[i64]) -> Params {
    Params::from([(
        "l".to_string(),
        Value::List(l.iter().map(|x| Value::Int(*x)).collect()),
    )])
}

/// Makes the batches of `c` hold at most `n` rows.
fn batches_of(c: &mut Cursor, n: usize) {
    let width = c.st.width;
    let memory = 4 * n * width.max(1) * size_of::<Value>();
    c.st.ledger = Ledger::sized(memory as u64, 1, width);
}

/// The rows that `text` returns in `tx`, in batches of at most `batch`, and the
/// code of the error after them.
fn drain(
    tx: &mut Transaction,
    text: &str,
    p: &Params,
    batch: usize,
) -> (Vec<Vec<Value>>, Option<String>) {
    let mut c = run(text, tx, &session(), p).unwrap_or_else(|e| panic!("{text}: {e}"));
    batches_of(&mut c, batch);
    let mut out = Vec::new();
    loop {
        match c.next_batch(tx) {
            Ok(Some(b)) => {
                assert!(b.len() <= batch, "{text}: a batch of {} rows", b.len());
                out.extend(b.rows().map(<[Value]>::to_vec));
            }
            Ok(None) => return (out, None),
            Err(e) => return (out, Some(e.code().to_string())),
        }
    }
}

/// [`drain`] in a transaction of its own, for a statement of one integer
/// column.
fn outcome(e: &Engine, text: &str, p: &Params, batch: usize) -> (Vec<i64>, Option<String>) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let (out, code) = drain(&mut tx, text, p, batch);
    // A failed statement ends its transaction, a deferred error included.
    assert_eq!(tx.is_active(), code.is_none(), "{text}");
    let ints = out.iter().map(|r| match r[..] {
        [Value::Int(i)] => i,
        ref other => panic!("{text}: {other:?}"),
    });
    (ints.collect(), code)
}

/// A database with a node `:S` with edges `:T` to two nodes `:D`.
fn graph() -> (tempfile::TempDir, Engine) {
    let (d, e) = db();
    rows(&e, "INSERT (:S)");
    rows(
        &e,
        "MATCH (s:S) INSERT (s)-[:T]->(:D {k: 1}), (s)-[:T]->(:D {k: 2})",
    );
    (d, e)
}

/// A statement over `$l` whose rows for the element `x` are `per(x)`, and which
/// fails at `x = 0`.
struct Case {
    name: &'static str,
    text: &'static str,
    per: fn(i64) -> Vec<i64>,
}

const STREAMING: &[Case] = &[
    Case {
        name: "project",
        text: "FOR x IN $l RETURN x + 0 * (1 / x) AS y",
        per: |x| vec![x],
    },
    Case {
        name: "project below a project",
        text: "FOR x IN $l RETURN 1 / x AS z, x AS w NEXT RETURN w AS y",
        per: |x| vec![x],
    },
    Case {
        name: "filter",
        text: "FOR x IN $l FILTER 0 * (1 / x) = 0 RETURN x AS y",
        per: |x| vec![x],
    },
    Case {
        name: "selective filter",
        text: "FOR x IN $l FILTER x - x / 3 * 3 + 0 * (1 / x) = 0 RETURN x AS y",
        per: |x| if x % 3 == 0 { vec![x] } else { vec![] },
    },
    Case {
        name: "source of FOR",
        text: "FOR x IN $l FOR z IN [x + 0 * (1 / x), -x] RETURN z AS y",
        per: |x| vec![x, -x],
    },
    Case {
        name: "error below an expansion",
        text: "FOR x IN $l FILTER 0 * (1 / x) = 0 MATCH (:S)-[:T]->(:D) RETURN x AS y",
        per: |x| vec![x, x],
    },
    Case {
        name: "error in the right side of an apply",
        text: "FOR x IN $l MATCH (d:D) WHERE d.k + 0 * (1 / x) > 0 RETURN x AS y",
        per: |x| vec![x, x],
    },
    Case {
        name: "error in an optional match",
        text: "FOR x IN $l OPTIONAL MATCH (d:D) WHERE d.k + 0 * (1 / x) = 7 RETURN x AS y",
        per: |x| vec![x],
    },
    Case {
        name: "value query",
        text: "FOR x IN $l RETURN VALUE { RETURN x + 0 * (1 / x) AS v } AS y",
        per: |x| vec![x],
    },
    Case {
        name: "exists",
        text: "FOR x IN $l FILTER EXISTS { MATCH (d:D) WHERE d.k + 0 * (1 / x) > 0 } RETURN x AS y",
        per: |x| vec![x],
    },
    Case {
        name: "distinct",
        text: "FOR x IN $l RETURN DISTINCT x + 0 * (1 / x) AS y",
        per: |x| vec![x],
    },
    Case {
        name: "expression over a group",
        text: "FOR x IN $l RETURN x AS k, SUM(x) + 0 * (1 / SUM(x)) AS z NEXT RETURN z AS y",
        per: |x| vec![x],
    },
    Case {
        name: "error below a page",
        text: "FOR x IN $l RETURN x + 0 * (1 / x) AS z LIMIT 5000 NEXT RETURN z AS y",
        per: |x| vec![x],
    },
    Case {
        name: "error in a quantified step",
        text: "FOR x IN $l MATCH (:S)-[:T WHERE 0 * (1 / x) = 0]->{1,2}(:D) RETURN x AS y",
        per: |x| vec![x, x],
    },
];

/// Checks `case` over a list of `n` elements with a 0 at each of `zeros`,
/// without a limit and with limits up to, at and past the failing row.
fn check(e: &Engine, case: &Case, n: usize, zeros: &[usize], batch: usize) {
    let l = list(n, zeros);
    let p = params(&l);
    let first = l.iter().position(|x| *x == 0);
    let good: Vec<i64> = l[..first.unwrap_or(n)]
        .iter()
        .flat_map(|x| (case.per)(*x))
        .collect();
    let error = first.map(|_| "22012".to_string());
    let at = format!(
        "{}: {n} elements, 0 at {zeros:?}, batches of {batch}",
        case.name
    );
    let (got, code) = outcome(e, case.text, &p, batch);
    assert_eq!((got.len(), &code), (good.len(), &error), "{at}");
    assert_eq!(got, good, "{at}");
    for limit in [1, good.len() / 2, good.len(), good.len() + 1] {
        if limit == 0 {
            continue;
        }
        let (got, code) = outcome(e, &format!("{} LIMIT {limit}", case.text), &p, batch);
        let want = &good[..limit.min(good.len())];
        assert_eq!(got, want, "{at}, LIMIT {limit}");
        let error = error.clone().filter(|_| limit > good.len());
        assert_eq!(code, error, "{at}, LIMIT {limit}");
    }
}

/// The failing row first, in the middle, last, and in a second batch, with
/// and without `LIMIT`, for every operator that fails on a row or whose input
/// does; and no failing row at all.
#[test]
fn the_rows_before_an_error_are_returned_whatever_the_batch() {
    let (_d, e) = graph();
    for case in STREAMING {
        for batch in [1, 7, BATCH] {
            for zeros in [&[][..], &[0], &[9], &[19], &[9, 10, 15]] {
                check(&e, case, 20, zeros, batch);
            }
        }
        for zero in [500, BATCH - 1, BATCH, BATCH + 75] {
            check(&e, case, BATCH + 76, &[zero], BATCH);
        }
    }
}

/// The same after an aggregation and a distinct have gone to their sorted
/// modes, which read the groups and the keys in another order.
#[test]
fn a_spilled_operator_returns_the_same_rows_before_an_error() {
    let (_d, e) = graph();
    for name in ["distinct", "expression over a group"] {
        let case = STREAMING.iter().find(|c| c.name == name).unwrap();
        spy::SORTED_MODES.with(|c| c.set(0));
        spy::SPILL_AT_ROW.with(|c| c.set(Some(4)));
        for batch in [1, 7, BATCH] {
            for zeros in [&[][..], &[0], &[2], &[9], &[19], &[9, 10, 15]] {
                check(&e, case, 20, zeros, batch);
            }
        }
        spy::SPILL_AT_ROW.with(|c| c.set(None));
        assert!(spy::SORTED_MODES.with(std::cell::Cell::get) > 0, "{name}");
    }
}

/// A subquery that has its answer leaves the error of a later row behind. The
/// next evaluation starts without it, in every operator.
#[test]
fn an_error_nobody_asked_for_does_not_reach_the_next_use_of_the_operator() {
    let (_d, e) = graph();
    let p = params(&list(20, &[9]));
    for case in STREAMING {
        // Correlated, so that it runs once per row.
        let sub = case.text.replacen("$l", "$l FILTER o > 0", 1);
        let first = list(20, &[9])
            .into_iter()
            .flat_map(case.per)
            .next()
            .unwrap();
        for batch in [1, 7, BATCH] {
            let text = format!("FOR o IN [1, 2, 3] RETURN VALUE {{ {sub} LIMIT 1 }} AS y");
            let got = outcome(&e, &text, &p, batch);
            assert_eq!(got, (vec![first; 3], None), "{}: {text}", case.name);
            let text = format!("FOR o IN [1, 2, 3] FILTER EXISTS {{ {sub} }} RETURN o AS y");
            let got = outcome(&e, &text, &p, batch);
            assert_eq!(got, (vec![1, 2, 3], None), "{}: {text}", case.name);
        }
    }
}

/// An operator that needs its whole input returns no row when one fails, at
/// any place, with and without a limit; nor does it when it spills.
#[test]
fn an_operator_that_reads_its_whole_input_fails_without_a_row() {
    let (_d, e) = graph();
    let texts = [
        "FOR x IN $l RETURN x + 0 * (1 / x) AS y ORDER BY y",
        "FOR x IN $l RETURN SUM(1 / x) AS y",
        "FOR x IN $l RETURN COUNT(DISTINCT 1 / x) AS y",
        "FOR x IN $l RETURN 1 / x AS z, x AS w NEXT RETURN COUNT(*) AS y",
        "FOR x IN $l RETURN x AS k, SUM(1 / x) AS z NEXT RETURN z AS y",
        "FOR x IN $l INSERT (n:W {v: 1 / x}) RETURN n.v AS y",
        "FOR x IN $l FILTER 1 / x >= 0 INSERT (n:W {v: x}) RETURN n.v AS y",
        "FOR x IN $l MATCH (d:D) SET d.v = 1 / x RETURN d.k AS y",
        "FOR x IN $l RETURN CARDINALITY(VALUE { FOR z IN [2, 1] RETURN COLLECT_LIST(z / x) AS c }) \
         AS y ORDER BY y",
    ];
    for spill in [None, Some(4)] {
        spy::SPILL_AT_ROW.with(|c| c.set(spill));
        for text in texts {
            for batch in [1, 7, BATCH] {
                for zero in [0, 9, 19] {
                    let p = params(&list(20, &[zero]));
                    for limit in ["", " LIMIT 1", " LIMIT 5"] {
                        let text = format!("{text}{limit}");
                        assert_eq!(
                            outcome(&e, &text, &p, batch),
                            (Vec::new(), Some("22012".to_string())),
                            "{text}: 0 at {zero}, batches of {batch}"
                        );
                    }
                }
            }
        }
    }
    spy::SPILL_AT_ROW.with(|c| c.set(None));
    let n = rows(&e, "MATCH (n:W) RETURN COUNT(*) AS n");
    assert_eq!(n, [[Value::Int(0)]], "a failed statement stored its writes");
}

/// A `FOR` over a value that is not a list fails after the rows of the lists
/// before it.
#[test]
fn a_source_of_for_that_is_no_list_fails_after_the_rows_before_it() {
    let (_d, e) = db();
    let two = Value::List(vec![Value::Int(1), Value::Int(2)].into());
    let m = Value::List(vec![two.clone(), two, Value::Int(3)].into());
    let p = Params::from([("m".to_string(), m)]);
    for batch in [1, 7, BATCH] {
        let text = "FOR m IN $m FOR z IN m RETURN z AS y";
        let want = (vec![1, 2, 1, 2], Some("22G03".to_string()));
        assert_eq!(outcome(&e, text, &p, batch), want);
        let got = outcome(&e, &format!("{text} LIMIT 4"), &p, batch);
        assert_eq!(got, (vec![1, 2, 1, 2], None));
    }
}

/// A quantified step returns the trails found before the iteration that
/// fails, also when several iterations leave one node and when the failure is
/// deeper in the search.
#[test]
fn a_quantified_step_returns_the_trails_before_the_failing_iteration() {
    let (_d, e) = db();
    // From `:R`: 1 to 4, with 11 and 12 after 1; the edge to 3 fails, or the
    // one from 1 to 12.
    for (fails, one, two) in [
        (3, vec![1, 2], vec![1, 11, 12, 2]),
        (12, vec![1, 2, 3, 4], vec![1, 11]),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let none = Params::new();
        drain(&mut tx, "INSERT (:R {k: 0})", &none, BATCH);
        for (from, k) in [(0, 1), (0, 2), (0, 3), (0, 4), (1, 11), (1, 12)] {
            let w = i32::from(k != fails);
            let text =
                format!("MATCH (a) WHERE a.k = {from} INSERT (a)-[:E {{w: {w}}}]->(:V {{k: {k}}})");
            assert_eq!(drain(&mut tx, &text, &none, BATCH).1, None);
        }
        tx.commit().unwrap();
        for batch in [1, 7, BATCH] {
            for (max, good) in [(1, &one), (2, &two)] {
                let step = format!("((x)-[r:E WHERE 1 / r.w > 0]->(y)){{1,{max}}}");
                let text = format!("MATCH (:R) {step} (b) RETURN b.k AS y");
                let error = (fails == 3 || max == 2).then(|| "22012".to_string());
                let got = outcome(&e, &text, &none, batch);
                assert_eq!(got, (good.clone(), error.clone()), "{text}");
                let got = outcome(&e, &format!("{text} LIMIT {}", good.len()), &none, batch);
                assert_eq!(got, (good.clone(), None), "{text}");
            }
        }
        rows(&e, "MATCH (n) DETACH DELETE n");
    }
}

/// A statement that writes and then fails on a row returns the rows before it
/// and stores nothing, nor do the statements before it in its transaction. A
/// page over the write reads its input to the end, so it meets the error.
#[test]
fn a_statement_that_fails_after_its_rows_stores_nothing() {
    let (_d, e) = db();
    let p = params(&list(11, &[10]));
    let good: Vec<Vec<Value>> = (1..=10).map(|i| vec![Value::Int(i)]).collect();
    for batch in [1, 7, BATCH] {
        for (limit, n) in [("", 10), (" LIMIT 5", 5)] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            assert_eq!(drain(&mut tx, "INSERT (:W {v: 1})", &p, batch).1, None);
            let text = format!(
                "FOR x IN $l INSERT (:W {{v: x}}) RETURN x + 0 * (1 / x) AS z NEXT RETURN z AS y{limit}"
            );
            let (got, code) = drain(&mut tx, &text, &p, batch);
            assert_eq!(code.as_deref(), Some("22012"), "{text}");
            assert_eq!(got, good[..n], "{text}");
            assert!(tx.check_active().is_err(), "a later statement is refused");
            assert!(tx.commit().is_err());
            let n = rows(&e, "MATCH (n) RETURN COUNT(*) AS n");
            assert_eq!(n, [[Value::Int(0)]], "{text}");
        }
    }
}

/// A write that fails once it has begun ends the transaction at once, so the
/// rows of an earlier run of it are not returned first: an application that
/// stopped at one of them could otherwise store half a statement.
#[test]
fn a_write_that_fails_halfway_does_not_wait_behind_rows() {
    let (_d, e) = db();
    for batch in [1, 7, BATCH] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let none = Params::new();
        assert_eq!(drain(&mut tx, "INSERT (:P {k: 1})", &none, batch).1, None);
        // The node has an edge, so its deletion fails after the insert.
        let text = "MATCH (p:P) INSERT (p)-[:E]->(:Q)";
        assert_eq!(drain(&mut tx, text, &none, batch).1, None);
        let text = "MATCH (p:P) INSERT (:R) NODETACH DELETE p RETURN 1 AS y LIMIT 1";
        let mut c = run(text, &mut tx, &session(), &none).unwrap();
        batches_of(&mut c, batch);
        assert!(c.next_batch(&mut tx).is_err());
        assert!(!tx.is_active());
        assert!(tx.commit().is_err());
        let n = rows(&e, "MATCH (n) RETURN COUNT(*) AS n");
        assert_eq!(n, [[Value::Int(0)]]);
    }
}

/// The items of a projection are computed after the `ORDER BY` and the page
/// that follow it, except those the sort reads and those of a `DISTINCT`. The
/// expected results are those of Neo4j 2026.09.0 (observed).
#[test]
fn a_row_outside_the_page_cannot_fail_the_statement() {
    let (_d, e) = db();
    let p = params(&[1, 0]);
    let error = Some("22012".to_string());
    let texts = [
        ("FOR x IN $l RETURN 1 / x AS y OFFSET 2", vec![], false),
        ("FOR x IN $l RETURN 1 / x AS y OFFSET 1", vec![], true),
        ("FOR x IN $l RETURN 1 / x AS y LIMIT 0", vec![], false),
        // The operands share the rows before them, which are read whole.
        (
            "FOR x IN $l RETURN 1 / x AS y NEXT LIMIT 0 RETURN 1 AS a \
             UNION LIMIT 0 RETURN 1 AS a",
            vec![],
            true,
        ),
        // The sort key is read, the other item is not.
        (
            "FOR x IN $l RETURN 1 / x AS y, x AS k ORDER BY k DESC LIMIT 1 NEXT RETURN y",
            vec![1],
            false,
        ),
        (
            "FOR x IN $l RETURN 1 / x AS y, x AS k ORDER BY k DESC NEXT RETURN y",
            vec![1],
            true,
        ),
        (
            "FOR x IN $l RETURN 1 / x AS y ORDER BY y LIMIT 1",
            vec![],
            true,
        ),
        // The groups of an aggregation, whose own errors remain.
        (
            "FOR x IN $l RETURN x AS k, 1 / SUM(x) AS y OFFSET 2 NEXT RETURN y",
            vec![],
            false,
        ),
        (
            "FOR x IN $l RETURN x AS k, SUM(1 / x) AS y LIMIT 1 NEXT RETURN y",
            vec![],
            true,
        ),
        (
            "FOR x IN $l RETURN DISTINCT 1 / x AS y OFFSET 1",
            vec![],
            true,
        ),
        // The item of the statement before is not part of this projection.
        (
            "FOR x IN $l RETURN 1 / x AS y LIMIT 1 NEXT RETURN y",
            vec![1],
            false,
        ),
        (
            "FOR x IN $l LET y = 1 / x ORDER BY x DESC LIMIT 1 RETURN y",
            vec![1],
            false,
        ),
        // A second sort reads what the first page left out.
        (
            "FOR x IN $l LET y = 1 / x ORDER BY x DESC LIMIT 1 RETURN y ORDER BY y LIMIT 1",
            vec![1],
            false,
        ),
    ];
    for batch in [1, 7, BATCH] {
        for (text, rows, fails) in &texts {
            let want = (rows.clone(), error.clone().filter(|_| *fails));
            assert_eq!(outcome(&e, text, &p, batch), want, "{text}");
        }
    }
    // Every row is written, whatever the page, and stored.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let text = "FOR x IN $l INSERT (:N {v: x}) RETURN 1 / x AS y LIMIT 1";
    let got = drain(&mut tx, text, &p, BATCH);
    assert_eq!(got, (vec![vec![Value::Int(1)]], None));
    tx.commit().unwrap();
    let n = rows(&e, "MATCH (n:N) RETURN COUNT(*) AS n");
    assert_eq!(n, [[Value::Int(2)]]);
}

/// A shortest-path search fails only for an iteration that could lead to a
/// path of its answer. `w: 0` marks the edges that fail; the edges of a node
/// are read in the order of their insertion.
#[test]
fn a_shortest_search_fails_only_for_a_path_it_needs() {
    let (_d, e) = db();
    let none = Params::new();
    // Graph, search, end node, rows, whether it fails after them. The first
    // node has a `MATCH` of its own: the planner tests its key after a closed
    // step of the same pattern, which would then search from every node.
    let to = |k: i64| format!("(b:V {{k: {k}}})");
    let r = "(a:V {k: 0})".to_string();
    let star: &[(i64, i64, i64)] = &[(0, 1, 1), (0, 2, 0), (1, 3, 1), (2, 3, 1)];
    let deep: &[(i64, i64, i64)] = &[(0, 1, 1), (0, 2, 1), (1, 3, 1), (1, 4, 0), (2, 5, 1)];
    let looped: &[(i64, i64, i64)] = &[(0, 0, 1), (0, 1, 0)];
    let cycles: &[(i64, i64, i64)] = &[(0, 1, 1), (1, 0, 1), (0, 2, 1), (2, 3, 0), (3, 0, 1)];
    let hidden: &[(i64, i64, i64)] = &[(0, 1, 1), (1, 0, 1), (0, 2, 0)];
    for (edges, prefix, end, good, fails) in [
        // The answer is found at the level of the error: enough for one.
        (star, "ANY SHORTEST", to(1), vec![1], false),
        (star, "ALL SHORTEST", to(1), vec![1], true),
        // The failing edge could be the way.
        (star, "ANY SHORTEST", to(2), vec![], true),
        (star, "ANY SHORTEST", to(3), vec![], true),
        // To every node: those reached before the error.
        (star, "ANY SHORTEST", "(b)".into(), vec![1], true),
        (deep, "ANY SHORTEST", "(b)".into(), vec![1, 2, 3], true),
        (deep, "ALL SHORTEST", "(b)".into(), vec![1, 2, 3], true),
        (deep, "ANY SHORTEST", to(2), vec![2], false),
        // Closed trails.
        (looped, "ANY SHORTEST", "(a)".into(), vec![0], false),
        (looped, "ALL SHORTEST", "(a)".into(), vec![], true),
        (cycles, "ANY SHORTEST", "(a)".into(), vec![0], false),
        (cycles, "ALL SHORTEST", "(a)".into(), vec![], true),
        (hidden, "ANY SHORTEST", "(a)".into(), vec![], true),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in 0..6 {
            let text = format!("INSERT (:V {{k: {k}}})");
            assert_eq!(drain(&mut tx, &text, &none, BATCH).1, None);
        }
        for (from, to, w) in edges {
            let text = format!(
                "MATCH (a:V {{k: {from}}}), (b:V {{k: {to}}}) INSERT (a)-[:E {{w: {w}}}]->(b)"
            );
            assert_eq!(drain(&mut tx, &text, &none, BATCH).1, None);
        }
        tx.commit().unwrap();
        let out = if end == "(a)" { "a.k" } else { "b.k" };
        let text = format!(
            "MATCH {r} MATCH p = {prefix} (a)-[r:E WHERE 1 / r.w > 0]->{{1,}}{end} \
             RETURN {out} AS y"
        );
        for batch in [1, 7, BATCH] {
            let error = fails.then(|| "22012".to_string());
            let (mut got, code) = outcome(&e, &text, &none, batch);
            got.sort_unstable();
            assert_eq!((got, code), (good.clone(), error), "{edges:?}: {text}");
            if !good.is_empty() {
                let text = format!("{text} LIMIT {}", good.len());
                let (_, code) = outcome(&e, &text, &none, batch);
                assert_eq!(code, None, "{edges:?}: {text}");
            }
        }
        rows(&e, "MATCH (n) DETACH DELETE n");
    }
}

/// Cancellation and a refusal of memory stop the statement at once, with the
/// good rows of the batch lost.
#[test]
fn a_stop_does_not_wait_for_the_rows_before_it() {
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let p = params(&list(900, &[]));
    let mut c = run("FOR x IN $l RETURN 1 / x AS y", &mut tx, &session(), &p).unwrap();
    // The iterations pass 1 024 in the projection, after good rows.
    c.set_check(std::sync::Arc::new(|n| match n {
        0 => Ok(()),
        _ => Err(Error::new(codes::C25N14, "cancelled")),
    }));
    assert_eq!(c.next_batch(&mut tx).unwrap_err().code(), "25N14");

    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.memory_limit = Some(2 << 20);
    let mut l = vec![Value::string("a"); 10];
    l.push(Value::string(&"b".repeat(3 << 20)));
    let p = Params::from([("l".to_string(), Value::List(l.into()))]);
    let mut c = run("FOR s IN $l RETURN s || s AS y", &mut tx, &session(), &p).unwrap();
    assert_eq!(c.next_batch(&mut tx).unwrap_err().code(), "51N73");
}

/// Which errors wait behind rows, what an operator gives and when, and that
/// an error is given again, as another, to a consumer that goes on.
#[test]
fn a_waiting_error_is_given_once_and_never_lost() {
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut st = state(None);
    let row = || Error::new(codes::C22012, "division by zero");
    let code = |r: Result<(), Error>| r.err().map(|e| e.code().to_string());
    {
        let cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let mut d = Deferred::default();
        assert_eq!(d.meet(&cx, true, Ok(())), Ok(()));
        assert!(!d.waits());
        assert_eq!(d.due(), Ok(()));
        assert_eq!(d.meet(&cx, true, Err(row())), Ok(()));
        assert!(d.waits());
        assert_eq!(d.due(), Err(row()));
        assert_eq!(code(d.due()), Some("50N00".into()));
        // Without a row before it, it is given at once.
        let mut d = Deferred::default();
        assert_eq!(d.meet(&cx, false, Err(row())), Err(row()));
        assert_eq!(code(d.due()), Some("50N00".into()));
        for stop in [
            StorageError::MemoryLimit { requested: 1 },
            StorageError::TransactionMemoryLimit { limit: 1 },
            StorageError::Corruption("page".into()),
            StorageError::Io(std::io::Error::other("disk")),
            StorageError::Unusable,
            StorageError::Serialization,
            StorageError::Deadlock,
            StorageError::Aborted,
        ] {
            let stop = Error::from(stop);
            let mut d = Deferred::default();
            assert_eq!(d.meet(&cx, true, Err(stop.clone())), Err(stop));
        }
        let stop = Error::new(codes::C25N14, "cancelled");
        assert_eq!(
            Deferred::default().meet(&cx, true, Err(stop.clone())),
            Err(stop)
        );
    }
    // The error that ended the transaction: its rows can be read no more.
    tx.fail_active();
    let cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    assert_eq!(Deferred::default().meet(&cx, true, Err(row())), Err(row()));
}

/// The rows before an error are charged as the same rows without one: what
/// the failing row built is given back, and the charge ends with the batch.
#[test]
fn the_rows_before_an_error_are_charged_as_without_it() {
    let (_d, e) = db();
    let texts = [
        "FOR x IN $l RETURN $s || $s AS s, 1 / x AS y",
        "FOR x IN $l FILTER CHAR_LENGTH($s || $s) / x > 0 RETURN $s || $s AS s, x AS y",
        "FOR x IN $l FOR z IN [$s || $s, LEFT($s, 1 / x)] RETURN z AS s, x AS y",
        "FOR x IN $l RETURN x AS k, $s || $s AS s, 1 / SUM(x) AS y",
    ];
    for text in texts {
        let charged = |l: &[i64]| {
            let mut p = params(l);
            p.insert("s".into(), Value::string(&"s".repeat(3000)));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = run(text, &mut tx, &session(), &p).unwrap();
            let b = c.next_batch(&mut tx).unwrap().expect("the good rows");
            let held = c.st.ledger.charged();
            let rows = b.len();
            drop(b);
            let r = c.next_batch(&mut tx).map(|b| b.is_none());
            assert_eq!(r.is_err(), l.contains(&0), "{text}");
            (rows, held, c.st.ledger.charged())
        };
        let (rows, held, after) = charged(&[1, 2, 3, 4, 0]);
        assert!(held > 4 * 6000, "{text}: {held} B");
        assert_eq!((rows, held, after), charged(&[1, 2, 3, 4]), "{text}");
        assert_eq!(after, 0, "{text}");
    }
}

/// A node that a predicate of the pattern excludes cannot fail the statement
/// from inside a quantified step (rmp #526): only a search from node 2 meets
/// the edge that fails.
#[test]
fn a_node_outside_the_match_cannot_fail_a_quantified_step() {
    let (_d, e) = db();
    let none = Params::new();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for k in 0..4 {
        drain(&mut tx, &format!("INSERT (:V {{k: {k}}})"), &none, BATCH);
    }
    for (from, to, w) in [(0, 1, 1), (1, 0, 1), (2, 3, 0)] {
        let text =
            format!("MATCH (a:V {{k: {from}}}), (b:V {{k: {to}}}) INSERT (a)-[:E {{w: {w}}}]->(b)");
        drain(&mut tx, &text, &none, BATCH);
    }
    tx.commit().unwrap();
    let step = "-[r:E WHERE 1 / r.w > 0]->";
    for text in [
        format!("MATCH p = ANY SHORTEST (a:V {{k: 0}}){step}{{1,}}(a) RETURN a.k AS y"),
        format!("MATCH (a:V {{k: 0}}){step}{{2,2}}(a) RETURN a.k AS y"),
        format!("MATCH (a:V){step}{{2,2}}(a) WHERE a.k = 0 RETURN a.k AS y"),
    ] {
        for batch in [1, BATCH] {
            let got = outcome(&e, &text, &none, batch);
            assert_eq!(got, (vec![0], None), "{text}");
        }
    }
}
