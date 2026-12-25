//! Tests of the spilling operators: the external sort of `ORDER BY`
//! (rmp #89) and the sorted modes of aggregation and `DISTINCT` (rmp #90);
//! TS-20 Sort, Aggregation spill, Distinct spill.
//!
//! The oracle of every differential test is the in-memory execution: the
//! same statement over the same data with an unlimited operator quota,
//! which writes no spill file and never enters a sorted mode (checked).
//! The quota override and the switch hook ([`super::ops::spy`]) then force
//! the spill, and the rows must be the same bit for bit (compared as their
//! row-codec encodings, which keep float bits, record field order and
//! every value variant), in the same order.

use std::path::Path;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::ops::spy;
use super::tests::support::session;
use super::{Check, Params, collect, profile, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::obs::recording::RecordingSink;
use crate::query::aggregate::{Accumulator, AggKind};
use crate::query::expr::{Expr, Tok};
use crate::query::plan::{Node, Op};
use crate::storage::FsStorage;
use crate::storage::engine::Engine;
use crate::storage::fault::{Fault, FaultStorage, Kind};
use crate::storage::spill::TMP;
use crate::sync::Arc;
use crate::test_support::r#gen::values::random_value;
use crate::test_support::{OWNER, lpg_test};
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::duration::tests::dur;
use crate::types::tests::{codec_edge_values, every_type};
use crate::types::{Value, record};
use support_spill::*;

/// Helpers of the spill tests.
pub(super) mod support_spill {
    use super::*;

    /// An operator quota no test input reaches: the in-memory path.
    pub(in crate::query::exec) const INF: u64 = 1 << 40;

    /// How a statement runs: the operator quota and the input row before
    /// which aggregation and distinct switch to their sorted mode.
    #[derive(Debug, Clone, Copy)]
    pub(in crate::query::exec) struct Mode {
        pub(in crate::query::exec) quota: u64,
        pub(in crate::query::exec) at: Option<u64>,
    }

    /// The reference mode: everything in memory.
    pub(in crate::query::exec) const MEMORY: Mode = Mode {
        quota: INF,
        at: None,
    };

    /// Mode with quota `quota` and no forced switch.
    pub(in crate::query::exec) fn quota(quota: u64) -> Mode {
        Mode { quota, at: None }
    }

    /// The operator quota of the forced switches: half of the tests' cap
    /// ([`crate::tx::tests::CAP`], 32 MiB). It must hold the hash mode of
    /// the whole input, so that the switch comes at the forced row and not
    /// earlier from a refused growth ([`differential`] checks it; the
    /// in-memory runs of [`group_by_spilled_equals_in_memory`] reserved at
    /// most 9.2 MiB over 203 seeds), and it must leave room under the cap:
    /// with [`INF`] the sorters of the sorted mode grow until the cap
    /// refuses them, and the reservations that cannot spill, such as a
    /// cursor's read-ahead, then fail with 51N72 (rmp #90). The product's
    /// quota, min(64 MiB, cap / 16), never allows that.
    pub(in crate::query::exec) const FORCED_QUOTA: u64 = crate::tx::tests::CAP / 2;

    /// Mode with [`FORCED_QUOTA`] and the switch before row `at`.
    pub(in crate::query::exec) fn at(at: u64) -> Mode {
        Mode {
            quota: FORCED_QUOTA,
            at: Some(at),
        }
    }

    /// What the operators did during a run: sorted modes entered, of
    /// them those the switch hook forced, and runs written.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in crate::query::exec) struct Spied {
        pub(in crate::query::exec) sorted_modes: u64,
        pub(in crate::query::exec) forced: u64,
        pub(in crate::query::exec) runs: u64,
    }

    /// Installs `m` on `e` and clears the counters.
    pub(in crate::query::exec) fn install(e: &Engine, m: Mode) {
        *e.core().spill_quota_override.lock().unwrap() = Some(m.quota);
        spy::SPILL_AT_ROW.with(|c| c.set(m.at));
        spy::SORTED_MODES.with(|c| c.set(0));
        spy::FORCED.with(|c| c.set(0));
        spy::RUNS.with(|c| c.set(0));
    }

    /// The counters since [`install`]; removes the switch hook.
    pub(in crate::query::exec) fn spied() -> Spied {
        spy::SPILL_AT_ROW.with(|c| c.set(None));
        Spied {
            sorted_modes: spy::SORTED_MODES.with(std::cell::Cell::get),
            forced: spy::FORCED.with(std::cell::Cell::get),
            runs: spy::RUNS.with(std::cell::Cell::get),
        }
    }

    /// The names in the database's `tmp/`.
    pub(in crate::query::exec) fn tmp_names(e: &Engine) -> Vec<String> {
        let core = e.core();
        core.storage
            .list(&core.location.join(TMP))
            .unwrap()
            .into_iter()
            .map(|n| n.into_string().unwrap())
            .collect()
    }

    /// Runs `text` in `m` in a transaction of its own, committed on
    /// success, and returns its rows (or its error) and the counters. The
    /// database's `tmp/` must be empty afterwards.
    pub(in crate::query::exec) fn try_run_in(
        e: &Engine,
        text: &str,
        m: Mode,
    ) -> (Result<Vec<Vec<Value>>, Error>, Spied) {
        install(e, m);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let r = run(text, &mut tx, &session(), &Params::new())
            .and_then(|mut c| collect(&mut c, &mut tx));
        let s = spied();
        if r.is_ok() {
            tx.commit().unwrap();
        } else {
            drop(tx);
        }
        assert!(tmp_names(e).is_empty(), "{text} {m:?}: spill files left");
        (r, s)
    }

    /// The rows as row-codec encodings: equal encodings are the same
    /// values bit for bit.
    pub(in crate::query::exec) fn encoded(rows: &[Vec<Value>]) -> Vec<Vec<u8>> {
        rows.iter()
            .map(|r| {
                let mut b = Vec::new();
                record::encode_row(r, &mut b).unwrap();
                b
            })
            .collect()
    }

    /// Runs `text` in memory and in each of `modes`, and checks that the
    /// rows are the same bit for bit and in the same order. `sorted`: a
    /// mode with a forced switch or a zero quota must enter a sorted mode;
    /// `files`: a mode with a zero quota must write runs. Returns the
    /// reference rows.
    pub(in crate::query::exec) fn differential(
        e: &Engine,
        text: &str,
        modes: &[Mode],
        sorted: bool,
        files: bool,
    ) -> Vec<Vec<Value>> {
        let (want, s) = try_run_in(e, text, MEMORY);
        let want = want.unwrap_or_else(|err| panic!("{text}: {err}"));
        assert_eq!(
            s,
            Spied {
                sorted_modes: 0,
                forced: 0,
                runs: 0
            },
            "{text}: the reference runs in memory"
        );
        let want_bits = encoded(&want);
        for &m in modes {
            let (got, s) = try_run_in(e, text, m);
            let got = got.unwrap_or_else(|err| panic!("{text} {m:?}: {err}"));
            let got_bits = encoded(&got);
            assert_eq!(got_bits.len(), want_bits.len(), "{text} {m:?}: row count");
            for (i, (g, w)) in got_bits.iter().zip(&want_bits).enumerate() {
                assert!(
                    g == w,
                    "{text} {m:?}: row {i} differs: {:?} vs {:?}",
                    got[i],
                    want[i]
                );
            }
            if sorted && (m.at.is_some() || m.quota == 0) {
                assert!(s.sorted_modes > 0, "{text} {m:?}: no sorted mode");
            }
            if sorted && m.at.is_some() && m.quota > 0 {
                assert_eq!(
                    s.forced, s.sorted_modes,
                    "{text} {m:?}: a switch before the forced row"
                );
            }
            if files && m.quota == 0 {
                assert!(s.runs > 0, "{text} {m:?}: no run written");
            }
        }
        want
    }

    /// Creates one node of `label` per row, with the row's non-null
    /// properties.
    pub(in crate::query::exec) fn insert(e: &Engine, label: &str, rows: &[Vec<(&str, Value)>]) {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let l = e.token(TokenKind::Label, label).unwrap();
        for r in rows {
            let mut props: Vec<(u64, Value)> = r
                .iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (e.token(TokenKind::PropertyKey, k).unwrap(), v.clone()))
                .collect();
            props.sort_by_key(|(k, _)| *k);
            tx.create_node(&g, &[l], &props)
                .unwrap_or_else(|err| panic!("{props:?}: {err}"));
        }
        tx.commit().unwrap();
    }

    /// A string of about 100 KiB ending with `tag`.
    pub(in crate::query::exec) fn big(tag: u32) -> Value {
        let mut s = "x".repeat(100 << 10);
        s.push_str(&format!("{tag:08}"));
        Value::string(&s)
    }

    /// A database with the memory cap `cap` on fault-injecting storage.
    pub(in crate::query::exec) fn fault_engine(
        dir: &Path,
        cap: u64,
    ) -> (Arc<FaultStorage>, Engine) {
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        fault.skip_device_sync();
        let e = Engine::create(
            dir,
            fault.clone(),
            cap,
            OWNER,
            Arc::new(RecordingSink::default()),
        )
        .unwrap();
        (fault, e)
    }
}

/// The values of the sort tests: every type, the codec's edge values
/// (NaN patterns, −0.0, subnormals, nested lists and records), seeded
/// random values with frequent ties, and NULLs.
fn sort_rows(rng: &mut ChaCha8Rng, n: usize) -> Vec<Vec<(&'static str, Value)>> {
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
            vec![("v", v), ("w", w)]
        })
        .collect()
}

lpg_test! {
    /// rmp #89, AC 1: every `ORDER BY` returns the same rows bit for bit and
    /// in the same order with the minimum quota (runs written, several merge
    /// passes) as in memory: all value types, NULLs, duplicates and ties
    /// (stability), ascending, descending and mixed multi-key orders, and
    /// strings of 100 KiB (records larger than the sorter's arena).
    fn order_by_spilled_equals_in_memory(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let mut rows = sort_rows(&mut rng, 3_000);
        for i in 0..6u32 {
            rows.push(vec![("v", big(5 - i)), ("w", Value::Int(i64::from(i % 2)))]);
            rows.push(vec![("v", big(i)), ("w", Value::Null)]);
        }
        insert(&e, "S", &rows);
        for text in [
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v",
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v DESC",
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY w ASC, v DESC",
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY w DESC, v ASC",
            // Ties on w keep the input order (the node identifiers show it).
            "MATCH (n:S) RETURN n AS n, n.w AS w ORDER BY w",
            "MATCH (n:S) RETURN n AS n, n.w AS w ORDER BY w DESC",
        ] {
            let want = differential(&e, text, &[quota(0), quota(256 << 10)], false, true);
            assert_eq!(want.len(), rows.len(), "{text}");
        }
    }
}

lpg_test! {
    /// rmp #89, AC 1 ("under `Apply`"): a sort on the right side of an
    /// `Apply` runs once per left row, reset between them; spilled, it gives
    /// the same rows as in memory and leaves no file.
    fn order_by_under_apply_spills_per_left_row(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        insert(&e, "S", &sort_rows(&mut rng, 2_000));
        insert(
            &e,
            "O",
            &(0..3)
                .map(|i| vec![("k", Value::Int(i))])
                .collect::<Vec<_>>(),
        );
        let text = "MATCH (a:O), (b:S) RETURN a.k AS ak, b.v AS bv, b.w AS bw";
        let w = e.token(TokenKind::PropertyKey, "w").unwrap();
        let v = e.token(TokenKind::PropertyKey, "v").unwrap();
        let run_mode = |m: Mode| {
            install(&e, m);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut p = super::prepare(text, &mut tx, &session(), &Params::new()).unwrap();
            let slot = |name: &str| p.plan.names.iter().position(|n| &**n == name).unwrap();
            let b = slot("b");
            let prop = |s: usize, name: &str, t: u64| {
                Expr::Prop(
                    Box::new(Expr::Slot(s)),
                    Tok {
                        kind: TokenKind::PropertyKey,
                        name: Arc::from(name),
                        token: Some(t),
                    },
                )
            };
            let keys = vec![(prop(b, "w", w), true), (prop(b, "v", v), false)];
            // The `Apply` of the two scans: its right side becomes a sort.
            fn graft(n: &mut Node, keys: &[(Expr, bool)]) -> bool {
                if matches!(n.op, Op::Apply { .. }) {
                    let right = n.children.remove(1);
                    let est = right.est;
                    n.children
                        .push(Node::new(Op::Sort(keys.to_vec()), vec![right], est));
                    return true;
                }
                n.children.iter_mut().any(|c| graft(c, keys))
            }
            assert!(graft(&mut std::sync::Arc::make_mut(&mut p.plan).root, &keys), "an Apply in the plan");
            let mut c = super::start_prepared(p, &mut tx, &session(), false).unwrap();
            let r = collect(&mut c, &mut tx).unwrap();
            drop(c);
            tx.commit().unwrap();
            assert!(tmp_names(&e).is_empty(), "{m:?}: files left");
            (r, spied())
        };
        let (want, s) = run_mode(MEMORY);
        assert_eq!(s.runs, 0);
        assert_eq!(want.len(), 3 * 2_000);
        // Each left row's block is sorted by w descending.
        for block in want.chunks(2_000) {
            assert!(block.iter().all(|r| r[0] == block[0][0]));
            assert!(
                block
                    .windows(2)
                    .all(|x| { crate::query::expr::sort_cmp(&x[0][2], &x[1][2], true).is_le() })
            );
        }
        let (got, s) = run_mode(quota(0));
        assert!(s.runs >= 3, "a spilled sort per left row: {s:?}");
        assert_eq!(encoded(&got), encoded(&want));
    }
}

lpg_test! {
    /// rmp #89, AC 3: PROFILE reports the sort's workspace peak as its
    /// memory: within the quota when it spills (it never asks past it), and
    /// past that quota when the rows fit an unlimited one.
    fn profile_reports_the_sort_workspace_peak(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        insert(&e, "S", &sort_rows(&mut rng, 20_000));
        let text = "MATCH (n:S) RETURN n.v AS v ORDER BY v";
        let held = |m: Mode| {
            install(&e, m);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
            collect(&mut c, &mut tx).unwrap();
            let d = c.profile().unwrap();
            fn find(d: &crate::query::plan::Description) -> Option<u64> {
                if d.name == "Sort" {
                    return d.profile.map(|p| p.peak_memory);
                }
                d.children.iter().find_map(find)
            }
            let h = find(&d).expect("a Sort");
            drop(c);
            tx.commit().unwrap();
            (h, spied())
        };
        let q = 256 << 10;
        let (h, s) = held(quota(q));
        assert!(s.runs > 0, "spilled");
        assert!(
            (super::CHUNK..=q).contains(&h),
            "peak {h} within one chunk and the quota {q}"
        );
        let (h, s) = held(MEMORY);
        assert_eq!(s.runs, 0, "in memory");
        assert!(h > q, "peak {h} past {q} when the rows fit");
    }
}

lpg_test! {
    /// rmp #89 and #90, FR-LIM-007: the transaction's memory limit makes the
    /// operators spill instead of failing with 51N73, with the same rows.
    fn the_transaction_memory_limit_makes_the_operators_spill(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let mut rows = sort_rows(&mut rng, 10_000);
        for (i, r) in rows.iter_mut().enumerate() {
            r.push(("g", Value::Int(i as i64)));
        }
        insert(&e, "S", &rows);
        for text in [
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v DESC",
            "MATCH (n:S) RETURN n.g AS g, count(DISTINCT n.v) AS c, max(n.v) AS m",
            "MATCH (n:S) RETURN DISTINCT n.g AS g, n.v AS v",
        ] {
            let (want, _) = try_run_in(&e, text, MEMORY);
            let want = want.unwrap();
            // No override: the quota is a sixteenth of the limit.
            install(&e, quota(INF));
            *e.core().spill_quota_override.lock().unwrap() = None;
            // Snapshot isolation: a serializable transaction's read tracking
            // would take part of the limit as it scans.
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            tx.memory_limit = Some(640 << 10);
            {
                let mut st = super::spill_tests::state(None);
                let cx = super::Cx {
                    tx: &mut tx,
                    st: &mut st,
                };
                assert_eq!(super::Workspace::quota(&cx), 40 << 10);
            }
            let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
            let got = collect(&mut c, &mut tx).unwrap_or_else(|err| panic!("{text}: {err}"));
            drop(c);
            let s = spied();
            assert!(s.runs > 0, "{text}: spilled at the limit: {s:?}");
            assert_eq!(encoded(&got), encoded(&want), "{text}");
            tx.commit().unwrap();
            assert!(tmp_names(&e).is_empty());
        }
    }
}

/// The data of the aggregation tests: group keys (integers, NULL, and a
/// few 100 KiB strings), float sequences whose sums round differently in
/// another order, integers whose `SUM` leaves the `INT64` range,
/// durations of both kinds, values of every type with 100 KiB strings
/// for `MIN`/`MAX`, and a unique value per row.
fn agg_rows(rng: &mut ChaCha8Rng, n: usize, groups: i64) -> Vec<Vec<(&'static str, Value)>> {
    let floats = [1e16, 1.0, -1e16, 0.1, 3.0, -0.0, 1e-300, 2.5e15, -7.25];
    let ints = [i64::MAX - 10, 7, -3, i64::MAX / 2, 1, i64::MIN + 5];
    (0..n)
        .map(|i| {
            let g = match rng.random_range(0..50) {
                0 => Value::Null,
                1 => big(rng.random_range(0..3)),
                _ => Value::Int(rng.random_range(0..groups)),
            };
            let m = match rng.random_range(0..400) {
                0 => big(rng.random_range(0..1000)),
                _ => random_value(rng, 0),
            };
            let d = dur(rng.random_range(-50..50), 0, 0, 0);
            let t = dur(
                0,
                0,
                rng.random_range(-5..5),
                rng.random_range(0..1_000_000_000),
            );
            vec![
                ("g", g),
                ("x", Value::Float(floats[rng.random_range(0..floats.len())])),
                ("i", Value::Int(ints[rng.random_range(0..ints.len())])),
                ("d", d),
                ("t", t),
                ("m", m),
                ("u", Value::Int(i as i64)),
            ]
        })
        .collect()
}

/// The aggregation statements: every `AggKind` with and without
/// `DISTINCT`, grouped and global, with post items and `HAVING`.
const AGG_QUERIES: [&str; 5] = [
    "MATCH (n:G) RETURN n.g AS g, count(*) AS c, count(n.x) AS c1, count(DISTINCT n.x) AS c2, \
     sum(n.x) AS s1, sum(DISTINCT n.x) AS s2, avg(n.x) AS a1, avg(DISTINCT n.x) AS a2, \
     stddev_samp(n.x) AS d1, stddev_samp(DISTINCT n.x) AS d2, stddev_pop(n.x) AS p1, \
     stddev_pop(DISTINCT n.x) AS p2",
    "MATCH (n:G) RETURN n.g AS g, min(n.m) AS a, min(DISTINCT n.m) AS b, max(n.m) AS c, \
     max(DISTINCT n.m) AS d, count(DISTINCT n.m) AS e, sum(n.i) AS f, sum(DISTINCT n.i) AS h, \
     sum(n.d) AS k, sum(DISTINCT n.t) AS l, sum(n.t) AS o",
    "MATCH (n:G) RETURN count(DISTINCT n.u) AS c, sum(n.x) AS s, count(*) AS n, \
     max(n.m) AS m, sum(DISTINCT n.u) AS su",
    "MATCH (n:G) RETURN n.g AS g, count(*) * 10 + 1 AS c, sum(n.i) AS s, avg(n.x) - 1 AS a",
    "SELECT n.g AS g, count(*) AS c, sum(n.x) AS s FROM CURRENT_GRAPH MATCH (n:G) \
     HAVING count(*) > 4",
];

lpg_test! {
    /// rmp #90, AC 1: every aggregation returns the same rows bit for bit,
    /// in order of first appearance, when it switches to the sorted mode at
    /// row 1, in the middle and at the last row, and with the minimum quota
    /// (every group and every distinct set spilled, runs written) or a small
    /// one (the switch in the middle, from a refused group or accumulator).
    fn group_by_spilled_equals_in_memory(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let n = 3_000u64;
        insert(&e, "G", &agg_rows(&mut rng, n as usize, 400));
        let modes = [
            at(1),
            at(n / 2),
            at(n),
            quota(0),
            quota(24 << 10),
            Mode {
                quota: 0,
                at: Some(n / 3),
            },
        ];
        for text in AGG_QUERIES {
            let want = differential(&e, text, &modes, true, true);
            assert!(!want.is_empty(), "{text}");
        }
    }
}

/// rmp #90, AC 1: with the switch before every row of a small input, the
/// float sums, averages and standard deviations (sequences that round
/// differently in another order), the `SUM` that widens to `FLOAT64`
/// across the switch, the distinct sets and the `MIN`/`MAX` values come
/// out bit for bit as in memory.
#[test]
fn aggregates_are_bit_identical_with_the_switch_at_every_row() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let xs = [
        1e16, 1.0, -1e16, 1.0, 0.1, 1.0, 1e16, -0.0, 0.2, 1.0, 1e16, 3.0,
    ];
    let is = [
        i64::MAX - 1,
        1,
        1,
        -3,
        i64::MAX,
        2,
        5,
        i64::MIN,
        1,
        1,
        7,
        -1,
    ];
    let rows: Vec<Vec<(&str, Value)>> = (0..xs.len())
        .map(|k| {
            vec![
                ("g", Value::Int(k as i64 % 2)),
                ("x", Value::Float(xs[k])),
                ("i", Value::Int(is[k])),
                ("m", Value::Int((k as i64 * 7) % 5)),
                ("u", Value::Int(k as i64)),
            ]
        })
        .collect();
    insert(&e, "G", &rows);
    let mut modes: Vec<Mode> = (1..=rows.len() as u64).map(at).collect();
    modes.push(quota(0));
    for text in [
        AGG_QUERIES[0],
        "MATCH (n:G) RETURN n.g AS g, sum(n.i) AS s, sum(DISTINCT n.i) AS sd, \
         min(n.m) AS a, max(DISTINCT n.m) AS b, count(DISTINCT n.m) AS c",
        "MATCH (n:G) RETURN sum(n.i) AS s, sum(n.x) AS x, stddev_pop(DISTINCT n.x) AS p",
    ] {
        differential(&e, text, &modes, true, false);
    }
}

lpg_test! {
    /// rmp #90, AC 2: `DISTINCT` gives the same output sequence when it
    /// switches at row 1, at a third, at the last row, and with the minimum
    /// and a small quota; combined with a spilled `ORDER BY` too.
    fn distinct_spilled_equals_in_memory(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut rng = ctx.stream("rows");
        let n = 3_000u64;
        let rows: Vec<Vec<(&str, Value)>> = (0..n)
            .map(|_| {
                let v = if rng.random_range(0..60) == 0 {
                    big(rng.random_range(0..4))
                } else {
                    random_value(&mut rng, 0)
                };
                vec![("v", v), ("w", Value::Int(rng.random_range(0..5)))]
            })
            .collect();
        insert(&e, "D", &rows);
        let modes = [at(1), at(n / 3), at(n), quota(0), quota(16 << 10)];
        for text in [
            "MATCH (n:D) RETURN DISTINCT n.v AS v, n.w AS w",
            "MATCH (n:D) RETURN DISTINCT n.w AS w",
            "MATCH (n:D) RETURN DISTINCT n.v AS v",
        ] {
            differential(&e, text, &modes, true, true);
        }
        differential(
            &e,
            "MATCH (n:D) RETURN DISTINCT n.v AS v ORDER BY v DESC",
            &[at(1), quota(0)],
            true,
            true,
        );
    }
}

lpg_test! {
    /// rmp #90, AC 3: the state of every `AggKind`, with and without
    /// `DISTINCT`, round-trips bit for bit after every update, and a decoded
    /// state continued with the same later inputs (new values only, for a
    /// `DISTINCT` one) ends with the same state and result bits as the
    /// original.
    fn every_aggregate_state_round_trips_bit_exactly(ctx) {
        let mut rng = ctx.stream("rows");
        let kinds = [
            AggKind::CountStar,
            AggKind::Count,
            AggKind::Sum,
            AggKind::Avg,
            AggKind::Min,
            AggKind::Max,
            AggKind::StddevSamp,
            AggKind::StddevPop,
        ];
        let state = |a: &Accumulator| {
            let mut b = Vec::new();
            a.encode_state(&mut b).unwrap();
            b
        };
        let result = |a: &Accumulator| encoded(&[vec![a.finish().unwrap()]]);
        let floats = [1e16, 1.0, -1e16, 0.1, -0.0, 5e-324, 2.5, 1e150];
        for kind in kinds {
            for distinct in [false, true] {
                // Inputs the function takes, with duplicates and NULLs.
                let inputs: Vec<Vec<Value>> = match kind {
                    AggKind::Sum => vec![
                        vec![Value::Int(i64::MAX - 2), Value::Int(1), Value::Int(5)],
                        (0..40)
                            .map(|_| Value::Float(floats[rng.random_range(0..floats.len())]))
                            .collect(),
                        vec![dur(3, 0, 0, 0), dur(-9, 2, 0, 7)],
                        vec![
                            dur(0, 0, 1, 5),
                            dur(0, 0, -3, 999_999_999),
                        ],
                    ],
                    AggKind::Avg | AggKind::StddevSamp | AggKind::StddevPop => vec![
                        (0..40)
                            .map(|_| match rng.random_range(0..3) {
                                0 => Value::Int(rng.random_range(-5..5)),
                                1 => Value::Null,
                                _ => Value::Float(floats[rng.random_range(0..floats.len())]),
                            })
                            .collect(),
                    ],
                    _ => vec![
                        every_type()
                            .into_iter()
                            .chain(codec_edge_values())
                            .chain((0..40).map(|_| random_value(&mut rng, 0)))
                            .collect(),
                    ],
                };
                for seq in inputs {
                    let mut acc = Accumulator::new(kind, distinct);
                    let empty = state(&acc);
                    let (back, n) = Accumulator::decode_state(&empty).unwrap();
                    assert_eq!((state(&back), n), (empty.clone(), empty.len()));
                    for (j, v) in seq.iter().enumerate() {
                        acc.update(v).unwrap();
                        let s = state(&acc);
                        let (mut back, n) = Accumulator::decode_state(&s)
                            .unwrap_or_else(|| panic!("{kind:?} {distinct}: {s:?}"));
                        assert_eq!(n, s.len());
                        assert_eq!(state(&back), s, "{kind:?} {distinct} after {j}");
                        // What decoding builds is known before (rmp #415).
                        let held = if matches!(
                            kind,
                            AggKind::Min | AggKind::Max | AggKind::CollectList
                        ) {
                            super::value_bytes(&acc.finish().unwrap()) - size_of::<Value>()
                        } else {
                            0
                        };
                        let built = Accumulator::state_built(&s).unwrap();
                        assert_eq!(built.bytes, held as u64, "{kind:?} {distinct} after {j}");
                        assert_eq!(result(&back), result(&acc), "{kind:?} {distinct}");
                        // Continue both with the rest; the decoded one sees
                        // only values the original's set accepts.
                        let mut orig = acc.clone();
                        for w in &seq[j + 1..] {
                            let mut k = Vec::new();
                            crate::types::key::encode(w, &mut k);
                            let new = !orig.distinct_keys().any(|x| x == k.as_slice());
                            orig.update(w).unwrap();
                            if !distinct || new || kind == AggKind::CountStar {
                                back.update_deduped(w).unwrap();
                            }
                        }
                        assert_eq!(state(&back), state(&orig), "{kind:?} {distinct}");
                        assert_eq!(result(&back), result(&orig), "{kind:?} {distinct}");
                    }
                    // Prefixes are rejected.
                    let s = state(&acc);
                    for cut in 0..s.len() {
                        if let Some((_, n)) = Accumulator::decode_state(&s[..cut]) {
                            panic!("{kind:?}: a prefix of {cut} bytes decoded ({n})");
                        }
                    }
                }
            }
        }
    }
}

/// rmp #90: an aggregation whose input fails a function's type check
/// fails with the same GQLSTATUS whether the error comes from the hash
/// table or from the sorted mode, and leaves no file.
#[test]
fn a_type_error_fails_the_spilled_aggregation_alike() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let mut rows: Vec<Vec<(&str, Value)>> = (0..2_000)
        .map(|i| vec![("g", Value::Int(i % 300)), ("x", Value::Int(i))])
        .collect();
    rows[1_500][1].1 = Value::string("not a number");
    insert(&e, "G", &rows);
    let text = "MATCH (n:G) RETURN n.g AS g, sum(n.x) AS s";
    let (want, _) = try_run_in(&e, text, MEMORY);
    let want = want.unwrap_err();
    for m in [quota(0), at(1), at(1_000)] {
        let (got, s) = try_run_in(&e, text, m);
        let got = got.unwrap_err();
        assert_eq!(got.status(), want.status(), "{m:?}: {got} vs {want}");
        assert_eq!(got.status(), codes::C22G03, "{got}");
        assert!(s.sorted_modes > 0);
    }
}

lpg_test! {
    /// rmp #89 and #90: for each spilling operator, the database's `tmp/` is
    /// empty after a success, an error (ENOSPC on a spill write: storage
    /// full), a cancellation (25N14, while spill files exist) and an abort
    /// (while the operator holds files); the accountant is back where it was.
    fn tmp_is_empty_after_success_error_cancellation_and_abort(ctx) {
        let mut rng = ctx.stream("rows");
        let dir = ctx.temp_dir().to_path_buf();
        let (fault, e) = fault_engine(&dir, 32 << 20);
        let mut rows = sort_rows(&mut rng, 10_000);
        for (i, r) in rows.iter_mut().enumerate() {
            r.push(("g", Value::Int(i as i64 % 5_000)));
        }
        insert(&e, "S", &rows);
        // The plan cache keeps each statement's plan, its memory reserved
        // (rmp #220): each is compiled once before the baseline.
        for text in [
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v",
            "MATCH (n:S) RETURN n.g AS g, count(DISTINCT n.v) AS c, min(n.v) AS m",
            "MATCH (n:S) RETURN DISTINCT n.v AS v, n.w AS w",
        ] {
            assert!(try_run_in(&e, text, quota(0)).0.is_ok(), "{text}");
        }
        let base = e.accountant().used();
        for text in [
            "MATCH (n:S) RETURN n.v AS v, n.w AS w ORDER BY v",
            "MATCH (n:S) RETURN n.g AS g, count(DISTINCT n.v) AS c, min(n.v) AS m",
            "MATCH (n:S) RETURN DISTINCT n.v AS v, n.w AS w",
        ] {
            // Success.
            let (r, s) = try_run_in(&e, text, quota(0));
            assert!(r.is_ok() && s.runs > 0, "{text}: {s:?}");
            // Error: ENOSPC on a spill write.
            install(&e, quota(0));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            fault.fail_nth(
                Kind::WriteAt,
                fault.count(Kind::WriteAt) + 5,
                Fault::NoSpace,
            );
            let err = run(text, &mut tx, &session(), &Params::new())
                .and_then(|mut c| collect(&mut c, &mut tx))
                .unwrap_err();
            assert_eq!(err.status(), codes::C50N00, "{text}: {err}");
            drop(tx);
            assert!(
                tmp_names(&e).is_empty(),
                "{text}: files left after an error"
            );
            assert!(e.accountant().used() <= base, "{text}");
            // Cancellation, with spill files present when it comes.
            install(&e, quota(0));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
            let storage = e.core().storage.clone();
            let tmp = e.core().location.join(TMP);
            let seen = Arc::new(crate::sync::atomic::AtomicUsize::new(0));
            let saw = seen.clone();
            let check: Check = Arc::new(move |it| {
                let files = storage.list(&tmp).map_or(0, |l| l.len());
                if files > 0 && it >= 4_096 {
                    saw.store(files, crate::sync::atomic::Ordering::Relaxed);
                    return Err(Error::new(codes::C25N14, "cancelled by the test"));
                }
                Ok(())
            });
            c.set_check(check);
            let err = collect(&mut c, &mut tx).unwrap_err();
            assert_eq!(err.status(), codes::C25N14, "{text}: {err}");
            assert!(seen.load(crate::sync::atomic::Ordering::Relaxed) > 0);
            drop(c);
            drop(tx);
            assert!(tmp_names(&e).is_empty(), "{text}: files left after cancel");
            assert!(e.accountant().used() <= base, "{text}");
            // Abort while the operator holds files: the first batch is out.
            install(&e, quota(0));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
            assert!(c.next_batch(&mut tx).unwrap().is_some());
            assert!(!tmp_names(&e).is_empty(), "{text}: files held");
            tx.abort();
            drop(c);
            assert!(tmp_names(&e).is_empty(), "{text}: files left after abort");
            assert!(e.accountant().used() <= base, "{text}");
            spied();
        }
    }
}
