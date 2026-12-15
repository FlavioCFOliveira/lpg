//! Tests of the time limit in the algorithms that ran past it (rmp #223):
//! ALG-173 `independent_set` and `saturation_largest_first`, ALG-078's
//! Fiduccia-Mattheyses passes and ALG-157's Bellman-Ford potentials. Each
//! call starts in a transaction whose time limit expires in the step under
//! test, the limit set from a measured run of the same graph, and must
//! fail with 25N14 within a bound that one step of the old check spacing
//! exceeds. Also the reservation of ALG-030 against its input (rmp
//! #224). Graph data lives under `/tmp/lpgram` (CLAUDE.md).

use std::time::{Duration, Instant};

use super::tests_paths::{call_text, int, txt};
use crate::test_support::algo::{AllowAll, drain, record};
use crate::test_support::generator::{GenEdge, GenNode, OracleGraph, load_oracle, write_oracle};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::types::Value;
use crate::{Database, Limits, Options, Parameters, Session, TransactionOptions};

/// The memory cap of these databases.
const CAP: u64 = 256 << 20;

/// How far past the limit a stopped call may return.
const SLACK: Duration = Duration::from_millis(1500);

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

/// A database holding `g`.
async fn loaded(g: &OracleGraph) -> (tempfile::TempDir, Database, Session) {
    let dir = graph_dir();
    let db = Database::create(
        dir.path(),
        no_flush(),
        CAP,
        OWNER,
        Options::new(std::sync::Arc::new(AllowAll)),
    )
    .await
    .expect("create");
    let s = db.session(OWNER, None, None).await.expect("session");
    let files = tempfile::tempdir().expect("a directory for the CSV files");
    write_oracle(files.path(), g);
    load_oracle(&s, files.path()).await;
    (dir, db, s)
}

/// An edge: its ends and its numeric properties.
type Edge = (usize, usize, Vec<(&'static str, f64)>);

/// `n` nodes `V` and the edges `(src, dst, props)` of type `E`.
fn graph(n: usize, edges: Vec<Edge>) -> OracleGraph {
    OracleGraph {
        nodes: (0..n)
            .map(|i| GenNode {
                labels: vec!["V".to_owned()],
                props: vec![("uid".to_owned(), Value::Int(i as i64))],
            })
            .collect(),
        edges: edges
            .into_iter()
            .map(|(src, dst, props)| GenEdge {
                src,
                dst,
                ty: "E".to_owned(),
                props: props
                    .into_iter()
                    .map(|(k, x)| (k.to_owned(), Value::Float(x)))
                    .collect(),
            })
            .collect(),
        directed: true,
    }
}

/// Runs `text` with `ps` in a transaction limited to `limit` (or none);
/// returns its outcome and how long it took.
async fn timed(
    s: &Session,
    text: &str,
    ps: &Parameters,
    limit: Option<Duration>,
) -> (Result<Vec<Vec<Value>>, crate::Error>, Duration) {
    let tx = s
        .begin(TransactionOptions {
            limits: Some(Limits {
                time: limit,
                ..Limits::default()
            }),
            ..TransactionOptions::default()
        })
        .await
        .unwrap();
    let t0 = Instant::now();
    let r = match tx.execute(text, ps.clone()).await {
        Ok(st) => drain(st).await,
        Err(e) => Err(e),
    };
    let took = t0.elapsed();
    // A stopped transaction may refuse the rollback; the session is free
    // again either way.
    let _ = tx.rollback().await;
    (r, took)
}

/// Asserts that `r` is 25N14 within [`SLACK`] of `limit`.
fn stopped(what: &str, r: Result<Vec<Vec<Value>>, crate::Error>, took: Duration, limit: Duration) {
    match r {
        Ok(rows) => panic!(
            "{what}: ran to the end ({} rows) in {took:?} past a {limit:?} limit",
            rows.len()
        ),
        Err(e) => assert_eq!(e.code(), "25N14", "{what}: {e}"),
    }
    eprintln!("rmp #223: {what} stopped after {took:?} (limit {limit:?})");
    assert!(
        took < limit + SLACK,
        "{what}: stopped {:?} after its {limit:?} limit",
        took.saturating_sub(limit)
    );
}

/// A seeded uniform random edge list: `m` edges between `n` nodes.
fn uniform(seed: u64, n: usize, m: usize) -> Vec<(usize, usize)> {
    use rand::{RngExt, SeedableRng};
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    (0..m)
        .map(|_| (r.random_range(0..n), r.random_range(0..n)))
        .collect()
}

/// rmp #223 AC 2, ALG-173: `independent_set` (O(n² · degree) minimum
/// searches) and `saturation_largest_first` (O(n²) selection) on 40 000
/// nodes stop with 25N14 at a limit three times the `largest_first` call
/// on the same graph; before, neither strategy reached a status check.
#[test]
fn greedy_colouring_strategies_stop_at_the_time_limit() {
    current(async {
        let edges = uniform(173, 40_000, 80_000)
            .into_iter()
            .map(|(a, b)| (a, b, Vec::new()))
            .collect();
        let (_d, db, s) = loaded(&graph(40_000, edges)).await;
        let config = record(&[
            ("nodeLabels", txt("V")),
            ("relationshipTypes", txt("E")),
            ("concurrency", int(1)),
        ]);
        let call = |strategy: &str| {
            call_text(
                "graph_coloring.color_graph",
                &[record(&[("strategy", txt(strategy))])],
                &config,
            )
        };
        let (text, ps) = call("largest_first");
        let (r, base) = timed(&s, &text, &ps, None).await;
        assert_eq!(r.unwrap().len(), 40_000);
        let limit = 3 * base + Duration::from_millis(100);
        for strategy in ["independent_set", "saturation_largest_first"] {
            let (text, ps) = call(strategy);
            let (r, took) = timed(&s, &text, &ps, Some(limit)).await;
            stopped(strategy, r, took, limit);
        }
        db.close().await.unwrap();
    });
}

/// rmp #223 AC 2, ALG-157: minimum-cost flow over a path of 20 000 nodes
/// whose edges point down with cost −1, beside 40 000 more downward edges
/// of cost 1, so the Bellman-Ford potentials need a pass per node (each
/// pass relaxes the path one edge further) over 120 000 arcs; the limit,
/// twice the call with positive costs plus 300 ms, expires in those
/// passes, and the call stops with 25N14 within the slack; before, the
/// passes had no status check.
#[test]
fn min_cost_flow_potentials_stop_at_the_time_limit() {
    current(async {
        const N: usize = 20_000;
        let mut edges: Vec<Edge> = (1..N)
            .map(|i| {
                (
                    i,
                    i - 1,
                    vec![("capacity", 1.0), ("cost", -1.0), ("weight", 1.0)],
                )
            })
            .collect();
        for (a, b) in uniform(157, N, 40_000) {
            if a != b {
                let (hi, lo) = (a.max(b), a.min(b));
                edges.push((
                    hi,
                    lo,
                    vec![("capacity", 1.0), ("cost", 1.0), ("weight", 1.0)],
                ));
            }
        }
        let (_d, db, s) = loaded(&graph(N, edges)).await;
        let node = |uid: usize| {
            let s = &s;
            async move {
                let r = crate::test_support::algo::rows(
                    s,
                    &format!("MATCH (n:V {{uid: {uid}}}) RETURN n"),
                    Parameters::new(),
                )
                .await
                .unwrap();
                r[0][0].clone()
            }
        };
        let (source, target) = (node(N - 1).await, node(0).await);
        let call = |cost: &str| {
            call_text(
                "gds.maxFlow.minCost.stream",
                &[],
                &record(&[
                    ("nodeLabels", txt("V")),
                    ("relationshipTypes", txt("E")),
                    ("sourceNodes", source.clone()),
                    ("targetNodes", target.clone()),
                    ("capacityProperty", txt("capacity")),
                    ("costProperty", txt(cost)),
                    ("concurrency", int(1)),
                ]),
            )
        };
        let (text, ps) = call("weight");
        let (r, base) = timed(&s, &text, &ps, None).await;
        r.unwrap();
        let limit = 2 * base + Duration::from_millis(300);
        let (text, ps) = call("cost");
        let (r, took) = timed(&s, &text, &ps, Some(limit)).await;
        stopped("min-cost flow", r, took, limit);
        db.close().await.unwrap();
    });
}

/// A read-only procedure that builds the undirected weighted projection
/// and its `Net`, requests a stop, and runs one Fiduccia-Mattheyses pass:
/// whether the pass failed with 25N14.
struct CutProbe {
    stopped: std::sync::Mutex<Option<bool>>,
}

impl crate::proc::ReadProcedure for CutProbe {
    fn call(
        &self,
        cx: &mut crate::proc::ReadContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::Error> {
        use super::projection::{self, Any, Orientation, Spec};
        let g = cx.st.graphs[cx.graph];
        let mut mem = super::mem::Mem::new(cx.tx, cx.st);
        let spec = Spec {
            edge_props: vec!["weight".into()],
            ..Spec::default()
        };
        let Any::Small(p) = projection::build(&mut mem, &g, &spec, Orientation::Undirected, 1)?
        else {
            panic!("a small projection");
        };
        let net = super::community::Net::of(&p, &mut mem, true, None)?;
        let mut part: Vec<usize> = (0..net.len()).map(|v| v % 2).collect();
        // The statement is stopped: its next check fails.
        mem.st.check = Some(std::sync::Arc::new(|_| {
            Err(crate::Error::new(
                crate::gqlstatus::codes::C25N14,
                "transaction termination client error: the transaction was timed out",
            ))
        }));
        let r = super::community::refine_cut(&net, &mem, &mut part, 2, 0);
        mem.st.check = None;
        *self.stopped.lock().unwrap() = Some(matches!(&r, Err(e) if e.code() == "25N14"));
        Ok(Box::new(std::iter::empty()))
    }
}

/// rmp #223 AC 2, ALG-078: a Fiduccia-Mattheyses pass checks the
/// statement's status inside the pass, so a stop requested before it
/// fails the pass with 25N14 instead of letting it run to its end (before,
/// the only check was between two passes, 104-226 s apart on the kgs dev
/// prefix).
#[test]
fn a_max_k_cut_refinement_pass_checks_the_status() {
    current(async {
        let edges = uniform(780, 500, 5_000)
            .into_iter()
            .map(|(a, b)| (a, b, vec![("weight", 1.0)]))
            .collect();
        let (_d, db, s) = loaded(&graph(500, edges)).await;
        let probe = std::sync::Arc::new(CutProbe {
            stopped: std::sync::Mutex::new(None),
        });
        db.register_procedure(
            crate::proc::Signature::new("algo_cut_probe", vec![], &[]),
            probe.clone(),
        )
        .unwrap();
        crate::test_support::algo::rows(&s, "CALL algo_cut_probe()", Parameters::new())
            .await
            .unwrap();
        assert_eq!(*probe.stopped.lock().unwrap(), Some(true));
        db.close().await.unwrap();
    });
}

/// The bytes the last ALG-030 run reserved: `k = 3` walks from the node of
/// uid 0 over `g`, weighted.
async fn k_shortest_reserved(g: &OracleGraph) -> u64 {
    use super::mem_check::RECORD;
    let (_d, db, s) = loaded(g).await;
    let source =
        crate::test_support::algo::rows(&s, "MATCH (n:V {uid: 0}) RETURN n", Parameters::new())
            .await
            .unwrap()[0][0]
            .clone();
    *RECORD.lock().unwrap() = Some(Vec::new());
    let (text, ps) = call_text(
        "gds.kShortestPath.stream",
        &[],
        &record(&[
            ("sourceNode", source),
            ("k", int(3)),
            ("relationshipWeightProperty", txt("weight")),
        ]),
    );
    crate::test_support::algo::rows(&s, &text, ps)
        .await
        .unwrap();
    let runs = RECORD.lock().unwrap().take().unwrap_or_default();
    db.close().await.unwrap();
    runs.last().expect("the run's figures").reserved
}

/// rmp #224 AC 2: ALG-030's reservation follows its input. On 3 000
/// nodes with 3 000 and 60 000 random weighted edges, the sparse graph
/// reserves less than the dense one, and the dense one less than 64 bytes
/// per edge, its projection included: the unpruned search pushed up to
/// `k` 16-byte entries per edge and reserved each doubling of that heap
/// (measured: 9 533 760 B on the dense graph before, 1 765 440 B after).
#[test]
fn k_shortest_reservation_follows_the_input() {
    current(async {
        use rand::{RngExt, SeedableRng};
        let mut w = rand::rngs::ChaCha8Rng::seed_from_u64(224);
        let mut make = |m: usize| {
            let edges = uniform(224 + m as u64, 3_000, m)
                .into_iter()
                .map(|(a, b)| (a, b, vec![("weight", 0.5 + w.random::<f64>())]))
                .collect();
            graph(3_000, edges)
        };
        let (sparse, dense) = (make(3_000), make(60_000));
        let small = k_shortest_reserved(&sparse).await;
        let large = k_shortest_reserved(&dense).await;
        eprintln!("rmp #224: ALG-030 reserved {small} B (m = 3 000), {large} B (m = 60 000)");
        assert!(small < large, "{small} B, {large} B");
        assert!(large < 64 * 60_000, "{large} B for 60 000 edges");
    });
}
