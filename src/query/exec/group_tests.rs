//! The hash table of an aggregation that takes no more groups (rmp #674), and
//! its switch to the sorted mode, against the table that holds them all.
//!
//! As in [`super::spill_ops_tests`], the oracle is the execution in memory and
//! the rows are compared bit for bit, in their order.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::ops::spy;
use super::spill_ops_tests::support_spill::*;
use super::tests::support::session;
use super::{Params, collect, profile};
use crate::gqlstatus::codes;
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::Value;
use crate::types::duration::tests::dur;

/// Runs `text` in `m`, its tables full from input row `full` on. Returns the
/// rows, or the code of the error, the counters, and the rows that went to a
/// spool.
fn run_full(
    e: &Engine,
    text: &str,
    m: Mode,
    full: Option<u64>,
) -> (Result<Vec<Vec<u8>>, &'static str>, Spied, u64) {
    spy::FULL_AT_ROW.with(|c| c.set(full));
    spy::SPOOLED.with(|c| c.set(0));
    let (r, s) = try_run_in(e, text, m);
    spy::FULL_AT_ROW.with(|c| c.set(None));
    let r = r.map(|r| encoded(&r)).map_err(|e| e.status().code());
    (r, s, spy::SPOOLED.with(std::cell::Cell::get))
}

fn rows(rng: &mut ChaCha8Rng, n: usize, groups: i64) -> Vec<Vec<(&'static str, Value)>> {
    let floats = [1e16, 1.0, -1e16, 0.1, 3.0, -0.0, 1e-300, 2.5e15, -7.25];
    (0..n)
        .map(|i| {
            let g = match rng.random_range(0..12) {
                0 => Value::Null,
                1 => Value::Bool(rng.random_range(0..2) == 0),
                // Equal to an integer, with the key of it.
                2 => Value::Float(rng.random_range(0..groups) as f64),
                3 => Value::string(&format!("s{}", rng.random_range(0..groups))),
                _ => Value::Int(rng.random_range(0..groups)),
            };
            let m = match rng.random_range(0..6) {
                0 => Value::Null,
                1 => Value::string(&"z".repeat(rng.random_range(0..300))),
                _ => Value::Int(rng.random_range(0..9)),
            };
            vec![
                ("g", g),
                ("h", Value::Bool(rng.random_range(0..2) == 0)),
                ("x", Value::Float(floats[rng.random_range(0..floats.len())])),
                (
                    "i",
                    Value::Int([i64::MAX - 3, 7, -3, i64::MIN + 5][rng.random_range(0..4)]),
                ),
                ("d", dur(rng.random_range(-50..50), 0, 0, 0)),
                ("m", m),
                ("u", Value::Int(i as i64)),
            ]
        })
        .collect()
}

/// The functions of the generated statements.
const FUNCTIONS: [&str; 24] = [
    "count(*)",
    "count(n.m)",
    "count(DISTINCT n.m)",
    "sum(n.x)",
    "sum(DISTINCT n.x)",
    "sum(n.i)",
    "sum(DISTINCT n.i)",
    "sum(n.d)",
    "avg(n.x)",
    "avg(DISTINCT n.i)",
    "avg(n.d)",
    "stddev_samp(n.x)",
    "stddev_pop(DISTINCT n.x)",
    "min(n.m)",
    "max(n.m)",
    "min(DISTINCT n.m)",
    "max(n.x)",
    "collect_list(n.m)",
    "collect_list(DISTINCT n.x)",
    "percentile_cont(n.x, 0.3)",
    "percentile_disc(n.x, 0.6)",
    "percentile_disc(DISTINCT n.x, 0.5)",
    "count(*) * 3 + sum(n.u)",
    "sum(n.u) / count(*)",
];

/// A grouping of a random number of keys and functions.
fn grouping(rng: &mut ChaCha8Rng) -> String {
    let keys = ["n.g", "n.h", "n", "n.m"];
    let keys: Vec<&str> = keys
        .into_iter()
        .filter(|_| rng.random_range(0..2) == 0)
        .collect();
    let mut items: Vec<String> = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        items.push(format!("{k} AS k{i}"));
    }
    for i in 0..rng.random_range(1..6) {
        items.push(format!(
            "{} AS f{i}",
            FUNCTIONS[rng.random_range(0..FUNCTIONS.len())]
        ));
    }
    format!("MATCH (n:G) RETURN {}", items.join(", "))
}

lpg_test! {
    /// rmp #674, AC: generated groupings return the same rows bit for bit, or
    /// the same error, in memory, with the switch at each row, with the table
    /// full from each row on, with the switch after that, and at small quotas.
    fn a_full_table_gives_the_groups_of_one_in_memory(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let n = 40u64;
        insert(&e, "G", &rows(&mut rng, n as usize, 9));
        let mut spooled = 0;
        for _ in 0..25 {
            let text = grouping(&mut rng);
            let (want, s, _) = run_full(&e, &text, MEMORY, None);
            assert_eq!((s.sorted_modes, s.runs), (0, 0), "{text}");
            for row in 1..=n {
                let (got, s, _) = run_full(&e, &text, at(row), None);
                assert_eq!(got, want, "{text}: the switch at row {row}");
                assert!(s.sorted_modes > 0 || want.is_err());
                let (got, _, rows) = run_full(&e, &text, MEMORY, Some(row));
                assert_eq!(got, want, "{text}: full at row {row}");
                spooled += rows;
                let later = at(rng.random_range(row..=n));
                let (got, _, _) = run_full(&e, &text, later, Some(row));
                assert_eq!(got, want, "{text}: full at row {row}, {later:?}");
            }
            for q in [0, 1 << 10, 8 << 10] {
                let (got, _, _) = run_full(&e, &text, quota(q), None);
                assert_eq!(got, want, "{text}: a quota of {q}");
            }
        }
        assert!(spooled > 1_000, "{spooled} rows went to a spool");
    }
}

/// The most bytes that the aggregation of `text` reserved with `m`.
fn peak(e: &Engine, text: &str, m: Mode) -> u64 {
    install(e, m);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    fn find(d: &crate::query::plan::Description) -> Option<u64> {
        if d.name == "EagerAggregation" {
            return d.profile.map(|p| p.peak_memory);
        }
        d.children.iter().find_map(find)
    }
    let h = find(&c.profile().unwrap()).expect("an aggregation");
    spied();
    h
}

lpg_test! {
    /// rmp #674: a table that the quota refuses groups keeps those it has:
    /// their rows are not written, and the reservations stay in the quota.
    fn a_table_past_its_quota_keeps_its_groups(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let n = 30_000usize;
        // The first groups come back all the time.
        let mut all = rows(&mut rng, n, 20_000);
        for (i, r) in all.iter_mut().enumerate() {
            let g = if i % 2 == 0 { rng.random_range(0..5_000) } else { i as i64 };
            r[0].1 = Value::Int(g);
        }
        insert(&e, "G", &all);
        // Only the first one's groups never grow: in the others, the first growth
        // refused may be that of a group, which ends the table.
        for (text, fixed) in [
            ("MATCH (n:G) RETURN n.g AS g, count(*) AS c, sum(n.x) AS s, avg(n.x) AS a", true),
            ("MATCH (n:G) RETURN n.g AS g, count(DISTINCT n.m) AS c, max(n.m) AS m", false),
            (
                "MATCH (n:G) RETURN n.g AS g, collect_list(n.u) AS l, percentile_disc(n.x, 0.5) AS p",
                false,
            ),
        ] {
            let (want, ..) = run_full(&e, text, MEMORY, None);
            let mut kept = 0;
            for q in [600 << 10, 1 << 20, 3 << 19] {
                spy::FULL_TABLES.with(|c| c.set(0));
                let (got, s, spooled) = run_full(&e, text, quota(q), None);
                assert!(got == want, "{text}: a quota of {q}");
                if spy::FULL_TABLES.with(std::cell::Cell::get) > 0 {
                    assert!(s.sorted_modes > 0 && spooled > 0, "{text} {q}: {s:?}");
                    assert!(spooled < n as u64, "{spooled} rows");
                    kept += 1;
                }
                let most = peak(&e, text, quota(q));
                // The sorters may each read a record past their half.
                assert!(most <= q + (256 << 10), "{text}: {most} B of {q}");
            }
            assert!(kept > 0 || !fixed, "{text}: no table kept its groups");
        }
    }
}

/// An input that a function refuses fails with the same code when its row is
/// in the spool.
#[test]
fn a_row_of_the_spool_fails_as_in_the_table() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let mut all: Vec<Vec<(&str, Value)>> = (0..60)
        .map(|i| {
            vec![
                ("g", Value::Int(i % 20)),
                ("x", Value::Int(i)),
                ("p", Value::Float(0.5)),
            ]
        })
        .collect();
    all[57][1].1 = Value::string("not a number");
    all[58][2].1 = Value::Float(0.25);
    all[59][2].1 = Value::Float(7.0);
    insert(&e, "G", &all);
    for (text, code) in [
        ("MATCH (n:G) RETURN n.g AS g, sum(n.x) AS s", codes::C22G03),
        (
            "MATCH (n:G) WHERE n.g < 19 AND n.g <> 17 RETURN n.g AS g, percentile_disc(n.x, n.p) AS s",
            codes::C22000,
        ),
        (
            "MATCH (n:G) WHERE n.g = 19 RETURN n.g AS g, percentile_disc(n.x, n.p) AS s",
            codes::C22003,
        ),
    ] {
        for full in [None, Some(1), Some(10), Some(30)] {
            let (got, _, spooled) = run_full(&e, text, MEMORY, full);
            assert_eq!(got.unwrap_err(), code.code(), "{text}: full at {full:?}");
            assert!(
                full.is_none_or(|f| f > 3) || spooled > 0,
                "{text}: {full:?}"
            );
        }
    }
}
