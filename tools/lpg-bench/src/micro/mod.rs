//! The component micro-benchmark layer (TS-30 Benchmark framework,
//! Layers; rmp #122): each internal component of lpg measured alone, down
//! to sub-microsecond operations, as Apache Lucene's
//! `lucene/benchmark-jmh` measures hot paths (Lucene @ `3d903e3`,
//! Apache-2.0, Copyright The Apache Software Foundation;
//! `AdvanceBenchmark.java`: `@Fork`, `@Warmup`, `@Measurement`,
//! `@BenchmarkMode`, `@State`, `@Setup(Level.Trial)`).
//!
//! The layer uses the framework's own batch timer: a micro-benchmark is
//! the task `Micro(<name> [key:value]...)` of an algorithm file, so it
//! runs under the same executor, probes, statistics, result checks and
//! competition runner as every other task (rmp #122 DECISION). The JMH
//! parts map as follows:
//!
//! | JMH | Here |
//! |---|---|
//! | `@Fork(n)` | one fresh process per iteration of `lpg-bench compare` (`iterations`) |
//! | `@State`, `@Setup(Level.Trial)` | [`Bench::prepare`], once per task, untimed; it builds the state and checks the operation's result (count or digest) before anything is measured |
//! | `@Warmup(iterations)` | `warmup:N`: N batches run untimed and unrecorded after `prepare` |
//! | `@Measurement(iterations)` | the repetitions of the sequence, `{ Micro(...) } : N` |
//! | `@Setup(Level.Iteration)` | [`Bench::before`], untimed, before each batch |
//! | `@OperationsPerInvocation` | `batch:B`: one task run is B operations; its record count is the operations done, so time and allocations per operation are the run's figures divided by its records |
//! | `Blackhole` | `std::hint::black_box` on every result |
//!
//! **Batching under the probe-cost rule.** Every task run is wrapped by the
//! probes, whose cost is the calibration's empty interval; a run shorter
//! than 100 empty intervals is flagged `batch` in the reports (rmp #115).
//! The batch is a parameter of the file, never sized at run time, so that
//! every process of a competition runs the same batch and compares like
//! with like. [`report`]'s `RepMicro` prints, per micro-benchmark, the
//! batch, the time and allocations per operation with their uncertainty,
//! and the probe cost as a share of a run.
//!
//! **Result checks** (Reporting honesty, rule 5). `prepare` checks the
//! operation's result against an expectation computed independently and
//! records it as the run's result check (`TaskCtx::check`, compared across
//! processes and competitors by the competition runner); each batch's
//! result is checked again after the batch, outside the measured interval
//! ([`Bench::after`]). A wrong result is a fatal error: the run fails and
//! no figure of it is reported.
//!
//! **Data.** Every benchmark keeps its files in its own subdirectory of
//! `LPG_BENCH_WORK_DIR`. Its state (engines, databases, pools, files) is
//! released when the sequence that runs it ends ([`PerfTask::close`]), not
//! when the run ends (rmp #122 FINDING: `algs/micro/btree.alg` held 11
//! databases at once).
//!
//! **Shared preparation** (rmp #269). A benchmark whose batches leave its
//! state unchanged, or whose [`Bench::rewind`] restores it exactly
//! ([`Bench::reusable`]), parks its state when its sequence ends; the next
//! task of the same name and state parameters (every parameter but
//! `batch` and `warmup`) takes it, rewound, instead of preparing again,
//! and records the same result check. One state at most is parked: it is
//! dropped when any other task prepares or parks, or when the last task of
//! its key is dropped.
//!
//! **Pool counters.** lpg publishes its buffer pool's hits and faults only
//! at checkpoints; each benchmark publishes those of the engines it holds
//! ([`Bench::publish_metrics`]) at both ends of every measured run, outside
//! the measured figures, so that the cache verdict of a `Micro(...)` run is
//! its own (rmp #122 FINDING).

pub mod report;

#[cfg(feature = "bolt")]
mod bolt;
mod btree;
mod codec;
mod gql;
mod latch;
mod numeric;
mod ops;
mod path;
mod pool;
pub(crate) mod queries;
mod rows;
mod space;
mod wal;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

use lpg::obs::MetricsSink;
use lpg::storage::Storage;

use crate::run::PerfRunData;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// The command of the micro-benchmark task.
pub const TASK: &str = "Micro";

/// What a measured batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Done {
    /// Operations done: the run's record count.
    pub ops: u64,
    /// The batch's result (a count or a digest), checked by
    /// [`Bench::after`].
    pub result: u64,
}

/// What a benchmark runs with.
pub struct Env {
    /// Its own directory under `LPG_BENCH_WORK_DIR`, removed with it.
    pub dir: PathBuf,
    /// The run's storage (lpg's `FsStorage` behind the counting wrapper).
    pub storage: Arc<dyn Storage>,
    /// The metrics sink lpg is given: the run's aggregator, behind a tally
    /// the result checks read.
    pub sink: Arc<dyn MetricsSink>,
    /// The tally of every metric lpg sent through [`Env::sink`].
    pub tally: Arc<Tally>,
}

impl Drop for Env {
    fn drop(&mut self) {
        // Graph data is deleted after the run (CLAUDE.md); a failure is
        // printed, never hidden.
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("micro: could not remove {}: {e}", self.dir.display());
        }
    }
}

/// The context of each step of a benchmark.
pub struct Cx<'a> {
    /// The run.
    pub run: &'a PerfRunData,
    /// The benchmark's environment.
    pub env: &'a Env,
}

/// A micro-benchmark.
pub trait Bench: Send {
    /// Builds the state (JMH `@Setup(Level.Trial)`), untimed, then runs the
    /// operation and checks its result against an expectation computed
    /// independently. Returns the checked value, recorded as the run's
    /// result check.
    ///
    /// # Errors
    ///
    /// [`TaskError::Fatal`] for a wrong result; [`TaskError::Failed`] for
    /// an lpg error.
    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError>;

    /// Untimed preparation of one batch (JMH `@Setup(Level.Iteration)`).
    ///
    /// # Errors
    ///
    /// As [`Bench::prepare`].
    fn before(&mut self, cx: &Cx<'_>, batch: u64) -> Result<(), TaskError> {
        let _ = (cx, batch);
        Ok(())
    }

    /// The measured batch of `batch` operations.
    ///
    /// # Errors
    ///
    /// As [`Bench::prepare`].
    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError>;

    /// Checks the result of the batch that returned `done`, untimed.
    ///
    /// # Errors
    ///
    /// [`TaskError::Fatal`] for a wrong result.
    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError>;

    /// The only batch the benchmark accepts, for a whole operation whose
    /// state [`Bench::before`] resets (a checkpoint, an open, a backup).
    fn fixed_batch(&self) -> Option<u64> {
        None
    }

    /// Whether its prepared state may serve the next task of the same
    /// benchmark and state parameters (rmp #269): true only when no batch
    /// changes that state, or [`Bench::rewind`] restores it exactly, so
    /// that every measured batch starts from the state a fresh
    /// [`Bench::prepare`] would give. False by default.
    fn reusable(&self) -> bool {
        false
    }

    /// Returns a reusable state to what [`Bench::prepare`] left (cursors,
    /// generators), before it serves another task. Nothing by default.
    fn rewind(&mut self) {}

    /// Publishes the buffer-pool counters of the engines or databases the
    /// benchmark holds to the environment's sink
    /// ([`PerfTask::publish_metrics`]): lpg publishes them only at
    /// checkpoints, so without it every micro task's cache verdict was void
    /// (rmp #122 FINDING). Nothing for a benchmark without a pool.
    fn publish_metrics(&self) {}
}

/// Publishes the pool counters of an engine, if open.
pub(crate) fn publish_engine(e: Option<&lpg::bench::engine::Engine>) {
    if let Some(e) = e {
        e.pool().publish_metrics();
    }
}

/// Publishes the pool counters of a database, if open (a closed one has
/// nothing to publish).
pub(crate) fn publish_database(db: Option<&lpg::Database>) {
    if let Some(db) = db {
        let _ = lpg::bench::publish_metrics(db);
    }
}

/// The parameters of a `Micro(...)` task: `key:value` words after the
/// benchmark's name. Every key must be read by the benchmark.
#[derive(Debug, Default)]
pub struct Params {
    values: BTreeMap<String, String>,
    read: std::collections::BTreeSet<String>,
}

impl Params {
    fn parse(words: &[&str]) -> Result<Params, String> {
        let mut values = BTreeMap::new();
        for w in words {
            let (k, v) = w
                .split_once(':')
                .ok_or_else(|| format!("parameter {w:?} is not key:value"))?;
            if values.insert(k.to_owned(), v.to_owned()).is_some() {
                return Err(format!("parameter {k} given twice"));
            }
        }
        Ok(Params {
            values,
            read: std::collections::BTreeSet::new(),
        })
    }

    /// The value of `key` parsed as `T`, or `default`.
    ///
    /// # Errors
    ///
    /// A value that does not parse.
    pub fn get<T: std::str::FromStr>(&mut self, key: &str, default: T) -> Result<T, String> {
        self.read.insert(key.to_owned());
        match self.values.get(key) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|_| format!("parameter {key}:{v} is not a valid value")),
        }
    }

    /// The value of `key`, one of `allowed`, or `default`.
    ///
    /// # Errors
    ///
    /// Another value.
    pub fn choice(
        &mut self,
        key: &str,
        allowed: &[&'static str],
        default: &'static str,
    ) -> Result<&'static str, String> {
        let v: String = self.get(key, default.to_owned())?;
        allowed.iter().copied().find(|a| *a == v).ok_or_else(|| {
            format!(
                "parameter {key}:{v}: expected one of {}",
                allowed.join(", ")
            )
        })
    }

    fn unread(&self) -> Vec<&str> {
        self.values
            .keys()
            .filter(|k| !self.read.contains(*k))
            .map(String::as_str)
            .collect()
    }
}

#[cfg(feature = "bolt")]
pub(crate) use bolt::AnyClient;

/// Makes a benchmark from its name; `None` for a name the module does
/// not have.
type Maker = fn(&str, &mut Params) -> Option<Result<Box<dyn Bench>, String>>;

/// The modules' makers, in catalogue order.
const MAKERS: &[Maker] = &[
    btree::make,
    pool::make,
    wal::make,
    codec::make,
    gql::make,
    numeric::make,
    path::make,
    ops::make,
    queries::make,
    rows::make,
    latch::make,
    space::make,
    #[cfg(feature = "bolt")]
    bolt::make,
];

/// Every micro-benchmark name, in catalogue order, for the help of an
/// unknown name.
pub const NAMES: &[&str] = &[
    "btree.build",
    "btree.insert",
    "btree.seek",
    "btree.scan",
    "btree.adjacency",
    "btree.leaf_search",
    "btree.leaf_decode",
    "btree.leaf_encode",
    "pool.hit",
    "pool.miss",
    "pool.evict",
    "pool.random",
    "pool.cleaner",
    "pool.floor",
    "pool.threads",
    "wal.append",
    "wal.fpi",
    "wal.commit",
    "wal.group_commit",
    "wal.checkpoint",
    "wal.checkpoint_trigger",
    "wal.recovery",
    "value.encode",
    "value.decode",
    "value.key",
    "mvcc.visible",
    "spill.spool",
    "spill.map",
    "sort.external",
    "bulk.build",
    "obs.counter",
    "gql.parse",
    "gql.bind",
    "gql.plan",
    "gql.call",
    "numeric.arith",
    "numeric.less",
    "numeric.cast",
    "numeric.typed",
    "path.match",
    "storage.read",
    "storage.write_sync",
    "files.create",
    "files.open",
    "files.grow",
    "backup",
    "restore",
    "migrate",
    "query.layout",
    "query.layout_insert",
    "query.snb_short",
    "query.rows",
    "latch.read",
    "space.estimate",
    "space.extent",
    #[cfg(feature = "bolt")]
    "bolt.encode",
    #[cfg(feature = "bolt")]
    "bolt.decode",
    #[cfg(feature = "bolt")]
    "bolt.frame",
    #[cfg(feature = "bolt")]
    "bolt.dechunk",
    #[cfg(feature = "bolt")]
    "bolt.handshake",
    #[cfg(feature = "bolt")]
    "bolt.connect",
    #[cfg(feature = "bolt")]
    "bolt.exchange",
];

fn make(name: &str, params: &mut Params) -> Result<Box<dyn Bench>, String> {
    for m in MAKERS {
        if let Some(r) = m(name, params) {
            return r;
        }
    }
    Err(format!(
        "unknown micro-benchmark {name:?}; known: {}",
        NAMES.join(", ")
    ))
}

/// A prepared state kept for the next task of its state key (rmp #269).
struct Parked {
    // Field order is drop order, as in `MicroTask`.
    bench: Box<dyn Bench>,
    env: Env,
    /// The result check its `prepare` returned.
    check: String,
}

/// Where the tasks of one state key (the benchmark's name and its
/// parameters other than `batch` and `warmup`) park a prepared state.
/// Every task of the key holds it, so a parked state is dropped, its
/// directory removed, at the latest when the last of them is.
#[derive(Default)]
struct Slot {
    parked: Mutex<Option<Parked>>,
}

/// The live slots by state key.
static SLOTS: Mutex<Vec<(String, Weak<Slot>)>> = Mutex::new(Vec::new());
/// The slot that holds the one parked state of the process, if any: a
/// state stays parked only until the next task prepares or parks, so at
/// most one state more than before is held at a time (rmp #122 FINDING:
/// states are released when their sequence ends).
static LAST: Mutex<Option<Weak<Slot>>> = Mutex::new(None);

/// The slot of `key`, shared with every live task of that key.
fn slot_for(key: &str) -> Arc<Slot> {
    let mut slots = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
    slots.retain(|(_, w)| w.strong_count() > 0);
    if let Some(s) = slots
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, w)| w.upgrade())
    {
        return s;
    }
    let s = Arc::new(Slot::default());
    slots.push((key.to_owned(), Arc::downgrade(&s)));
    s
}

/// Drops the parked state, if any (outside every lock: dropping it
/// closes engines and removes a directory).
fn drop_parked() {
    let last = LAST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .and_then(|w| w.upgrade());
    if let Some(slot) = last {
        let p = slot
            .parked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(p);
    }
}

/// Parks `p` in `slot`, dropping the state parked before.
fn park(slot: &Arc<Slot>, p: Parked) {
    drop_parked();
    *slot.parked.lock().unwrap_or_else(PoisonError::into_inner) = Some(p);
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(slot));
}

/// A micro-benchmark task.
struct MicroTask {
    // Field order is drop order: the benchmark's engines and files go
    // before the environment removes its directory.
    bench: Box<dyn Bench>,
    env: Option<Env>,
    /// The result check of the prepared state, kept to park it.
    check: Option<String>,
    /// The parking place of its state key (rmp #269).
    slot: Arc<Slot>,
    name: String,
    /// The text between the parentheses, the task's identity.
    params: String,
    batch: u64,
    warmup: u64,
    last: Option<Done>,
}

impl MicroTask {
    fn from_spec(spec: &TaskSpec) -> Result<MicroTask, String> {
        let text = spec
            .params
            .clone()
            .ok_or("needs a micro-benchmark name: Micro(<name> [key:value]...)")?;
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|w| !w.is_empty())
            .collect();
        let (name, rest) = words
            .split_first()
            .ok_or("needs a micro-benchmark name: Micro(<name> [key:value]...)")?;
        let mut p = Params::parse(rest)?;
        let batch: u64 = p.get("batch", 0)?;
        let warmup: u64 = p.get("warmup", 0)?;
        // The state key (rmp #269): what `prepare` builds depends on the
        // name and these parameters only.
        let state_key = std::iter::once((*name).to_owned())
            .chain(
                p.values
                    .iter()
                    .filter(|(k, _)| *k != "batch" && *k != "warmup")
                    .map(|(k, v)| format!("{k}:{v}")),
            )
            .collect::<Vec<_>>()
            .join(" ");
        let bench = make(name, &mut p)?;
        let unread = p.unread();
        if !unread.is_empty() {
            return Err(format!(
                "{name} does not take the parameter(s) {}",
                unread.join(", ")
            ));
        }
        let batch = match (bench.fixed_batch(), batch) {
            (Some(f), 0) => f,
            (Some(f), b) if b == f => f,
            (Some(f), b) => {
                return Err(format!(
                    "{name} measures one whole operation per run: batch must be {f}, got {b}"
                ));
            }
            (None, 0) => {
                return Err(format!(
                    "{name} needs batch:<operations per run>: no source fixes a default, and \
                     every process of a comparison must run the same batch"
                ));
            }
            (None, b) => b,
        };
        Ok(MicroTask {
            bench,
            env: None,
            check: None,
            slot: slot_for(&state_key),
            name: (*name).to_owned(),
            params: text,
            batch,
            warmup,
            last: None,
        })
    }

    /// A new task of the same text, with no state.
    fn fresh(&self) -> Result<MicroTask, String> {
        MicroTask::from_spec(&TaskSpec {
            name: TASK.to_owned(),
            params: Some(self.params.clone()),
            prefix: None,
            line: 0,
        })
    }

    fn env(run: &PerfRunData, name: &str) -> Result<Env, TaskError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = run.work_dir().ok_or_else(|| {
            TaskError::Fatal("micro-benchmarks need LPG_BENCH_WORK_DIR".to_owned())
        })?;
        let dir = base.join(format!(
            "micro-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)
            .map_err(|e| TaskError::Fatal(format!("create {}: {e}", dir.display())))?;
        let tally = Arc::new(Tally::new(run.metrics_sink()));
        Ok(Env {
            dir,
            storage: run.storage(),
            sink: tally.clone(),
            tally,
        })
    }
}

impl PerfTask for MicroTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if self.env.is_none() {
            // rmp #269: the state a task of the same key parked, rewound
            // to what `prepare` left; else a fresh one.
            let parked = if self.bench.reusable() {
                self.slot
                    .parked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
            } else {
                None
            };
            let (env, check) = match parked {
                Some(p) => {
                    self.bench = p.bench;
                    self.bench.rewind();
                    (p.env, p.check)
                }
                None => {
                    drop_parked();
                    let env = MicroTask::env(ctx.run, &self.name)?;
                    let check = self.bench.prepare(&Cx {
                        run: ctx.run,
                        env: &env,
                    })?;
                    (env, check)
                }
            };
            let cx = Cx {
                run: ctx.run,
                env: &env,
            };
            ctx.check(&format!("micro/{}", self.params), &check)?;
            self.check = Some(check);
            for _ in 0..self.warmup {
                self.bench.before(&cx, self.batch)?;
                let d = self.bench.run(&cx, self.batch)?;
                self.bench.after(&cx, self.batch, d)?;
            }
            self.env = Some(env);
        }
        let env = self
            .env
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("no environment".into()))?;
        self.bench.before(&Cx { run: ctx.run, env }, self.batch)
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        ctx.set_label("micro", &self.params);
        let env = self
            .env
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("no environment".into()))?;
        let d = self
            .bench
            .run(&Cx { run: ctx.run, env }, black_box(self.batch))?;
        let ops = d.ops;
        // `planted.wrong` (rmp #599): another result, for the check of
        // `after` to refuse.
        let result = d.result ^ u64::from(crate::task::planted_wrong());
        self.last = Some(black_box(Done { ops, result }));
        Ok(ops)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let (Some(d), Some(env)) = (self.last.take(), self.env.as_ref()) else {
            return Ok(());
        };
        self.bench.after(&Cx { run: ctx.run, env }, self.batch, d)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        // A clone for another thread builds its own state.
        match self.fresh() {
            Ok(t) => Box::new(t),
            Err(e) => Box::new(Broken(e)),
        }
    }

    fn close(&mut self) {
        // The benchmark's engines and files go first, then the environment
        // removes its directory (the field order of `MicroTask`); a later
        // run prepares a new state, or takes this one when it is reusable
        // and parked (rmp #269).
        match self.fresh() {
            Ok(t) => {
                let bench = std::mem::replace(&mut self.bench, t.bench);
                let (env, check) = (self.env.take(), self.check.take());
                self.last = None;
                match (env, check) {
                    (Some(env), Some(check)) if bench.reusable() => {
                        park(&self.slot, Parked { bench, env, check });
                    }
                    (env, _) => {
                        drop(bench);
                        drop(env);
                    }
                }
            }
            // It built from the same text once, so this does not happen;
            // the state is then released when the run ends.
            Err(e) => eprintln!("micro: {}: could not release: {e}", self.name),
        }
    }

    fn publish_metrics(&self) {
        if self.env.is_some() {
            self.bench.publish_metrics();
        }
    }

    fn log_message(&self, runs: u64) -> String {
        format!("{}: {runs} batches of {} operations", self.name, self.batch)
    }
}

/// A clone whose spec no longer builds (it built once, so this does not
/// happen); it fails every run with the reason.
struct Broken(String);

impl PerfTask for Broken {
    fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        Err(TaskError::Fatal(self.0.clone()))
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(Broken(self.0.clone()))
    }
}

/// Registers `Micro` and `RepMicro`.
pub fn register(r: &mut Registry) {
    r.register(TASK, |s: &TaskSpec| {
        MicroTask::from_spec(s).map(|t| Box::new(t) as Box<dyn PerfTask>)
    });
    report::register(r);
}

/// Counts and sums every metric lpg sends, then forwards it to the run's
/// aggregator, so that a result check can read exact totals (the
/// aggregator keeps histograms, not their sums). Reads take a shared
/// lock; the first call of a name takes the write lock once.
pub struct Tally {
    inner: Arc<dyn MetricsSink>,
    slots: RwLock<HashMap<&'static str, Arc<[AtomicU64; 2]>>>,
}

impl Tally {
    fn new(inner: Arc<dyn MetricsSink>) -> Tally {
        Tally {
            inner,
            slots: RwLock::new(HashMap::new()),
        }
    }

    fn slot(&self, name: &'static str) -> Arc<[AtomicU64; 2]> {
        if let Some(s) = self
            .slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            return Arc::clone(s);
        }
        Arc::clone(
            self.slots
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name)
                .or_insert_with(|| Arc::new([AtomicU64::new(0), AtomicU64::new(0)])),
        )
    }

    fn add(&self, name: &'static str, value: u64) {
        let s = self.slot(name);
        s[0].fetch_add(1, Ordering::Relaxed);
        s[1].fetch_add(value, Ordering::Relaxed);
    }

    /// Calls and the sum of values of `name` (a counter's sum is its
    /// total; a histogram's calls are its samples).
    #[must_use]
    pub fn get(&self, name: &str) -> (u64, u64) {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .map_or((0, 0), |s| {
                (s[0].load(Ordering::Relaxed), s[1].load(Ordering::Relaxed))
            })
    }

    /// The sum of values of `name`.
    #[must_use]
    pub fn sum(&self, name: &str) -> u64 {
        self.get(name).1
    }
}

impl MetricsSink for Tally {
    fn counter(&self, name: &'static str, delta: u64) {
        self.add(name, delta);
        self.inner.counter(name, delta);
    }

    fn gauge(&self, name: &'static str, value: u64) {
        self.inner.gauge(name, value);
    }

    fn histogram(&self, name: &'static str, value: u64) {
        self.add(name, value);
        self.inner.histogram(name, value);
    }
}

// ---------------------------------------------------------------------
// Helpers shared by the benchmark modules.

/// An lpg error: the run is recorded as failed and continues.
pub(crate) fn failed(what: &str, e: impl std::fmt::Display) -> TaskError {
    TaskError::Failed(format!("{what}: {e}"))
}

/// A wrong result: the run fails and no figure of it is reported.
pub(crate) fn wrong(what: impl std::fmt::Display) -> TaskError {
    TaskError::Fatal(format!("wrong result: {what}"))
}

/// Fails with [`wrong`] unless `got == want`.
pub(crate) fn expect_eq<T: PartialEq + std::fmt::Debug>(
    what: &str,
    got: T,
    want: T,
) -> Result<(), TaskError> {
    if got == want {
        Ok(())
    } else {
        Err(wrong(format!("{what}: got {got:?}, expected {want:?}")))
    }
}

/// FNV-1a, 64 bits: the digest of result checks.
#[must_use]
pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Drops the clean pages of the file at `path` from the operating-system
/// cache (`posix_fadvise(POSIX_FADV_DONTNEED)`, no root).
pub(crate) fn evict(path: &Path) -> Result<(), TaskError> {
    let f = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| failed(&format!("open {}", path.display()), e))?;
    rustix::fs::fadvise(&f, 0, None, rustix::fs::Advice::DontNeed)
        .map_err(|e| failed(&format!("posix_fadvise {}", path.display()), e))
}

/// [`evict`] for every regular file of `dir`.
pub(crate) fn evict_dir(dir: &Path) -> Result<(), TaskError> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| failed(&format!("list {}", dir.display()), e))?;
    for e in entries {
        let e = e.map_err(|e| failed(&format!("list {}", dir.display()), e))?;
        if e.file_type().is_ok_and(|t| t.is_file()) {
            evict(&e.path())?;
        }
    }
    Ok(())
}

/// A new empty directory `name` under the benchmark's directory,
/// replacing one of that name.
pub(crate) fn fresh_dir(env: &Env, name: &str) -> Result<PathBuf, TaskError> {
    let d = env.dir.join(name);
    match std::fs::remove_dir_all(&d) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(&format!("remove {}", d.display()), e)),
    }
    std::fs::create_dir_all(&d).map_err(|e| failed(&format!("create {}", d.display()), e))?;
    Ok(d)
}

/// `n` indices below `len` drawn uniformly with seed `seed`.
pub(crate) fn picks(n: u64, len: usize, seed: u64) -> Vec<u32> {
    use rand::{RngExt, SeedableRng};
    let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    let len = u32::try_from(len).unwrap_or(u32::MAX).max(1);
    (0..n).map(|_| rng.random_range(0..len)).collect()
}

/// The 29-byte adjacency key `(node, direction, type, neighbour, edge)`,
/// big-endian (TS-06), as the laboratory's B+tree and bulk workloads
/// built them.
#[must_use]
pub(crate) fn adj_key(node: u64, dir: u8, ty: u32, nbr: u64, edge: u64) -> [u8; 29] {
    let mut k = [0u8; 29];
    k[..8].copy_from_slice(&node.to_be_bytes());
    k[8] = dir;
    k[9..13].copy_from_slice(&ty.to_be_bytes());
    k[13..21].copy_from_slice(&nbr.to_be_bytes());
    k[21..].copy_from_slice(&edge.to_be_bytes());
    k
}

/// Shorthand for an lpg error's text in a result.
pub(crate) trait OrFail<T> {
    /// Maps an error to [`failed`] with `what`.
    fn or_fail(self, what: &str) -> Result<T, TaskError>;
}

impl<T, E: std::fmt::Display> OrFail<T> for Result<T, E> {
    fn or_fail(self, what: &str) -> Result<T, TaskError> {
        self.map_err(|e| failed(what, e))
    }
}
