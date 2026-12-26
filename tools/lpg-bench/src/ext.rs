//! Per-run state of the database, ingestion, maintenance, read, algorithm
//! and cache tasks (rmp #119, #120, #192, #193), and the two hooks the
//! executor calls around each measured run, outside its measured interval
//! (`before_run`, `after_run`).
//!
//! * **Extras.** A task records figures its probes cannot see (PROFILE
//!   counters, algorithm phases, checksums) with [`record`] during its
//!   logic. They are kept per thread until the run ends; `after_run`
//!   returns them, and the executor keeps them in the run's record
//!   (`crate::spool`), not in memory (rmp #124 FINDING). A run without
//!   statistics (the children of `>`) leaves them to its enclosing
//!   sequence.
//! * **Residency** (`cache.residency=true`; rmp #192): `fincore` on every
//!   file of the database location before and after each measured leaf
//!   run, outside its interval (Cache diagnosis). It is a process launch:
//!   inside the interval of every enclosing sequence, which the cache
//!   report states.
//! * **Heap markers** (`--profile heap` only; rmp #193): an allocation of a
//!   unique size at the start and the end of every measured run, so that
//!   the `heaptrack` recording can be cut into task windows
//!   ([`crate::attrib::hot`]). The probes place them next to the
//!   allocation window, outside the counting allocator's counters
//!   (`Probes::start_marked`, `probes::alloc::marker`; rmp #309).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::probes::Measure;
use crate::run::PerfRunData;
use crate::task::TaskCtx;

/// The environment variable a profiled child runs with (`main.rs`).
pub const PROFILED: &str = "LPG_BENCH_PROFILED";

/// The size of the first heap marker; the start marker of run `n` has
/// size `MARKER_BASE + 2n`, its end marker `MARKER_BASE + 2n + 1`. An odd
/// size near 22.4 MiB that no lpg structure allocates; the allocation is
/// never written, so the kernel maps no page of it. Below glibc's largest
/// dynamic mmap threshold (32 MiB on 64-bit, `mallopt(3)`
/// `M_MMAP_THRESHOLD`), so that after the first marker the markers come
/// from the heap without an `mmap` and `munmap` pair each: the pair of
/// the former 118 MiB markers changed the timing of concurrent writers
/// enough to lower their heap peaks (rmp #309 TEST: `Writers_2_Par` 0.937
/// of the plain run, p 0.006; 0.962 with these). For runs up to 4.3
/// million the markers stay below 32 MiB.
pub const MARKER_BASE: usize = 23_456_789;

/// The sizes of the markers that enclose a section in which every
/// thread's allocations count as the framework's
/// ([`crate::probes::alloc::framework_all`]; rmp #309): the two sizes just
/// below the run markers'.
pub const MARKER_ASIDE_START: usize = MARKER_BASE - 2;
/// See [`MARKER_ASIDE_START`].
pub const MARKER_ASIDE_END: usize = MARKER_BASE - 1;

/// Figures a task recorded during one run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extras {
    /// Figures by name; a name recorded twice adds up.
    pub figures: BTreeMap<String, f64>,
    /// Texts by name (checksums); the last one recorded is kept.
    pub texts: BTreeMap<String, String>,
}

impl Extras {
    /// Adds `o`: figures add up, texts of `o` replace.
    pub fn add(&mut self, o: &Extras) {
        for (k, v) in &o.figures {
            *self.figures.entry(k.clone()).or_default() += v;
        }
        for (k, v) in &o.texts {
            self.texts.insert(k.clone(), v.clone());
        }
    }

    fn is_empty(&self) -> bool {
        self.figures.is_empty() && self.texts.is_empty()
    }
}

/// The residency of one file (`fincore` columns RES, PAGES, SIZE, FILE).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Residency {
    /// The file, relative to the database location.
    pub file: String,
    /// Bytes of the file in the OS page cache.
    pub res_bytes: u64,
    /// Pages of the file in the OS page cache.
    pub pages: u64,
    /// File size, bytes.
    pub size: u64,
}

/// What a run left besides its statistics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunExtras {
    /// Its extras.
    pub extras: Extras,
    /// Residency before the run, when `cache.residency` is on.
    pub residency_before: Option<Measure<Vec<Residency>>>,
    /// Residency after the run.
    pub residency_after: Option<Measure<Vec<Residency>>>,
}

/// One open of a database: the round, the cap and the database size the
/// cap was resolved from (CacheSweep).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapRecord {
    /// The round of the open.
    pub round: usize,
    /// The memory cap given to lpg, bytes.
    pub cap: u64,
    /// The `memory.cap` property as written.
    pub spec: String,
    /// Bytes of the database files when it opened.
    pub db_bytes: u64,
}

/// The `concurrency` of a run and its other by-round settings, as
/// `key=value` ([`RunExt::note_settings`]).
pub type RoundSettings = (Option<String>, Vec<String>);

/// The per-run state.
#[derive(Default)]
pub struct RunExt {
    location: Mutex<Option<PathBuf>>,
    sessions_open: AtomicBool,
    pending: Mutex<HashMap<String, Extras>>,
    caps: Mutex<Vec<CapRecord>>,
    /// Each completed load: its round and the elements (nodes + edges) it
    /// imported (growth over size rounds, report audit rmp #193).
    sizes: Mutex<Vec<(usize, u64)>>,
    /// The by-round settings in effect when each task name first recorded
    /// a run in each round: `concurrency`, then every other by-round
    /// property (scaling groups, report audit rmp #193).
    settings: Mutex<HashMap<(String, usize), RoundSettings>>,
    synthetic_csv: Mutex<Option<PathBuf>>,
    subgraphs: Mutex<crate::feeds::subgraph::Built>,
    /// Whether the latest load of each `graph.source` completed (long-run
    /// step 3: a refused `TxImport` left the previous round's digest in the
    /// run's checks, and `PortalBaseOracle(digest)` passed on the partial
    /// graph).
    loads: Mutex<HashMap<String, bool>>,
    /// Residency probes taken.
    pub residency_probes: AtomicU64,
    /// Nanoseconds the residency probes took.
    pub residency_ns: AtomicU64,
    procs_registered: AtomicBool,
    data_version: AtomicU64,
    /// Writes between [`RunExt::write_guard`] and its drop.
    writes_in_flight: AtomicU64,
    /// Which threads wrote ([`RunExt::write_guard`]).
    write_order: Mutex<WriteOrder>,
    /// Per read task, how its results were checked (rmp #213).
    read_checks: Mutex<BTreeMap<String, ReadChecks>>,
    /// The Bolt host between `OpenBolt` and `CloseBolt` (rmp #518).
    #[cfg(feature = "bolt")]
    bolt: crate::tasks::bolt::Slot,
}

/// The threads that made the run's guarded writes, to tell the data versions
/// that hold the same data in every process from those that do not (rmp
/// #601).
struct WriteOrder {
    /// The thread that made the run's state and runs its main sequence.
    home: std::thread::ThreadId,
    /// The data version of the first write of another thread.
    first_other: Option<u64>,
    /// The threads that wrote from that write on.
    writers: std::collections::HashSet<std::thread::ThreadId>,
}

impl Default for WriteOrder {
    fn default() -> WriteOrder {
        WriteOrder {
            home: std::thread::current().id(),
            first_other: None,
            writers: std::collections::HashSet::new(),
        }
    }
}

impl WriteOrder {
    fn note(&mut self, version: u64) {
        let me = std::thread::current().id();
        if me != self.home {
            self.first_other = Some(self.first_other.map_or(version, |v| v.min(version)));
        }
        if self.first_other.is_some() {
            self.writers.insert(me);
        }
    }
}

/// How the results of one read task were checked (rmp #213, DECISION 159:
/// a read that was not checked is counted, never hidden).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadChecks {
    /// Reads whose result was recorded as a check under their data
    /// version.
    pub checked: u64,
    /// Reads not checked because a write overlapped them
    /// ([`RunExt::stable_since`] was false): their result may hold part of
    /// the write.
    pub skipped_write: u64,
    /// Reads not checked because they read a part of an unordered result
    /// (`Query`'s first batch), which is any subset of the rows.
    pub partial: u64,
}

/// How a read's result was checked ([`RunExt::count_read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadCheck {
    /// Recorded as a check.
    Checked,
    /// Not checked: a write overlapped the read.
    SkippedWrite,
    /// Not checked: a partial unordered result.
    Partial,
}

/// A write in progress (module documentation of [`RunExt::write_guard`]):
/// its drop, after the commit or the rollback, changes the data version
/// again and ends the write.
pub struct WriteGuard<'a>(&'a RunExt);

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.data_version.fetch_add(1, Ordering::SeqCst);
        self.0.writes_in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RunExt {
    /// The place of the run's Bolt host.
    #[cfg(feature = "bolt")]
    pub(crate) fn bolt(&self) -> &crate::tasks::bolt::Slot {
        &self.bolt
    }

    /// The database location of the run (`<LPG_BENCH_WORK_DIR>/db`, or the
    /// target of the last `Restore`).
    #[must_use]
    pub fn location(&self) -> Option<PathBuf> {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.location).clone()
    }

    /// Sets the database location.
    pub fn set_location(&self, p: Option<PathBuf>) {
        *lock(&self.location) = p;
    }

    /// Whether `OpenSession` holds the run's sessions open.
    #[must_use]
    pub fn sessions_open(&self) -> bool {
        self.sessions_open.load(Ordering::Acquire)
    }

    /// Sets whether sessions are held open.
    pub fn set_sessions_open(&self, on: bool) {
        self.sessions_open.store(on, Ordering::Release);
    }

    /// Records an open's cap.
    pub fn push_cap(&self, c: CapRecord) {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.caps).push(c);
    }

    /// Every open's cap, in order.
    #[must_use]
    pub fn caps(&self) -> Vec<CapRecord> {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.caps).clone()
    }

    /// Records a completed load of `elements` nodes and edges in `round`.
    pub fn push_size(&self, round: usize, elements: u64) {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.sizes).push((round, elements));
    }

    /// The elements of the last load completed in `round` or, without one,
    /// in the latest earlier round: the size of the graph the round's tasks
    /// ran on, whatever properties a later `SetProp` changed (report audit,
    /// rmp #193). Rounds only grow, so the records are in round order.
    #[must_use]
    pub fn size_in_round(&self, round: usize) -> Option<u64> {
        lock(&self.sizes)
            .iter()
            .rev()
            .find(|(r, _)| *r <= round)
            .map(|(_, e)| *e)
    }

    /// Notes the by-round settings in effect now for a run of `name` in
    /// `round` (the first run of each name and round): the end-of-run
    /// properties can differ, since `SetProp` changes them later.
    pub fn note_settings(&self, name: &str, round: usize, cfg: &crate::config::Config) {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        let mut m = lock(&self.settings);
        if m.contains_key(&(name.to_owned(), round)) {
            return;
        }
        m.insert(
            (name.to_owned(), round),
            (
                cfg.get_str_in("concurrency", round).map(str::to_owned),
                cfg.round_settings_except("concurrency", round),
            ),
        );
    }

    /// The settings [`RunExt::note_settings`] noted for `name` in `round`.
    #[must_use]
    pub fn settings_of(&self, name: &str, round: usize) -> Option<RoundSettings> {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.settings).get(&(name.to_owned(), round)).cloned()
    }

    /// The directory of the synthetic source's CSV files, once written.
    pub fn synthetic_csv(&self) -> MutexGuard<'_, Option<PathBuf>> {
        lock(&self.synthetic_csv)
    }

    /// Records whether the latest load of `source` completed.
    pub fn record_load(&self, source: &str, completed: bool) {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.loads).insert(source.to_owned(), completed);
    }

    /// Whether the latest load of `source` completed; `None` before any.
    #[must_use]
    pub fn load_completed(&self, source: &str) -> Option<bool> {
        lock(&self.loads).get(source).copied()
    }

    /// The subgraph samples built in this run ([`crate::feeds::subgraph`]).
    pub fn subgraphs(&self) -> MutexGuard<'_, crate::feeds::subgraph::Built> {
        lock(&self.subgraphs)
    }

    /// Whether the procedures of [`crate::tasks::algo`] are registered on
    /// the open database; cleared when it closes.
    #[must_use]
    pub fn procs_registered(&self) -> bool {
        self.procs_registered.load(Ordering::Acquire)
    }

    /// Sets whether the procedures are registered.
    pub fn set_procs_registered(&self, on: bool) {
        self.procs_registered.store(on, Ordering::Release);
    }

    /// The data version: the number of runs that changed the graph so
    /// far. A result check is keyed by it, so that results must agree
    /// across threads and rounds while the data is unchanged (TS-30
    /// Correctness).
    #[must_use]
    pub fn data_version(&self) -> u64 {
        self.data_version.load(Ordering::Acquire)
    }

    /// Records that the graph changed.
    pub fn bump_data(&self) {
        self.data_version.fetch_add(1, Ordering::AcqRel);
    }

    /// Starts a write that may run while readers run: the data version
    /// changes now and again when the guard drops (after the commit or the
    /// rollback), and the write counts as in flight in between. A
    /// version bumped only after the commit let a read that started after
    /// the commit and ended before the bump record the new data under the
    /// old version (long-run step 2: `engine/mixed.alg` failed "changed
    /// within the run"; its writers bumped nothing at all).
    #[must_use]
    pub fn write_guard(&self) -> WriteGuard<'_> {
        self.writes_in_flight.fetch_add(1, Ordering::SeqCst);
        let version = self.data_version.fetch_add(1, Ordering::SeqCst) + 1;
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.write_order).note(version);
        WriteGuard(self)
    }

    /// The first data version whose data depends on how the scheduler
    /// ordered the writes of several threads, once the run has ended (rmp
    /// #601). The version counts writes, so from the first write of a
    /// thread other than the main one, when more than one thread wrote from
    /// there on, the same version can hold other data in another process.
    /// `None` when the writes had one order. Threads that wrote one after
    /// the other count as several too: their results are then compared
    /// within the process only, and the comparison counts them.
    #[must_use]
    pub fn unordered_from(&self) -> Option<u64> {
        let o = lock(&self.write_order);
        o.first_other.filter(|_| o.writers.len() > 1)
    }

    /// Whether the data stayed unchanged since a read took `v0` from
    /// [`RunExt::data_version`] at its start: the version is still `v0`
    /// and no guarded write is in flight (one that began before the read
    /// and is still running could have committed during it).
    #[must_use]
    pub fn stable_since(&self, v0: u64) -> bool {
        self.data_version.load(Ordering::SeqCst) == v0
            && self.writes_in_flight.load(Ordering::SeqCst) == 0
    }

    /// Counts one read of task `task` as `how` (rmp #213).
    pub fn count_read(&self, task: &str, how: ReadCheck) {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        let mut m = lock(&self.read_checks);
        let c = m.entry(task.to_owned()).or_default();
        match how {
            ReadCheck::Checked => c.checked += 1,
            ReadCheck::SkippedWrite => c.skipped_write += 1,
            ReadCheck::Partial => c.partial += 1,
        }
    }

    /// Per read task, how its reads were checked so far.
    #[must_use]
    pub fn read_checks(&self) -> BTreeMap<String, ReadChecks> {
        // rmp #328: the framework's bookkeeping, called from a task's logic.
        let _fw = crate::probes::alloc::framework();
        lock(&self.read_checks).clone()
    }
}

/// The end-of-run section of the read checks (rmp #213): per read task,
/// its reads, how many were checked and how many were not, and why; and
/// its JSON for the results file. `None` when no read was counted.
#[must_use]
pub fn read_checks_section(run: &PerfRunData) -> Option<(String, serde_json::Value)> {
    let m = run.ext().read_checks();
    if m.is_empty() {
        return None;
    }
    let mut text = String::from(
        "\n------------> result checks of reads (a read is checked only when no write \
         overlapped it)\n",
    );
    let mut tasks = serde_json::Map::new();
    for (task, c) in &m {
        let reads = c.checked + c.skipped_write + c.partial;
        let mut line = format!(
            "{task}: {reads} reads: {} checked, {} not checked (a write overlapped them)",
            c.checked, c.skipped_write
        );
        if c.partial > 0 {
            line.push_str(&format!(
                ", {} not checked (a partial unordered result)",
                c.partial
            ));
        }
        text.push_str(&line);
        text.push('\n');
        tasks.insert(
            task.clone(),
            serde_json::json!({
                "reads": reads,
                "checked": c.checked,
                "skipped_write": c.skipped_write,
                "partial": c.partial,
            }),
        );
    }
    Some((
        text,
        serde_json::json!({ "type": "read_checks", "tasks": tasks }),
    ))
}

/// Records `value` under `name` for the running task (module
/// documentation); a name recorded twice in one run adds up.
pub fn record(ctx: &TaskCtx<'_>, name: &str, value: f64) {
    // Framework bookkeeping inside the task's logic (rmp #246).
    let _fw = crate::probes::alloc::framework();
    let mut p = lock(&ctx.run.ext().pending);
    *p.entry(ctx.thread.to_owned())
        .or_default()
        .figures
        .entry(name.to_owned())
        .or_default() += value;
}

/// Records the text `value` under `name` for the running task.
pub fn record_text(ctx: &TaskCtx<'_>, name: &str, value: &str) {
    // Framework bookkeeping inside the task's logic (rmp #246).
    let _fw = crate::probes::alloc::framework();
    let mut p = lock(&ctx.run.ext().pending);
    p.entry(ctx.thread.to_owned())
        .or_default()
        .texts
        .insert(name.to_owned(), value.to_owned());
}

/// What `before_run` took.
pub struct Hook {
    residency: Option<Measure<Vec<Residency>>>,
    /// The sizes of a heap-profiled run's start and end markers, which
    /// the probes place next to the allocation window (rmp #309).
    pub(crate) markers: Option<(usize, usize)>,
}

/// Whether this process runs under the heap profiler (read once).
pub(crate) fn heap_profiled() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var(PROFILED).is_ok_and(|v| v == "Heap"))
}

fn residency_on(run: &PerfRunData) -> bool {
    run.config().get("cache.residency", false).unwrap_or(false)
}

/// Before the measured interval of run `run_num` of a node on `thread`
/// (`leaf`: a task, not a sequence): drops extras left on the thread,
/// takes the residency of a leaf when `cache.residency` is on, and gives
/// the marker sizes of a heap-profiled run, which the probes place (rmp
/// #309).
pub(crate) fn before_run(run: &PerfRunData, thread: &str, run_num: u64, leaf: bool) -> Hook {
    publish_pool_metrics(run);
    let ext = run.ext();
    lock(&ext.pending).remove(thread);
    let residency = (leaf && residency_on(run)).then(|| take_residency(run));
    Hook {
        residency,
        markers: heap_profiled().then(|| {
            let start = MARKER_BASE + 2 * usize::try_from(run_num).unwrap_or(0);
            (start, start + 1)
        }),
    }
}

/// Publishes the open database's buffer-pool hits and misses to the run's
/// metrics sink (`lpg::bench::publish_metrics`). lpg publishes them only at
/// checkpoints, so without this a task's `page_cache.hits` and
/// `page_cache.page_faults` deltas were those of the checkpoints that ran
/// inside it, usually none (rmp #192 FINDING). Called before each run's
/// probes start and before its metrics are read at the end, outside the
/// measured figures; a closed database has nothing to publish.
pub(crate) fn publish_pool_metrics(run: &PerfRunData) {
    if let Some(db) = run.database().as_ref() {
        let _ = lpg::bench::publish_metrics(db);
    }
}

/// After a measured interval: the residency after a leaf; returns the run's extras, if it left any.
pub(crate) fn after_run(run: &PerfRunData, thread: &str, hook: Hook) -> Option<RunExtras> {
    let ext = run.ext();
    let after = hook.residency.as_ref().map(|_| take_residency(run));
    let extras = lock(&ext.pending).remove(thread).unwrap_or_default();
    if extras.is_empty() && hook.residency.is_none() {
        return None;
    }
    Some(RunExtras {
        extras,
        residency_before: hook.residency,
        residency_after: after,
    })
}

/// The regular files under `dir` and its subdirectories, sorted.
///
/// # Errors
///
/// A directory that cannot be listed.
pub fn files_under(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| format!("list {}: {e}", d.display()))? {
            let e = e.map_err(|e| format!("list {}: {e}", d.display()))?;
            let t = e
                .file_type()
                .map_err(|x| format!("{}: {x}", e.path().display()))?;
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() {
                out.push(e.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Parses `fincore --json --bytes --output RES,PAGES,SIZE,FILE` output;
/// file names are made relative to `base`.
///
/// # Errors
///
/// Output that is not that JSON.
pub fn parse_fincore(text: &str, base: &Path) -> Result<Vec<Residency>, String> {
    let j: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("fincore output: {e}"))?;
    let rows = j
        .get("fincore")
        .and_then(serde_json::Value::as_array)
        .ok_or("fincore output has no `fincore` array")?;
    let num = |r: &serde_json::Value, k: &str| -> Result<u64, String> {
        match r.get(k) {
            Some(serde_json::Value::Number(n)) => n
                .as_u64()
                .ok_or_else(|| format!("fincore `{k}` is not a count: {n}")),
            Some(serde_json::Value::String(s)) => {
                s.parse().map_err(|e| format!("fincore `{k}` {s:?}: {e}"))
            }
            other => Err(format!("fincore row without `{k}`: {other:?}")),
        }
    };
    rows.iter()
        .map(|r| {
            let file = r
                .get("file")
                .and_then(serde_json::Value::as_str)
                .ok_or("fincore row without `file`")?;
            let rel = Path::new(file)
                .strip_prefix(base)
                .map_or_else(|_| file.to_owned(), |p| p.display().to_string());
            Ok(Residency {
                file: rel,
                res_bytes: num(r, "res")?,
                pages: num(r, "pages")?,
                size: num(r, "size")?,
            })
        })
        .collect()
}

/// The residency of every file of the run's database location now, or
/// why it cannot be taken.
pub fn take_residency(run: &PerfRunData) -> Measure<Vec<Residency>> {
    let t0 = crate::probes::mono_ns();
    let r = residency_of(run.ext().location().as_deref());
    let ext = run.ext();
    ext.residency_probes.fetch_add(1, Ordering::Relaxed);
    ext.residency_ns
        .fetch_add(crate::probes::mono_ns() - t0, Ordering::Relaxed);
    r
}

fn residency_of(location: Option<&Path>) -> Measure<Vec<Residency>> {
    let dir = location.ok_or("no database location in this run")?;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let files = files_under(dir)?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let program = crate::profile::require("fincore")?;
    let out = std::process::Command::new(program)
        .args(["--json", "--bytes", "--output", "RES,PAGES,SIZE,FILE"])
        .args(&files)
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("run fincore: {e}"))?;
    // fincore exits 1 when one file fails; the files it read are still in
    // its output, and a missing file is missing from the table.
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return Err(format!("fincore printed nothing ({})", out.status));
    }
    parse_fincore(&text, dir)
}
