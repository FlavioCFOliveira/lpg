//! `CREATE GRAPH … AS COPY OF` (GG05; rmp #587) under a crash and over the
//! memory cap, on the suite's file systems ([`suite_dirs`]).

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{each_dir, suite_dirs};
use crate::obs::recording::RecordingSink;
use crate::query::binder::SessionCtx;
use crate::query::exec::{self, Params};
use crate::storage::engine::{Engine, Tuning};
use crate::storage::fault::{Crash, Fault, FaultStorage, Kind};
use crate::storage::{FsStorage, Storage};
use crate::sync::Arc;
use crate::test_support::r#gen::graph::{Degree, GraphSpec, graph};
use crate::test_support::generator::{GenEdge, GenNode};
use crate::test_support::graphs::{self, ByValue};
use crate::test_support::random::stream_seed;
use crate::test_support::{OWNER, lpg_test};
use crate::tx::Isolation;
use crate::types::Value;

const HOME: &str = "/public/lpg";
const COPY: &str = "/public/c";
const CAP: u64 = 32 << 20;

/// No checkpoint but those a test runs: its crash points are the copy's.
fn tuning() -> Tuning {
    Tuning {
        checkpoint_interval: Duration::from_secs(3600),
        checkpoint_commits: u64::MAX,
        ..Tuning::default()
    }
}

fn open(dir: &Path, storage: Arc<dyn Storage>) -> Engine {
    let sink = Arc::new(RecordingSink::default());
    Engine::open_tuned(dir, storage, CAP, sink, tuning()).unwrap()
}

/// Runs `f` with the quotas of the write set and of the operators' memory set
/// to `quota` bytes: a small one makes a small copy spill.
fn with_quota<T>(e: &Engine, quota: Option<u64>, f: impl FnOnce() -> T) -> T {
    let set = |q| {
        crate::tx::FORCED_WS_QUOTA.with(|c| c.set(q));
        *e.core().spill_quota_override.lock().expect("a lock") = q;
    };
    set(quota);
    let r = f();
    set(None);
    r
}

/// Runs the statement `gql` in a transaction of its own.
fn run(e: &Engine, gql: &str) -> Result<(), crate::Error> {
    let mut tx = e.begin(Isolation::Serializable)?;
    let mut c = exec::run(gql, &mut tx, &SessionCtx::new(OWNER), &Params::new())?;
    exec::collect(&mut c, &mut tx)?;
    drop(c);
    tx.commit()?;
    Ok(())
}

fn assert_whole(e: &Engine, what: &str) {
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{what}: {problems:?}");
    let stats = e.core().catalog.stats().exact();
    let counted = crate::storage::graph::recount(e.core(), &e.store()).unwrap();
    assert!(
        stats == counted,
        "{what}: the statistics differ from a recount"
    );
}

/// How a run is broken.
#[derive(Debug, Clone, Copy)]
enum Arm {
    Nothing,
    Crash(u64, Crash),
    Fail(Kind, u64, Fault),
}

/// Copies the database `made` into a new directory of `base`, runs the copy of
/// its graph with `arm`, and checks the database after a reopen. Returns the
/// calls the copy made, its crash points and those of each of `KINDS`, and
/// whether the copy was there after the reopen.
fn once(
    base: &Path,
    made: &Path,
    source: &ByValue,
    arm: Arm,
    q: &str,
    quota: Option<u64>,
) -> (u64, Vec<u64>, bool) {
    let dir = tempfile::tempdir_in(base).unwrap();
    crate::test_support::copy_dir(made, dir.path());
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    fault.skip_device_sync();
    let e = open(dir.path(), fault.clone());
    let what = format!("{arm:?} {q}");
    let before = (fault.points(), KINDS.map(|k| fault.count(k)));
    match arm {
        Arm::Nothing => {}
        Arm::Crash(k, _) => fault.crash_after(k),
        Arm::Fail(kind, n, f) => fault.fail_nth(kind, fault.count(kind) + n, f),
    }
    let done = with_quota(&e, quota, || run(&e, q));
    let points = fault.points() - before.0;
    let calls = KINDS.iter().zip(before.1).map(|(k, b)| fault.count(*k) - b);
    let calls = calls.collect();
    if matches!(arm, Arm::Nothing) {
        done.as_ref().unwrap_or_else(|e| panic!("{what}: {e}"));
    }
    drop(e);
    let mode = if let Arm::Crash(_, m) = arm {
        m
    } else {
        Crash::DropAll
    };
    fault.crash(mode).unwrap();
    fault.clear_faults();
    let e = open(dir.path(), fault);
    assert_eq!(
        graphs::read(&e, HOME).unwrap().as_ref(),
        Some(source),
        "{what}"
    );
    let copy = graphs::read(&e, COPY).unwrap();
    let there = copy.is_some();
    match copy {
        None => assert!(done.is_err(), "{what}: a copy that returned is lost"),
        Some(c) => assert!(c == *source, "{what}: a part of the graph"),
    }
    assert_whole(&e, &what);
    // The database takes the copy again.
    run(&e, "DROP GRAPH IF EXISTS c").unwrap();
    run(&e, "CREATE GRAPH c ANY AS COPY OF lpg").unwrap_or_else(|x| panic!("{what}: again: {x}"));
    assert!(
        graphs::read(&e, COPY).unwrap().as_ref() == Some(source),
        "{what}: again"
    );
    (points, calls, there)
}

const KINDS: [Kind; 4] = [Kind::WriteAt, Kind::SyncData, Kind::Reserve, Kind::Create];

/// At most `most` values of `1..=n`, spread over the range, both ends in it.
fn spread(n: u64, most: u64) -> Vec<u64> {
    if n <= most {
        return (1..=n).collect();
    }
    (0..most).map(|i| 1 + i * (n - 1) / (most - 1)).collect()
}

/// The copy that a run cuts short.
struct Copy {
    nodes: usize,
    edges: usize,
    /// Bytes of text in each node.
    text: usize,
    /// The quota of [`with_quota`].
    quota: Option<u64>,
    /// The crash points, spread over the whole copy.
    most: u64,
}

/// Cuts the copy of a graph short in every way and checks each outcome.
fn cut_short(run_seed: u64, fs: &str, base: &Path, copy: &Copy) {
    let &Copy {
        nodes,
        edges,
        text,
        quota,
        most,
    } = copy;
    let mut rng =
        <rand::rngs::ChaCha8Rng as rand::SeedableRng>::seed_from_u64(stream_seed(run_seed, "copy"));
    let spec = GraphSpec {
        nodes,
        edges,
        degree: Degree::Zipf,
        mixed: true,
        names: 2,
        undirected: true,
    };
    let mut g = graph(&mut rng, &spec);
    if text > 0 {
        for (i, n) in g.0.iter_mut().enumerate() {
            let s = char::from(b'a' + (i % 26) as u8).to_string().repeat(text);
            n.props.push(("text".into(), Value::string(&s)));
        }
    }
    let made = tempfile::tempdir_in(base).unwrap();
    let sink = Arc::new(RecordingSink::default());
    let storage: Arc<dyn Storage> = crate::test_support::no_flush();
    let e = Engine::create_tuned(made.path(), storage, CAP, OWNER, sink, tuning()).unwrap();
    graphs::write(&e, HOME, &g).unwrap();
    let source = graphs::read(&e, HOME).unwrap().unwrap();
    e.close().unwrap();
    let q = "CREATE GRAPH c ANY AS COPY OF lpg";
    let whole = |arm| once(base, made.path(), &source, arm, q, quota);
    let (points, calls, there) = whole(Arm::Nothing);
    assert!(there && points > 0, "{points} crash points");
    if text > 0 {
        assert!(
            points > 50,
            "the copy does not spill: {points} crash points"
        );
    }
    if quota.is_some() {
        // The same copy in memory writes to fewer places.
        let (fewer, ..) = once(base, made.path(), &source, Arm::Nothing, q, None);
        assert!(
            points > fewer,
            "the copy does not spill: {points} crash points, {fewer} in memory"
        );
    }
    let mut arms = Vec::new();
    for k in spread(points, most) {
        let seed = stream_seed(run_seed, &format!("crash {k}"));
        for mode in [
            Crash::DropAll,
            Crash::KeepAll,
            Crash::KeepRandom { seed },
            Crash::Tear { seed },
        ] {
            arms.push(Arm::Crash(k, mode));
        }
    }
    for (kind, n) in KINDS.into_iter().zip(&calls) {
        for i in spread(*n, most) {
            arms.push(Arm::Fail(kind, i, Fault::Eio));
            if kind != Kind::SyncData {
                arms.push(Arm::Fail(kind, i, Fault::NoSpace));
            }
        }
    }
    // Runs that left no copy, and runs that left all of it.
    let ends = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, usize::from) {
            scope.spawn(|| {
                while let Some(arm) = arms.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (.., there) = whole(*arm);
                    ends[usize::from(there)].fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    let ends = ends.map(AtomicUsize::into_inner);
    println!(
        "SUITE copy fs={fs} nodes={nodes} text={text} quota={quota:?} crash_points={points} calls={calls:?} absent={} whole={}",
        ends[0], ends[1]
    );
    assert!(ends.iter().all(|n| *n > 0), "absent and whole: {ends:?}");
}

lpg_test! {
    /// A crash after any I/O call of the copy, and a failure of any write,
    /// sync, reservation or file creation, leave the whole copy or none of it,
    /// the source as it was, and a database that passes the integrity check.
    fn a_copy_cut_short_is_whole_or_absent(ctx) {
        let run_seed = ctx.run_seed;
        let (dirs, _) = suite_dirs();
        let copy = Copy { nodes: 300, edges: 900, text: 0, quota: None, most: u64::MAX };
        each_dir(&dirs, |fs, base| cut_short(run_seed, fs, base, &copy));
    }
}

lpg_test! {
    /// The same for a copy whose write set spills to a file, cut short at
    /// points spread over it.
    fn a_spilling_copy_cut_short_is_whole_or_absent(ctx) {
        let run_seed = ctx.run_seed;
        let (dirs, _) = suite_dirs();
        let copy = Copy { nodes: 300, edges: 900, text: 40 << 10, quota: None, most: 6 };
        each_dir(&dirs, |fs, base| cut_short(run_seed, fs, base, &copy));
    }
}

lpg_test! {
    /// A crash after every I/O call of a copy that spills, and a failure of
    /// every one of them, of a graph of a few elements under a quota of 512
    /// bytes. A run without the lab directories takes a sample of them.
    fn every_call_of_a_spilling_copy_leaves_it_whole_or_absent(ctx) {
        let run_seed = ctx.run_seed;
        let (dirs, full) = suite_dirs();
        let copy = Copy { nodes: 4, edges: 6, text: 0, quota: Some(512), most: if full { u64::MAX } else { 8 } };
        each_dir(&dirs, |fs, base| cut_short(run_seed, fs, base, &copy));
    }
}

lpg_test! {
    /// A graph three times larger than the memory cap is copied within it,
    /// whatever its type; the thread's heap stays under the cap too.
    fn a_graph_larger_than_the_cap_is_copied_within_it(ctx) {
        const NODES: usize = 12_000;
        let big: String = (0..8_000u32).map(|i| char::from(b'a' + (i * i % 23) as u8)).collect();
        let node = |i: usize| GenNode {
            labels: vec!["P".into()],
            props: vec![("uid".into(), Value::Int(i as i64)), ("s".into(), Value::string(&format!("{i}{big}")))],
        };
        let edge = |i: usize| GenEdge { src: i, dst: (i * 7 + 1) % NODES, ty: "R".into(), directed: !i.is_multiple_of(3), props: vec![("eid".into(), Value::Int(i as i64))] };
        let (dirs, _) = suite_dirs();
        let base = &dirs[0].1;
        let dir = tempfile::tempdir_in(base).unwrap();
        let sink = Arc::new(RecordingSink::default());
        let e = Engine::create(dir.path(), crate::test_support::no_flush(), CAP, OWNER, sink).unwrap();
        let _ = ctx.rng();
        for part in 0..12 {
            let nodes: Vec<GenNode> = (part * 1000..(part + 1) * 1000).map(node).collect();
            graphs::write(&e, HOME, &(nodes, Vec::new())).unwrap();
        }
        // The edges, between the nodes by `uid`.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let id = tx.resolve(&["public", "lpg"]).unwrap().unwrap().id;
        let g = tx.graph(id).unwrap();
        let mut ids = vec![0u64; NODES];
        crate::ops::bulk::export::each_node(&e, &mut tx, &g, &mut |n| {
            if let Some((_, Value::Int(u))) = n.props.iter().find(|p| p.0 == "uid") {
                ids[*u as usize] = n.id;
            }
            Ok(())
        })
        .unwrap();
        let ty = e.token(crate::catalog::TokenKind::EdgeType, "R").unwrap();
        let key = e.token(crate::catalog::TokenKind::PropertyKey, "eid").unwrap();
        for i in 0..NODES {
            let d = edge(i);
            let ends = crate::storage::graph::EdgeEnds::new(ids[d.src], ids[d.dst], ty, d.directed);
            tx.insert_edge(&g, ends, &[(key, d.props[0].1.clone())]).unwrap();
        }
        tx.commit().unwrap();

        let digest = "MATCH (n:P) RETURN COUNT(*) AS c, SUM(n.uid) AS u, SUM(CHAR_LENGTH(n.s)) AS l";
        let paths = "MATCH (a)-[e]-(b) RETURN COUNT(*) AS c, SUM(e.eid) AS i, SUM(a.uid) AS u";
        let answer = |g: &str, q: &str| {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let text = format!("USE {g} {q}");
            let mut c = exec::run(&text, &mut tx, &SessionCtx::new(OWNER), &Params::new()).unwrap();
            exec::collect(&mut c, &mut tx).unwrap()
        };
        let want = (answer("lpg", digest), answer("lpg", paths));
        for q in [
            "CREATE GRAPH c ANY AS COPY OF lpg",
            "CREATE GRAPH c {(:P {uid INT, s STRING}), (:P)-[:R {eid INT}]->(:P), (:P)~[:R {eid INT}]~(:P)} AS COPY OF lpg",
        ] {
            e.core().accountant.reset_peak();
            let heap = allocation_counter::measure(|| run(&e, q).unwrap()).bytes_max;
            let peak = e.core().accountant.peak();
            println!("copy of {} MiB: accounted {peak}, heap of the thread {heap}", (NODES * 8_000) >> 20);
            assert!(peak <= CAP, "{q}: {peak}");
            assert!(heap <= CAP, "{q}: {heap}");
            assert_eq!((answer("c", digest), answer("c", paths)), want, "{q}");
            run(&e, "DROP GRAPH c").unwrap();
        }
        e.close().unwrap();
    }
}
