//! Tests of writes near the transaction's memory limit (FR-LIM-007, rmp
//! #455): a transaction that writes more than its limit moves its writes to
//! temporary storage and commits, whichever reservation meets the limit
//! first: the write set's, a lock's, a write key's, a cursor's or an
//! operator's. Before the fix only the write set's own did, so the outcome
//! depended on the limit without order: 40 statements of 1 500 nodes
//! committed at 2, 6 and 16 MiB and failed with 51N73 at 4 and 8 MiB.

use std::fmt::Write;
use std::path::Path;

use super::bounds_tests::isolated;
use super::tests::support::{rows, session};
use super::{Params, run};
use crate::error::Error;
use crate::storage::engine::Engine;
use crate::sync::atomic::Ordering;
use crate::test_support::OWNER;
use crate::tx::tests::{db_with_cap, reopen};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

const CAP: u64 = 64 << 20;
const MIB: u64 = 1 << 20;

/// What a statement may hold beyond the limit (TS-08 Allowance of a
/// statement).
const ALLOWANCE: u64 = 8 << 20;

/// `$ids`: the `n` integers from `from`; `$p`: a string of 200 bytes.
fn params(from: i64, n: i64) -> Params {
    Params::from([
        (
            "ids".to_string(),
            Value::List((from..from + n).map(Value::Int).collect()),
        ),
        ("p".to_string(), Value::string(&"s".repeat(200))),
    ])
}

const NODES: &str = "FOR i IN $ids INSERT (:B {i: i, p: $p})";
const PAIRS: &str = "FOR i IN $ids INSERT (:B {i: i, p: $p})-[:E {i: i}]->(:C {i: i})";

/// Runs `text` to its end; the transaction holds at most `limit` bytes at
/// every batch.
pub(super) fn exec(
    tx: &mut Transaction,
    text: &str,
    p: &Params,
    limit: u64,
) -> Result<usize, Error> {
    let mut c = run(text, tx, &session(), p)?;
    let mut n = 0;
    while let Some(b) = c.next_batch(tx)? {
        n += b.len();
        assert!(tx.memory_held() <= limit, "{text}: {}", tx.memory_held());
    }
    let peak = c.peak_memory();
    assert!(peak <= limit, "{text}: a peak of {peak} bytes at {limit}");
    Ok(n)
}

pub(super) fn count(e: &Engine, pattern: &str) -> i64 {
    match rows(e, &format!("MATCH {pattern} RETURN COUNT(*) AS n"))[..] {
        [ref r] => match r[..] {
            [Value::Int(n)] => n,
            ref other => panic!("{other:?}"),
        },
        ref other => panic!("{other:?}"),
    }
}

/// Reopens the database at `dir` after `e` and checks its integrity.
pub(super) fn reopened(e: Engine, dir: &Path) -> Engine {
    drop(e);
    let e = reopen(dir);
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    e
}

/// The transaction of the power-loss workload `spill`: 12 MB in 40
/// statements at a limit of 8 MiB. It commits, every node is there after a
/// reopen, and the heap of its thread stays within the limit and the
/// allowance of TS-08.
#[test]
fn a_transaction_larger_than_its_limit_spills_and_commits() {
    isolated(
        "query::exec::write_limit_tests::a_transaction_larger_than_its_limit_spills_and_commits",
        || {
            const LIMIT: u64 = 8 * MIB;
            let (d, e) = db_with_cap(CAP);
            // The test's wrapper encodes every row it checks.
            e.core().asserting_ops.store(false, Ordering::Relaxed);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.memory_limit = Some(LIMIT);
            let heap = allocation_counter::measure(|| {
                for k in 0..40 {
                    let r = exec(&mut tx, NODES, &params(k * 1500, 1500), LIMIT);
                    r.unwrap_or_else(|e| panic!("statement {k}: {e}"));
                }
            });
            println!("peak heap {} B at a limit of {LIMIT} B", heap.bytes_max);
            assert!(heap.bytes_max <= LIMIT + ALLOWANCE, "{}", heap.bytes_max);
            assert!(tx.writes.spilled(), "the write set spilled");
            tx.commit().unwrap();
            let e = reopened(e, d.path());
            assert_eq!(count(&e, "(n:B)"), 60_000);
        },
    );
}

/// Every form of write, at limits of 2, 4 and 8 MiB, with more to write
/// than the limit holds: one `INSERT`, `SET`, `DELETE` and `DETACH DELETE` of
/// all rows, and edges. Each commits, and a reopen finds its result.
#[test]
fn every_form_of_write_commits_at_every_limit() {
    // Rows for each MiB of the limit: nodes, and pairs of nodes with an edge,
    // which take more each.
    const N: i64 = 2_500;
    const P: i64 = 1_250;
    let forms = [
        ("insert", N, "", NODES, (N, 0)),
        ("set", N, NODES, "MATCH (n:B) SET n.p = n.p || 'x'", (N, 0)),
        ("delete", N, NODES, "MATCH (n:B) DELETE n", (0, 0)),
        ("edges", P, "", PAIRS, (P, P)),
        ("detach", P, PAIRS, "MATCH (n:B) DETACH DELETE n", (0, 0)),
        (
            "edge delete",
            P,
            PAIRS,
            "MATCH ()-[e:E]->() DELETE e",
            (P, 0),
        ),
    ];
    let mut failed = Vec::new();
    for (name, n, setup, text, (nodes, edges)) in forms {
        for limit in [2, 4, 8] {
            let (d, e) = db_with_cap(CAP);
            e.core().asserting_ops.store(false, Ordering::Relaxed);
            let p = params(0, n * limit);
            if !setup.is_empty() {
                let mut tx = e.begin(Isolation::Snapshot).unwrap();
                exec(&mut tx, setup, &p, u64::MAX).unwrap();
                tx.commit().unwrap();
            }
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.memory_limit = Some(limit as u64 * MIB);
            match exec(&mut tx, text, &p, limit as u64 * MIB) {
                Ok(_) => {
                    assert!(tx.writes.spilled(), "{name} at {limit} MiB: too small");
                    tx.commit().unwrap();
                    let e = reopened(e, d.path());
                    let got = (count(&e, "(n:B)"), count(&e, "()-[e:E]->()"));
                    assert_eq!(got, (nodes * limit, edges * limit), "{name} at {limit} MiB");
                }
                Err(err) => failed.push(format!("{name} at {limit} MiB: {err}")),
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Statements that need memory of their own run after writes that filled
/// the limit: a sort, a distinct and a scan, whose operators and cursors
/// ask for memory that the write set then gives back.
#[test]
fn a_statement_after_writes_that_fill_the_limit_runs() {
    const N: i64 = 20_000;
    let (d, e) = db_with_cap(CAP);
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    for limit in 2..=8 {
        let limit = limit * MIB;
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.memory_limit = Some(limit);
        // One batch of writes more at a time, so that some statement starts
        // with the write set at the limit.
        for k in 0..8 {
            exec(&mut tx, NODES, &params(k * N / 8, N / 8), limit).unwrap();
            for text in [
                "MATCH (n:B) RETURN n.i AS i, n.p AS p ORDER BY i DESC",
                "MATCH (n:B) RETURN DISTINCT n.i AS i, n.p AS p",
            ] {
                let n = exec(&mut tx, text, &Params::new(), limit);
                let n = n.unwrap_or_else(|e| panic!("{text} at {limit}, step {k}: {e}"));
                assert_eq!(n as i64, (k + 1) * N / 8, "{text}");
            }
        }
        tx.abort();
    }
    let e = reopened(e, d.path());
    assert_eq!(count(&e, "(n:B)"), 0);
}

/// A transactional import with a memory limit commits more than the limit
/// holds: the identifier maps, which spill, need their minimum while the
/// write set holds the rest.
#[test]
fn a_transactional_import_commits_at_every_limit() {
    use crate::ops::bulk::{ImportRequest, InputFile, import};
    const N: usize = 20_000;
    let files = crate::test_support::graph_dir();
    let mut csv = String::from(":ID,i:long,p:string,:LABEL\n");
    for i in 0..N {
        writeln!(csv, "{i},{i},{},B", "s".repeat(200)).unwrap();
    }
    std::fs::write(files.path().join("n.csv"), csv).unwrap();
    for limit in [1, 2, 4] {
        let (d, e) = db_with_cap(CAP);
        let nodes = vec![InputFile::new("n.csv")];
        let report = format!("report-{limit}");
        let req = ImportRequest::csv("/public/lpg", files.path(), nodes, Vec::new(), &report);
        let n = import::run(&e, &req, OWNER, Some(limit * MIB), &|_| Ok(()));
        let n = n.unwrap_or_else(|err| panic!("{limit} MiB: {err}"));
        assert_eq!(n.nodes, N as u64);
        let e = reopened(e, d.path());
        assert_eq!(count(&e, "(n:B)"), N as i64, "{limit} MiB");
    }
}
