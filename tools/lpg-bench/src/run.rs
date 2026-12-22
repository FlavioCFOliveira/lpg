//! The run context (TS-30 Benchmark framework, Task contract; rmp #114),
//! as Apache Lucene's `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/PerfRunData.java` @ `3d903e3` (Apache-2.0): the
//! configuration, the round, the points, the root seed, the work
//! directory, the open database and sessions, and the sources. It is
//! shared by every thread of the run, so each mutable part sits behind its
//! own lock.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rand::rngs::ChaCha8Rng;

use crate::config::Config;
use crate::env::Environment;
use crate::feeds::Sources;
use crate::probes::calibrate::Calibration;
use crate::probes::hw::HwCounters;
use crate::probes::storage::CountingStorage;
use crate::probes::{Probes, mono_ns};
use crate::seeds;
use crate::stats::Points;
use crate::task::TaskError;

/// What a run needs besides its configuration.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// The root seed.
    pub seed: u64,
    /// `LPG_BENCH_WORK_DIR`: the directory of the run's database files.
    pub work_dir: Option<PathBuf>,
    /// The directory relative paths of the algorithm are read from (task
    /// files): the algorithm file's directory.
    pub base_dir: PathBuf,
    /// `LPG_DATASETS_DIR`.
    pub datasets_dir: PathBuf,
    /// Whether to print nothing (tests).
    pub quiet: bool,
    /// The directory of the run's record spool (`crate::spool`): the
    /// results directory, on persistent storage for a long run; `None`
    /// takes the system temporary directory.
    pub spool_dir: Option<PathBuf>,
}

impl RunOptions {
    /// Options with `seed`, no work directory, the current directory as
    /// base, and the default dataset cache.
    #[must_use]
    pub fn new(seed: u64) -> RunOptions {
        RunOptions {
            seed,
            work_dir: None,
            base_dir: PathBuf::from("."),
            datasets_dir: crate::feeds::datasets_dir(),
            quiet: false,
            spool_dir: None,
        }
    }
}

/// A report kept for the results file (rmp #289).
#[derive(Debug, Clone)]
pub enum ReportEntry {
    /// A line built as JSON (the cache, attribution and micro reports).
    Json(serde_json::Value),
    /// A report task's rows and the round it ran in, written straight
    /// from the statistics in the compact form
    /// ([`crate::results`], Compact report lines).
    Rows {
        /// The computed report.
        report: crate::report::Report,
        /// The round at the report task.
        round: usize,
    },
}

/// The run context.
pub struct PerfRunData {
    config: RwLock<Config>,
    points: Mutex<Points>,
    seed: u64,
    work_dir: Option<PathBuf>,
    base_dir: PathBuf,
    datasets_dir: PathBuf,
    start_mono: u64,
    runtime: tokio::runtime::Runtime,
    database: Mutex<Option<lpg::Database>>,
    sessions: Mutex<Vec<lpg::Session>>,
    sources: Mutex<Sources>,
    probes: Probes,
    calibration: Calibration,
    environment: Environment,
    reports: Mutex<Vec<ReportEntry>>,
    checks: Mutex<BTreeMap<String, String>>,
    quiet: bool,
    /// Framework threads running (parallel clones and background tasks).
    pub(crate) live_workers: AtomicU64,
    /// Framework threads started since the run began.
    pub(crate) started_workers: AtomicU64,
    /// The state of the database, read, algorithm and cache tasks (rmp
    /// #119, #120, #192, #193).
    ext: crate::ext::RunExt,
    framework_runs: Mutex<crate::probes::FrameworkRuns>,
    /// The relative planted cost and its task (`planted.cost=N%`).
    planted_share: Option<(String, f64)>,
}

/// A planted extra cost (`planted.cost`; rmp #121, #129).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlantedCost {
    /// A fixed extra CPU time per run: a duration (`5ms`).
    Absolute(std::time::Duration),
    /// An extra CPU time per run equal to this share of the run's own
    /// measured logic time: a percentage (`5%` is 0.05). The calibration
    /// of rmp #129 plants 1 %, 5 % and 10 % this way, so that the planted
    /// change is the stated share of every run whatever the task's mean.
    Share(f64),
}

/// Parses `planted.cost`: a duration as `task.timeout` takes it, or a
/// percentage `N%` with a finite `N` of at least 0.
///
/// # Errors
///
/// A value that is neither.
pub fn parse_planted_cost(text: &str) -> Result<PlantedCost, String> {
    let t = text.trim();
    if let Some(n) = t.strip_suffix('%') {
        let x: f64 = n
            .trim()
            .parse()
            .map_err(|e| format!("planted.cost: {text:?} is not a percentage: {e}"))?;
        if !x.is_finite() || x < 0.0 {
            return Err(format!(
                "planted.cost: {text:?}: a percentage must be finite and at least 0"
            ));
        }
        return Ok(PlantedCost::Share(x / 100.0));
    }
    crate::tasks::parse_duration(t)
        .map(PlantedCost::Absolute)
        .map_err(|e| format!("planted.cost: {e}"))
}

/// Applies the test-only plant of the competition runner's tests (rmp
/// #121): `planted.task=<task name>`, `planted.cost=<duration>` (extra CPU
/// time inside each of its runs) or `planted.cost=<N>%` (extra CPU time of
/// N % of each run's own logic time, rmp #129), and `planted.wrong=true`
/// (its result checks get another value). The absolute cost and the wrong
/// result go through `lpg::bench::planted`; the relative cost is returned,
/// with its task, for the executor (`exec.rs`), since it depends on the
/// run's measured time. Without `planted.task` any earlier plant is
/// removed.
fn plant(config: &Config) -> Result<Option<(String, f64)>, String> {
    let Some(task) = config.get_str("planted.task") else {
        lpg::bench::planted::clear();
        return Ok(None);
    };
    let cost = match config.get_str("planted.cost") {
        Some(c) => parse_planted_cost(c)?,
        None => PlantedCost::Absolute(std::time::Duration::ZERO),
    };
    let wrong = config
        .get("planted.wrong", false)
        .map_err(|e| e.to_string())?;
    let (extra, share) = match cost {
        PlantedCost::Absolute(d) => (d, None),
        PlantedCost::Share(f) => (std::time::Duration::ZERO, Some((task.to_owned(), f))),
    };
    lpg::bench::planted::set(task, extra, wrong);
    Ok(share)
}

/// Spins on the CPU (not a sleep) for `ns` nanoseconds of
/// `CLOCK_MONOTONIC`: the relative planted cost, as
/// `lpg::bench::planted::apply` spins for the absolute one.
pub(crate) fn spin_ns(ns: u64) {
    let end = mono_ns().saturating_add(ns);
    let mut x = 0u64;
    while mono_ns() < end {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

impl PerfRunData {
    /// Builds the context: applies `cpu.affinity` to the calling thread,
    /// opens the hardware counters when `perf.counters` is on (both before
    /// any thread is created, so that later threads inherit them), starts
    /// the tokio runtime of lpg's async API, collects the environment
    /// fingerprint and calibrates the probes.
    ///
    /// # Errors
    ///
    /// An invalid property, an affinity that cannot be set, or a runtime
    /// that cannot start.
    pub fn new(config: Config, opts: RunOptions) -> Result<PerfRunData, String> {
        if let Some(a) = config.get_str("cpu.affinity") {
            let cpus = crate::profile::parse_cpu_list(a)?;
            crate::profile::set_affinity(&cpus)?;
        }
        let hw = if config
            .get("perf.counters", false)
            .map_err(|e| e.to_string())?
        {
            HwCounters::open()
        } else {
            Err("perf.counters is off".to_owned())
        };
        // Thread creations (rmp #248): opened, like the hardware counters,
        // before any other thread exists, so that every later thread is
        // followed. Off by default: each thread the process creates then
        // inherits one event per CPU, which made a thread's creation and
        // join take 53 µs instead of 32 µs (rmp #248 TEST), a cost charged
        // to lpg's own figures.
        let spawns = if config
            .get("probe.spawns", false)
            .map_err(|e| e.to_string())?
        {
            crate::probes::spawn::Spawns::open()
        } else {
            Err("probe.spawns is off".to_owned())
        };
        let threads = config
            .get("probe.threads", false)
            .map_err(|e| e.to_string())?;
        let planted_share = plant(&config)?;
        // `alloc.count=false` (rmp #122 DECISION): the run times without
        // the counting allocator's overhead; every allocation figure is
        // then unavailable. Set before the calibration, which then has no
        // counting overhead to measure.
        if !config.get("alloc.count", true).map_err(|e| e.to_string())? {
            crate::probes::alloc::stop_counting();
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .map_err(|e| format!("start the tokio runtime: {e}"))?;
        let probes = Probes::new(hw, spawns, opts.work_dir.clone(), threads);
        let environment =
            Environment::collect(&crate::env::RealHost, &config, opts.work_dir.as_deref());
        let calibration = Calibration::measure(&probes);
        Ok(PerfRunData {
            config: RwLock::new(config),
            points: Mutex::new(Points::with_spool_dir(opts.spool_dir)),
            seed: opts.seed,
            work_dir: opts.work_dir,
            base_dir: opts.base_dir,
            datasets_dir: opts.datasets_dir,
            start_mono: mono_ns(),
            runtime,
            database: Mutex::new(None),
            sessions: Mutex::new(Vec::new()),
            sources: Mutex::new(Sources::default()),
            probes,
            calibration,
            environment,
            reports: Mutex::new(Vec::new()),
            checks: Mutex::new(BTreeMap::new()),
            quiet: opts.quiet,
            live_workers: AtomicU64::new(0),
            started_workers: AtomicU64::new(0),
            ext: crate::ext::RunExt::default(),
            framework_runs: Mutex::new(crate::probes::FrameworkRuns::default()),
            planted_share,
        })
    }

    /// The relative planted cost of the task named `task` (a share of its
    /// run's logic time), when `planted.cost=N%` plants it.
    #[must_use]
    pub(crate) fn planted_share(&self, task: &str) -> Option<f64> {
        self.planted_share
            .as_ref()
            .filter(|(t, _)| t == task)
            .map(|(_, f)| *f)
    }

    /// The configuration.
    pub fn config(&self) -> RwLockReadGuard<'_, Config> {
        self.config.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The configuration, for `NewRound` and `SetProp`.
    pub fn config_mut(&self) -> RwLockWriteGuard<'_, Config> {
        self.config.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The statistics.
    pub fn points(&self) -> MutexGuard<'_, Points> {
        self.points.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The root seed.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The static seed (TS-30 Seeds): the property `tasks.static.seed`
    /// (hexadecimal; `lpg-bench compare` sets it to one value for every
    /// process of both competitors), else the stream `tasks/static` of the
    /// root seed. It selects the tasks of a task file and drives every
    /// generated input: the synthetic graph, the start of a subgraph
    /// sample and the values `UpdateProps` writes, so that the graph and
    /// the results are the same in every process of a comparison while
    /// the root seed of each process iteration orders the tasks.
    ///
    /// # Errors
    ///
    /// A malformed `tasks.static.seed` (fatal).
    pub fn static_seed(&self) -> Result<u64, TaskError> {
        match self.config().get_str("tasks.static.seed") {
            Some(s) => seeds::parse_seed(s)
                .map_err(|e| TaskError::Fatal(format!("tasks.static.seed: {e}"))),
            None => Ok(seeds::stream_seed(self.seed, "tasks/static")),
        }
    }

    /// The generator of stream `label` under the root seed.
    #[must_use]
    pub fn stream(&self, label: &str) -> ChaCha8Rng {
        seeds::stream(self.seed, label)
    }

    /// `LPG_BENCH_WORK_DIR`.
    #[must_use]
    pub fn work_dir(&self) -> Option<&Path> {
        self.work_dir.as_deref()
    }

    /// The directory relative paths of the algorithm are read from.
    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// `LPG_DATASETS_DIR`.
    #[must_use]
    pub fn datasets_dir(&self) -> &Path {
        &self.datasets_dir
    }

    /// `CLOCK_MONOTONIC` when the run started, ns.
    #[must_use]
    pub fn start_mono(&self) -> u64 {
        self.start_mono
    }

    /// Runs `fut` to completion on the run's runtime (lpg's API is async).
    pub fn block_on<F: std::future::Future>(&self, fut: F) -> F::Output {
        self.runtime.block_on(fut)
    }

    /// The open database, if any (lifecycle tasks, rmp #119).
    pub fn database(&self) -> MutexGuard<'_, Option<lpg::Database>> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The open sessions (session tasks, rmp #120).
    pub fn sessions(&self) -> MutexGuard<'_, Vec<lpg::Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sources.
    pub fn sources(&self) -> MutexGuard<'_, Sources> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `ResetInputs`: every source starts again from its first element.
    pub fn reset_inputs(&self) {
        self.sources().reset();
    }

    /// The storage a database of the run is created or opened with: lpg's
    /// `FsStorage` behind the counting wrapper. A task's logic calls it, so
    /// its allocations are counted as the framework's (rmp #328).
    #[must_use]
    pub fn storage(&self) -> Arc<dyn lpg::storage::Storage> {
        let _fw = crate::probes::alloc::framework();
        Arc::new(CountingStorage::new(
            Arc::new(lpg::storage::FsStorage),
            self.probes.storage_counters(),
        ))
    }

    /// The metrics sink a database of the run is given
    /// (`Options::with_metrics`).
    #[must_use]
    pub fn metrics_sink(&self) -> Arc<dyn lpg::obs::MetricsSink> {
        self.probes.metrics()
    }

    /// The framework work of every recorded run (rmp #272).
    pub fn framework_runs(&self) -> MutexGuard<'_, crate::probes::FrameworkRuns> {
        self.framework_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The probes.
    #[must_use]
    pub fn probes(&self) -> &Probes {
        &self.probes
    }

    /// The calibration.
    #[must_use]
    pub fn calibration(&self) -> &Calibration {
        &self.calibration
    }

    /// Calibrates the edges read with two clocks for a run whose framework
    /// threads are at most `max_width` at once (rmp #304,
    /// [`Calibration::calibrate_edges`]).
    pub(crate) fn calibrate_edges(&mut self, max_width: u64) {
        self.calibration.calibrate_edges(max_width);
    }

    /// Calibrates the CPU of a framework thread's exit when the run has
    /// threads joined in a section of the joining thread's clock (rmp
    /// #311, #312, [`Calibration::calibrate_exits`]).
    pub(crate) fn calibrate_exits(&mut self, needed: bool, max_width: u64) {
        self.calibration.calibrate_exits(needed, max_width);
    }

    /// The environment fingerprint and its noise warnings.
    #[must_use]
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Keeps a report line built as JSON for the results file.
    pub fn push_report(&self, report: serde_json::Value) {
        self.reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ReportEntry::Json(report));
    }

    /// Keeps a report task's rows for the results file, which writes them
    /// straight from the statistics (rmp #289).
    pub fn push_report_rows(&self, report: crate::report::Report, round: usize) {
        self.reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ReportEntry::Rows { report, round });
    }

    /// The reports produced so far, as JSON in the full form.
    #[must_use]
    pub fn reports(&self) -> Vec<serde_json::Value> {
        self.reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|e| match e {
                ReportEntry::Json(v) => v.clone(),
                ReportEntry::Rows { report, round } => crate::report::json_at(report, *round),
            })
            .collect()
    }

    /// Takes the reports produced so far, for the results file: written
    /// once, without a copy (rmp #289, #283 FINDING 2560 E2).
    #[must_use]
    pub fn take_reports(&self) -> Vec<ReportEntry> {
        std::mem::take(&mut *self.reports.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Records the result check `key` = `value` ([`crate::task::TaskCtx::check`]).
    ///
    /// # Errors
    ///
    /// [`TaskError::Fatal`] naming the key and both values when the key
    /// already holds another value.
    pub fn record_check(&self, key: &str, value: &str) -> Result<(), TaskError> {
        let mut checks = self.checks.lock().unwrap_or_else(PoisonError::into_inner);
        match checks.get(key) {
            Some(old) if old != value => Err(TaskError::Fatal(format!(
                "result {key} changed within the run: {old} then {value}"
            ))),
            Some(_) => Ok(()),
            None => {
                checks.insert(key.to_owned(), value.to_owned());
                Ok(())
            }
        }
    }

    /// The result checks recorded so far, by key.
    #[must_use]
    pub fn checks(&self) -> BTreeMap<String, String> {
        self.checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The state of the database, read, algorithm and cache tasks.
    #[must_use]
    pub fn ext(&self) -> &crate::ext::RunExt {
        &self.ext
    }

    /// Prints `text` unless the run is quiet.
    pub fn log(&self, text: &str) {
        if !self.quiet {
            println!("{text}");
        }
    }
}
