//! rmp #219: the projection build's parallel snapshot scans
//! ([`crate::tx::parscan`]) give the arrays, the read set and the entry
//! counts of the serial scans at every `concurrency`; a transaction that
//! wrote to a tree scans it serially and sees its own writes; concurrent
//! committers meet the same serialization outcome.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::mem::Mem;
use super::projection::{self, Any, Arrays, Orientation, Spec};
use crate::error::Error;
use crate::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
use crate::storage::counters;
use crate::test_support::algo::{AllowAll, drain, param, record, rows};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::tx::conflict::Interval;
use crate::tx::parscan;
use crate::types::Value;
use crate::{Database, Options, Parameters, Session, TransactionOptions};

/// What one build saw.
#[derive(Debug, PartialEq)]
struct Seen {
    arrays: Arrays,
    /// The transaction's read set after the build.
    reads: BTreeMap<u64, Vec<Interval>>,
    /// `entries_read` and the thread's entry counter, added by the build.
    entries_read: u64,
    entries: u64,
}

/// A read-only procedure that builds the projection of `spec` at the
/// `concurrency` of its argument in the caller's transaction.
struct ScanProbe {
    spec: Spec,
    /// Each build: what it saw, and the parallel scans and ranges it ran.
    out: Mutex<Vec<(Seen, (u64, u64))>>,
}

impl ReadProcedure for ScanProbe {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let Value::Int(c) = args[0] else {
            panic!("an integer concurrency");
        };
        let g = cx.st.graphs[cx.graph];
        let (entries, read, runs) = (
            counters::current().entries,
            cx.tx.entries_read,
            parscan::runs(),
        );
        let mut mem = Mem::new(cx.tx, cx.st);
        let Any::Small(p) =
            projection::build(&mut mem, &g, &self.spec, Orientation::Natural, c as usize)?
        else {
            panic!("a small projection");
        };
        let arrays = Arrays::of(&p);
        drop(p);
        drop(mem);
        let after = parscan::runs();
        let seen = Seen {
            arrays,
            reads: cx.tx.reads.all_intervals().clone(),
            entries_read: cx.tx.entries_read - read,
            entries: counters::current().entries - entries,
        };
        self.out
            .lock()
            .unwrap()
            .push((seen, (after.0 - runs.0, after.1 - runs.1)));
        Ok(Box::new(std::iter::empty()))
    }
}

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

async fn new_db() -> (tempfile::TempDir, Database, Session) {
    let dir = graph_dir();
    let db = Database::create(
        dir.path(),
        no_flush(),
        64 << 20,
        OWNER,
        Options::new(Arc::new(AllowAll)),
    )
    .await
    .expect("create");
    let s = db.session(OWNER, None, None).await.expect("session");
    (dir, db, s)
}

/// A graph whose node, adjacency and edge trees span several leaves
/// (inner roots, so the scans cut ranges): 3 000 pairs of `:A` nodes with
/// an edge each way, a hub with 2 000 more edges (its adjacency entries
/// share one 8-byte prefix) and 500 `:B` nodes the label filter drops.
async fn graph(s: &Session) {
    let xs = Value::List(
        (0..3000)
            .map(|k| record(&[("k", Value::Int(k)), ("c", Value::Int(k % 7))]))
            .collect::<Vec<_>>()
            .into(),
    );
    rows(
        s,
        "FOR x IN $xs INSERT (a:A {k: x.k, w: x.k * 2})-[:R {cap: x.c}]->(b:A {k: x.k + 100000}), \
         (b)-[:R {cap: 1}]->(a)",
        param("xs", xs),
    )
    .await
    .unwrap();
    rows(
        s,
        "MATCH (h:A {k: 0}), (x:A) WHERE x.k < 2000 INSERT (h)-[:R {cap: 2}]->(x)",
        Parameters::new(),
    )
    .await
    .unwrap();
    let bs = Value::List((0..500).map(Value::Int).collect::<Vec<_>>().into());
    rows(s, "FOR k IN $ks INSERT (:B {k: k})", param("ks", bs))
        .await
        .unwrap();
}

fn spec() -> Spec {
    Spec {
        labels: Some(vec!["A".into()]),
        types: Some(vec!["R".into()]),
        edge_props: vec!["cap".into()],
        node_props: vec!["w".into()],
        ..Spec::default()
    }
}

fn register(db: &Database) -> Arc<ScanProbe> {
    let p = Arc::new(ScanProbe {
        spec: spec(),
        out: Mutex::new(Vec::new()),
    });
    db.register_procedure(
        Signature::new("scan_probe", vec![Parameter::new("c")], &[]),
        p.clone(),
    )
    .unwrap();
    p
}

/// (a), (b): a build at `concurrency` 2, 3 and 16, each in a transaction
/// of its own, gives the arrays, the read set, `entries_read` and the
/// entry counter of the build at 1; the parallel builds ran a parallel
/// scan of each of the three trees, cut into more than one range.
#[test]
fn parallel_scans_read_what_the_serial_scans_read() {
    current(async {
        let (_d, db, s) = new_db().await;
        graph(&s).await;
        let probe = register(&db);
        for c in [1, 2, 3, 16] {
            // In an explicit transaction: the implicit transaction of a read
            // statement keeps no read set (FR-TX-010, rmp #243).
            rows(
                &s,
                "START TRANSACTION CALL scan_probe($c) COMMIT",
                param("c", Value::Int(c)),
            )
            .await
            .unwrap();
        }
        let out = std::mem::take(&mut *probe.out.lock().unwrap());
        let (serial, runs) = &out[0];
        assert_eq!(*runs, (0, 0), "concurrency 1 scans serially");
        assert_eq!(serial.arrays.ids.len(), 6000, "the :A nodes");
        assert_eq!(serial.arrays.edge_ids.len(), 8000);
        // One interval from the first key on, per tree scanned.
        let whole = Interval {
            lo: Vec::new(),
            hi: None,
        };
        assert!(
            serial
                .reads
                .values()
                .filter(|v| **v == [whole.clone()])
                .count()
                >= 3,
            "{:?}",
            serial.reads
        );
        for (c, (seen, runs)) in [2, 3, 16].iter().zip(&out[1..]) {
            assert_eq!(seen, serial, "concurrency {c}");
            assert_eq!(
                runs.0, 3,
                "concurrency {c}: the node, adjacency and edge trees"
            );
            assert!(runs.1 > 3, "concurrency {c}: ranges {}", runs.1);
        }
    });
}

/// (c): in a transaction that wrote to a tree, the build reads that tree
/// serially through its cursor and sees the write, and reads the trees it
/// did not write in parallel; its arrays equal the serial build's in the
/// same transaction.
#[test]
fn a_transaction_that_wrote_scans_its_own_writes() {
    current(async {
        let (_d, db, s) = new_db().await;
        graph(&s).await;
        let probe = register(&db);
        // A new isolated node: only the node tree is written.
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        drain(
            t.execute("INSERT (:A {k: -1, w: 7})", Parameters::new())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        for c in [16, 1] {
            drain(
                t.execute("CALL scan_probe($c)", param("c", Value::Int(c)))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        }
        t.rollback().await.unwrap();
        // A new edge between existing nodes.
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        drain(
            t.execute(
                "MATCH (a:A {k: 1}), (b:A {k: 2}) INSERT (a)-[:R {cap: 9}]->(b)",
                Parameters::new(),
            )
            .await
            .unwrap(),
        )
        .await
        .unwrap();
        for c in [16, 1] {
            drain(
                t.execute("CALL scan_probe($c)", param("c", Value::Int(c)))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        }
        t.rollback().await.unwrap();
        let out = std::mem::take(&mut *probe.out.lock().unwrap());
        let [(node16, r16), (node1, _), (edge16, e16), (edge1, _)] = &out[..] else {
            panic!("four builds");
        };
        assert_eq!(node16.arrays, node1.arrays);
        assert_eq!(node1.arrays.ids.len(), 6001, "the new node is seen");
        assert_eq!(
            *r16,
            (2, r16.1),
            "the node tree serially, the adjacency and edge trees in parallel"
        );
        assert_eq!(edge16.arrays, edge1.arrays);
        assert_eq!(edge1.arrays.edge_ids.len(), 8001, "the new edge is seen");
        let cap = edge1.arrays.edge_props[0]
            .iter()
            .filter(|b| f64::from_bits(**b) == 9.0)
            .count();
        assert_eq!(cap, 1, "its property is read from the write set");
        assert_eq!(
            e16.0, 1,
            "the adjacency and edge trees the edge wrote serially, the node tree in parallel"
        );
    });
}

/// (d): a transaction that ran an algorithm at `concurrency` 1 or 16 and
/// then wrote meets the same outcome at commit: a serialization failure
/// (25N11) when another transaction changed a node it projected and
/// committed first, and a commit when the other transaction changed only
/// an edge property the projection did not read.
#[test]
fn concurrent_committers_meet_the_same_conflicts() {
    current(async {
        let (_d, db, s1) = new_db().await;
        graph(&s1).await;
        let s2 = db.session(OWNER, None, None).await.expect("session");
        let mut outcomes = Vec::new();
        for c in [1, 16] {
            let mut row = Vec::new();
            for (i, other) in [
                "MATCH (n:A {k: $k}) SET n.w = 0",
                "MATCH (:A {k: $k})-[e:R]->() SET e.cap = 99",
            ]
            .into_iter()
            .enumerate()
            {
                let t1 = s1.begin(TransactionOptions::default()).await.unwrap();
                let config = record(&[
                    ("concurrency", Value::Int(c)),
                    ("nodeLabels", Value::List(vec![Value::string("A")].into())),
                ]);
                drain(
                    t1.execute("CALL gds.wcc.stream($c)", param("c", config))
                        .await
                        .unwrap(),
                )
                .await
                .unwrap();
                let t2 = s2.begin(TransactionOptions::default()).await.unwrap();
                let k = Value::Int(10 * c + i as i64);
                drain(t2.execute(other, param("k", k)).await.unwrap())
                    .await
                    .unwrap();
                t2.commit().await.unwrap();
                drain(
                    t1.execute("INSERT (:Audit)", Parameters::new())
                        .await
                        .unwrap(),
                )
                .await
                .unwrap();
                row.push(t1.commit().await.err().map(|e| e.code()));
            }
            outcomes.push(row);
        }
        assert_eq!(outcomes[0], [Some("25N11"), None], "concurrency 1");
        assert_eq!(outcomes[1], outcomes[0], "concurrency 16");
    });
}

/// A read-only procedure that runs a parallel scan of the adjacency tree
/// while every pool thread is busy, its status check failing from the
/// start, and records what it saw.
struct StopProbe {
    /// Whether the check failed before the pool's threads were freed, the
    /// chunks `work` read, and whether the scan returned the check's error.
    out: Mutex<Option<(bool, usize, bool)>>,
}

impl ReadProcedure for StopProbe {
    fn call(&self, cx: &mut ReadContext<'_>, _args: &[Value]) -> Result<Rows, Error> {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let g = cx.st.graphs[cx.graph];
        let ps = cx.tx.par_scan(g.adj, true)?.expect("a parallel scan");
        let pool = crate::workers::pool().expect("the pool");
        // Every pool thread busy until `free` is set, 300 ms from now.
        let free = Arc::new(AtomicBool::new(false));
        for _ in 0..pool.current_num_threads() {
            let free = free.clone();
            pool.spawn(move || {
                while !free.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
        }
        let timer = {
            let free = free.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                free.store(true, Ordering::Relaxed);
            })
        };
        let early = AtomicBool::new(false);
        let chunks = AtomicUsize::new(0);
        let tasks = crate::workers::Tasks::new(4);
        let r = ps.run(
            pool,
            &tasks,
            4,
            64,
            1 << 20,
            || {
                early.fetch_or(!free.load(Ordering::Relaxed), Ordering::Relaxed);
                Err("stopped")
            },
            |_| {
                chunks.fetch_add(1, Ordering::Relaxed);
            },
            |_, ()| Ok(()),
        );
        timer.join().unwrap();
        let stopped = matches!(r, Err(parscan::ScanFail::Deliver("stopped")));
        *self.out.lock().unwrap() = Some((early.into_inner(), chunks.into_inner(), stopped));
        Ok(Box::new(std::iter::empty()))
    }
}

/// rmp #241 review (FINDING 2228): a parallel scan whose tasks queue
/// behind other work of the pool notices that its statement stopped
/// while it waits, before any of its chunks is read, and returns the
/// stop; the queued tasks then end at their start without reading.
#[test]
fn a_scan_waiting_for_the_pool_notices_a_stop() {
    current(async {
        let (_d, db, s) = new_db().await;
        graph(&s).await;
        let p = Arc::new(StopProbe {
            out: Mutex::new(None),
        });
        db.register_procedure(Signature::new("stop_probe", vec![], &[]), p.clone())
            .unwrap();
        rows(&s, "CALL stop_probe()", Parameters::new())
            .await
            .unwrap();
        let (early, chunks, stopped) = p.out.lock().unwrap().take().expect("ran");
        assert!(stopped, "the check's error is returned");
        assert!(early, "noticed while the pool was busy");
        assert_eq!(chunks, 0, "no chunk read after the stop");
        db.close().await.unwrap();
    });
}
