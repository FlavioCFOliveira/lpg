//! Tests of `OFFSET` and `LIMIT` (rmp #164; GQ12, GQ13; TS-20 Limit,
//! Top): the `Limit` operator's window and early termination, the bounded
//! heap of `Top` and its spill path, parameters, refusals, and pages over
//! writes.
//!
//! The oracle of every differential test is the same statement without
//! its page, whose rows are sliced `[o, o + l)`: equal row-codec encodings
//! (float bits, every value variant) in the same order.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::ops::spy;
use super::tests::support::session;
use super::{BATCH, Params, collect, explain, profile, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::query::plan::Description;
use crate::storage::engine::Engine;
use crate::storage::spill::TMP;
use crate::test_support::r#gen::values::random_value;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::{CAP, db_with_cap};
use crate::types::tests::{codec_edge_values, every_type};
use crate::types::{Value, record};

/// An operator quota no test input reaches: the heap never spills.
const INF: u64 = 1 << 40;

/// Creates one `S` node per row, with its non-null properties `v`, `w`.
fn insert(e: &Engine, rows: &[(Value, Value)]) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let l = e.token(TokenKind::Label, "S").unwrap();
    let kv = e.token(TokenKind::PropertyKey, "v").unwrap();
    let kw = e.token(TokenKind::PropertyKey, "w").unwrap();
    for (v, w) in rows {
        let mut props: Vec<(u64, Value)> = [(kv, v), (kw, w)]
            .into_iter()
            .filter(|(_, x)| !x.is_null())
            .map(|(k, x)| (k, x.clone()))
            .collect();
        props.sort_by_key(|(k, _)| *k);
        tx.create_node(&g, &[l], &props).unwrap();
    }
    tx.commit().unwrap();
}

/// Every value type, the codec's edge values, seeded random values with
/// frequent ties on `w`, and NULLs.
fn rows(rng: &mut ChaCha8Rng, n: usize) -> Vec<(Value, Value)> {
    let fixed: Vec<Value> = every_type()
        .into_iter()
        .chain(codec_edge_values())
        .collect();
    (0..n)
        .map(|i| {
            let v = if i < fixed.len() {
                fixed[i].clone()
            } else if rng.random_range(0..10) == 0 {
                Value::Null
            } else {
                random_value(rng, 0)
            };
            let w = if rng.random_range(0..8) == 0 {
                Value::Null
            } else {
                Value::Int(rng.random_range(0..12))
            };
            (v, w)
        })
        .collect()
}

fn encoded(rows: &[Vec<Value>]) -> Vec<Vec<u8>> {
    rows.iter()
        .map(|r| {
            let mut b = Vec::new();
            record::encode_row(r, &mut b).unwrap();
            b
        })
        .collect()
}

/// Sets the operator quota and clears the `Top` counters.
fn install(e: &Engine, quota: u64) {
    *e.core().spill_quota_override.lock().unwrap() = Some(quota);
    spy::TOP_ROWS.with(|c| c.set(0));
    spy::TOP_SPILLS.with(|c| c.set(0));
}

/// Runs `text` with `params` in a transaction of its own; the database's
/// `tmp/` must be empty afterwards.
fn try_rows(e: &Engine, text: &str, params: &Params) -> Result<Vec<Vec<Value>>, Error> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = run(text, &mut tx, &session(), params).and_then(|mut c| collect(&mut c, &mut tx));
    if r.is_ok() {
        tx.commit().unwrap();
    }
    let core = e.core();
    let tmp = core.storage.list(&core.location.join(TMP)).unwrap();
    assert!(tmp.is_empty(), "{text}: spill files left");
    r
}

fn rows_of(e: &Engine, text: &str, params: &Params) -> Vec<Vec<Value>> {
    try_rows(e, text, params).unwrap_or_else(|err| panic!("{text}: {err}"))
}

/// `[o, o + l)` of `all`, or the rows from `o` without a limit.
fn slice(all: &[Vec<Value>], o: u64, l: Option<u64>) -> &[Vec<Value>] {
    let n = all.len() as u64;
    let start = o.min(n);
    let end = l.map_or(n, |l| start.saturating_add(l).min(n));
    &all[start as usize..end as usize]
}

/// The page of `text` written as literals and as parameters.
fn paged(text: &str, o: Option<u64>, l: Option<u64>) -> [(String, Params); 2] {
    let mut lit = text.to_string();
    let mut par = text.to_string();
    let mut params = Params::new();
    if let Some(o) = o {
        lit.push_str(&format!(" OFFSET {o}"));
        par.push_str(" OFFSET $o");
        params.insert("o".into(), Value::Int(o as i64));
    }
    if let Some(l) = l {
        lit.push_str(&format!(" LIMIT {l}"));
        par.push_str(" LIMIT $l");
        params.insert("l".into(), Value::Int(l as i64));
    }
    [(lit, Params::new()), (par, params)]
}

/// The first plan node named `name`, depth first.
fn find<'a>(d: &'a Description, name: &str) -> Option<&'a Description> {
    if d.name == name {
        return Some(d);
    }
    d.children.iter().find_map(|c| find(c, name))
}

const ORDERS: [&str; 5] = [
    "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v",
    "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v DESC",
    "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY w ASC, v DESC",
    // Ties on w keep the input order (the node identifiers show it).
    "MATCH (n:S) RETURN n AS n, n.w AS w ORDER BY w",
    "MATCH (n:S) RETURN n AS n, n.w AS w ORDER BY w DESC",
];

lpg_test! {
    /// rmp #164, AC 1: `ORDER BY … OFFSET o LIMIT l` equals the full sorted
    /// result sliced `[o, o+l)`, bit for bit, with ties, NULLs, every value
    /// type, l = 0, o at and beyond the end, a limit past the end, and the
    /// page written as literals or as parameters; through the bounded heap
    /// (no spill, at most o+l rows held) and through the spill path a small
    /// quota forces for a large o+l (the external sorter, no file left).
    fn order_by_offset_limit_equals_the_sorted_slice(ctx) {
        let (_d, e) = db_with_cap(CAP);
        let mut rng = ctx.stream("rows");
        let n = 2_000u64;
        insert(&e, &rows(&mut rng, n as usize));
        let mut pages: Vec<(Option<u64>, Option<u64>)> = vec![
            (None, Some(0)),
            (Some(0), Some(1)),
            (None, Some(10)),
            (Some(5), Some(20)),
            (Some(n - 3), Some(10)),
            (Some(n), Some(5)),
            (Some(n + 7), Some(5)),
            (None, Some(n + 100)),
            (Some(17), None),
            (Some(n + 1), None),
        ];
        for _ in 0..4 {
            pages.push((
                Some(rng.random_range(0..n + 10)),
                Some(rng.random_range(0..n / 2)),
            ));
        }
        for order in ORDERS {
            install(&e, INF);
            let all = rows_of(&e, order, &Params::new());
            assert_eq!(all.len() as u64, n);
            for &(o, l) in &pages {
                let want = encoded(slice(&all, o.unwrap_or(0), l));
                for (text, params) in paged(order, o, l) {
                    install(&e, INF);
                    let got = rows_of(&e, &text, &params);
                    assert_eq!(encoded(&got), want, "{text} {params:?}");
                    let held = spy::TOP_ROWS.with(std::cell::Cell::get);
                    let k = o.unwrap_or(0).saturating_add(l.unwrap_or(0));
                    if l.is_some() {
                        assert!(held <= k.min(n), "{text}: {held} rows held, k = {k}");
                    }
                    assert_eq!(spy::TOP_SPILLS.with(std::cell::Cell::get), 0, "{text}");
                }
            }
            // A quota of 64 KiB holds a few hundred rows: a page of 1 500
            // rows moves to the external sorter and stays exact.
            for (o, l) in [(Some(300), Some(1_200)), (None, Some(n)), (Some(n - 1), Some(1))] {
                let want = encoded(slice(&all, o.unwrap_or(0), l));
                for (text, params) in paged(order, o, l) {
                    install(&e, 64 << 10);
                    let got = rows_of(&e, &text, &params);
                    assert_eq!(encoded(&got), want, "{text} {params:?} (spilled)");
                    assert_eq!(spy::TOP_SPILLS.with(std::cell::Cell::get), 1, "{text}");
                }
            }
        }
    }
}

lpg_test! {
    /// rmp #164, AC 1: a page without `ORDER BY` is the unpaged result's
    /// `[o, o+l)`, in its order; also in the middle of a statement (an
    /// `ORDER BY … LIMIT` statement before another `MATCH`).
    fn offset_and_limit_without_order_by_slice_the_input(ctx) {
        let (_d, e) = db_with_cap(CAP);
        let mut rng = ctx.stream("rows");
        let n = 3_000u64;
        insert(&e, &rows(&mut rng, n as usize));
        install(&e, INF);
        let text = "MATCH (n:S) RETURN n AS n, n.w AS w";
        let all = rows_of(&e, text, &Params::new());
        for (o, l) in [
            (None, Some(0)),
            (None, Some(5)),
            (Some(3), Some(4)),
            (Some(1_020), Some(10)),
            (Some(2_999), Some(10)),
            (Some(n + 1), Some(1)),
            (Some(1_500), None),
            (None, Some(n)),
        ] {
            let want = encoded(slice(&all, o.unwrap_or(0), l));
            for (t, params) in paged(text, o, l) {
                assert_eq!(encoded(&rows_of(&e, &t, &params)), want, "{t}");
            }
        }
        // Mid-statement: the first two S by w, then each with the three O.
        rows_of(&e, "INSERT (:O {k: 1}), (:O {k: 2}), (:O {k: 3})", &Params::new());
        let got = rows_of(
            &e,
            "MATCH (n:S) ORDER BY n LIMIT 2 MATCH (m:O) RETURN n AS n, m.k AS k",
            &Params::new(),
        );
        assert_eq!(got.len(), 6);
        let first_two: Vec<&Value> = all.iter().take(2).map(|r| &r[0]).collect();
        for r in &got {
            assert!(first_two.contains(&&r[0]), "{r:?}");
        }
    }
}

lpg_test! {
    /// rmp #164, AC 2: PROFILE shows that `Top` reads its input once (its
    /// input operator produced every row, one run) and keeps at most o+l
    /// rows, and that a plain `LIMIT` stops pulling its input: the scan
    /// produced at most one batch of rows and read entries for at most one
    /// batch, against the whole label without the limit.
    fn profile_shows_top_reads_once_and_limit_stops_early(ctx) {
        let (_d, e) = db_with_cap(CAP);
        let mut rng = ctx.stream("rows");
        let n = 5_000u64;
        insert(&e, &rows(&mut rng, n as usize));
        install(&e, INF);
        let profiled = |text: &str| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
            let r = collect(&mut c, &mut tx).unwrap();
            let d = c.profile().unwrap();
            let scanned = c.scan_rows();
            drop(c);
            tx.commit().unwrap();
            (r, d, scanned)
        };
        let (r, d, scanned) =
            profiled("MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY w DESC, v OFFSET 7 LIMIT 13");
        assert_eq!(r.len(), 13);
        assert_eq!(scanned, n, "the input is read once");
        let top = find(&d, "Top").expect("a Top");
        assert!(find(&d, "Sort").is_none(), "no full sort");
        assert_eq!(top.profile.unwrap().rows, 13);
        let input = top.children[0].profile.unwrap();
        assert_eq!(input.rows, n, "the input produced every row once");
        assert_eq!(input.batches, n.div_ceil(BATCH as u64));
        assert!(spy::TOP_ROWS.with(std::cell::Cell::get) <= 20, "at most o + l rows held");
        assert!(top.details.contains("OFFSET 7 LIMIT 13"), "{}", top.details);

        let (_, full, full_scanned) = profiled("MATCH (n:S) RETURN n.v AS v");
        assert_eq!(full_scanned, n);
        let entries = |d: &Description| {
            let mut sum = 0;
            let mut stack = vec![d];
            while let Some(x) = stack.pop() {
                sum += x.profile.unwrap().entries_read;
                stack.extend(x.children.iter());
            }
            sum
        };
        let (r, d, scanned) = profiled("MATCH (n:S) RETURN n.v AS v LIMIT 5");
        assert_eq!(r.len(), 5);
        let limit = find(&d, "Limit").expect("a Limit");
        assert_eq!(limit.profile.unwrap().rows, 5);
        assert!(scanned <= BATCH as u64, "{scanned} rows scanned for LIMIT 5");
        assert!(
            entries(&d) * 4 < entries(&full),
            "entries read {} with LIMIT 5, {} without",
            entries(&d),
            entries(&full)
        );
        let (r, _, scanned) = profiled("MATCH (n:S) RETURN n.v AS v LIMIT 0");
        assert!(r.is_empty());
        assert_eq!(scanned, 0, "LIMIT 0 pulls nothing");
    }
}

/// rmp #164: EXPLAIN names the page operators (Neo4j's names): `Top` for
/// a sort followed by `LIMIT`, `Skip` for an `OFFSET` alone, `Limit`, and
/// `ExhaustiveLimit` over a write.
#[test]
fn explain_names_the_page_operators() {
    let (_d, e) = db_with_cap(CAP);
    let names = |text: &str| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
        let mut out = Vec::new();
        let mut stack = vec![&d];
        while let Some(x) = stack.pop() {
            out.push(x.name.clone());
            stack.extend(x.children.iter());
        }
        out
    };
    let has = |text: &str, name: &str| names(text).iter().any(|n| n == name);
    assert!(has("MATCH (n) RETURN n ORDER BY n LIMIT 3", "Top"));
    assert!(!has("MATCH (n) RETURN n ORDER BY n LIMIT 3", "Sort"));
    assert!(has("MATCH (n) RETURN n ORDER BY n OFFSET 3", "Sort"));
    assert!(has("MATCH (n) RETURN n ORDER BY n OFFSET 3", "Skip"));
    assert!(has("MATCH (n) RETURN n LIMIT 3", "Limit"));
    assert!(has("INSERT (n:W) RETURN n LIMIT 0", "ExhaustiveLimit"));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let d = explain(
        "MATCH (n) RETURN n LIMIT 3",
        &mut tx,
        &session(),
        &Params::new(),
    )
    .unwrap();
    assert_eq!(find(&d, "Limit").unwrap().details, "LIMIT 3");
}

/// rmp #164 and #593: a negative value of `OFFSET` or `LIMIT` fails with
/// 22G02 when the statement runs, and one that is no INT64 with 22G03; a
/// missing parameter is 42002.
#[test]
fn a_page_value_that_is_not_a_non_negative_integer_fails() {
    let (_d, e) = db_with_cap(CAP);
    insert(&e, &[(Value::Int(1), Value::Int(1))]);
    for text in [
        "MATCH (n:S) RETURN n LIMIT $p",
        "MATCH (n:S) RETURN n ORDER BY n LIMIT $p",
        "MATCH (n:S) RETURN n ORDER BY n OFFSET $p LIMIT 1",
        "MATCH (n:S) RETURN n OFFSET $p",
    ] {
        for v in [
            Value::Int(-1),
            Value::Int(i64::MIN),
            Value::Null,
            Value::Float(1.0),
            Value::string("1"),
        ] {
            let params = Params::from([("p".to_string(), v.clone())]);
            let err = try_rows(&e, text, &params).expect_err(text);
            let code = if matches!(v, Value::Int(_)) {
                "22G02"
            } else {
                "22G03"
            };
            assert_eq!(err.code(), code, "{text} {v:?}: {err}");
        }
        let err = try_rows(&e, text, &Params::new()).expect_err(text);
        assert_eq!(err.code(), "42002", "{text}: {err}");
    }
}

/// rmp #164: a page over a write reads its input to the end, so `LIMIT`
/// never cuts a write (Neo4j's `ExhaustiveLimit`).
#[test]
fn a_limit_over_a_write_lets_every_write_happen() {
    let (_d, e) = db_with_cap(CAP);
    install(&e, INF);
    assert!(rows_of(&e, "INSERT (n:W {k: 1}) RETURN n LIMIT 0", &Params::new()).is_empty());
    let got = rows_of(
        &e,
        "MATCH (n:W) INSERT (:X), (:X), (:X) RETURN n ORDER BY n LIMIT 0",
        &Params::new(),
    );
    assert!(got.is_empty());
    let count =
        |label: &str| rows_of(&e, &format!("MATCH (n:{label}) RETURN n"), &Params::new()).len();
    assert_eq!(count("W"), 1);
    assert_eq!(count("X"), 3);
}
