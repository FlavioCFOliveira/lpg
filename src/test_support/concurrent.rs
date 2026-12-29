//! The concurrent combination harness (TS-30 Test framework, Concurrent
//! harness; rmp #106).
//!
//! [`ConcurrentWorkload`] runs, at once and on one database, *W* writer
//! and *R* reader threads, a checkpointer that also wakes the garbage
//! collector, a backup and a transactional import, each thread with its
//! own seeded stream, then checks invariants at the end, as Lucene's
//! `ThreadedIndexingAndSearchingTestCase` runs indexing and searching
//! threads together and checks the index after they stop
//! (`lucene/test-framework/src/java/org/apache/lucene/tests/index/ThreadedIndexingAndSearchingTestCase.java`,
//! Lucene @ `3d903e3`, Apache-2.0). The writers and readers run the
//! transaction templates of Turso's chaotic Elle workloads over graph
//! operations, as `src/tx/tests/elle.rs` does: list `k` is the integer
//! list property `L` of node `k`, register `k` the property `V` of the
//! edge from a hub node to node `k`. Written values are unique, as Elle
//! needs. The harness works on the crate's engine API (`Engine`,
//! `Transaction`), the layer under `Session`: the public API runs on
//! tokio, whose threads `shuttle` cannot schedule, and the same harness
//! must run under `--cfg shuttle` (rmp #106 DECISION).
//!
//! Invariants at the end ([`ConcurrentWorkload::check`]):
//!
//! * no read saw a value that no committed transaction wrote (an aborted
//!   or uncommitted write, Adya's G1a and G1b);
//! * the default graph equals the model replayed in commit order (the
//!   commit timestamps the commits returned): each list holds its appended
//!   values in commit order, each register the value of its last write; a
//!   lost update leaves a list without a committed append;
//! * the imported graph equals its generated graph;
//! * the backup restores to the model replayed over a prefix of the
//!   commits, and to an imported graph that is empty or whole;
//! * the integrity check passes;
//! * the Elle check of the recorded list-append and rw-register histories
//!   for the isolation used ([`super::history::elle`]): the caller runs it
//!   ([`Recorded`]), so that one `elle-cli` run checks the histories of
//!   many seeds;
//! * the lifecycle checks, at the end of the test.
//!
//! Under `--cfg shuttle`, `run_shuttle` runs the same harness under the
//! scheduler of `shuttle::check_random_with_seed`, seeded from the context
//! (`RandomScheduler::new_from_seed`, `shuttle-schedulers-0.1.1/src/check.rs:45-53`),
//! with 4 MiB task stacks; the schedule of a failing run is printed for
//! `shuttle::replay` and replayed by the scheduler `shuttle::replay` uses
//! (`ReplayScheduler`, `check.rs:96-104`).
//!
//! **Origin.** The transaction templates are Turso's
//! `testing/concurrent-simulator/chaotic_elle.rs` (R-TURSO @ `8cc059b`,
//! MIT licence, "Copyright 2024 the Turso authors";
//! <https://github.com/tursodatabase/turso>), as copied and adapted in
//! `src/tx/tests/elle.rs`: the templates build `Op`s of this crate's
//! recorder, keys are integers, the weights are Turso's (rw-register
//! favours read-modify-write 3 to 1). Turso's licence notice: "Permission
//! is hereby granted, free of charge, to any person obtaining a copy of
//! this software and associated documentation files (the "Software"), to
//! deal in the Software without restriction, including without limitation
//! the rights to use, copy, modify, merge, publish, distribute,
//! sublicense, and/or sell copies of the Software, and to permit persons
//! to whom the Software is furnished to do so, subject to the following
//! conditions: The above copyright notice and this permission notice shall
//! be included in all copies or substantial portions of the Software. THE
//! SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED."

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
#[cfg(all(shuttle, not(loom)))]
use std::path::PathBuf;

use rand::RngExt;
#[cfg(all(shuttle, not(loom)))]
use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::r#gen::graph::{GraphSpec, graph};
use super::r#gen::import::import_files;
use super::history::{Event, History, Op};
use super::model::{DEFAULT_GRAPH_PATH, GraphModel, ModelEdge, ModelGraph, ModelNode, graph_path};
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, TokenKind};
use crate::ops::bulk::{Format, ImportRequest};
use crate::storage::engine::{Core, Engine};
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Arc, Mutex, PoisonError};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

/// The name of the graph the import fills.
const IMPORT_GRAPH: &str = "imp";

/// One run of the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConcurrentWorkload {
    /// Writer threads.
    pub(crate) writers: usize,
    /// Reader threads.
    pub(crate) readers: usize,
    /// Transactions of each writer and each reader.
    pub(crate) txs: usize,
    /// Lists and registers: `keys` of each.
    pub(crate) keys: u64,
    /// The isolation of every transaction.
    pub(crate) isolation: Isolation,
    /// Planted lost-update defect: the write-write rule is off
    /// ([`crate::storage::wal::TestPoints::no_write_write`]) and every
    /// writer runs read-modify-write appends on list 0.
    pub(crate) lost_update: bool,
}

/// One planned transaction: its operations, and whether it rolls back.
pub(crate) struct Plan {
    pub(crate) ops: Vec<Op>,
    pub(crate) rollback: bool,
}

/// The graph of the keys: node `k` holds list `k`, the edge from the hub
/// to node `k` register `k`; the hub has `uid` -1, node `k` `uid` `k`.
#[derive(Debug, Clone)]
struct Keys {
    nodes: Vec<u64>,
    edges: Vec<u64>,
    l: u64,
    v: u64,
}

/// A committed writing transaction: its commit timestamp and operations.
type Commit = (u64, Vec<Op>);

/// What the threads share.
struct Shared {
    core: Arc<Core>,
    keys: Keys,
    isolation: Isolation,
    list: History,
    reg: History,
    next: AtomicU64,
    commits: Mutex<Vec<Commit>>,
    /// Whether the import and the backup returned.
    imported: Mutex<Option<bool>>,
    backed_up: Mutex<Option<bool>>,
}

/// The recorded histories of a run, for the Elle check, and the isolation
/// they ran at.
pub(crate) struct Recorded {
    pub(crate) list: History,
    pub(crate) reg: History,
    pub(crate) isolation: Isolation,
}

/// Starts threads with a label and a seeded stream, and joins them.
pub(crate) trait Spawner {
    /// Starts `f` on a thread named `label`, with the stream of `label`.
    fn spawn(&mut self, label: &str, f: Box<dyn FnOnce(ChaCha8Rng) + Send + 'static>);
    /// Joins every thread started; a panic of one fails, naming it.
    fn join(&mut self);
}

impl Spawner for super::TestContext {
    fn spawn(&mut self, label: &str, f: Box<dyn FnOnce(ChaCha8Rng) + Send + 'static>) {
        super::TestContext::spawn(self, label, f);
    }

    fn join(&mut self) {
        self.join_spawned();
    }
}

/// The Elle consistency model of an isolation level.
#[must_use]
pub(crate) fn consistency(isolation: Isolation) -> &'static str {
    match isolation {
        Isolation::Serializable => "serializable",
        Isolation::Snapshot => "snapshot-isolation",
    }
}

fn value(next: &AtomicU64) -> i64 {
    i64::try_from(next.fetch_add(1, Ordering::Relaxed)).expect("fewer than 2^63 values")
}

fn read_op(list: bool, key: u64) -> Op {
    if list {
        Op::ReadList { key, result: None }
    } else {
        Op::Read { key, result: None }
    }
}

fn write_op(list: bool, key: u64, next: &AtomicU64) -> Op {
    let value = value(next);
    if list {
        Op::Append { key, value }
    } else {
        Op::Write { key, value }
    }
}

fn distinct(rng: &mut ChaCha8Rng, keys: u64, n: usize) -> Vec<u64> {
    let n = n.min(keys as usize);
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let k = rng.random_range(0..keys);
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// A transaction of Turso's chaotic templates (module documentation).
pub(crate) fn plan(rng: &mut ChaCha8Rng, list: bool, keys: u64, next: &AtomicU64) -> Plan {
    let ops = |ops| Plan {
        ops,
        rollback: false,
    };
    let pick = if list {
        rng.random_range(0..7u32)
    } else {
        // 0..=2: read-modify-write; then one in nine each.
        match rng.random_range(0..9u32) {
            0..=2 => 2,
            3 => 0,
            4 => 1,
            5 => 3,
            6 => 4,
            7 => 5,
            _ => 6,
        }
    };
    match pick {
        // ReadThenWriteElsewhere: G-single, G2.
        0 if keys >= 2 => {
            let k = distinct(rng, keys, 2);
            ops(vec![read_op(list, k[0]), write_op(list, k[1], next)])
        }
        // MultiKeyReader: snapshot inconsistency.
        1 => {
            let n = rng.random_range(2..=4);
            ops(distinct(rng, keys, n)
                .into_iter()
                .map(|k| read_op(list, k))
                .collect())
        }
        // Aborter: G1a.
        3 => {
            let n = rng.random_range(1..=3);
            Plan {
                ops: (0..n)
                    .map(|_| write_op(list, rng.random_range(0..keys), next))
                    .collect(),
                rollback: true,
            }
        }
        // LongReader: snapshot stability.
        4 => {
            let k = rng.random_range(0..keys);
            let mut v = vec![read_op(list, k)];
            for _ in 0..rng.random_range(1..=3) {
                let o = rng.random_range(0..keys);
                v.push(if o != k && rng.random_bool(0.5) {
                    write_op(list, o, next)
                } else {
                    read_op(list, o)
                });
            }
            v.push(read_op(list, k));
            ops(v)
        }
        // BlindMultiWriter: G0.
        5 => {
            let n = rng.random_range(2..=3);
            ops((0..n)
                .map(|_| write_op(list, rng.random_range(0..keys), next))
                .collect())
        }
        // MixedReadWrite: general dependencies.
        6 => {
            let n = rng.random_range(2..=5);
            ops((0..n)
                .map(|_| {
                    let k = rng.random_range(0..keys);
                    if rng.random_bool(0.5) {
                        read_op(list, k)
                    } else {
                        write_op(list, k, next)
                    }
                })
                .collect())
        }
        // ReadModifyWrite: G0, G2 (and template 0 with one key).
        _ => {
            let k = rng.random_range(0..keys);
            ops(vec![read_op(list, k), write_op(list, k, next)])
        }
    }
}

/// A read-only transaction of the templates: a multi-key or a long
/// reader.
pub(crate) fn read_plan(rng: &mut ChaCha8Rng, list: bool, keys: u64) -> Plan {
    let n = rng.random_range(1..=4);
    let mut ops: Vec<Op> = distinct(rng, keys, n)
        .into_iter()
        .map(|k| read_op(list, k))
        .collect();
    if rng.random_bool(0.5) {
        let again = read_op(list, op_key(&ops[0]));
        ops.push(again);
    }
    Plan {
        ops,
        rollback: false,
    }
}

fn op_key(op: &Op) -> u64 {
    match op {
        Op::Append { key, .. }
        | Op::ReadList { key, .. }
        | Op::Write { key, .. }
        | Op::Read { key, .. } => *key,
    }
}

fn list_of(props: &[(u64, Value)], l: u64) -> Result<Vec<i64>, String> {
    match props.iter().find(|p| p.0 == l) {
        None => Ok(Vec::new()),
        Some((_, Value::List(xs))) => xs
            .iter()
            .map(|x| match x {
                Value::Int(i) => Ok(*i),
                x => Err(format!("list element {x:?}")),
            })
            .collect(),
        Some(p) => Err(format!("property L: {p:?}")),
    }
}

/// Runs `plan` in one transaction; returns the commit timestamp, `None`
/// for a read-only commit, or `Err` with the reason it did not commit.
/// The reads of `plan` are filled in.
fn run_plan(e: &Engine, k: &Keys, iso: Isolation, plan: &mut Plan) -> Result<Option<u64>, String> {
    use crate::storage::error::Result as SResult;
    let mut tx = e.begin(iso).map_err(|e| format!("begin: {e}"))?;
    let list = |tx: &mut Transaction, key: u64| -> SResult<Vec<i64>> {
        let g = tx.graph(DEFAULT_GRAPH_ID)?;
        let (_, props) = tx.node(&g, k.nodes[key as usize])?.expect("the key node");
        Ok(list_of(&props, k.l).expect("an integer list"))
    };
    for op in &mut plan.ops {
        let r = match op {
            Op::Append { key, value } => list(&mut tx, *key).and_then(|mut l| {
                l.push(*value);
                let g = tx.graph(DEFAULT_GRAPH_ID)?;
                let l: Vec<Value> = l.into_iter().map(Value::Int).collect();
                tx.set_property(&g, k.nodes[*key as usize], k.l, Value::List(l.into()))
            }),
            Op::ReadList { key, result } => list(&mut tx, *key).map(|l| *result = Some(l)),
            Op::Write { key, value } => tx.graph(DEFAULT_GRAPH_ID).and_then(|g| {
                tx.set_edge(&g, k.edges[*key as usize], &[(k.v, Value::Int(*value))])
            }),
            Op::Read { key, result } => tx.graph(DEFAULT_GRAPH_ID).and_then(|g| {
                let edge = tx.edge(&g, k.edges[*key as usize])?.expect("the key edge");
                *result = Some(edge.props.iter().find(|p| p.0 == k.v).map(|p| match p.1 {
                    Value::Int(i) => i,
                    ref x => panic!("property V: {x:?}"),
                }));
                Ok(())
            }),
        };
        if let Err(err) = r {
            return Err(format!("{err}"));
        }
        // A point where another thread may run: a lost update needs a
        // second transaction between a read and its write.
        crate::sync::thread::yield_now();
    }
    if plan.rollback {
        tx.abort();
        return Err("rolled back".to_owned());
    }
    tx.commit().map_err(|e| format!("commit: {e}"))
}

/// Records and runs one transaction of thread `process`.
fn transact(s: &Shared, e: &Engine, process: usize, list: bool, mut p: Plan) {
    let h = if list { &s.list } else { &s.reg };
    h.record(Event::Invoke, process, p.ops.clone());
    let r = run_plan(e, &s.keys, s.isolation, &mut p);
    match r {
        Ok(ts) => {
            if let Some(ts) = ts {
                s.commits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((ts, p.ops.clone()));
            }
            h.record(Event::Ok, process, p.ops);
        }
        Err(_) => h.record(Event::Fail, process, p.ops),
    }
}

/// The key graph, created in one transaction.
fn make_keys(e: &Engine, keys: u64) -> Result<Keys, String> {
    let r = (|| {
        let label = e.token(TokenKind::Label, "E")?;
        let ty = e.token(TokenKind::EdgeType, "R")?;
        let uid = e.token(TokenKind::PropertyKey, "uid")?;
        let mut tx = e.begin(Isolation::Serializable)?;
        let g = tx.graph(DEFAULT_GRAPH_ID)?;
        let hub = tx.create_node(&g, &[label], &[(uid, Value::Int(-1))])?;
        let mut nodes = Vec::new();
        for k in 0..keys {
            nodes.push(tx.create_node(&g, &[label], &[(uid, Value::Int(k as i64))])?);
        }
        let mut edges = Vec::new();
        for &n in &nodes {
            edges.push(tx.create_edge(&g, hub, n, ty, &[])?);
        }
        tx.commit()?;
        Ok::<_, crate::storage::error::Error>(Keys {
            nodes,
            edges,
            l: e.token(TokenKind::PropertyKey, "L")?,
            v: e.token(TokenKind::PropertyKey, "V")?,
        })
    })();
    r.map_err(|err| format!("create the key graph: {err}"))
}

/// The default graph after `commits` replayed in commit order.
fn replay(keys: u64, commits: &[Commit]) -> ModelGraph {
    let mut lists: BTreeMap<u64, Vec<i64>> = BTreeMap::new();
    let mut regs: BTreeMap<u64, i64> = BTreeMap::new();
    for (_, ops) in commits {
        for op in ops {
            match op {
                Op::Append { key, value } => lists.entry(*key).or_default().push(*value),
                Op::Write { key, value } => {
                    regs.insert(*key, *value);
                }
                _ => {}
            }
        }
    }
    let node = |uid: i64, list: Option<&Vec<i64>>| {
        let mut props: BTreeMap<String, Value> = [("uid".to_owned(), Value::Int(uid))].into();
        if let Some(l) = list.filter(|l| !l.is_empty()) {
            let l: Vec<Value> = l.iter().map(|x| Value::Int(*x)).collect();
            props.insert("L".to_owned(), Value::List(l.into()));
        }
        ModelNode {
            labels: ["E".to_owned()].into(),
            props,
        }
    };
    let mut g = ModelGraph::default();
    g.nodes.insert(-1, node(-1, None));
    for k in 0..keys {
        g.nodes.insert(k as i64, node(k as i64, lists.get(&k)));
        let props = regs
            .get(&k)
            .map(|v| [("V".to_owned(), Value::Int(*v))].into())
            .unwrap_or_default();
        g.edges.push(ModelEdge {
            src: -1,
            ty: "R".to_owned(),
            props,
            dst: k as i64,
        });
    }
    g
}

/// The values every committed transaction wrote.
fn committed_values(commits: &[Commit]) -> BTreeSet<i64> {
    commits
        .iter()
        .flat_map(|(_, ops)| ops.iter())
        .filter_map(|op| match op {
            Op::Append { value, .. } | Op::Write { value, .. } => Some(*value),
            _ => None,
        })
        .collect()
}

impl ConcurrentWorkload {
    /// The workload of the environment: *W* writers and *R* readers, the
    /// environment's isolation, `txs` transactions each, `keys` keys.
    pub(crate) fn of_env(env: &super::env::RandomEnv, txs: usize, keys: u64) -> ConcurrentWorkload {
        ConcurrentWorkload {
            writers: env.writers,
            readers: env.readers,
            txs,
            keys,
            isolation: env.isolation,
            lost_update: false,
        }
    }

    /// Runs the harness on the open engine `e`, whose directory's parent
    /// `dir` takes the import files and the backup, starting the threads
    /// with `spawner`; `rng` draws the set-up (the imported graph). Then
    /// checks the invariants ([`ConcurrentWorkload::check`]) with
    /// `restore`, which restores a backup artefact into a new engine.
    /// Returns the recorded histories, and the first invariant that
    /// failed, if any.
    ///
    /// # Panics
    ///
    /// If the set-up fails (the key graph, the import graph and files).
    pub(crate) fn execute(
        &self,
        e: &Engine,
        dir: &Path,
        rng: &mut ChaCha8Rng,
        spawner: &mut dyn Spawner,
        restore: &mut dyn FnMut(&Path) -> Engine,
    ) -> (Recorded, Result<(), String>) {
        let keys = make_keys(e, self.keys).unwrap_or_else(|err| panic!("{err}"));
        if self.lost_update {
            e.core()
                .wal
                .points
                .no_write_write
                .store(true, Ordering::SeqCst);
        }
        // The import's graph and files, and the backup's target.
        {
            let mut tx = e.begin(Isolation::Serializable).expect("begin");
            tx.create_graph(DEFAULT_SCHEMA_ID, IMPORT_GRAPH, super::OWNER, None)
                .expect("create the import graph");
            tx.commit().expect("commit the import graph");
        }
        let spec = GraphSpec::random(rng, 10, 14);
        let generated = graph(rng, &spec);
        let format = [Format::Csv, Format::JsonLines, Format::Dump][rng.random_range(0..3)];
        let files = import_files(rng, format, &generated, "imp", 0);
        let files_dir = dir.join("import-files");
        std::fs::create_dir_all(&files_dir).expect("create the import directory");
        files.write_to(&files_dir);
        let request: ImportRequest =
            files.request(&graph_path(IMPORT_GRAPH), &files_dir, "report.jsonl");
        let backup_dir = dir.join("backup");
        std::fs::create_dir_all(&backup_dir).expect("create the backup directory");

        let shared = Arc::new(Shared {
            core: e.core_arc(),
            keys,
            isolation: self.isolation,
            list: History::default(),
            reg: History::default(),
            next: AtomicU64::new(1),
            commits: Mutex::new(Vec::new()),
            imported: Mutex::new(None),
            backed_up: Mutex::new(None),
        });
        let (txs, nkeys, lost) = (self.txs, self.keys, self.lost_update);
        for w in 0..self.writers {
            let s = shared.clone();
            spawner.spawn(
                &format!("writer-{w}"),
                Box::new(move |mut rng| {
                    let e = Engine::handle(s.core.clone());
                    for _ in 0..txs {
                        if lost {
                            let p = Plan {
                                ops: vec![read_op(true, 0), write_op(true, 0, &s.next)],
                                rollback: false,
                            };
                            transact(&s, &e, w, true, p);
                            continue;
                        }
                        let list = rng.random_bool(0.5);
                        let p = plan(&mut rng, list, nkeys, &s.next);
                        transact(&s, &e, w, list, p);
                    }
                }),
            );
        }
        let readers = self.readers;
        for r in 0..readers {
            let s = shared.clone();
            let process = self.writers + r;
            spawner.spawn(
                &format!("reader-{r}"),
                Box::new(move |mut rng| {
                    let e = Engine::handle(s.core.clone());
                    for _ in 0..txs {
                        let list = rng.random_bool(0.5);
                        let p = read_plan(&mut rng, list, nkeys);
                        transact(&s, &e, process, list, p);
                    }
                }),
            );
        }
        {
            let s = shared.clone();
            spawner.spawn(
                "checkpointer",
                Box::new(move |mut rng| {
                    let e = Engine::handle(s.core.clone());
                    for _ in 0..rng.random_range(2..=4) {
                        e.checkpoint()
                            .expect("a checkpoint under concurrent commits");
                        e.core().mvcc.notify_gc();
                        crate::sync::thread::yield_now();
                    }
                }),
            );
        }
        {
            let s = shared.clone();
            let target = backup_dir.clone();
            spawner.spawn(
                "backup",
                Box::new(move |mut rng| {
                    let e = Engine::handle(s.core.clone());
                    for _ in 0..rng.random_range(0..4) {
                        crate::sync::thread::yield_now();
                    }
                    let ok = e.backup(&target).is_ok();
                    *s.backed_up.lock().unwrap_or_else(PoisonError::into_inner) = Some(ok);
                }),
            );
        }
        {
            let s = shared.clone();
            spawner.spawn(
                "import",
                Box::new(move |_| {
                    let e = Engine::handle(s.core.clone());
                    let r = crate::ops::bulk::tests::import(&e, &request);
                    if let Err(err) = &r {
                        eprintln!("NOTE: the concurrent import failed: {} {err}", err.code());
                    }
                    *s.imported.lock().unwrap_or_else(PoisonError::into_inner) = Some(r.is_ok());
                }),
            );
        }
        spawner.join();
        let shared = Arc::into_inner(shared).expect("every thread has ended");
        let result = self.check(e, &shared, &generated, &backup_dir, restore);
        let _ = std::fs::remove_dir_all(&files_dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let recorded = Recorded {
            list: shared.list,
            reg: shared.reg,
            isolation: self.isolation,
        };
        (recorded, result)
    }

    /// The invariants at the end (module documentation), but Elle's.
    fn check(
        &self,
        e: &Engine,
        s: &Shared,
        generated: &super::r#gen::graph::Graph,
        backup_dir: &Path,
        restore: &mut dyn FnMut(&Path) -> Engine,
    ) -> Result<(), String> {
        let mut commits = s
            .commits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        commits.sort_by_key(|c| c.0);
        let committed = committed_values(&commits);
        for (name, h) in [("list-append", &s.list), ("rw-register", &s.reg)] {
            for (event, process, ops) in h.events() {
                if event != Event::Ok {
                    continue;
                }
                for op in &ops {
                    let seen: Vec<i64> = match op {
                        Op::ReadList {
                            result: Some(l), ..
                        } => l.clone(),
                        Op::Read {
                            result: Some(Some(v)),
                            ..
                        } => vec![*v],
                        _ => Vec::new(),
                    };
                    if let Some(v) = seen.iter().find(|v| !committed.contains(v)) {
                        return Err(format!(
                            "{name}: a committed transaction of process {process} read {v}, \
                             which no committed transaction wrote: {ops:?}"
                        ));
                    }
                }
            }
        }
        let got = GraphModel::observe(e)?;
        let want = replay(self.keys, &commits);
        let default = got
            .graphs
            .get(DEFAULT_GRAPH_PATH)
            .ok_or("the default graph is missing")?;
        let mut want_model = GraphModel::new();
        want_model
            .graphs
            .insert(DEFAULT_GRAPH_PATH.to_owned(), want.clone());
        let mut got_model = GraphModel::new();
        got_model
            .graphs
            .insert(DEFAULT_GRAPH_PATH.to_owned(), default.clone());
        if let Some(d) = want_model.diff(&got_model) {
            return Err(format!(
                "the default graph is not the model replayed in commit order ({} commits): {d}",
                commits.len()
            ));
        }
        let imported = s
            .imported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(false);
        if !imported {
            return Err("the transactional import failed".to_owned());
        }
        let gen_model = ModelGraph::generated(&generated.0, &generated.1);
        let imp = got
            .graphs
            .get(&graph_path(IMPORT_GRAPH))
            .ok_or("the import graph is missing")?;
        let one = |g: &ModelGraph| {
            let mut m = GraphModel::new();
            m.graphs.insert(DEFAULT_GRAPH_PATH.to_owned(), g.clone());
            m
        };
        if let Some(d) = one(&gen_model).diff(&one(imp)) {
            return Err(format!(
                "the imported graph is not its generated graph: {d}"
            ));
        }
        let problems = e
            .check_integrity()
            .map_err(|err| format!("integrity check: {err}"))?;
        if !problems.is_empty() {
            return Err(format!("integrity check: {problems:?}"));
        }
        let backed_up = s
            .backed_up
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(false);
        if !backed_up {
            return Err("the backup failed".to_owned());
        }
        let r = restore(backup_dir);
        let restored = GraphModel::observe(&r);
        let closed = r.close();
        let restored = restored?;
        closed.map_err(|err| format!("close the restored backup: {err}"))?;
        let rdefault = restored
            .graphs
            .get(DEFAULT_GRAPH_PATH)
            .ok_or("the restored default graph is missing")?;
        if !(0..=commits.len()).any(|n| {
            one(&replay(self.keys, &commits[..n]))
                .diff(&one(rdefault))
                .is_none()
        }) {
            return Err(
                "the restored backup's default graph is the model of no prefix of the commits"
                    .to_owned(),
            );
        }
        let rimp = restored
            .graphs
            .get(&graph_path(IMPORT_GRAPH))
            .ok_or("the restored import graph is missing")?;
        let empty = ModelGraph::default();
        if one(rimp).diff(&one(&empty)).is_some() && one(rimp).diff(&one(&gen_model)).is_some() {
            return Err("the restored import graph is neither empty nor whole".to_owned());
        }
        Ok(())
    }

    /// Runs the harness on a new framework engine of `ctx`, its threads on
    /// `ctx.spawn`, and closes the engine; the lifecycle checks and the
    /// check on close run at the end of the test.
    ///
    /// # Panics
    ///
    /// If an invariant fails.
    pub(crate) fn run(&self, ctx: &mut super::TestContext) -> Recorded {
        let (recorded, r) = self.run_checked(ctx);
        if let Err(err) = r {
            panic!(
                "the concurrent harness failed (seed {}, {self:?}): {err}",
                ctx.seed_text()
            );
        }
        recorded
    }

    /// [`ConcurrentWorkload::run`], returning the first invariant that
    /// failed instead of panicking.
    pub(crate) fn run_checked(
        &self,
        ctx: &mut super::TestContext,
    ) -> (Recorded, Result<(), String>) {
        let e = ctx.new_engine();
        let dir = ctx.temp_dir().join("concurrent");
        std::fs::create_dir_all(&dir).expect("create the harness directory");
        let mut rng = ctx.stream("concurrent-setup");
        // The restore and the threads both need the context; the restore
        // runs after the join.
        let ctx_cell = std::cell::RefCell::new(ctx);
        let mut restore = |artefact: &Path| ctx_cell.borrow_mut().restore_engine(artefact);
        let mut spawner = CellSpawner(&ctx_cell);
        let out = self.execute(&e, &dir, &mut rng, &mut spawner, &mut restore);
        e.close().expect("close the harness engine");
        let _ = std::fs::remove_dir_all(&dir);
        out
    }
}

/// The context as a [`Spawner`] through a cell, beside the restore that
/// also borrows it.
struct CellSpawner<'a, 'b>(&'a std::cell::RefCell<&'b mut super::TestContext>);

impl Spawner for CellSpawner<'_, '_> {
    fn spawn(&mut self, label: &str, f: Box<dyn FnOnce(ChaCha8Rng) + Send + 'static>) {
        Spawner::spawn(&mut **self.0.borrow_mut(), label, f);
    }

    fn join(&mut self) {
        Spawner::join(&mut **self.0.borrow_mut());
    }
}

/// Histories of many runs merged into one per model and isolation, each
/// run's keys and processes moved past the earlier runs', so that one
/// `elle-cli` run checks them all: the runs share no key, and the
/// serializable and snapshot-isolation models use no real-time order.
/// One merged history of an [`ElleBatch`]: the history, the next key
/// base, the next process base, and the first key and seed of each run.
#[derive(Default)]
struct Merged {
    history: History,
    keys: u64,
    processes: usize,
    seeds: Vec<(u64, String)>,
}

/// Whether Elle can tell anything from `h`: a committed transaction read a
/// key that another one wrote, or saw a value that it did not write itself,
/// which may be that of an aborted transaction. Without either, no two
/// transactions depend on each other, and Elle has no verdict
/// (`empty-transaction-graph`): a short run may draw only readers and
/// writers that roll back (rmp #396).
pub(super) fn tells(h: &History) -> bool {
    let ok: Vec<Vec<Op>> = h
        .events()
        .into_iter()
        .filter(|e| e.0 == Event::Ok)
        .map(|e| e.2)
        .collect();
    let writes = |tx: &[Op], k: u64, v: Option<i64>| {
        tx.iter().any(|op| match *op {
            Op::Append { key, value } | Op::Write { key, value } => {
                key == k && v.is_none_or(|v| v == value)
            }
            _ => false,
        })
    };
    ok.iter().enumerate().any(|(i, tx)| {
        let depends = |k: u64, seen: &[i64]| {
            seen.iter().any(|v| !writes(tx, k, Some(*v)))
                || ok
                    .iter()
                    .enumerate()
                    .any(|(j, other)| j != i && writes(other, k, None))
        };
        tx.iter().any(|op| match op {
            Op::ReadList { key, result } => depends(*key, result.as_deref().unwrap_or_default()),
            Op::Read { key, result } => depends(*key, result.flatten().as_slice()),
            Op::Append { .. } | Op::Write { .. } => false,
        })
    })
}

#[derive(Default)]
pub(crate) struct ElleBatch {
    /// The merged history of each `(model, consistency)`.
    batches: BTreeMap<(&'static str, &'static str), Merged>,
}

impl ElleBatch {
    /// Adds the histories of one run, `seed` its seed text, with `keys`
    /// keys and `processes` processes. A history that tells Elle nothing
    /// ([`tells`]) is left out.
    pub(crate) fn add(&mut self, r: &Recorded, keys: u64, processes: usize, seed: &str) {
        let c = consistency(r.isolation);
        for (model, h) in [("list-append", &r.list), ("rw-register", &r.reg)] {
            if !tells(h) {
                continue;
            }
            let b = self.batches.entry((model, c)).or_default();
            b.history.append_shifted(h, b.keys, b.processes);
            b.seeds.push((b.keys, seed.to_owned()));
            b.keys += keys;
            b.processes += processes;
        }
    }

    /// Checks every merged history with `elle-cli`.
    ///
    /// # Panics
    ///
    /// If one is invalid, with the checker's output and the seed of each
    /// key range.
    pub(crate) fn check(&self, name: &str) {
        for ((model, c), b) in &self.batches {
            let (h, seeds) = (&b.history, &b.seeds);
            let v = super::history::elle(&format!("{name}-{model}-{c}"), &h.to_edn(), model, c);
            assert!(
                v.valid,
                "Elle: the {model} history is not {c}: {:?}\nkey ranges from (first key, seed): \
                 {seeds:?}\n{}\n{}",
                v.anomalies,
                v.path.display(),
                v.output
            );
        }
    }

    /// What `elle-cli` finds in each merged history: the model and
    /// consistency, the verdict, the anomaly types and the checker's
    /// output.
    pub(crate) fn anomalies(&self, name: &str) -> Vec<(String, bool, Vec<String>, String)> {
        let mut out = Vec::new();
        for ((model, c), b) in &self.batches {
            let v = super::history::elle(
                &format!("{name}-{model}-{c}"),
                &b.history.to_edn(),
                model,
                c,
            );
            out.push((
                format!("{model} {c}"),
                v.valid,
                v.anomalies.clone(),
                v.output.clone(),
            ));
        }
        out
    }
}

/// A [`Spawner`] of `shuttle` threads: each thread's stream is the run
/// seed's stream of its label, as `ctx.spawn` gives it.
#[cfg(all(shuttle, not(loom)))]
struct ShuttleSpawner {
    seed: u64,
    handles: Vec<(String, shuttle::thread::JoinHandle<()>)>,
}

#[cfg(all(shuttle, not(loom)))]
impl Spawner for ShuttleSpawner {
    fn spawn(&mut self, label: &str, f: Box<dyn FnOnce(ChaCha8Rng) + Send + 'static>) {
        let rng = ChaCha8Rng::seed_from_u64(super::random::stream_seed(self.seed, label));
        let handle = shuttle::thread::Builder::new()
            .name(label.to_owned())
            .spawn(move || f(rng))
            .expect("start a shuttle thread");
        self.handles.push((label.to_owned(), handle));
    }

    fn join(&mut self) {
        for (label, h) in self.handles.drain(..) {
            if h.join().is_err() {
                panic!("the harness thread `{label}` panicked");
            }
        }
    }
}

/// The outcome of `run_shuttle`.
#[cfg(all(shuttle, not(loom)))]
#[derive(Debug)]
pub(crate) enum ShuttleOutcome {
    /// Every schedule passed.
    Passed,
    /// A schedule failed: the panic message, the schedule, and the panic
    /// message of its replay.
    Failed {
        message: String,
        schedule: String,
        replayed: String,
    },
}

/// The `shuttle` configuration of the harness: the default, with 4 MiB
/// stacks. The default 60 KiB stack (`shuttle-engine-0.1.3/src/config.rs`,
/// `stack_size: 0xf000`) overflows in a restore (SIGSEGV, measured).
#[cfg(all(shuttle, not(loom)))]
pub(crate) fn shuttle_config() -> shuttle::Config {
    let mut c = shuttle::Config::new();
    c.stack_size = 4 << 20;
    c
}

/// `shuttle::check_random` with [`shuttle_config`]'s stacks: every
/// `shuttle` test outside the harness uses it, never `check_random`, whose
/// default stack overflows in the engine (rmp #423). The schedules derive
/// from the root seed of the run and the name of the test.
///
/// # Panics
///
/// If a schedule fails, after the seed is printed.
#[cfg(all(shuttle, not(loom)))]
pub(crate) fn check_random(f: impl Fn() + Send + Sync + 'static, iterations: usize) {
    let config = super::random::Config::from_env().unwrap_or_else(|e| panic!("{e}"));
    let test = std::thread::current().name().unwrap_or("").to_owned();
    println!("NOTE: LPG_TEST_SEED={:X}", config.root);
    shuttle::Runner::new(
        shuttle::scheduler::RandomScheduler::new_from_seed(
            super::random::test_seed(config.root, &test),
            iterations,
        ),
        shuttle_config(),
    )
    .run(f);
}

/// Runs `w` under `iterations` random `shuttle` schedules seeded with the
/// run seed of `ctx`: `shuttle::check_random_with_seed`'s scheduler
/// (`RandomScheduler::new_from_seed`) with [`shuttle_config`]'s stacks, on
/// the environment's storage stack, cap and `Tuning` (time triggers off);
/// each schedule creates its engine in its own directory under the test's
/// directory and removes it. When an invariant fails, the schedule of the
/// whole run, taken once its engine has closed, is serialised
/// (`shuttle_engine`'s `CurrentSchedule` and `serialize_schedule`, what
/// `shuttle` prints for `shuttle::replay`), printed, kept for the failure
/// output and replayed with `shuttle::replay`'s scheduler
/// (`ReplayScheduler`), allowed to end with the schedule: what the run does
/// after the capture (its panic, its directory's removal) is not in it. A
/// schedule taken at the failure itself, before the close, did not replay
/// to it (measured: the replay ended with its schedule, without the
/// panic).
///
/// # Panics
///
/// If a schedule fails without a recorded schedule (a panic outside the
/// invariant checks).
#[cfg(all(shuttle, not(loom)))]
pub(crate) fn run_shuttle(
    ctx: &mut super::TestContext,
    w: ConcurrentWorkload,
    iterations: usize,
) -> ShuttleOutcome {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let seed = ctx.run_seed;
    let env = ctx.env().clone();
    let base = ctx.temp_dir().to_path_buf();
    let failed: std::sync::Arc<std::sync::Mutex<Option<String>>> = std::sync::Arc::default();
    let body = || {
        let (env, base, failed) = (env.clone(), base.clone(), failed.clone());
        move || shuttle_schedule(&env, &base, seed, w, &failed)
    };
    let first = catch_unwind(AssertUnwindSafe(|| {
        shuttle::Runner::new(
            shuttle::scheduler::RandomScheduler::new_from_seed(seed, iterations),
            shuttle_config(),
        )
        .run(body());
    }));
    let Err(payload) = first else {
        return ShuttleOutcome::Passed;
    };
    let message = super::lifecycle::payload_text(&*payload);
    let schedule = failed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .unwrap_or_else(|| {
            panic!("a shuttle schedule failed outside the invariant checks: {message}")
        });
    eprintln!("NOTE: failing shuttle schedule (shuttle::replay): {schedule}");
    ctx.life.schedule = Some(schedule.clone());
    let replayed = catch_unwind(AssertUnwindSafe(|| {
        // The schedule ends where the invariant failed; what the failing
        // run does after it (the threads stopping while the panic
        // unwinds) is not part of it.
        let mut replay = shuttle::scheduler::ReplayScheduler::new_from_encoded(&schedule);
        replay.set_allow_incomplete();
        shuttle::Runner::new(replay, shuttle_config()).run(body());
    }));
    let replayed = match replayed {
        Ok(()) => "the replay passed".to_owned(),
        Err(p) => super::lifecycle::payload_text(&*p),
    };
    ShuttleOutcome::Failed {
        message,
        schedule,
        replayed,
    }
}

/// One `shuttle` schedule: a fresh engine on the environment's stack in a
/// directory of its own, the harness, the engine's close, the directory's
/// removal.
#[cfg(all(shuttle, not(loom)))]
fn shuttle_schedule(
    env: &super::env::RandomEnv,
    base: &Path,
    seed: u64,
    w: ConcurrentWorkload,
    failed: &std::sync::Mutex<Option<String>>,
) {
    use crate::storage::fault::FaultStorage;
    /// Removes the schedule's directory, also when it fails.
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = Dir(base.join(format!("schedule-{n}")));
    let location = dir.0.join("db");
    std::fs::create_dir_all(&location).expect("create the schedule directory");
    let storage = |stream: &str| -> Arc<FaultStorage> {
        let base_storage: Box<dyn crate::storage::Storage> = match env.base {
            super::env::Base::Fs => Box::new(crate::storage::FsStorage),
            super::env::Base::NoFlush => Box::new(super::NoFlush),
        };
        let stack = super::storage::stack(
            base_storage,
            &env.wrappers,
            false,
            &std::sync::Arc::new(super::storage::Violations::default()),
            &std::sync::Arc::new(super::storage::Handles::new(super::storage::HANDLE_LIMIT)),
        );
        let rng = ChaCha8Rng::seed_from_u64(super::random::stream_seed(seed, stream));
        Arc::new(FaultStorage::with_rng(stack, rng))
    };
    // The time triggers of the collector and the checkpointer read the
    // wall clock (`src/tx/mvcc.rs`, `wait_gc`; `src/storage/checkpoint.rs`,
    // `run_thread`), which `shuttle` does not control: a pass that a slow
    // schedule triggers by time would make its replay take another path.
    // Commits and WAL bytes still trigger both.
    let tuning = crate::storage::engine::Tuning {
        checkpoint_interval: std::time::Duration::from_secs(3600),
        gc_interval: std::time::Duration::from_secs(3600),
        ..env.tuning.tuning()
    };
    let e = Engine::create_tuned(
        &location,
        storage("fault-1"),
        env.cap,
        super::OWNER,
        Arc::new(super::env::NullSink),
        tuning,
    )
    .expect("create the schedule's engine");
    let mut rng = ChaCha8Rng::seed_from_u64(super::random::stream_seed(seed, "concurrent-setup"));
    let mut spawner = ShuttleSpawner {
        seed,
        handles: Vec::new(),
    };
    let restored_dir = dir.0.join("restored");
    let mut restore = |artefact: &Path| {
        std::fs::create_dir_all(&restored_dir).expect("create the restore target");
        crate::ops::restore::restore(
            artefact,
            &restored_dir,
            storage("fault-2"),
            env.cap,
            Arc::new(super::env::NullSink),
        )
        .expect("restore the backup")
    };
    let (_, r) = w.execute(&e, &dir.0, &mut rng, &mut spawner, &mut restore);
    let accountant = e.core().accountant.clone();
    e.close().expect("close the schedule's engine");
    if let Err(err) = r {
        // The schedule of the whole run, taken at its end as for a run that
        // passes: the replay then runs the same steps to the same panic.
        let schedule = shuttle_engine::scheduler::serialization::serialize_schedule(
            &shuttle_engine::runtime::execution::CurrentSchedule::get_schedule(),
        );
        *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(schedule);
        panic!("the concurrent harness failed under shuttle (seed {seed:X}): {err}");
    }
    assert_eq!(accountant.used(), 0, "the accountant after the close");
}
