//! Tests that an operator gives its memory back when it has returned its last
//! row, or when the operator above needs no more of them (rmp #656, #659 to #662; FR-LIM-008):
//! any number of operators that run one after the other fit where one fits.

use super::ops::spy;
use super::tests::support::{rows, session};
use super::{Params, collect, run};
use crate::error::Error;
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::Value;

const GRAPH: &str =
    "INSERT (a:A {i: 1}), (b:A {i: 2}), (a)-[:R]->(b), (b)-[:R]->(a), (a)-[:R]->(a)";

/// A statement whose path matcher stops before its end below a `LIMIT`.
const PATHS: &str = "MATCH ANY (a)-[]->{1,3}(b) RETURN a.i AS";

/// The parts `f(0)`, `f(1)`, … of a statement, 60 of them: each takes at least
/// 128 KiB, so together they do not fit in 4 MiB.
fn parts(sep: &str, f: impl Fn(usize) -> String) -> String {
    (0..60).map(f).collect::<Vec<_>>().join(sep)
}

/// The rows of `text` and the most bytes its transaction held.
fn outcome(e: &Engine, text: &str, p: &Params) -> Result<(Vec<Vec<Value>>, u64), Error> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(text, &mut tx, &session(), p)?;
    let r = collect(&mut c, &mut tx)?;
    Ok((r, c.peak_memory()))
}

/// Runs each of `cases` under a cap of 4 MiB and under one that nothing
/// reaches: the same rows.
fn fit(cases: &[(&str, String)]) {
    let (_d, small) = db_with_cap(4 << 20);
    let (_d, large) = db_with_cap(256 << 20);
    rows(&small, GRAPH);
    rows(&large, GRAPH);
    let none = Params::new();
    let mut refused = Vec::new();
    for (name, text) in cases {
        let (want, _) = outcome(&large, text, &none).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!want.is_empty(), "{name}");
        match outcome(&small, text, &none) {
            Ok((got, _)) => assert_eq!(got, want, "{name}"),
            Err(e) => refused.push(format!("{name}: {e}")),
        }
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// A `LIMIT` ends what is below it with its last row.
#[test]
fn what_a_limit_stops_holds_no_memory() {
    fit(&[
        (
            "a chain of limits",
            format!(
                "{} RETURN i",
                parts(" ", |_| format!("{PATHS} i LIMIT 1 NEXT"))
            ),
        ),
        (
            "limits below blocking operators",
            format!(
                "{} RETURN i",
                parts(" ", |_| format!(
                    "{PATHS} i LIMIT 1 NEXT RETURN SUM(i) AS i NEXT"
                ))
            ),
        ),
        (
            "limits in calls",
            format!(
                "{} RETURN s0",
                parts(" ", |k| format!("CALL () {{ {PATHS} s{k} LIMIT 1 }}"))
            ),
        ),
        (
            "limits in optional calls",
            format!(
                "{} RETURN s0",
                parts(" ", |k| format!(
                    "OPTIONAL CALL () {{ {PATHS} s{k} LIMIT 1 }}"
                ))
            ),
        ),
    ]);
}

/// A subquery ends with its value, also one that its first row answers.
#[test]
fn a_subquery_that_was_evaluated_holds_no_memory() {
    let exists = |q: &str| {
        let all = parts(" AND ", |_| format!("EXISTS {{ {q} }}"));
        format!("MATCH (x:A) WHERE {all} RETURN x.i")
    };
    fit(&[
        ("EXISTS over any paths", exists(&format!("{PATHS} i"))),
        (
            "EXISTS over trails",
            exists("MATCH TRAIL (a)-[]->{1,3}(b) RETURN a"),
        ),
        (
            "EXISTS over a distinct",
            exists("FOR y IN [1, 2, 3] RETURN DISTINCT y"),
        ),
        (
            "EXISTS over a set operator",
            exists(&format!("{PATHS} i INTERSECT ALL {PATHS} i")),
        ),
        (
            "value queries with a limit",
            format!(
                "MATCH (x:A) RETURN {}",
                parts(", ", |k| format!("VALUE {{ {PATHS} i LIMIT 1 }} AS c{k}"))
            ),
        ),
        (
            "value queries with a distinct",
            format!(
                "MATCH (x:A) RETURN {}",
                parts(", ", |k| format!(
                    "VALUE {{ FOR y IN [x.i, x.i] RETURN DISTINCT y }} AS c{k}"
                ))
            ),
        ),
    ]);
}

/// A `DISTINCT` read to its end, and the blocking operators with their last
/// row, give their memory back.
#[test]
fn an_operator_after_its_last_row_holds_no_memory() {
    let calls = |f: &dyn Fn(usize) -> String| {
        format!(
            "{} RETURN s0",
            parts(" ", |k| format!("CALL () {{ {} }}", f(k)))
        )
    };
    fit(&[
        (
            "distinct below blocking operators",
            format!(
                "RETURN 1 AS x NEXT {} RETURN x",
                parts(" ", |_| {
                    "FOR y IN [1, 2] RETURN DISTINCT y AS x NEXT RETURN SUM(x) AS x NEXT".into()
                })
            ),
        ),
        (
            "aggregates",
            calls(&|k| format!("FOR x IN [1, 2] RETURN SUM(x) AS s{k}")),
        ),
        (
            "aggregates over paths",
            calls(&|k| format!("MATCH ANY (a)-[]->{{1,3}}(b) RETURN SUM(a.i) AS s{k}")),
        ),
        (
            "aggregates over tables",
            calls(&|k| {
                format!("FOR r IN TABLE {{ FOR y IN [1, 2] RETURN y }} RETURN SUM(r.y) AS s{k}")
            }),
        ),
        (
            "top",
            calls(&|k| format!("FOR x IN [2, 1] RETURN x AS s{k} ORDER BY x LIMIT 1")),
        ),
        (
            "sorts",
            calls(&|k| format!("FOR x IN [2] RETURN x AS s{k} ORDER BY x")),
        ),
    ]);
}

/// The input that the operands of a composite query share ends with the
/// composite query, also when a `LIMIT` stops it.
#[test]
fn the_shared_input_of_a_stopped_set_operator_holds_no_memory() {
    fit(&[(
        "shared inputs",
        parts(" UNION ALL ", |_| {
            "{ FOR z IN [1, 2, 3] RETURN z NEXT RETURN z AS i UNION ALL RETURN z AS i \
             NEXT RETURN i LIMIT 1 }"
                .into()
        }),
    )]);
}

/// What the element cache holds goes to an operator that needs it.
#[test]
fn the_element_cache_refuses_no_operator() {
    let (_d, e) = db_with_cap(4 << 20);
    rows(&e, GRAPH);
    // The most of these operators, all running at once, that fit.
    let most = |input: &str| {
        (1..60)
            .take_while(|k| {
                let chain = "RETURN DISTINCT x + 1 AS x NEXT ".repeat(*k);
                let text = format!("{input} AS x NEXT {chain} RETURN x");
                outcome(&e, &text, &Params::new()).is_ok()
            })
            .count()
    };
    assert_eq!(
        most("MATCH (n:A) RETURN n.i"),
        most("FOR x IN [1, 2] RETURN x")
    );
}

/// A collected list that several slots of a spilled row share is written and
/// read back once (rmp #659): 10 080 zoned date-times, whose list needs less
/// than half the cap.
#[test]
fn a_collected_list_is_read_back_once() {
    let mut graph = "INSERT (n:N), (n)-[:S]->(n), (n)-[:R]->(n)".to_string();
    for z in [
        "2024-01-31T12:00:00+01:00[Europe/Berlin]",
        "2024-01-31T12:00:00+01:00",
        "1969-12-31T23:59:59.5-01:30",
        "1969-12-31T23:59:59.5-01:30",
        "2024-01-31T11:00:00Z",
        "2024-01-31T11:00:00+00:00[Europe/Lisbon]",
    ] {
        graph += &format!(", (n)-[:S {{z: ZONED_DATETIME('{z}')}}]->(n)");
    }
    let (_d, small) = db_with_cap(4 << 20);
    let (_d, large) = db_with_cap(256 << 20);
    rows(&small, &graph);
    rows(&large, &graph);
    for tail in [
        "",
        "ORDER BY c",
        "ORDER BY c LIMIT 1",
        "NEXT RETURN c ORDER BY c",
        "NEXT RETURN DISTINCT c",
    ] {
        let text = format!(
            "MATCH -[]-> OPTIONAL MATCH ()<-[]-(), ()-[]-()-[e]->()<-[]-() \
             RETURN COLLECT_LIST(e.z) AS c {tail}"
        );
        let (want, _) = outcome(&large, &text, &Params::new()).unwrap();
        assert!(matches!(&want[0][0], Value::List(l) if l.len() == 10_080));
        match outcome(&small, &text, &Params::new()) {
            Ok((got, _)) => assert!(got == want, "{tail}"),
            Err(e) => panic!("{tail}: {e}"),
        }
    }
}

/// The definitions of a body end with each of its runs (rmp #661): 60 bodies,
/// each with a value of 150 KiB, need the memory of one.
#[test]
fn the_definitions_of_an_ended_body_hold_no_memory() {
    let mut p = Params::new();
    p.insert("s".into(), Value::String("a".repeat(150 << 10).into()));
    let next =
        |f: &dyn Fn(usize) -> String| format!("RETURN 0 AS t NEXT {} RETURN t", parts(" ", f));
    let cases = [
        (
            "bodies below blocking sums",
            next(&|_| {
                "CALL (t) { VALUE v = $s || 'x' RETURN CHAR_LENGTH(v) + t AS u } \
                 RETURN SUM(u) AS t NEXT"
                    .into()
            }),
        ),
        (
            "bodies stopped by a limit inside",
            next(&|_| {
                "CALL (t) { VALUE v = $s || 'x' FOR y IN [1, 2] \
                 RETURN CHAR_LENGTH(v) + t + y AS u LIMIT 1 } RETURN SUM(u) AS t NEXT"
                    .into()
            }),
        ),
        (
            "bodies stopped by a limit above",
            next(&|_| {
                "CALL (t) { VALUE v = $s || 'x' FOR y IN [1, 2] \
                 RETURN CHAR_LENGTH(v) + t + y AS u } RETURN u AS t LIMIT 1 NEXT"
                    .into()
            }),
        ),
        (
            "nested bodies",
            next(&|_| {
                "CALL (t) { VALUE v = $s || 'x' CALL (t) { VALUE w = v || 'y' \
                 RETURN CHAR_LENGTH(w) + t AS u } RETURN u } RETURN SUM(u) AS t NEXT"
                    .into()
            }),
        ),
        (
            "operands",
            next(&|_| {
                "CALL (t) { { VALUE v = $s || 'x' RETURN CHAR_LENGTH(v) + t AS u } UNION ALL \
                 { VALUE v = $s || 'y' RETURN CHAR_LENGTH(v) AS u } } RETURN SUM(u) AS t NEXT"
                    .into()
            }),
        ),
        (
            "value queries",
            next(&|_| {
                "RETURN t + VALUE { VALUE v = $s || 'x' RETURN CHAR_LENGTH(v) } AS t NEXT".into()
            }),
        ),
        (
            "EXISTS",
            format!(
                "FOR x IN [1, 2] FILTER {} RETURN x",
                parts(" AND ", |_| {
                    "EXISTS { VALUE v = $s || 'x' FOR y IN [1, 2] FILTER CHAR_LENGTH(v) > x \
                     RETURN y }"
                        .into()
                })
            ),
        ),
    ];
    let (_d, small) = db_with_cap(4 << 20);
    let (_d, large) = db_with_cap(256 << 20);
    let mut refused = Vec::new();
    for (name, text) in &cases {
        let (want, _) = outcome(&large, text, &p).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!want.is_empty(), "{name}");
        match outcome(&small, text, &p) {
            Ok((got, _)) => assert_eq!(got, want, "{name}"),
            Err(e) => refused.push(format!("{name}: {e}")),
        }
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// `n` sorts of [`SORTED`] integers, one inside another, and their first
/// `2 * SORTED` rows, the values of the last two sorts.
fn sorts(n: usize) -> String {
    let calls: Vec<String> = (0..n)
        .map(|k| format!("CALL () {{ FOR x IN $l RETURN x AS s{k} ORDER BY x }}"))
        .collect();
    let limit = 2 * SORTED;
    format!(
        "{} RETURN s0, s{}, s{} LIMIT {limit}",
        calls.join(" "),
        n - 2,
        n - 1
    )
}

const SORTED: usize = 20_000;

/// `$l`: the integers below [`SORTED`], out of order.
fn integers() -> Params {
    let list: Vec<Value> = (0..SORTED as i64)
        .map(|i| Value::Int(i * 7_919 % SORTED as i64))
        .collect();
    let mut p = Params::new();
    p.insert("l".into(), Value::List(list.into()));
    p
}

/// Sorts that grew to their quota write their rows out while memory is short
/// (rmp #662): each keeps the minimum workspace, and the later ones have room.
/// Their rows come in order, also where a sort runs again. While memory is not
/// short, they write nothing.
#[test]
fn grown_sorts_leave_room_for_later_operators() {
    let p = integers();
    let want: Vec<Vec<Value>> = (0..2 * SORTED as i64)
        .map(|i| vec![0, i / SORTED as i64, i % SORTED as i64])
        .map(|r| r.into_iter().map(Value::Int).collect())
        .collect();
    for (cap, n) in [(4, 15), (16, 24), (256, 12)] {
        let (_d, e) = db_with_cap(cap << 20);
        spy::RUNS.with(|c| c.set(0));
        match outcome(&e, &sorts(n), &p) {
            Ok((got, _)) => assert!(got == want, "{n} sorts under {cap} MiB: other rows"),
            Err(err) => panic!("{n} sorts under {cap} MiB: {err}"),
        }
        let runs = spy::RUNS.with(std::cell::Cell::get);
        assert_eq!(
            runs == 0,
            cap == 256,
            "{n} sorts under {cap} MiB: {runs} runs"
        );
    }
}

/// The other operators that return the rows of a sort give the same rows while
/// memory is short (rmp #662).
#[test]
fn the_sorted_modes_give_the_same_rows_when_memory_is_short() {
    let p = integers();
    let (_d, small) = db_with_cap(16 << 20);
    let (_d, large) = db_with_cap(256 << 20);
    let before: Vec<String> = (0..10)
        .map(|k| format!("CALL () {{ FOR x IN $l RETURN x AS s{k} ORDER BY x }}"))
        .collect();
    for body in [
        "FOR x IN $l RETURN DISTINCT x AS v",
        "FOR x IN $l RETURN x AS v, COUNT(*) AS n GROUP BY x",
        "FOR x IN $l RETURN x AS v ORDER BY x DESC LIMIT 15000",
        "FOR x IN $l RETURN x AS v INTERSECT ALL FOR x IN $l RETURN x AS v",
    ] {
        let text = format!(
            "{} CALL () {{ {body} }} RETURN s0, s9, v LIMIT 30000",
            before.join(" ")
        );
        let run = |e: &Engine| {
            spy::RUNS.with(|c| c.set(0));
            let (r, _) = outcome(e, &text, &p).unwrap_or_else(|err| panic!("{body}: {err}"));
            (r, spy::RUNS.with(std::cell::Cell::get))
        };
        let ((want, none), (got, runs)) = (run(&large), run(&small));
        assert_eq!((none, want.len()), (0, 30_000), "{body}");
        assert!(runs > 0, "{body}: nothing was written out");
        assert!(got == want, "{body}: other rows");
    }
}
