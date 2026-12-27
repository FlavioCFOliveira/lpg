//! Tests of the charges of the rows in flight and of the status check
//! (rmp #386, #415, #417, #427; TS-20 Rows in flight, Limits and
//! cancellation): what an operator discards is not charged, what a statement
//! keeps is, and a loop over large values stops as soon as one over many
//! rows.

use super::bounds_tests::{bounded, chain, isolated};
use super::ops::spy;
use super::tests::support::{error, rows, rows_in, session};
use super::{Check, Cx, Params, Workspace, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::{Entity, SchemaKind};
use crate::proc::{Body, Procs, ReadContext, ReadProcedure, Routine, Rows, Signature};
use crate::storage::engine::Engine;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicUsize, Ordering};
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::Value;
use crate::types::spatial::{Point, Srid};

/// `$p`, the integers from 0 to `n - 1`, and `$s`, a string of `bytes`.
fn params(n: i64, bytes: usize) -> Params {
    Params::from([
        (
            "p".to_string(),
            Value::List((0..n).map(Value::Int).collect()),
        ),
        ("s".to_string(), Value::string(&"a".repeat(bytes))),
    ])
}

/// The peak heap of the thread while `text` runs in a transaction of
/// `isolation`, its rows dropped as they come.
fn peak(e: &Engine, isolation: Isolation, text: &str, params: &Params) -> u64 {
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let mut tx = e.begin(isolation).unwrap();
    let heap = allocation_counter::measure(|| {
        let mut c = run(text, &mut tx, &session(), params).unwrap();
        while c.next_batch(&mut tx).unwrap().is_some() {}
    });
    println!("{text}: peak heap {} B", heap.bytes_max);
    heap.bytes_max
}

/// rmp #415: groups that `HAVING` rejects do not fill a batch. Their bytes
/// ended the batch before its first row, and the operator above read row 0
/// of an empty batch (50N00).
#[test]
fn the_groups_having_rejects_fill_no_batch() {
    let (_d, e) = chain(0);
    // 100 groups of 8 KiB: three times the bytes that end a batch.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let p = params(100, 8 << 10);
    rows_in(
        &mut tx,
        "MATCH (z:Z) FOR i IN $p INSERT (:B {i: i, s: $s})-[:K]->(z)",
        &p,
    )
    .unwrap();
    tx.commit().unwrap();
    // The 50N00 also came without the test wrapper, which refuses an empty
    // batch first.
    for asserting in [true, false] {
        e.core().asserting_ops.store(asserting, Ordering::Relaxed);
        for (having, groups) in [
            ("CHAR_LENGTH(MAX(a.s)) = 0", 0),
            ("MAX(a.i) = 99", 1),
            ("MAX(a.i) >= 0", 100),
        ] {
            for (tail, each) in [
                ("RETURN 1 AS x", 1),
                ("MATCH (a)-[:K]->(b) RETURN 1 AS x", 1),
                ("OPTIONAL MATCH (a)-[:K]->(b) RETURN 1 AS x", 1),
                ("FOR j IN [1, 2] RETURN j AS x", 2),
                ("LET y = m || 'a' RETURN 1 AS x", 1),
            ] {
                let text = format!(
                    "SELECT a, MAX(a.s) AS m FROM lpg MATCH (a:B) HAVING {having} NEXT {tail}"
                );
                assert_eq!(rows(&e, &text).len(), groups * each, "{text}");
            }
        }
    }
}

/// rmp #386: rows that share the charge of large values their batch no
/// longer holds, or never held, do not add up to a refusal.
#[test]
fn a_selective_operator_does_not_accumulate_charges() {
    isolated(
        "query::exec::flight_tests::a_selective_operator_does_not_accumulate_charges",
        || {
            let (_d, e) = chain(1);
            // Each batch ends with one string of 256 KiB; the row that
            // stays holds one character.
            let kept = "MATCH (z:Z {i: 0}) FOR i IN $p \
                        LET v = CASE WHEN i - (i / 2) * 2 = 1 THEN $s || 'x' ELSE 'y' END \
                        FILTER CHAR_LENGTH(v) = 1";
            for (name, text, n) in [
                ("filter", format!("{kept} RETURN i AS x"), 1_024),
                (
                    "FOR over a filter",
                    format!("{kept} FOR j IN [1] RETURN i AS x"),
                    1_024,
                ),
                (
                    "expand over a filter",
                    format!("{kept} MATCH (z)-[:K]->(b) RETURN i AS x"),
                    1_024,
                ),
                (
                    "apply over a filter",
                    format!("{kept} OPTIONAL MATCH (z)-[:K]->(b) RETURN i AS x"),
                    1_024,
                ),
                (
                    "repeat over a filter",
                    format!("{kept} MATCH (z)-[:K]->{{1,2}}(b) RETURN i AS x"),
                    1_024,
                ),
                (
                    "FOR over a large list per row",
                    "FOR i IN $p FOR x IN [$s || 'x'] RETURN CHAR_LENGTH(x) AS x".to_string(),
                    2_048,
                ),
                (
                    "FOR over lists without elements",
                    "FOR i IN $p FOR x IN CASE WHEN CHAR_LENGTH($s || 'x') = 0 \
                     THEN [1] ELSE [] END RETURN x"
                        .to_string(),
                    0,
                ),
                (
                    "expand of nodes without edges",
                    "MATCH (z:Z {i: 1}) FOR i IN $p LET v = $s || 'x' \
                     MATCH (z)-[:K]->(b) RETURN i AS x"
                        .to_string(),
                    0,
                ),
            ] {
                let r = bounded(&e, name, &text, &params(2_048, 256 << 10));
                assert_eq!(r.expect(name), n, "{name}");
            }
        },
    );
}

/// rmp #415: the value of an uncorrelated value query lives as long as the
/// statement, and so does its charge.
#[test]
fn a_kept_value_query_result_stays_charged() {
    const BYTES: usize = 1 << 20;
    let (_d, e) = chain(0);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(
        "FOR i IN $p RETURN CHAR_LENGTH(VALUE { RETURN $s || 'x' AS y }) AS n",
        &mut tx,
        &session(),
        &params(3_000, BYTES),
    )
    .unwrap();
    let mut n = 0;
    while let Some(b) = c.next_batch(&mut tx).unwrap() {
        n += b.len();
        drop(b);
        let charged = c.st.ledger.charged();
        assert!(charged > BYTES as u64, "{charged} B after {n} rows");
        // Once, not once per row.
        assert!(charged < 2 * BYTES as u64, "{charged} B after {n} rows");
    }
    assert_eq!(n, 3_000);
}

/// rmp #417: a loop of fewer rows than [`super::CHECK_EVERY`] checks the
/// status by the bytes it walks.
#[test]
fn a_loop_over_large_values_checks_the_status() {
    let (_d, e) = chain(0);
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let mut p = params(20, 2 << 20);
    p.insert("t".to_string(), Value::string(&"a".repeat(2 << 20)));
    p.insert(
        "l".to_string(),
        Value::List(vec![p["s"].clone(), Value::Int(1)].into()),
    );
    p.insert(
        "m".to_string(),
        Value::List(vec![p["t"].clone(), Value::Int(2)].into()),
    );
    for text in [
        // Built.
        "FOR i IN $p FILTER ($s || 'x') = 'x' RETURN i AS x",
        "FOR i IN $p FILTER UPPER($s) = 'x' RETURN i AS x",
        // Only walked.
        "FOR i IN $p FILTER CHAR_LENGTH($s) = i RETURN i AS x",
        "FOR i IN $p FILTER $s <> $t RETURN i AS x",
        "FOR i IN $p FILTER $l = $m RETURN i AS x",
        "FOR i IN $p FILTER NULLIF($s, $t) = 'x' RETURN i AS x",
        "FOR i IN $p FILTER CASE $s WHEN < $t THEN TRUE ELSE FALSE END RETURN i AS x",
        // Encoded.
        "FOR i IN $p RETURN DISTINCT $s AS x",
        "FOR i IN $p RETURN $s AS x ORDER BY x",
        "FOR i IN $p RETURN MAX($s) AS x",
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(text, &mut tx, &session(), &p).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let check: Check = Arc::new(move |_| {
            // The first call is the cursor's, before the first batch.
            if seen.fetch_add(1, Ordering::Relaxed) < 5 {
                Ok(())
            } else {
                Err(Error::new(codes::C25N14, "cancelled by the test"))
            }
        });
        c.set_check(check);
        let r = loop {
            match c.next_batch(&mut tx) {
                Ok(Some(_)) => {}
                Ok(None) => break None,
                Err(err) => break Some(err),
            }
        };
        let err = r.unwrap_or_else(|| {
            let n = calls.load(Ordering::Relaxed);
            panic!("{text}: ran to its end after {n} checks")
        });
        assert_eq!(err.code(), "25N14", "{text}: {err}");
    }
}

/// Returns three rows, the last two with a value nested past any stack.
struct Deep;

impl ReadProcedure for Deep {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let deep = || {
            let mut v = Value::Int(1);
            for _ in 0..1_000_000 {
                v = Value::List(vec![v].into());
            }
            Ok(vec![v])
        };
        Ok(Box::new(
            vec![Ok(vec![Value::Int(1)]), deep(), deep()].into_iter(),
        ))
    }
}

/// rmp #411: after a procedure's row is refused for its depth, the rows it
/// still holds are dropped without recursion too.
#[test]
fn the_rows_after_a_refused_one_are_dropped_without_recursion() {
    isolated(
        "query::exec::flight_tests::the_rows_after_a_refused_one_are_dropped_without_recursion",
        || {
            let (_d, e) = chain(0);
            let mut session = session();
            let procs = Procs::builtins();
            procs
                .registry
                .write()
                .unwrap()
                .register(Routine {
                    sig: Signature::new("test.deep", vec![], &["x"]),
                    body: Body::Read(Arc::new(Deep)),
                })
                .unwrap();
            session.procs = procs;
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = run("CALL test.deep()", &mut tx, &session, &Params::new()).unwrap();
            let err = loop {
                match c.next_batch(&mut tx) {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("the deep row was accepted"),
                    Err(err) => break err,
                }
            };
            assert_eq!(err.code(), "22N11", "{err}");
        },
    );
}

/// Returns `rows` rows of an integer and a string of `bytes`, each made when
/// it is asked for.
struct Large {
    rows: i64,
    bytes: usize,
}

impl ReadProcedure for Large {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let bytes = self.bytes;
        Ok(Box::new((0..self.rows).map(move |i| {
            Ok(vec![Value::Int(i), Value::string(&"a".repeat(bytes))])
        })))
    }
}

/// rmp #415: the large rows a procedure returns fill a batch by their bytes.
/// 1 024 rows of 256 KiB, 256 MiB in all, were refused with 51N73 under a
/// limit of 32 MiB that holds them a batch at a time. Their charge lasts as
/// long as a batch shares them: the rows a filter keeps, 64 MiB, stay within
/// the limit too.
#[test]
fn large_rows_of_a_procedure_end_their_batch() {
    const LIMIT: u64 = 32 << 20;
    const ROWS: i64 = 1024;
    let (_d, e) = chain(0);
    let mut session = session();
    let procs = Procs::builtins();
    procs
        .registry
        .write()
        .unwrap()
        .register(Routine {
            sig: Signature::new("test.large", vec![], &["i", "s"]),
            body: Body::Read(Arc::new(Large {
                rows: ROWS,
                bytes: 256 << 10,
            })),
        })
        .unwrap();
    session.procs = procs;
    // The test's wrapper refuses an empty batch of any operator, and encodes
    // every row it checks, which the heap of the second round leaves out.
    for asserting in [true, false] {
        e.core().asserting_ops.store(asserting, Ordering::Relaxed);
        for (text, step) in [
            ("CALL test.large() YIELD i, s RETURN i, s", 1),
            (
                "CALL test.large() YIELD i, s FILTER i - (i / 4) * 4 = 0 RETURN i, s",
                4,
            ),
        ] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.memory_limit = Some(LIMIT);
            let mut got = Vec::new();
            let heap = allocation_counter::measure(|| {
                let mut c = run(text, &mut tx, &session, &Params::new()).unwrap();
                while let Some(b) = c.next_batch(&mut tx).unwrap() {
                    assert!(!b.is_empty(), "{text}: an empty batch");
                    got.extend(b.rows().map(|r| r[0].clone()));
                }
            });
            let expected: Vec<Value> = (0..ROWS).step_by(step).map(Value::Int).collect();
            assert!(got == expected, "{text}: {} rows", got.len());
            println!("{text}: peak heap {} B", heap.bytes_max);
            assert!(
                asserting || heap.bytes_max <= LIMIT + (8 << 20),
                "{text}: peak heap {} B",
                heap.bytes_max
            );
        }
    }
}

/// What [`Reserving`] reserves.
const RESERVED: u64 = 8 << 20;

/// Reserves [`RESERVED`] bytes for the 3 000 rows it makes at once; the row
/// `fails` is an error.
struct Reserving {
    fails: Option<i64>,
}

impl ReadProcedure for Reserving {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.reserve(RESERVED)?;
        let rows: Vec<Result<Vec<Value>, Error>> = (0..3_000)
            .map(|i| {
                if Some(i) == self.fails {
                    Err(Error::new(codes::C22N11, "refused by the test"))
                } else {
                    Ok(vec![Value::Int(i)])
                }
            })
            .collect();
        Ok(Box::new(rows.into_iter()))
    }
}

/// rmp #415: what a routine reserves stays charged until the rows of its
/// call end, over all their batches. It was released when the second batch
/// was asked for, while the routine still held the rows. The end of the
/// rows, an error, the last row of a `LIMIT` and dropping the cursor release
/// it, and the calls of several input rows do not add up.
#[test]
fn what_a_routine_reserves_is_charged_until_its_rows_end() {
    let (_d, e) = chain(0);
    let mut session = session();
    let procs = Procs::builtins();
    for (name, fails) in [("test.held", None), ("test.fails", Some(2_500))] {
        procs
            .registry
            .write()
            .unwrap()
            .register(Routine {
                sig: Signature::new(name, vec![], &["i"]),
                body: Body::Read(Arc::new(Reserving { fails })),
            })
            .unwrap();
    }
    session.procs = procs;
    let params = Params::new();

    // Every batch but the last leaves rows in the routine's hands.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run("CALL test.held()", &mut tx, &session, &params).unwrap();
    let (mut n, mut batches) = (0, 0);
    while let Some(b) = c.next_batch(&mut tx).unwrap() {
        n += b.len();
        batches += 1;
        let held = tx.memory_held();
        assert_eq!(held >= RESERVED, n < 3_000, "{held} B after {n} rows");
    }
    assert_eq!(n, 3_000);
    assert!(batches >= 3, "{batches} batches");
    drop(c);

    // A LIMIT leaves the routine's rows unread: they go with its last row.
    let text = "CALL test.held() YIELD i RETURN i LIMIT 1500";
    let mut c = run(text, &mut tx, &session, &params).unwrap();
    let mut n = 0;
    while let Some(b) = c.next_batch(&mut tx).unwrap() {
        n += b.len();
        let held = tx.memory_held();
        assert_eq!(held >= RESERVED, n < 1_500, "{held} B after {n} rows");
    }
    assert_eq!(n, 1_500);
    drop(c);
    assert!(tx.memory_held() < RESERVED, "after the LIMIT");

    // A cursor dropped after its first batch.
    let mut c = run("CALL test.held()", &mut tx, &session, &params).unwrap();
    assert!(c.next_batch(&mut tx).unwrap().is_some());
    assert!(tx.memory_held() >= RESERVED);
    drop(c);
    assert!(tx.memory_held() < RESERVED, "after the drop");

    // One call at a time is charged.
    let text = "FOR x IN [1, 2, 3, 4] CALL test.held() YIELD i RETURN i";
    let mut c = run(text, &mut tx, &session, &params).unwrap();
    let mut n = 0;
    while let Some(b) = c.next_batch(&mut tx).unwrap() {
        n += b.len();
        let held = tx.memory_held();
        assert!(held < 2 * RESERVED, "{held} B after {n} rows");
    }
    assert_eq!(n, 12_000);
    assert!(c.peak_memory() < 2 * RESERVED, "{} B", c.peak_memory());
    drop(c);

    // An error releases it before the cursor is dropped: the call has ended
    // when its last rows are returned, before the error (rmp #523).
    let mut c = run("CALL test.fails()", &mut tx, &session, &params).unwrap();
    let mut n = 0;
    let err = loop {
        match c.next_batch(&mut tx) {
            Ok(Some(b)) => {
                n += b.len();
                let held = tx.memory_held();
                assert_eq!(held >= RESERVED, n < 2_500, "{held} B after {n} rows");
            }
            Ok(None) => panic!("the error was lost"),
            Err(err) => break err,
        }
    };
    assert_eq!(n, 2_500, "the rows before the error");
    assert_eq!(err.code(), "22N11", "{err}");
    assert!(tx.memory_held() < RESERVED, "after the error");
}

/// rmp #415, #417: a point search charges the matches it keeps, with the
/// point index and without. 60 000 matches, 16 bytes each, are returned
/// under a limit that holds them and refused with 51N73 under one that does
/// not; the heap stays within the limit and the allowance of a statement
/// (TS-08). They were kept as rows, some 90 bytes each, and not charged. A
/// search that finds nothing checks the status as it reads.
#[test]
fn a_point_search_charges_its_matches_and_can_be_stopped() {
    const MATCHES: i64 = 60_000;
    const HOLDS: u64 = 4 << 20;
    const REFUSES: u64 = 512 << 10;
    const ALLOWANCE: u64 = 8 << 20;
    let (_d, e) = chain(0);
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let at =
        |x: f64, y: f64| Value::Point(Box::new(Point::new(Srid::Cartesian2D, &[x, y]).unwrap()));
    for part in 0..6 {
        let points: Vec<Value> = (0..MATCHES / 6)
            .map(|i| at((i % 100) as f64, (i / 100 + 100 * part) as f64))
            .collect();
        let p = Params::from([("ps".to_string(), Value::List(points.into()))]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, "FOR p IN $ps INSERT (:P {loc: p})", &p).unwrap();
        tx.commit().unwrap();
    }
    let around = |x: f64, r: f64| {
        Params::from([
            ("c".to_string(), at(x, 0.0)),
            ("r".to_string(), Value::Float(r)),
        ])
    };
    let text = "CALL point.nodesWithinDistance('P', 'loc', $c, $r)";

    // Nothing within reach: the status is checked while the nodes are read.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(text, &mut tx, &session(), &around(1e6, 1.0)).unwrap();
    let calls = AtomicUsize::new(0);
    let check: Check = Arc::new(move |_| {
        if calls.fetch_add(1, Ordering::Relaxed) < 5 {
            Ok(())
        } else {
            Err(Error::new(codes::C25N14, "cancelled by the test"))
        }
    });
    c.set_check(check);
    let err = c
        .next_batch(&mut tx)
        .expect_err("the search was not stopped");
    assert_eq!(err.code(), "25N14", "{err}");
    drop(c);
    drop(tx);

    let mut found = Vec::new();
    for indexed in [false, true] {
        if indexed {
            let label = e.token(TokenKind::Label, "P").unwrap();
            let loc = e.token(TokenKind::PropertyKey, "loc").unwrap();
            let ix = e
                .create_index(
                    DEFAULT_GRAPH_ID,
                    SchemaKind::Point,
                    Entity::Node,
                    label,
                    &[loc],
                )
                .unwrap();
            e.wait_index(ix).unwrap();
        }
        for limit in [HOLDS, REFUSES] {
            // Records no reads, whose charge is not the matches'.
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            tx.memory_limit = Some(limit);
            let params = around(0.0, 1e9);
            // Its room is not the search's.
            let mut ids = Vec::with_capacity(MATCHES as usize);
            let mut end = Ok(());
            let mut charged = 0;
            let heap = allocation_counter::measure(|| {
                let mut c = run(text, &mut tx, &session(), &params).unwrap();
                end = loop {
                    match c.next_batch(&mut tx) {
                        Ok(Some(b)) => ids.extend(b.rows().map(|r| match (&r[0], &r[1]) {
                            (Value::Node(id), Value::Float(d)) => (*id, d.to_bits()),
                            r => panic!("not a match: {r:?}"),
                        })),
                        Ok(None) => break Ok(()),
                        Err(err) => break Err(err),
                    }
                };
                charged = c.peak_memory();
            });
            let what = format!("indexed: {indexed}, limit {limit} B");
            println!("{what}: {end:?}, peak heap {} B", heap.bytes_max);
            assert!(
                heap.bytes_max <= limit + ALLOWANCE,
                "{what}: peak heap {} B",
                heap.bytes_max
            );
            if limit == HOLDS {
                assert!(end.is_ok(), "{what}: {end:?}");
                assert_eq!(ids.len(), MATCHES as usize, "{what}");
                assert!(
                    charged >= 16 * MATCHES as u64,
                    "{what}: {charged} B charged"
                );
                ids.sort_unstable();
                found.push(ids);
            } else {
                let err = end.expect_err("the matches were not charged");
                assert_eq!(err.code(), "51N73", "{what}: {err}");
                assert!(ids.is_empty(), "{what}");
            }
        }
    }
    assert!(found[0] == found[1], "the index changes the matches");
}

/// rmp #382: the operand of `NULLIF` and of a simple `CASE` is bound once.
/// It was copied at each level: 35 levels made 2^35 expressions.
#[test]
fn nested_operands_are_bound_once() {
    isolated(
        "query::exec::flight_tests::nested_operands_are_bound_once",
        || {
            const N: i64 = 60;
            let (_d, e) = chain(0);
            let nullif = (1..=N).fold("a.i".to_string(), |x, i| format!("NULLIF({x}, {i})"));
            let case = (1..=N).fold("a.i".to_string(), |x, i| {
                format!("CASE {x} WHEN {i} THEN -1 WHEN IS NULL THEN -2 ELSE 0 END")
            });
            for x in [nullif, case] {
                let text = format!("MATCH (a:Z) RETURN {x} AS x");
                assert_eq!(rows(&e, &text), [[Value::Int(0)]], "{text}");
            }
        },
    );
}

/// TS-20 Labels: a `SET` or `REMOVE` item names a node or an edge variable,
/// and a label item a node variable, also when the name of the label or the
/// property is new to the database.
#[test]
fn an_item_on_another_kind_of_variable_is_refused() {
    let (_d, e) = chain(1);
    for text in [
        "MATCH ()-[t:K]->() REMOVE t:Missing",
        "MATCH ()-[t:K]->() REMOVE t:K",
        "MATCH ()-[t:K]->() SET t:Missing",
        "MATCH (n:Z) LET v = n.i REMOVE v.missing",
        "MATCH (n:Z) LET v = n.i SET v.missing = 1",
        "MATCH (n:Z) LET v = n.i INSERT (v)-[:K]->(:Z)",
        "MATCH (n:Z) LET v = n.i LET w = v REMOVE w.missing",
        "MATCH (n:Z) LET v = n.i + 1 SET v.missing = 1",
        "MATCH (n:Z) LET v = n.i > 0 SET v.missing = 1",
    ] {
        assert_eq!(error(&e, text).code(), "42000", "{text}");
    }
    // A field of a record may hold one, so the row decides.
    let field = "MATCH (n:Z) LET r = {n: n, i: 1} LET v = r.i SET v.missing = 1";
    assert_eq!(error(&e, field).code(), "22G03");
    rows(
        &e,
        "MATCH (n:Z) LET r = {n: n, i: 1} LET v = r.n REMOVE v.missing",
    );
    // On an element, an unknown name changes nothing.
    rows(
        &e,
        "MATCH (n:Z)-[t:K]->() REMOVE n:Missing, n.missing, t.missing",
    );
}

/// rmp #427 (a): the argument rows that stopped subqueries left on the
/// statement's stack grew its memory with the number of evaluations. Each
/// subquery has more rows than a batch, so its `Apply` is stopped before its
/// end. Under snapshot isolation, since a serializable transaction records
/// what each evaluation reads (TS-15), which grows with their number.
#[test]
fn stopped_subqueries_hold_no_memory() {
    let (_d, e) = chain(super::BATCH + 100);
    let text = "FOR i IN $p FILTER EXISTS { MATCH (b:Z), (c:Z) RETURN 1 AS y } RETURN i AS x";
    let run = |n| peak(&e, Isolation::Snapshot, text, &params(n, 0));
    let few = run(1_024);
    let many = run(5 * 1_024);
    // One row of the frame, at least five slots of 24 bytes and its vector,
    // per evaluation left behind would be 576 KiB.
    assert!(many < few + (256 << 10), "{few} B, then {many} B");
}

/// rmp #415: a row read back from a spill is charged for its decoded values.
/// A list of small integers takes 24 bytes an element, and three times that
/// while it is decoded, against 2 encoded, and only the 2 were charged. The
/// list of 100 000 fits and comes back from every operator that spills rows;
/// decoding the one of 600 000 would take more than the limit.
#[test]
fn lists_of_small_integers_read_back_from_a_spill_are_charged() {
    isolated(
        "query::exec::flight_tests::lists_of_small_integers_read_back_from_a_spill_are_charged",
        || {
            let (_d, e) = chain(0);
            *e.core().spill_quota_override.lock().unwrap() = Some(crate::storage::sort::MIN_MEMORY);
            for (name, text, rows, sorts) in [
                (
                    "sort",
                    "FOR i IN [2, 1] LET x = $p RETURN i, x ORDER BY i",
                    2,
                    true,
                ),
                (
                    "top",
                    "FOR i IN [2, 1] LET x = $p RETURN i, x ORDER BY i LIMIT 5",
                    2,
                    true,
                ),
                (
                    "distinct",
                    "FOR i IN [1, 2, 1] LET x = $p || [i] RETURN DISTINCT x",
                    2,
                    true,
                ),
                (
                    "aggregation",
                    "FOR i IN [1, 2, 1] LET x = $p RETURN i, MAX(x) AS m",
                    2,
                    true,
                ),
                (
                    "write",
                    "MATCH (a:Z) FOR i IN [1, 2] LET x = $p SET a.i = i RETURN x",
                    2,
                    false,
                ),
            ] {
                for n in [100_000, 600_000] {
                    let p = Params::from([(
                        "p".to_string(),
                        Value::List((0..n).map(|i| Value::Int(i % 100)).collect()),
                    )]);
                    let runs = spy::RUNS.with(std::cell::Cell::get);
                    let r = bounded(&e, &format!("{name} of {n}"), text, &p);
                    if n == 100_000 {
                        assert_eq!(r.unwrap(), rows, "{name}");
                        let wrote = spy::RUNS.with(std::cell::Cell::get) > runs;
                        assert_eq!(wrote, sorts, "{name}: runs written");
                    }
                }
            }
        },
    );
}

/// rmp #415: a group of a sorted aggregation is charged for the `MIN` it
/// holds, not for each one it held. Every row replaces the value, by turns
/// with a list of 2 000 integers and with one of a single integer; the
/// growths alone add up to 72 MB, over the limit of 32 MiB.
#[test]
fn a_minimum_that_changes_size_is_charged_once() {
    isolated(
        "query::exec::flight_tests::a_minimum_that_changes_size_is_charged_once",
        || {
            let (_d, e) = chain(0);
            *e.core().spill_quota_override.lock().unwrap() = Some(crate::storage::sort::MIN_MEMORY);
            let list = |v: Vec<i64>| Value::List(v.into_iter().map(Value::Int).collect());
            let p = Params::from([
                ("p".to_string(), list(vec![1; 2_000])),
                ("r".to_string(), list((0..3_000).rev().collect())),
            ]);
            let text = "FOR k IN $r \
                        LET g = 1, x = CASE WHEN k - (k / 2) * 2 = 0 THEN [k] || $p ELSE [k] END \
                        RETURN g, MIN(x) AS m";
            let sorted = spy::SORTED_MODES.with(std::cell::Cell::get);
            let r = bounded(&e, "alternating minimum", text, &p);
            assert_eq!(r.unwrap(), 1);
            assert!(spy::SORTED_MODES.with(std::cell::Cell::get) > sorted);
        },
    );
}

/// rmp #415: a sorted distinct and a sorted aggregation keep a copy of the
/// last key they read, which may hold a large value. Keys of 512 KiB fit,
/// with each row once in the result; those of 6 MiB stay within the limit or
/// are refused.
#[test]
fn large_keys_of_a_sorted_mode_stay_within_the_limit() {
    isolated(
        "query::exec::flight_tests::large_keys_of_a_sorted_mode_stay_within_the_limit",
        || {
            let (_d, e) = chain(0);
            *e.core().spill_quota_override.lock().unwrap() = Some(crate::storage::sort::MIN_MEMORY);
            for bytes in [512 << 10, 6 << 20] {
                for text in [
                    "FOR i IN [1, 2, 1, 2] RETURN DISTINCT [$s, i] AS k",
                    "FOR i IN [1, 2, 1, 2] LET k = [$s, i] \
                     RETURN k, COUNT(DISTINCT i) AS c, MAX([$s, i]) AS m",
                    "FOR i IN [1, 2, 1, 2] LET k = [$s, i] \
                     RETURN k, COLLECT_LIST(DISTINCT [$s, i]) AS l",
                ] {
                    let sorted = spy::SORTED_MODES.with(std::cell::Cell::get);
                    let r = bounded(&e, &format!("{text} of {bytes} B"), text, &params(1, bytes));
                    if bytes == 512 << 10 {
                        assert_eq!(r.unwrap(), 2, "{text}");
                        assert!(spy::SORTED_MODES.with(std::cell::Cell::get) > sorted);
                    }
                }
            }
        },
    );
}

/// rmp #415: what a row took while it was decoded does not count beside the
/// workspace that keeps it. The statement's reservation outlives its charges,
/// and a workspace was refused memory that nothing used.
#[test]
fn ended_charges_leave_their_memory_to_a_workspace() {
    let (_d, e) = chain(0);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let held = tx.memory_held();
    tx.memory_limit = Some(held + (1 << 20));
    let mut st = super::spill_tests::state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mark = cx.mark();
    cx.build(700 << 10).unwrap();
    let mut ws = Workspace::default();
    let refused = ws.must_grow(&mut cx, 600 << 10).unwrap_err();
    assert_eq!(refused.status(), codes::C51N73, "both are in use");
    cx.forget(mark);
    // An operator that can spill leaves it to the next rows, which cannot.
    *e.core().spill_quota_override.lock().unwrap() = Some(1 << 20);
    assert!(!ws.try_grow(&mut cx, 600 << 10).unwrap());
    cx.build(700 << 10).unwrap();
    cx.forget(mark);
    // One that cannot takes it.
    ws.must_grow(&mut cx, 600 << 10).unwrap();
    assert_eq!(cx.tx.memory_held(), held + (600 << 10));
    // The other way: the room of rows that ended.
    ws.give_back(500 << 10);
    ws.trim();
    assert_eq!(ws.reserved(), 100 << 10);
    cx.build(700 << 10).unwrap();
}

/// rmp #433: large lists of small integers pass through the operators that
/// encode their rows. The sort's list takes three tenths of the limit
/// decoded, near the most that its read-back, charged at three times the
/// list, allows. The other two were refused with 51N73 from 280 000 and
/// 230 000 integers on: the buffers of the row and of the key were each
/// charged at twice the decoded size.
#[test]
fn lists_of_small_integers_are_charged_as_they_are_encoded() {
    isolated(
        "query::exec::flight_tests::lists_of_small_integers_are_charged_as_they_are_encoded",
        || {
            let (_d, e) = chain(0);
            let mut failures = Vec::new();
            for (text, n, rows) in [
                (
                    "FOR i IN [3, 1, 2] RETURN i, $p || [i] AS x ORDER BY i",
                    420_000,
                    3,
                ),
                (
                    "FOR i IN [3, 1, 2] RETURN DISTINCT $p || [i] AS x",
                    380_000,
                    3,
                ),
                (
                    "FOR i IN [3, 1, 2] RETURN COUNT(DISTINCT $p || [i]) AS c",
                    330_000,
                    1,
                ),
            ] {
                let list = (0..n).map(|i| Value::Int(i % 100)).collect();
                let p = Params::from([("p".to_string(), Value::List(list))]);
                match bounded(&e, &format!("{text}, {n} integers"), text, &p) {
                    Ok(n) => assert_eq!(n, rows, "{text}"),
                    Err(err) => failures.push(format!("{text}: {err}")),
                }
            }
            assert!(failures.is_empty(), "{failures:?}");
        },
    );
}

/// The bytes the probe of [`most_uncharged`] allocates when nothing is
/// charged: more than a statement of these tests holds.
const PROBE: u64 = 1 << 30;

/// The most heap that `text` holds at a status check beyond what it has
/// reserved from the cap. Each check allocates, for a moment, [`PROBE`] less
/// the bytes reserved, so the peak passes [`PROBE`] by what is held and not
/// reserved.
fn most_uncharged(e: &Engine, text: &str, params: &Params) -> u64 {
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let accountant = e.core().accountant.clone();
    let before = accountant.used();
    let check: Check = Arc::new(move |_| {
        let reserved = accountant.used().saturating_sub(before);
        let probe = Vec::<u8>::with_capacity((PROBE - reserved) as usize);
        std::hint::black_box(&probe);
        Ok(())
    });
    let heap = allocation_counter::measure(|| {
        let mut c = run(text, &mut tx, &session(), params).unwrap();
        c.set_check(check);
        while c.next_batch(&mut tx).unwrap().is_some() {}
    });
    heap.bytes_max.saturating_sub(PROBE)
}

/// rmp #433: the buffers that hold the encoding of a row of 8 MiB are freed
/// before their charge ends. `Top`, `Distinct` and the sorted aggregation
/// kept them, uncharged, into the next rows. Those are large enough for a
/// status check each, where the probe measures.
#[test]
fn a_large_row_leaves_no_uncharged_buffer() {
    let (_d, e) = db_with_cap(256 << 20);
    *e.core().spill_quota_override.lock().unwrap() = Some(crate::storage::sort::MIN_MEMORY);
    // The first row holds `bytes`, the others 1.5 MiB.
    let first = |bytes| {
        Params::from([
            ("l".to_string(), Value::string(&"a".repeat(bytes))),
            ("m".to_string(), Value::string(&"b".repeat(3 << 19))),
        ])
    };
    let rows = "FOR i IN [1, 2, 3, 4] LET x = CASE WHEN i = 1 THEN $l ELSE $m END ";
    let mut failures = Vec::new();
    for (name, tail) in [
        ("sort", "RETURN i, x ORDER BY x"),
        ("top", "RETURN i, x ORDER BY x LIMIT 3"),
        ("distinct", "RETURN DISTINCT i, x"),
        ("aggregation", "RETURN x, i, COUNT(*) AS c"),
        (
            "aggregation of distinct values",
            "RETURN i, COUNT(DISTINCT x) AS c",
        ),
        ("aggregation of a minimum", "RETURN i, MIN(x) AS c"),
    ] {
        let text = format!("{rows}{tail}");
        let usual = most_uncharged(&e, &text, &first(3 << 19));
        let bytes = most_uncharged(&e, &text, &first(8 << 20));
        println!("{name}: {bytes} B held and not reserved, {usual} B without the large row");
        // What a statement holds besides its buffers is the same in both.
        if usual > 256 << 10 || bytes > usual + (64 << 10) {
            failures.push((name, bytes, usual));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// rmp #433: an enumeration makes the row of a path from the path itself.
/// It made one more copy of the path first, only to drop it. The paths
/// of a chain of `n` edges have `n * n` elements together, 8 bytes each;
/// what a run allocates besides grows with `n`.
#[test]
fn the_row_of_a_path_is_made_from_the_path() {
    let total = |n: usize| {
        let (_d, e) = chain(n);
        e.core().asserting_ops.store(false, Ordering::Relaxed);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut rows = 0;
        let heap = allocation_counter::measure(|| {
            let text = "MATCH p = (a:Z {i: 0})-[:K]->{1,}(b) RETURN p";
            let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
            while let Some(b) = c.next_batch(&mut tx).unwrap() {
                rows += b.len();
            }
        });
        assert_eq!(rows, n);
        heap.bytes_total
    };
    let n = 600;
    let (one, two) = (total(n), total(2 * n));
    // What grows with `n` goes, and `4 n^2 - 2 n^2` elements stay.
    let copies = (two - 2 * one) as f64 / (16 * n * n) as f64;
    println!("{one} B, {two} B: {copies:.2} copies of each path");
    assert!(copies < 4.4, "{copies:.2} copies of each path");
}
