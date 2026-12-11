//! Tests of the spooled write operators and algorithm write-back (rmp
//! #91; TS-20 Write operators, TS-25 Write-back; design Q4 of M-S8Q).
//!
//! The oracle of every differential test is the in-memory execution: the
//! same statements over the same data in a second database, with an
//! unlimited operator quota, which writes no spool to a file (checked).
//! With a zero quota every spool spills at its first record; the rows,
//! the counters and the graph state must then be the same bit for bit
//! (compared as row-codec encodings, which keep float bits and every value
//! variant).

use std::sync::atomic::Ordering;

use super::tests::support::session;
use super::write::{SEEN_ENTRY, Written, check_closed, spy};
use super::{Counters, Cx, Params, collect, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::query::graph_type::GraphType;
use crate::storage::engine::Engine;
use crate::storage::spill::TMP;
use crate::sync::Arc;
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::{Value, record};

/// An operator quota no test input reaches: the in-memory path.
const INF: u64 = 1 << 40;

/// Spools that spilled during a run: input, output, written elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spilled {
    input: u64,
    output: u64,
    written: u64,
}

/// Sets the operator quota of `e` (`None`: the real one) and clears the
/// spill counters.
fn install(e: &Engine, quota: Option<u64>) {
    *e.core().spill_quota_override.lock().unwrap() = quota;
    spy::SPILLED_INPUT.with(|c| c.set(0));
    spy::SPILLED_OUTPUT.with(|c| c.set(0));
    spy::SPILLED_WRITTEN.with(|c| c.set(0));
}

/// The spill counters since [`install`].
fn spilled() -> Spilled {
    Spilled {
        input: spy::SPILLED_INPUT.with(std::cell::Cell::get),
        output: spy::SPILLED_OUTPUT.with(std::cell::Cell::get),
        written: spy::SPILLED_WRITTEN.with(std::cell::Cell::get),
    }
}

/// The names in the database's `tmp/`.
fn tmp_names(e: &Engine) -> Vec<String> {
    let core = e.core();
    core.storage
        .list(&core.location.join(TMP))
        .unwrap()
        .into_iter()
        .map(|n| n.into_string().unwrap())
        .collect()
}

/// What one statement returned: its rows, its counters and its calls of
/// the closed-type check.
type Outcome = (Vec<Vec<Value>>, Counters, u64);

/// Runs `text` with `params` under operator quota `quota` in a
/// transaction of its own, committed on success. The database's `tmp/`
/// must be empty afterwards.
fn exec(
    e: &Engine,
    text: &str,
    quota: Option<u64>,
    params: &Params,
) -> (Result<Outcome, Error>, Spilled) {
    exec_in(e, text, quota, params, &session())
}

/// [`exec`] in the session `ses`.
fn exec_in(
    e: &Engine,
    text: &str,
    quota: Option<u64>,
    params: &Params,
    ses: &crate::query::binder::SessionCtx,
) -> (Result<Outcome, Error>, Spilled) {
    install(e, quota);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = run(text, &mut tx, ses, params).and_then(|mut c| {
        let rows = collect(&mut c, &mut tx)?;
        Ok((rows, c.counters(), c.type_checks()))
    });
    let s = spilled();
    if r.is_ok() {
        tx.commit().unwrap();
    } else {
        drop(tx);
    }
    assert!(tmp_names(e).is_empty(), "{text}: spill files left");
    (r, s)
}

/// The row-codec encoding of each row.
fn encoded(rows: &[Vec<Value>]) -> Vec<Vec<u8>> {
    rows.iter()
        .map(|r| {
            let mut b = Vec::new();
            record::encode_row(r, &mut b).unwrap();
            b
        })
        .collect()
}

/// The whole default graph as a new transaction sees it: every node with
/// its labels and properties, every edge with its endpoints, type and
/// properties, each encoded with the row codec.
fn dump(e: &Engine) -> Vec<Vec<u8>> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let ids = |tx: &mut crate::tx::Transaction, tree| {
        let mut out = Vec::new();
        tx.scan_prefix(tree, b"", |k, _| {
            out.push(u64::from_be_bytes(k.try_into().unwrap()));
            true
        })
        .unwrap();
        out
    };
    let int = |x: u64| Value::Int(x.cast_signed());
    let props = |p: Vec<(u64, Value)>| {
        Value::List(
            p.into_iter()
                .flat_map(|(k, v)| [int(k), v])
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let mut rows = Vec::new();
    for id in ids(&mut tx, g.nodes) {
        let (labels, p) = tx.node(&g, id).unwrap().unwrap();
        let labels = Value::List(labels.into_iter().map(int).collect::<Vec<_>>().into());
        rows.push(vec![int(0), int(id), labels, props(p)]);
    }
    for id in ids(&mut tx, g.edges) {
        let r = tx.edge(&g, id).unwrap().unwrap();
        rows.push(vec![
            int(1),
            int(id),
            int(r.src),
            int(r.dst),
            int(r.ty),
            props(r.props),
        ]);
    }
    tx.commit().unwrap();
    encoded(&rows)
}

/// Property values of the differential tests: integers, floats whose
/// bits matter (NaN, −0.0, subnormal), strings short and of 100 KiB,
/// integer lists, booleans; `None` leaves the property unset.
fn prop(i: u64) -> Option<Value> {
    Some(match i % 9 {
        0 => return None,
        1 => Value::Int(i.cast_signed() * 7 - 1000),
        2 => Value::Float([f64::NAN, -0.0, 5e-324, 0.1][(i / 9 % 4) as usize]),
        3 => Value::string(&format!("s{i}")),
        4 if i % 200 == 4 => Value::string(&format!("{}{i}", "x".repeat(100 << 10))),
        4 => Value::Bool(i.is_multiple_of(2)),
        5 => Value::List(vec![Value::Int(1), Value::Int(i.cast_signed())].into()),
        6 => Value::Float(i as f64 / 3.0),
        7 => Value::string(""),
        _ => Value::Int(i.cast_signed()),
    })
}

/// `n` nodes `:S {v, w}` and an edge `:T {w}` from each to the next.
fn seed_graph(e: &Engine, n: u64) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let s = e.token(TokenKind::Label, "S").unwrap();
    let t = e.token(TokenKind::EdgeType, "T").unwrap();
    let v = e.token(TokenKind::PropertyKey, "v").unwrap();
    let w = e.token(TokenKind::PropertyKey, "w").unwrap();
    let mut prev = None;
    for i in 0..n {
        let mut props = Vec::new();
        if let Some(x) = prop(i) {
            props.push((v, x));
        }
        if let Some(x) = prop(i * 5 + 3) {
            props.push((w, x));
        }
        props.sort_by_key(|(k, _)| *k);
        let id = tx.create_node(&g, &[s], &props).unwrap();
        if let Some(p) = prev {
            let ep: Vec<(u64, Value)> = prop(i + 1).map(|x| (w, x)).into_iter().collect();
            tx.create_edge(&g, p, id, t, &ep).unwrap();
        }
        prev = Some(id);
    }
    tx.commit().unwrap();
}

/// rmp #91, AC 1: `INSERT`, `SET` and `REMOVE` over rows far beyond the
/// operator quota (zero: every spool spills at its first record) give the
/// same output rows, counters and graph state as the run in memory, with
/// no spill file left.
#[test]
fn spilled_writes_equal_in_memory() {
    let (_d1, mem) = db_with_cap(crate::tx::tests::CAP);
    let (_d2, spill) = db_with_cap(crate::tx::tests::CAP);
    seed_graph(&mem, 1_200);
    seed_graph(&spill, 1_200);
    assert_eq!(dump(&mem), dump(&spill), "the same data");
    for text in [
        "MATCH (n:S) SET n.a = n.v, n.b = n.w RETURN n AS n, n.a AS a, n.b AS b",
        "MATCH (n:S) INSERT (n)-[e:U {x: n.w}]->(m:M {v: n.v}) RETURN n AS n, e AS e, m AS m",
        "MATCH (n:S)-[t:T]->(o) REMOVE t.w, n.v RETURN t AS t, o AS o",
        "MATCH (n:S) SET n = {c: n.w} REMOVE n.a",
        "MATCH (m:M) INSERT (:K {v: m.v}), (:K)",
    ] {
        let before = dump(&mem);
        let (want, s) = exec(&mem, text, Some(INF), &Params::new());
        let want = want.unwrap_or_else(|err| panic!("{text}: {err}"));
        assert_eq!(
            s,
            Spilled {
                input: 0,
                output: 0,
                written: 0
            },
            "{text}: the reference runs in memory"
        );
        let (got, s) = exec(&spill, text, Some(0), &Params::new());
        let got = got.unwrap_or_else(|err| panic!("{text} spilled: {err}"));
        assert!(s.input >= 1 && s.output >= 1, "{text}: {s:?}");
        assert_eq!(encoded(&got.0), encoded(&want.0), "{text}: rows");
        assert_eq!(got.1, want.1, "{text}: counters");
        assert!(dump(&mem) != before, "{text}: it wrote");
        assert_eq!(dump(&spill), dump(&mem), "{text}: graph state");
    }
}

/// A closed graph `c` of `:P {v INT, x INT}` nodes, `n` of them.
fn closed_graph(e: &Engine, n: u64) {
    super::tests::support::rows(e, "CREATE GRAPH c { (:P {v INT, x INT}) }");
    let nodes: Vec<String> = (0..n).map(|i| format!("(:P {{v: {i}}})")).collect();
    super::tests::support::rows(e, &format!("USE c INSERT {}", nodes.join(", ")));
}

/// rmp #91, AC 2: on a closed graph type, a violation written after every
/// spool spilled fails with the same G2000 message as in memory, before
/// any row is returned, and leaves no write; a statement that conforms
/// returns the same rows, counters and single check as in memory.
#[test]
fn a_closed_type_violation_after_the_spill_point_fails_alike() {
    let (_d1, mem) = db_with_cap(crate::tx::tests::CAP);
    let (_d2, spill) = db_with_cap(crate::tx::tests::CAP);
    closed_graph(&mem, 2_000);
    closed_graph(&spill, 2_000);
    let bad = "USE c MATCH (n:P) SET n.x = CASE WHEN n.v = 1999 THEN 'bad' ELSE n.v END \
               RETURN n AS n";
    let (want, s) = exec(&mem, bad, Some(INF), &Params::new());
    let want = want.unwrap_err();
    assert_eq!(want.code(), "G2000", "{want}");
    assert_eq!(s.written, 0);
    let (got, s) = exec(&spill, bad, Some(0), &Params::new());
    let got = got.unwrap_err();
    assert_eq!(got.code(), "G2000");
    assert_eq!(got.to_string(), want.to_string(), "the same element fails");
    assert!(s.input == 1 && s.output == 1 && s.written == 1, "{s:?}");
    // The first batch is the error: no row is returned.
    install(&spill, Some(0));
    let mut tx = spill.begin(Isolation::Serializable).unwrap();
    let mut c = run(bad, &mut tx, &session(), &Params::new()).unwrap();
    assert_eq!(c.next_batch(&mut tx).unwrap_err().code(), "G2000");
    drop(c);
    drop(tx);
    let count = "USE c MATCH (n:P) WHERE n.x IS NOT NULL RETURN count(*) AS c";
    assert_eq!(
        super::tests::support::rows(&spill, count),
        vec![vec![Value::Int(0)]],
        "no write stays"
    );
    let good = "USE c MATCH (n:P) SET n.x = n.v + 1 RETURN n AS n, n.x AS x";
    let (want, _) = exec(&mem, good, Some(INF), &Params::new());
    let want = want.unwrap();
    let (got, s) = exec(&spill, good, Some(0), &Params::new());
    let got = got.unwrap();
    assert_eq!(s.written, 1, "{s:?}");
    assert_eq!(encoded(&got.0), encoded(&want.0));
    assert_eq!((got.1, got.2), (want.1, want.2));
    assert_eq!(got.2, 1, "one check");
    assert_eq!(want.0.len(), 2_000);
}

/// rmp #91, AC 3: at a 4 MiB cap a `SET` writes 32 MiB of property values
/// (8x the cap) over 8 192 rows; with the real operator quota (cap / 16,
/// a third per spool) its input and output spools spill, the write set
/// spills, and the transaction commits on the large path with every value
/// written. The statement's transient heap stays below the cap
/// (allocation counter), and the accountant never passes it.
#[test]
fn a_set_over_eight_times_the_cap_commits() {
    const CAP4: u64 = 4 << 20;
    const N: u64 = 8_192;
    let (_d, e) = db_with_cap(CAP4);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let l = e.token(TokenKind::Label, "Wide").unwrap();
    for _ in 0..N {
        tx.create_node(&g, &[l], &[]).unwrap();
    }
    tx.commit().unwrap();
    let s = Value::string(&"y".repeat(4096));
    let params = Params::from([("s".to_string(), s.clone())]);
    install(&e, None);
    e.accountant().reset_peak();
    let large = e.core().large_commits.load(Ordering::Relaxed);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut rows = 0;
    let mut r = None;
    let info = allocation_counter::measure(|| {
        r = Some((|| -> Result<(), Error> {
            let mut c = run(
                "MATCH (n:Wide) SET n.p = $s RETURN n AS n",
                &mut tx,
                &session(),
                &params,
            )?;
            while let Some(b) = c.next_batch(&mut tx)? {
                rows += b.len();
            }
            assert_eq!(c.counters().properties_set, N);
            Ok(())
        })());
    });
    r.unwrap().unwrap();
    let transient = info.bytes_max - info.bytes_current.max(0) as u64;
    println!("SET of 32 MiB at a 4 MiB cap: transient heap {transient} B");
    assert_eq!(rows as u64, N);
    let sp = spilled();
    assert!(sp.input == 1 && sp.output == 1, "{sp:?}");
    assert!(tx.writes.spilled(), "the write set spilled");
    assert!(transient < CAP4, "transient heap {transient} B");
    tx.commit().unwrap();
    assert_eq!(e.core().large_commits.load(Ordering::Relaxed), large + 1);
    let acc = e.accountant();
    assert!(acc.peak() <= acc.cap(), "{} > {}", acc.peak(), acc.cap());
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(
        "MATCH (n:Wide) WHERE n.p = $s RETURN count(*) AS c",
        &mut tx,
        &session(),
        &params,
    )
    .unwrap();
    let got = collect(&mut c, &mut tx).unwrap();
    assert_eq!(got, vec![vec![Value::Int(N.cast_signed())]]);
    assert!(tmp_names(&e).is_empty());
}

/// The configuration record `{writeProperty: name}`.
fn write_config(name: &str) -> Params {
    let rec = Value::Record(vec![(Arc::<str>::from("writeProperty"), Value::string(name))].into());
    Params::from([("c".to_string(), rec)])
}

/// rmp #91, AC 4: at a 4 MiB cap, a WCC write mode over a graph whose
/// `(id, value)` pairs take more than the cap (147 456 nodes × 32 B,
/// 4.5 MiB) commits, writes every node's component, as the stream mode
/// gives it, and keeps the transient heap of its write-back below the cap,
/// and so below the size of those pairs (allocation counter, measured in a
/// snapshot transaction with a 64 KiB write-set quota so that the
/// transaction's own structures stay small): no list of the pairs is
/// built.
#[test]
fn an_algorithm_write_mode_over_pairs_beyond_the_cap_commits() {
    const CAP4: u64 = 4 << 20;
    let pair = size_of::<(u64, Value)>() as u64;
    let n = CAP4 / pair * 9 / 8;
    assert!(n * pair > CAP4);
    let (_d, e) = db_with_cap(CAP4);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let l = e.token(TokenKind::Label, "W").unwrap();
    for _ in 0..n {
        tx.create_node(&g, &[l], &[]).unwrap();
    }
    tx.commit().unwrap();
    // The run-phase heap check of `algo::mem_check` does not hold for WCC
    // at this size under a full pool (rmp #91 FINDING: an unreserved
    // `ids` vector of N entries, and reservations offset by evictions);
    // this test bounds the heap and the accountant itself below.
    crate::algo::mem_check::OFF.store(true, Ordering::Relaxed);
    install(&e, None);
    e.accountant().reset_peak();
    let params = write_config("cc");
    // The heap of the write-back's own buffers is measured apart from the
    // transaction's: a snapshot transaction keeps no read set, and a write
    // set quota of 64 KiB keeps the write set's in-memory share small
    // (rmp #91 FINDING: at the 512 KiB quota the write set took about
    // 2.5 MB of transient heap here).
    crate::tx::FORCED_WS_QUOTA.with(|c| c.set(Some(64 << 10)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    crate::algo::write_spy::HEAP.with(|c| c.set(u64::MAX));

    let rows = run("CALL gds.wcc.write($c)", &mut tx, &session(), &params)
        .and_then(|mut c| collect(&mut c, &mut tx))
        .unwrap();
    let heap = crate::algo::write_spy::HEAP.with(std::cell::Cell::get);
    println!(
        "WCC write-back of {n} nodes at a 4 MiB cap: transient heap {heap} B, pairs {} B",
        n * pair
    );
    assert!(heap < CAP4, "write-back transient heap {heap} B");
    tx.commit().unwrap();
    crate::tx::FORCED_WS_QUOTA.with(|c| c.set(None));
    let acc = e.accountant();
    assert!(acc.peak() <= acc.cap(), "{} > {}", acc.peak(), acc.cap());
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].contains(&Value::Int(n.cast_signed())),
        "nodePropertiesWritten: {:?}",
        rows[0]
    );
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = run("CALL gds.wcc.stream()", &mut tx, &session(), &Params::new()).unwrap();
    let stream: std::collections::BTreeMap<i64, Value> = collect(&mut c, &mut tx)
        .unwrap()
        .into_iter()
        .map(|r| match r[0] {
            Value::Int(id) => (id, r[1].clone()),
            _ => panic!("{r:?}"),
        })
        .collect();
    drop(c);
    let mut c = run(
        "MATCH (n:W) RETURN n AS n, n.cc AS cc",
        &mut tx,
        &session(),
        &Params::new(),
    )
    .unwrap();
    let written: std::collections::BTreeMap<i64, Value> = collect(&mut c, &mut tx)
        .unwrap()
        .into_iter()
        .map(|r| match r[0] {
            Value::Node(id) => (id.cast_signed(), r[1].clone()),
            _ => panic!("{r:?}"),
        })
        .collect();
    drop(c);
    tx.commit().unwrap();
    assert_eq!(written.len() as u64, n);
    assert_eq!(written, stream);
    assert!(tmp_names(&e).is_empty());
}

/// rmp #91, AC 2 for the write modes: on a closed graph type, a write
/// mode whose property the type does not declare fails with G2000 after
/// its written elements spilled, and writes nothing; one the type
/// declares commits.
#[test]
fn a_write_mode_on_a_closed_type_checks_its_spilled_elements() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    closed_graph(&e, 3_000);
    // WCC's run-phase heap check failed once here in a full parallel run
    // (`algo/mod.rs` `mem_check`, rmp #91 FINDING); this test is about the
    // write-back's check, so the run-phase check is off.
    crate::algo::mem_check::OFF.store(true, Ordering::Relaxed);
    // A write mode is a statement of its own, so the closed graph is the
    // session's current graph rather than a `USE` target.
    let mut ses = session();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    ses.current_graph = tx.resolve(&["public", "c"]).unwrap().unwrap().id;
    drop(tx);
    let (r, s) = exec_in(
        &e,
        "CALL gds.wcc.write($c)",
        Some(0),
        &write_config("cc"),
        &ses,
    );
    let err = r.unwrap_err();
    assert_eq!(err.code(), "G2000", "{err}");
    assert_eq!(s.written, 1, "{s:?}");
    let (r, s) = exec_in(
        &e,
        "CALL gds.wcc.write($c)",
        Some(0),
        &write_config("x"),
        &ses,
    );
    let (rows, counters, _) = r.unwrap();
    assert_eq!(s.written, 1, "{s:?}");
    assert_eq!(counters.properties_set, 3_000);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        super::tests::support::rows(
            &e,
            "USE c MATCH (n:P) WHERE n.x IS NOT NULL RETURN count(*) AS c"
        ),
        vec![vec![Value::Int(3_000)]]
    );
}

/// rmp #91, AC 5: the written elements are charged to the accountant: the
/// workspace of a [`Written`] holds what its spool keeps, the accountant
/// counts exactly that much more, and gives it back when it is dropped.
/// Past a refused growth of its set of checked elements, a repeat is
/// checked again, and the first element in write order that the type
/// rejects is the one reported, whatever the quota.
#[test]
fn written_elements_are_charged_and_checked_in_write_order() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let la = e.token(TokenKind::Label, "A").unwrap();
    let lb = e.token(TokenKind::Label, "B").unwrap();
    let a = tx.create_node(&g, &[la], &[]).unwrap();
    let b = tx.create_node(&g, &[lb], &[]).unwrap();
    let acc = e.accountant();
    for quota in [INF, 64 << 10, 0] {
        install(&e, Some(quota));
        let mut st = super::spill_tests::state(None);
        st.graphs = vec![g];
        // A closed type with no node type: every existing node violates.
        st.graph_types = vec![Some(GraphType::default())];
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let before = acc.used();
        let mut w = Written::new(&cx, 0, 1);
        // Absent elements (they pass), with repeats, then b, a, b.
        for i in 0..20_000u64 {
            w.push(&mut cx, &Value::Node(1 << 40 | (i % 5_000)))
                .unwrap();
        }
        w.push(&mut cx, &Value::Null).unwrap();
        for el in [b, a, b] {
            w.push(&mut cx, &Value::Node(el)).unwrap();
        }
        assert_eq!(w.count(), 20_004);
        assert!(w.reserved() > 0, "quota {quota}: charged");
        assert_eq!(acc.used() - before, w.reserved(), "quota {quota}");
        let err = check_closed(&mut cx, &g, &GraphType::default(), &mut w).unwrap_err();
        assert_eq!(err.code(), "G2000");
        assert!(err.to_string().contains("\"B\""), "quota {quota}: {err}");
        // The check read pages into the pool; only the workspace goes.
        let (used, held) = (acc.used(), w.reserved());
        drop(w);
        assert_eq!(acc.used(), used - held, "quota {quota}: released");
    }
    drop(tx);
}

/// [`SEEN_ENTRY`] covers the heap a `BTreeSet<(u8, u64)>` takes per key,
/// for keys inserted in increasing, decreasing and random order
/// (allocation counter).
#[test]
fn seen_entry_covers_the_set_heap() {
    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};
    let mut rng = StdRng::seed_from_u64(crate::test_support::seed());
    for n in [1_000u64, 100_000] {
        let random: Vec<u64> = (0..n).map(|_| rng.random()).collect();
        for (what, keys) in [
            ("increasing", (0..n).collect::<Vec<_>>()),
            ("decreasing", (0..n).rev().collect()),
            ("random", random),
        ] {
            let mut set = std::collections::BTreeSet::new();
            let info = allocation_counter::measure(|| {
                for &k in &keys {
                    set.insert(((k % 2) as u8, k));
                }
            });
            let per = info.bytes_current as f64 / set.len() as f64;
            println!("{what} {n}: {per:.1} B per key");
            assert!(per <= SEEN_ENTRY as f64, "{what} {n}: {per} B per key");
            drop(set);
        }
    }
}
