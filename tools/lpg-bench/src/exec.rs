//! The task sequence executor (TS-30 Benchmark framework, Task contract;
//! rmp #114).
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/tasks/TaskSequence.java` and `PerfTask.java` @
//! `3d903e3` (Apache-2.0, Copyright The Apache Software Foundation):
//! serial sequences (`doSerialTasks`, `:168`), serial sequences at a rate
//! aimed at the average rate (`doSerialTasksWithRate`, `:239`), parallel
//! sequences with one task clone per OS thread, `repetitions × children`
//! threads (`doParallelTasks`, `:341`), fixed time (`: Ns`), exhaustion
//! (`: *`, `updateExhausted`), background tasks stopped at the end of
//! their sequence, `>` (no child statistics, `:470`), counts by time, and
//! `runAndMaybeStats` (`PerfTask.java:129`).
//!
//! **Record counting** follows Lucene's code and tests: a sequence counts
//! the sum of its children's counts and nothing for itself
//! (`TaskSequence.doSerialTasks`, `doParallelTasks`;
//! `TestPerfTasksLogic.testDisableCounting` asserts `20 + 2n`), not the
//! "plus their own count of 1" of `package-info.java:514-517` (coordinator
//! DECISION on rmp #114).
//!
//! Differences, each recorded in the rmp #114 DECISION:
//!
//! * A failed, refused or timed-out task is recorded with its outcome and
//!   the run continues (Reporting honesty, rule 2); a fatal error (wrong
//!   result, missing input) ends the run. Lucene ends the run on any
//!   exception.
//! * A rate-paced sequence records each scheduled start, and the response
//!   time of its children from it (DECISION 1571 on rmp #113). Pacing
//!   sleeps until the scheduled start, never less (`std::thread::sleep`
//!   sleeps at least the duration given), instead of Lucene's 1 ms polling.
//! * `: Ns` also bounds a rate-paced sequence; Lucene's rate loop ignores
//!   it. `: Ns` on a parallel sequence is refused with its line; Lucene
//!   silently runs one round.
//!
//! **Task time limit** (rmp #207). Each task run has the limit of its
//! parameter `timeout=<duration>` (taken out of the parameters before the
//! task's factory sees them; `0` or `none` turns it off), else of the
//! property `task.timeout` read in the current round; sequences have none.
//! As Lucene's benchmark stops a task cooperatively (`PerfTask.stopNow`,
//! `B/tasks/PerfTask.java:88-91`, checked by `TaskSequence.java:183`) and
//! Lucene's search stops at a deadline it checks itself
//! (`QueryTimeoutImpl.shouldExit`, `lucene/core/src/java/org/apache/lucene/
//! index/QueryTimeoutImpl.java:42-59`), the deadline reaches the task two
//! ways: the sessions it leases carry lpg's transaction time limit of the
//! time left (`Limits::time`, FR-API-007), which lpg checks per batch and
//! per algorithm block or round and fails with 25N14; and
//! [`TaskCtx::stop_requested`] turns true at the deadline. A run whose
//! elapsed time reaches the limit, or that lpg stopped for it, is recorded
//! as **timed out** with its elapsed time and the limit, and how it ended
//! (stopped, failed, or completed past the limit by a task that does not
//! check the deadline); it keeps no figure and the run continues
//! (Reporting honesty, rule 2).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use rand::rngs::ChaCha8Rng;

use crate::alg::{Node, Repeat, SeqNode, TaskNode};
use crate::config::Config;
use crate::probes::{FrameworkWork, SectionClock, alloc, mono_ns};
use crate::run::PerfRunData;
use crate::stats::{CountsByTime, Label, Outcome, TaskStats, Welford};
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// Lucene's default `log.step` (`PerfTask.DEFAULT_LOG_STEP`).
const DEFAULT_LOG_STEP: i64 = 1000;

/// A leaf of the executable tree.
pub(crate) struct Leaf {
    spec: TaskNode,
    name: String,
    depth: usize,
    task: Box<dyn PerfTask>,
    log_step: u64,
    log_count: u64,
    /// The parameter `timeout=`: `Some(None)` turns the limit off.
    timeout: Option<Option<Duration>>,
}

/// A time limit as written: a duration ([`crate::tasks::parse_duration`]),
/// or `0`/`none` for no limit.
///
/// # Errors
///
/// Any other text.
pub fn parse_limit(text: &str) -> Result<Option<Duration>, String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let d = crate::tasks::parse_duration(t)?;
    Ok((!d.is_zero()).then_some(d))
}

/// Takes the parameter `timeout=<limit>` out of task parameters: returns
/// the other parameters, as written, and the limit if given.
///
/// # Errors
///
/// Unbalanced parameters, a malformed limit, or `timeout=` given twice.
pub fn split_timeout(
    params: Option<&str>,
) -> Result<(Option<String>, Option<Option<Duration>>), String> {
    let Some(text) = params else {
        return Ok((None, None));
    };
    let mut kept = Vec::new();
    let mut limit = None;
    for part in crate::tasks::split_top(text, ',')? {
        match part.trim().split_once('=') {
            Some((k, v)) if k.trim() == "timeout" => {
                if limit.is_some() {
                    return Err("timeout= is given twice".to_owned());
                }
                limit = Some(parse_limit(v).map_err(|e| format!("timeout: {e}"))?);
            }
            _ => kept.push(part),
        }
    }
    let rest = kept.join(",");
    let rest = rest.trim();
    Ok(((!rest.is_empty()).then(|| rest.to_owned()), limit))
}

/// The time limit of a run of `leaf`: its parameter, else `task.timeout`.
fn limit_of(leaf: &Leaf, cfg: &Config) -> Result<Option<Duration>, TaskError> {
    if let Some(l) = leaf.timeout {
        return Ok(l);
    }
    match cfg.get_str("task.timeout") {
        Some(v) => parse_limit(v).map_err(|e| TaskError::Fatal(format!("task.timeout: {e}"))),
        None => Ok(None),
    }
}

/// A time limit, exactly (rmp #315): seconds with 3 decimals when it is
/// a whole number of milliseconds (`0.040 s`), else whole microseconds
/// (`50 us`), else nanoseconds; and its unit, for [`elapsed_in`].
fn limit_text(ns: u128) -> (String, u128) {
    if ns.is_multiple_of(1_000_000) {
        (secs(ns), 1_000_000_000)
    } else if ns.is_multiple_of(1_000) {
        (format!("{} us", ns / 1_000), 1_000)
    } else {
        (format!("{ns} ns"), 1)
    }
}

/// `ns` in the unit `unit` of [`limit_text`] (ns per unit): seconds with
/// 3 decimals, microseconds with 3, nanoseconds whole.
fn elapsed_in(ns: u128, unit: u128) -> String {
    #[allow(clippy::cast_precision_loss)]
    match unit {
        1_000_000_000 => secs(ns),
        1_000 => format!("{:.3} us", ns as f64 / 1e3),
        _ => format!("{ns} ns"),
    }
}

fn secs(ns: u128) -> String {
    #[allow(clippy::cast_precision_loss)]
    let s = ns as f64 / 1e9;
    format!("{s:.3} s")
}

/// The outcome of a run with time limit `limit` that took `elapsed_ns`
/// and returned `r` (module documentation): `Some` when it timed out.
fn timed_out(
    limit: Option<Duration>,
    elapsed_ns: u64,
    r: &Result<Done, TaskError>,
) -> Option<Outcome> {
    let limit = limit?;
    let stopped = matches!(r, Err(TaskError::TimedOut(_)));
    if !stopped && u128::from(elapsed_ns) < limit.as_nanos() {
        return None;
    }
    let how = match r {
        Err(TaskError::TimedOut(m)) => format!("stopped at the limit: {m}"),
        Err(e) => format!("ended past the limit with: {e}"),
        Ok(_) => "completed past the limit: the task does not check its deadline, so its \
                  result is not counted"
            .to_owned(),
    };
    let (limit_t, unit) = limit_text(limit.as_nanos());
    Some(Outcome::TimedOut(format!(
        "elapsed {} reached the limit {limit_t}; {how}",
        elapsed_in(u128::from(elapsed_ns), unit),
    )))
}

/// A sequence of the executable tree.
pub(crate) struct RunSeq {
    spec: SeqNode,
    name: String,
    depth: usize,
    children: Vec<RunNode>,
    log_by_time_ms: u64,
    log_step: u64,
    log_count: u64,
}

/// A node of the executable tree.
pub(crate) enum RunNode {
    Leaf(Leaf),
    Seq(RunSeq),
}

fn log_step(cfg: &Config, name: &str) -> Result<u64, String> {
    let key = format!("log.step.{name}");
    let v: i64 = if cfg.get_str(&key).is_some() {
        cfg.get(&key, DEFAULT_LOG_STEP)
    } else {
        cfg.get("log.step", DEFAULT_LOG_STEP)
    }
    .map_err(|e| e.to_string())?;
    // `log.step` ≤ 0 turns logging off (`PerfTask` constructor).
    Ok(u64::try_from(v).ok().filter(|&v| v > 0).unwrap_or(u64::MAX))
}

/// Builds the executable tree of `node`.
///
/// # Errors
///
/// An unknown task, a task that refuses its parameters, `: Ns` on a
/// parallel sequence, or an invalid property, each naming its line.
pub(crate) fn build(
    node: &Node,
    reg: &Registry,
    cfg: &Config,
    depth: usize,
) -> Result<RunNode, String> {
    match node {
        Node::Task(t) => {
            let (params, timeout) = split_timeout(t.params.as_deref())
                .map_err(|e| format!("line {}: {}: {e}", t.line, t.name))?;
            let task = reg.make(&TaskSpec {
                name: t.name.clone(),
                params,
                prefix: t.prefix.clone(),
                line: t.line,
            })?;
            Ok(RunNode::Leaf(Leaf {
                name: t.display_name(),
                spec: t.clone(),
                depth,
                task,
                log_step: log_step(cfg, &t.name)?,
                log_count: 0,
                timeout,
            }))
        }
        Node::Seq(s) => {
            if s.parallel && matches!(s.repeat, Repeat::Seconds(_)) {
                return Err(format!(
                    "line {}: `: Ns` (fixed time) applies to serial sequences only",
                    s.line
                ));
            }
            let children = s
                .children
                .iter()
                .map(|c| build(c, reg, cfg, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            let mut spec = s.clone();
            spec.children.clear();
            let ms: i64 = cfg
                .get("report.time.step.msec", 0)
                .map_err(|e| e.to_string())?;
            Ok(RunNode::Seq(RunSeq {
                name: s.display_name(),
                spec,
                depth,
                children,
                log_by_time_ms: u64::try_from(ms).unwrap_or(0),
                log_step: log_step(cfg, &s.display_name())?,
                log_count: 0,
            }))
        }
    }
}

impl RunNode {
    fn clone_for_thread(&self) -> RunNode {
        match self {
            RunNode::Leaf(l) => RunNode::Leaf(Leaf {
                spec: l.spec.clone(),
                name: l.name.clone(),
                depth: l.depth,
                task: l.task.clone_task(),
                log_step: l.log_step,
                log_count: 0,
                timeout: l.timeout,
            }),
            RunNode::Seq(s) => RunNode::Seq(RunSeq {
                spec: s.spec.clone(),
                name: s.name.clone(),
                depth: s.depth,
                children: s.children.iter().map(RunNode::clone_for_thread).collect(),
                log_by_time_ms: s.log_by_time_ms,
                log_step: s.log_step,
                log_count: 0,
            }),
        }
    }

    fn background(&self) -> bool {
        match self {
            RunNode::Leaf(l) => l.spec.background.is_some(),
            RunNode::Seq(s) => s.spec.background.is_some(),
        }
    }

    fn name(&self) -> &str {
        match self {
            RunNode::Leaf(l) => &l.name,
            RunNode::Seq(s) => &s.name,
        }
    }

    fn depth(&self) -> usize {
        match self {
            RunNode::Leaf(l) => l.depth,
            RunNode::Seq(s) => s.depth,
        }
    }

    fn line(&self) -> usize {
        match self {
            RunNode::Leaf(l) => l.spec.line,
            RunNode::Seq(s) => s.spec.line,
        }
    }
}

/// The state of one framework thread.
pub(crate) struct Thread<'a> {
    run: &'a PerfRunData,
    path: String,
    rng: ChaCha8Rng,
    stop: Arc<AtomicBool>,
    /// Whether the thread runs alongside other framework threads: a clone
    /// of a parallel sequence with several threads, a background task, or
    /// a descendant of one.
    concurrent: bool,
    /// Framework threads among this thread's ancestors, itself included.
    ancestor_workers: u64,
    /// Framework threads this thread and its descendants started.
    spawned: u64,
    /// Parallel sequences this thread executed (part of child paths).
    execs: u64,
    /// The label the running task set ([`TaskCtx::set_label`]).
    label: Option<Label>,
    /// The start of the window of the run in progress, while its logic
    /// runs: where a parallel block's first section starts (rmp #303).
    head: Option<Reading>,
    /// A parallel block's joining section, open until its window's end
    /// reading (rmp #303).
    tail: Option<Joining>,
}

impl<'a> Thread<'a> {
    /// The main thread of a run.
    pub(crate) fn main(run: &'a PerfRunData) -> Thread<'a> {
        // rmp #308: the executor's thread is the framework's, never lpg's.
        crate::probes::offcpu::register_current();
        Thread::new(
            run,
            "0".to_owned(),
            Arc::new(AtomicBool::new(false)),
            false,
            0,
        )
    }

    fn new(
        run: &'a PerfRunData,
        path: String,
        stop: Arc<AtomicBool>,
        concurrent: bool,
        ancestor_workers: u64,
    ) -> Thread<'a> {
        Thread {
            rng: run.stream(&format!("thread/{path}")),
            run,
            path,
            stop,
            concurrent,
            ancestor_workers,
            spawned: 0,
            execs: 0,
            label: None,
            head: None,
            tail: None,
        }
    }
}

/// What a node's logic returned.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub(crate) count: u64,
    exhausted: bool,
    reset_exhausted: bool,
    counts_by_time: Option<CountsByTime>,
}

fn ctx<'b>(th: &'b mut Thread<'_>) -> TaskCtx<'b> {
    TaskCtx {
        run: th.run,
        rng: &mut th.rng,
        thread: &th.path,
        stop: &th.stop,
        label: &mut th.label,
    }
}

fn outcome_of(e: &TaskError) -> Option<Outcome> {
    match e {
        TaskError::Failed(m) => Some(Outcome::Failed(m.clone())),
        TaskError::Refused(m) => Some(Outcome::Refused(m.clone())),
        TaskError::TimedOut(m) => Some(Outcome::TimedOut(m.clone())),
        TaskError::NoMoreData | TaskError::Fatal(_) => None,
    }
}

fn gettid() -> i32 {
    rustix::thread::gettid().as_raw_nonzero().get()
}

/// Records a failure of a run that took no statistics, so that no failure
/// is skipped silently (Reporting honesty, rule 2).
fn record_failure(node: &RunNode, th: &Thread<'_>, outcome: Outcome, elapsed_ns: u64) {
    let run = th.run;
    let round = run.config().round();
    let now = mono_ns();
    let start = now.saturating_sub(elapsed_ns);
    let mut points = run.points();
    let p = points.mark_start();
    let stats = TaskStats {
        name: node.name().to_owned(),
        depth: node.depth(),
        line: node.line(),
        thread: th.path.clone(),
        tid: gettid(),
        run_num: p.run_num,
        round: Some(round),
        start_ns: start.saturating_sub(run.start_mono()),
        mono_start_ns: start,
        mono_end_ns: now,
        elapsed_ns,
        parallel_tasks: 0,
        records: 0,
        num_runs: 0,
        elapsed: Welford::default(),
        counts_by_time: None,
        resources: crate::probes::Resources::default(),
        shared: th.concurrent,
        needs_batching: false,
        outcome,
        failed: 1,
        label: None,
    };
    points.mark_end(p, stats, None);
}

fn setup(node: &mut RunNode, th: &mut Thread<'_>) -> Result<(), TaskError> {
    match node {
        RunNode::Leaf(l) => l.task.setup(&mut ctx(th)),
        RunNode::Seq(_) => Ok(()),
    }
}

fn tear_down(node: &mut RunNode, th: &mut Thread<'_>) -> Result<(), TaskError> {
    let (step, count, msg) = match node {
        RunNode::Leaf(l) => {
            l.task.tear_down(&mut ctx(th))?;
            l.log_count += 1;
            (l.log_step, l.log_count, l.task.log_message(l.log_count))
        }
        RunNode::Seq(s) => {
            s.log_count += 1;
            (
                s.log_step,
                s.log_count,
                format!("processed {} records", s.log_count),
            )
        }
    };
    if count % step == 0 {
        #[allow(clippy::cast_precision_loss)]
        let secs = (mono_ns() - th.run.start_mono()) as f64 / 1e9;
        th.run.log(&format!("{secs:7.2} sec --> {} {msg}", th.path));
    }
    Ok(())
}

/// The time limit of a run of `node` (leaves only).
fn node_limit(node: &RunNode, run: &PerfRunData) -> Result<Option<Duration>, TaskError> {
    match node {
        RunNode::Leaf(l) => limit_of(l, &run.config()),
        RunNode::Seq(_) => Ok(None),
    }
}

/// Runs `logic` under the time limit `limit`: this thread's deadline is
/// set for its duration ([`crate::tasks::deadline`]).
fn limited_logic(
    node: &mut RunNode,
    th: &mut Thread<'_>,
    limit: Option<Duration>,
) -> Result<Done, TaskError> {
    let Some(l) = limit else {
        return logic(node, th);
    };
    let at = mono_ns().saturating_add(u64::try_from(l.as_nanos()).unwrap_or(u64::MAX));
    let prev = crate::tasks::set_deadline(Some(at));
    let r = logic(node, th);
    crate::tasks::set_deadline(prev);
    r
}

fn logic(node: &mut RunNode, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    match node {
        RunNode::Leaf(l) => {
            // The test-only plant of rmp #121 (`planted.*`): extra CPU
            // time inside the measured interval, and a wrong result check.
            // A relative cost (rmp #129) spins after the logic for its
            // share of the logic's own time, still inside the interval.
            let wrong = lpg::bench::planted::apply(&l.name);
            let share = th.run.planted_share(&l.name);
            crate::task::set_planted_wrong(wrong);
            let t0 = share.map(|_| mono_ns());
            // The task logic is the measured code; a task that records no
            // statistics (reports, `ClearStats`) is framework work
            // (rmp #246).
            let measured = (!l.task.should_not_record_stats()).then(alloc::measured);
            let r = l.task.do_logic(&mut ctx(th));
            drop(measured);
            if let (Some(f), Some(t0)) = (share, t0) {
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let extra = ((mono_ns() - t0) as f64 * f) as u64;
                crate::run::spin_ns(extra);
            }
            crate::task::set_planted_wrong(false);
            let n = r?;
            Ok(Done {
                count: if l.spec.disable_count { 0 } else { n },
                ..Done::default()
            })
        }
        RunNode::Seq(s) => run_seq(s, th),
    }
}

/// Publishes the counters of a leaf task's own engines
/// ([`PerfTask::publish_metrics`]); a sequence's runs see its leaves'.
fn publish_task_metrics(node: &RunNode) {
    if let RunNode::Leaf(l) = node {
        l.task.publish_metrics();
    }
}

fn no_stats(node: &RunNode) -> bool {
    match node {
        RunNode::Leaf(l) => l.task.should_not_record_stats(),
        RunNode::Seq(_) => false,
    }
}

fn never_log_start(node: &RunNode) -> bool {
    match node {
        RunNode::Leaf(l) => l.task.should_never_log_at_start(),
        RunNode::Seq(_) => false,
    }
}

thread_local! {
    /// The framework work of this thread's finished runs (rmp #272).
    static FRAMEWORK: std::cell::Cell<FrameworkWork> =
        std::cell::Cell::new(FrameworkWork::default());
}

/// This thread's framework work so far.
fn framework_total() -> FrameworkWork {
    FRAMEWORK.with(std::cell::Cell::get)
}

/// Adds `w` to this thread's framework work: a finished run's sections,
/// or the total of a joined child thread.
fn framework_add(w: &FrameworkWork) {
    FRAMEWORK.with(|c| {
        let mut a = c.get();
        a.add(w);
        c.set(a);
    });
}

/// Whether no measured code can run on another thread while `th` runs a
/// framework section (rmp #291): `th` is not a clone of a parallel
/// sequence with several threads nor a background task (or a descendant
/// of one), and every live framework worker is one of its ancestors, which
/// wait for it. Relaxed: the workers this thread starts are counted by
/// this thread before they start; a stale count of another thread's
/// exited worker only makes the section concurrent.
fn serial(th: &Thread<'_>) -> bool {
    serial_of(th.run, th.concurrent, th.ancestor_workers)
}

/// [`serial`] for a thread of `run` that is `concurrent` and has
/// `ancestors` framework threads among its ancestors, itself included.
fn serial_of(run: &PerfRunData, concurrent: bool, ancestors: u64) -> bool {
    !concurrent && run.live_workers.load(Ordering::Relaxed) <= ancestors
}

/// A framework section's CPU clock and process-wide counting (rmp #291):
/// in a serial section ([`serial`]), every thread counts its allocations
/// as the framework's and the section reads the process's CPU clock, so
/// that the lpg work the section starts on lpg's threads is the
/// framework's; otherwise only the running thread's.
///
/// Sections and windows alternate on a thread, and a serial section's
/// scope is closed before the window it precedes opens
/// ([`Section::close_counting`]), so the process-wide counting is on only
/// during serial sections and off in every window.
struct Section {
    clock: SectionClock,
    all: Option<alloc::AllScope>,
}

impl Section {
    fn open(th: &Thread<'_>) -> Section {
        Section::open_serial(serial(th))
    }

    /// [`Section::open`] for a thread whose [`serial`] is `serial`.
    fn open_serial(serial: bool) -> Section {
        Section {
            clock: SectionClock::of(serial),
            all: serial.then(alloc::framework_all),
        }
    }

    /// Ends the process-wide counting of a serial section: its window
    /// starts. The clock stays for the window's start reading.
    fn close_counting(&mut self) {
        self.all = None;
    }

    fn concurrent(&self) -> u64 {
        u64::from(self.clock == SectionClock::Thread)
    }

    /// A section during which measured code can run on another thread
    /// whatever [`serial`] says now (rmp #299): the spawning of a parallel
    /// block's clones, which run their measured code as soon as they
    /// start. The running thread's clock, no process-wide counting.
    fn concurrent_now() -> Section {
        Section {
            clock: SectionClock::Thread,
            all: None,
        }
    }
}

/// A framework section measured in segments (rmp #299): the spawning of a
/// parallel block's clones, paused while a rate-paced block waits for the
/// next start.
struct Segments {
    section: Section,
    elapsed_ns: u64,
    cpu_ns: u64,
    open: Option<(u64, u64)>,
    /// Elapsed time inside the segments that another section counts.
    elsewhere_ns: u64,
    /// The clock's reading at the last pause.
    last_cpu: u64,
}

impl Segments {
    fn new(section: Section) -> Segments {
        let mut s = Segments {
            section,
            elapsed_ns: 0,
            cpu_ns: 0,
            open: None,
            elsewhere_ns: 0,
            last_cpu: 0,
        };
        s.resume();
        s
    }

    /// A section that started at `mono` and `cpu` (its clock's reading)
    /// on another thread.
    fn starting_at(section: Section, mono: u64, cpu: u64) -> Segments {
        Segments {
            section,
            elapsed_ns: 0,
            cpu_ns: 0,
            open: Some((mono, cpu)),
            elsewhere_ns: 0,
            last_cpu: 0,
        }
    }

    fn resume(&mut self) {
        if self.open.is_none() {
            self.open = Some((mono_ns(), self.section.clock.now()));
        }
    }

    /// Pauses the section before a section of this thread's clock starts
    /// (rmp #346): returns its `CLOCK_MONOTONIC` end and this thread's
    /// clock read just after the section clock's end reading
    /// ([`SectionClock::now_marked`]), ns, where the edge to the next
    /// section starts.
    fn pause_marked(&mut self) -> (u64, u64) {
        match self.open.take() {
            Some((f0, c0)) => {
                let (c1, t) = self.section.clock.now_marked();
                let f1 = mono_ns();
                self.elapsed_ns += f1 - f0;
                self.cpu_ns += c1.saturating_sub(c0);
                self.last_cpu = c1;
                (f1, t)
            }
            None => (mono_ns(), crate::probes::thread_cpu_ns()),
        }
    }

    /// Pauses the section; returns its `CLOCK_MONOTONIC` end, ns.
    fn pause(&mut self) -> u64 {
        match self.open.take() {
            Some((f0, c0)) => {
                let c1 = self.section.clock.now();
                let f1 = mono_ns();
                self.elapsed_ns += f1 - f0;
                self.cpu_ns += c1.saturating_sub(c0);
                self.last_cpu = c1;
                f1
            }
            None => mono_ns(),
        }
    }

    /// Ends the section and adds it to this thread's framework work.
    fn finish(mut self) {
        self.pause();
        self.add();
    }

    /// [`Segments::finish`], returning the section clock's last reading
    /// (rmp #304).
    fn finish_reading(mut self) -> u64 {
        let c = match self.open {
            Some(_) => {
                self.pause();
                self.last_cpu
            }
            None => self.section.clock.now(),
        };
        self.add();
        c
    }

    /// Ends the section at `mono` and `cpu` (its clock's reading at a
    /// window's end, rmp #303) and adds it to this thread's framework
    /// work; returns its CPU, ns.
    fn finish_at(mut self, mono: u64, cpu: u64) -> u64 {
        if let Some((f0, c0)) = self.open.take() {
            self.elapsed_ns += mono.saturating_sub(f0);
            self.cpu_ns += cpu.saturating_sub(c0);
        }
        self.add();
        self.cpu_ns
    }

    fn add(&self) {
        framework_add(&FrameworkWork {
            sections: 1,
            runs: 0,
            elapsed_ns: self.elapsed_ns.saturating_sub(self.elsewhere_ns),
            cpu_ns: self.cpu_ns,
            concurrent_sections: self.section.concurrent(),
            ..FrameworkWork::default()
        });
    }
}

/// A parallel block's joining section, open until its window's end
/// reading (rmp #303), and the clones' exits that run in no section while
/// it does (rmp #346).
struct Joining {
    section: Segments,
    exits: Option<Exits>,
}

/// The exits of a parallel block's clones joined in a section of the
/// joining thread's clock (rmp #311, #346): every clone's exit follows
/// the last clone's end reading of the process's clock, `from`, ns; the
/// clones' exit tails (`tails`, ns) are measured; `count` clones.
struct Exits {
    from: u64,
    tails: u64,
    count: u64,
}

impl Joining {
    /// Ends the section at `mono` and `cpu` (its clock's reading at the
    /// block window's end, rmp #303). With `until`, the process's CPU at
    /// that end reading at or above the CPU at its sampling point, the
    /// clones' exits get their upper bound (rmp #346): the process's CPU
    /// from `from` to `until`, less this section and the clones' exit
    /// tails, all of it in that interval, so that the bound holds the
    /// exits' CPU up to the window's end and any other CPU of the interval
    /// that no section holds (this thread's wake-up before this section,
    /// other threads'). Without `until`, the exits stay counted, not
    /// measured.
    fn finish_at(self, mono: u64, cpu: u64, until: Option<u64>) {
        let joining = self.section.finish_at(mono, cpu);
        if let (Some(x), Some(u)) = (self.exits, until) {
            framework_add(&FrameworkWork {
                thread_exits_bounded: x.count,
                thread_exit_bound_ns: u
                    .saturating_sub(x.from)
                    .saturating_sub(joining)
                    .saturating_sub(x.tails),
                ..FrameworkWork::default()
            });
        }
    }
}

/// The start of a blocking wait of a framework thread for another (rmp
/// #308): its `CLOCK_MONOTONIC` and its thread clock.
struct Blocked {
    mono: u64,
    cpu: u64,
}

impl Blocked {
    fn start() -> Blocked {
        Blocked {
            mono: mono_ns(),
            cpu: crate::probes::thread_cpu_ns(),
        }
    }

    /// The time it was off CPU until `now` (`CLOCK_MONOTONIC`, ns): the
    /// elapsed time less the CPU it ran meanwhile (entering and leaving
    /// the wait), which is thread time.
    fn off_cpu_until(&self, now: u64) -> u64 {
        now.saturating_sub(self.mono)
            .saturating_sub(crate::probes::thread_cpu_ns().saturating_sub(self.cpu))
    }
}

/// The clones of a parallel block that have ended their last framework
/// section, the latest such end (`CLOCK_MONOTONIC` and the process's CPU
/// clock, ns), and whether the spawning thread lets them exit (rmp #299).
#[derive(Default)]
struct Ended {
    clones: u64,
    last: Option<(u64, u64)>,
    /// The clones started, once the spawning has ended.
    expected: Option<u64>,
    released: bool,
    /// The clones of a gated block that have started (rmp #302).
    ready: u64,
    /// When a gated block's clones may run (`CLOCK_MONOTONIC`, ns).
    go: Option<u64>,
    /// The clones' last sections, which end in the rendezvous (rmp #304).
    work: FrameworkWork,
    /// The threads waiting in the rendezvous whose last section ended
    /// before they blocked: their tid and their clock at that end (rmp
    /// #304). Whoever releases them reads their clocks first.
    waiting: Vec<(i32, u64)>,
    /// The clocks [`Ended::measure_waits`] read for those threads while
    /// they were blocked (rmp #318): where each one's exit tail starts.
    blocked_at: Vec<(i32, u64)>,
    /// A gated block's clones waiting for `go` (tids), and their clocks
    /// read by the spawning thread at `go` while they wait (rmp #304).
    gated: Vec<i32>,
    at_go: Vec<(i32, u64)>,
}

impl Ended {
    /// Adds the CPU each registered waiter spent from the end of its last
    /// section until it blocked (rmp #304): its clock read now, from this
    /// thread, while it is blocked. Called before waking them.
    fn measure_waits(&mut self) {
        for (tid, c) in self.waiting.drain(..) {
            if let Some(now) = crate::probes::thread_cpu_ns_of(tid) {
                self.work.add(&FrameworkWork {
                    cpu_ns: now.saturating_sub(c),
                    ..FrameworkWork::default()
                });
                self.blocked_at.push((tid, now));
            }
        }
    }
}

/// The rendezvous of a parallel block's clones with its spawning thread
/// (rmp #299): the state, the spawning thread's condition (every clone
/// ended, or every clone of a gated block started), the clones' (released)
/// and a gated block's clones' (go; rmp #302).
#[derive(Default)]
struct Rendezvous {
    state: Mutex<Ended>,
    all_ended: Condvar,
    released: Condvar,
    gate: Condvar,
}

impl Rendezvous {
    fn lock(&self) -> std::sync::MutexGuard<'_, Ended> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets every clone exit, and a gated block's clones run.
    fn release(&self) {
        self.lock().released = true;
        self.released.notify_all();
        self.gate.notify_all();
    }

    /// A clone of a gated block has started: waits until the spawning
    /// thread lets the clones run; returns when it did (`CLOCK_MONOTONIC`,
    /// ns), or now when the spawning thread unwound (rmp #302).
    ///
    /// Also returns the clone's clock when the block went, which the
    /// spawning thread read while the clone waited (rmp #304), or `None`.
    fn ready(&self, tid: i32) -> (u64, Option<u64>) {
        let mut e = self.lock();
        e.ready += 1;
        e.gated.push(tid);
        self.all_ended.notify_one();
        while e.go.is_none() && !e.released {
            e = self.gate.wait(e).unwrap_or_else(PoisonError::into_inner);
        }
        let cpu = e.at_go.iter().find(|(t, _)| *t == tid).map(|(_, c)| *c);
        (e.go.unwrap_or_else(mono_ns), cpu)
    }

    /// Waits until `started` clones of a gated block have started.
    fn wait_ready(&self, started: u64) {
        let mut e = self.lock();
        while e.ready < started {
            e = self
                .all_ended
                .wait(e)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lets a gated block's clones run, from `at` (`CLOCK_MONOTONIC`, ns),
    /// after reading each waiting clone's clock (rmp #304): its section
    /// starts there, so that its CPU until it blocked, which the spawning
    /// section held, is not counted again, and its wake-up is in it.
    fn go(&self, at: u64) {
        let mut e = self.lock();
        let gated = std::mem::take(&mut e.gated);
        for &tid in &gated {
            if let Some(c) = crate::probes::thread_cpu_ns_of(tid) {
                e.at_go.push((tid, c));
            }
        }
        e.gated = gated;
        e.go = Some(at);
        drop(e);
        self.gate.notify_all();
    }

    /// The spawning has ended with `started` clones: the last clone to end
    /// releases the others; if every clone has ended already, this thread
    /// does, now. Returns the state, locked.
    ///
    /// This thread's section until it waits (`until_wait`) ends here,
    /// under the lock and before any reading that starts the joining
    /// section, so that none of this thread's CPU is in both (rmp #341:
    /// when every clone had ended before the spawning did, the joining
    /// section started at a process reading taken here and this section
    /// ended after it, under the next lock, so that this thread's CPU in
    /// between, 5-9 µs per block, was in both). When this thread releases
    /// the clones, the joining section starts at a process reading that
    /// follows the section's end: where that section's clock is this
    /// thread's, an edge read with two clocks (rmp #304), measured (rmp
    /// #346); where it is the process's, at its last reading.
    fn expect(
        &self,
        started: u64,
        until_wait: Option<Segments>,
    ) -> std::sync::MutexGuard<'_, Ended> {
        let mut e = self.lock();
        e.expected = Some(started);
        let releasing = e.clones >= started;
        if releasing {
            // rmp #341: the waiters' clocks are read before the readings
            // that end this thread's section and start the joining
            // section, so that a waiter still running into its sleep
            // after them is not counted in its wait and in the joining
            // section too.
            e.measure_waits();
        }
        let own = until_wait.map(|s| {
            let thread = s.section.clock == SectionClock::Thread;
            (thread, s.finish_reading())
        });
        if releasing {
            // The joining section starts after this thread's section (rmp
            // #304). Where this thread's section has its own clock, every
            // clone's has its own too (`concurrent` in `run_parallel`, rmp
            // #342), so no clone has set `e.last`: a clone's process
            // reading replaced here would leave that clone's CPU until it
            // blocked in no section.
            match own {
                Some((true, c)) => {
                    debug_assert!(
                        e.last.is_none(),
                        "a process-clock clone of a thread-clock block"
                    );
                    // rmp #346: the edge's CPU on this thread, measured up
                    // to the process clock's read.
                    let mono = mono_ns();
                    let (pc, t) = crate::probes::process_cpu_ns_after_thread();
                    e.last = Some((mono, pc));
                    framework_add(&FrameworkWork {
                        clock_edges: 1,
                        clock_edge_ns: t.saturating_sub(c),
                        ..FrameworkWork::default()
                    });
                }
                Some((false, c)) => e.last = Some((mono_ns(), c)),
                None => {
                    if e.last.is_none() {
                        e.last = Some((mono_ns(), crate::probes::process_cpu_ns()));
                    }
                }
            }
            e.released = true;
            self.released.notify_all();
        } else if let Some((true, c)) = own {
            // rmp #304: its CPU until it blocks is read by the thread that
            // wakes it.
            e.waiting.push((gettid(), c));
        }
        e
    }
}

/// Releases the clones when dropped, also when the spawning thread
/// unwinds, so that no clone waits forever (rmp #299).
struct Release<'a>(&'a Rendezvous);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Counts a clone as ended when dropped (also by a panic) and wakes the
/// spawning thread (rmp #299). A clone that is not the last to end waits,
/// holding no CPU, until the last one releases it, so that every clone's
/// thread exit falls after the last end, in the spawning thread's joining
/// section.
///
/// The clone's last section (`open`: after its bookkeeping) ends here
/// (rmp #304): at the drop's process-clock reading, which is where the
/// joining section starts when this clone ends last; with the thread's
/// clock, just before the clone waits, so that its CPU until it blocks
/// is in it, or right after that reading when it releases the others.
/// Its work goes to the rendezvous, which the spawning thread adds to its
/// own.
///
/// It also sets where the clone's exit tail starts (rmp #318): the clone's
/// CPU after its last section, until its last reading, is the framework's
/// (the wake-up, the readings of its off-CPU life, its framework total).
/// A process-clock joining section holds it; a joining section of the
/// spawning thread's clock does not, and the spawning thread then adds it
/// ([`clone_tail`]).
struct CloneDone<'a> {
    rv: &'a Rendezvous,
    /// The thread clock where the exit tail starts (rmp #318): just after
    /// the readings that end the last section, or, for a clone that waited
    /// to be let exit, the clock its releaser read while it was blocked
    /// (its CPU until it blocked is in the rendezvous's work).
    tail_base: Option<u64>,
    /// The exit tail's CPU, ns, set at the end of its life ([`clone_tail`]).
    tail: &'a std::cell::Cell<u64>,
    open: Option<(Edge, u64)>,
    /// The clone's life, ended at its last instruction (rmp #308).
    life: Option<crate::probes::offcpu::Life>,
}

impl CloneDone<'_> {
    /// Ends the clone's last section at `f1` (`CLOCK_MONOTONIC`) and `c1`,
    /// its clock's reading.
    fn end_section(&mut self, e: &mut Ended, f1: u64, c1: u64) {
        let Some((s, start_up)) = self.open.take() else {
            return;
        };
        e.work.add(&FrameworkWork {
            sections: 1,
            runs: 0,
            elapsed_ns: f1.saturating_sub(s.mono),
            cpu_ns: c1.saturating_sub(s.cpu) + start_up,
            concurrent_sections: s.section.concurrent(),
            ..FrameworkWork::default()
        });
    }
}

impl Drop for CloneDone<'_> {
    fn drop(&mut self) {
        // rmp #304: every reading under the lock, so that the clone that
        // releases the others reads last, and the joining section starts
        // at its reading.
        let mut e = self.rv.lock();
        e.clones += 1;
        let releasing = e.expected.is_some_and(|x| e.clones >= x);
        if releasing {
            // rmp #341: before the readings that end this clone's section
            // and start the joining section (see `Rendezvous::expect`).
            e.measure_waits();
        }
        let thread = self
            .open
            .as_ref()
            .is_some_and(|(s, _)| s.section.clock == SectionClock::Thread);
        let c1 = if thread {
            Some(crate::probes::thread_cpu_ns())
        } else {
            None
        };
        let f1 = mono_ns();
        if releasing || !thread {
            // A process-clock section ends at this reading; the releasing
            // clone's thread-clock section ends at `c1` before it, an edge
            // read with two clocks.
            // rmp #346: the edge's CPU on this thread is measured up to
            // the process clock's read (`edge_end`).
            let (pc, edge_end) = crate::probes::process_cpu_ns_after_thread();
            // rmp #318: the CPU between the section's end and here is the
            // disclosed edge's; the tail starts after it, right after the
            // process clock's read (rmp #346), which starts the joining
            // section.
            let base = crate::probes::thread_cpu_ns();
            e.last = Some((f1, pc));
            self.end_section(&mut e, f1, c1.unwrap_or(pc));
            if let Some(c) = c1 {
                e.work.add(&FrameworkWork {
                    clock_edges: 1,
                    clock_edge_ns: edge_end.saturating_sub(c),
                    ..FrameworkWork::default()
                });
            }
            self.tail_base = Some(base);
        } else if let Some(c) = c1 {
            self.end_section(&mut e, f1, c);
            e.waiting.push((gettid(), c));
            self.tail_base = Some(c);
        }
        if releasing {
            e.released = true;
            drop(e);
            self.rv.all_ended.notify_one();
            self.rv.released.notify_all();
        } else {
            // rmp #308: a wait to be let exit, measured by this thread
            // once it runs again (its wake-up included), less its CPU.
            let park = (!e.released).then(|| (f1, c1.unwrap_or_else(crate::probes::thread_cpu_ns)));
            while !e.released {
                e = self
                    .rv
                    .released
                    .wait(e)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            // rmp #318: its CPU until it blocked is in the rendezvous's
            // work, read by its releaser; the tail starts at that reading.
            if park.is_some() {
                let tid = gettid();
                if let Some(&(_, at)) = e.blocked_at.iter().find(|(t, _)| *t == tid) {
                    self.tail_base = Some(at);
                }
            }
            drop(e);
            if let Some((p, c)) = park {
                let ran = crate::probes::thread_cpu_ns().saturating_sub(c);
                framework_add(&FrameworkWork {
                    waits_ns: mono_ns().saturating_sub(p).saturating_sub(ran),
                    ..FrameworkWork::default()
                });
            }
        }
        if let Some(l) = self.life.take() {
            // rmp #318: its last reading ends the tail.
            self.tail.set(clone_tail(self.tail_base, l.end_reading()));
        }
    }
}

/// The end of a run's exit section, handed to the next section of a
/// serial sequence on the same thread (rmp #296): the section (with its
/// process-wide counting), and its `CLOCK_MONOTONIC` and CPU clock at the
/// end, ns. The next section starts at those readings instead of reading
/// again, so that the framework's code between two sections (the
/// bookkeeping after a run, the sequence's loop) is in a section and no
/// CPU falls between two readings.
pub(crate) struct Edge {
    section: Section,
    mono: u64,
    cpu: u64,
}

/// Ends the section `chain` holds now, where no next section on this
/// thread starts at its end (rmp #301): before a pacing wait, a
/// background task's spawn or the joining of background tasks, and at
/// the end of a clone's or a background task's thread.
fn close_chain(chain: &mut Option<Edge>) -> Option<(SectionClock, u64)> {
    close_chain_with(chain, |c| (c.now(), 0)).map(|(c, r, _)| (c, r))
}

/// [`close_chain`], also returning this thread's clock read just after
/// the section clock's end reading ([`SectionClock::now_marked`], rmp
/// #346).
fn close_chain_marked(chain: &mut Option<Edge>) -> Option<(SectionClock, u64, u64)> {
    close_chain_with(chain, SectionClock::now_marked)
}

fn close_chain_with(
    chain: &mut Option<Edge>,
    read: impl FnOnce(SectionClock) -> (u64, u64),
) -> Option<(SectionClock, u64, u64)> {
    let e = chain.take()?;
    let (c1, t) = read(e.section.clock);
    let f1 = mono_ns();
    framework_add(&FrameworkWork {
        sections: 1,
        runs: 0,
        elapsed_ns: f1 - e.mono,
        cpu_ns: c1.saturating_sub(e.cpu),
        concurrent_sections: e.section.concurrent(),
        ..FrameworkWork::default()
    });
    Some((e.section.clock, c1, t))
}

/// A rate-paced wait of a serial sequence as a framework section (rmp
/// #301): the section `chain` holds ends at the wait, and the wait's CPU
/// (entering the sleep, waking up) is a section of the running thread's
/// clock, so that the work of lpg's threads meanwhile stays lpg's; the
/// time asleep is no framework time. The next run's entry section opens
/// at the wait's end, in `chain`. Returns `sleep_until`'s answer.
///
/// Where the two clocks differ, a section boundary has two readings, and
/// the CPU between them (one clock read's return and the other's entry,
/// about one system call) is in neither section before the wait and in
/// both after it, since the readings there are taken in the opposite
/// order: the two boundaries' errors have the same make-up and opposite
/// signs.
fn paced_wait(th: &Thread<'_>, at: u64, chain: &mut Option<Edge>) -> bool {
    let c0 = match close_chain(chain) {
        Some((SectionClock::Thread, c)) => c,
        _ => crate::probes::thread_cpu_ns(),
    };
    let r = sleep_until(at, &th.stop);
    let section = Section::open(th);
    let mono = mono_ns();
    let cpu = section.clock.now();
    let c1 = match section.clock {
        SectionClock::Thread => cpu,
        SectionClock::Process => crate::probes::thread_cpu_ns(),
    };
    framework_add(&FrameworkWork {
        sections: 1,
        runs: 0,
        elapsed_ns: 0,
        cpu_ns: c1.saturating_sub(c0),
        concurrent_sections: 0,
        ..FrameworkWork::default()
    });
    if r {
        *chain = Some(Edge { section, mono, cpu });
    }
    r
}

/// A clock reading at a window's start (rmp #303): `CLOCK_MONOTONIC` and
/// the section clock, ns.
#[derive(Clone, Copy)]
struct Reading {
    mono: u64,
    cpu: u64,
    clock: SectionClock,
}

/// A section for `th` that starts where `chain` ended when its clock is
/// the one [`Section::open`] would choose now, else a new one (rmp #296):
/// the section and its `CLOCK_MONOTONIC` and CPU clock at the start, ns.
/// The chained section is dropped before a new one opens, so the
/// process-wide counting scopes still nest in time.
fn open_chained(th: &Thread<'_>, chain: &mut Option<Edge>) -> (Section, u64, u64) {
    match chain.take() {
        Some(e) if e.section.clock == SectionClock::of(serial(th)) => (e.section, e.mono, e.cpu),
        other => {
            drop(other);
            let s = Section::open(th);
            let f0 = mono_ns();
            let c0 = s.clock.now();
            (s, f0, c0)
        }
    }
}

/// The window of a run as the framework sections see it: its clock and
/// the section clocks at both ends (rmp #284, #291).
struct Marks {
    t0: u64,
    cpu0: u64,
    t1: u64,
    cpu1: u64,
    /// Whether the run's record went to the statistics.
    recorded: bool,
    /// 1 when the section before the window ran while measured code could
    /// run on another thread (rmp #291).
    concurrent: u64,
    /// The window's edges read with two clocks (rmp #304,
    /// [`FrameworkWork::clock_edges`]), and their measured CPU, ns (rmp
    /// #346).
    clock_edges: u64,
    clock_edge_ns: u64,
    /// The thread's CPU between the thread readings just inside the edges
    /// of a task window read with the thread's clock at both edges, ns
    /// ([`FrameworkWork::window_thread_ns`], rmp #341, #346).
    window_thread_ns: u64,
    /// The window's [`crate::probes::End::edge_gap_ns`] (rmp #347).
    edge_gap_ns: u64,
}

/// [`FrameworkWork::window_thread_ns`] of a run of `node` whose section
/// clocks at its window's start and end are `entry` and `exit`, with this
/// thread's clock read as `cpu0` and `cpu1` just inside the window's edges
/// (or at them, for a window with one reading per edge), ns: their
/// difference for a task read with the thread's clock at both edges, else
/// 0.
fn window_thread_ns(
    node: &RunNode,
    entry: SectionClock,
    exit: SectionClock,
    cpu0: u64,
    cpu1: u64,
) -> u64 {
    if matches!(node, RunNode::Leaf(_))
        && entry == SectionClock::Thread
        && exit == SectionClock::Thread
    {
        cpu1.saturating_sub(cpu0)
    } else {
        0
    }
}

/// The framework sections of one run (rmp #272): from its entry to its
/// window and from its window to its exit, or the whole run when it has no
/// window (a task that records no statistics is framework work). `c0` and
/// `c1` are the entry section's clock at entry and the exit section's
/// clock at exit, ns (at entry, the previous section's end when the two
/// are chained; rmp #296); `concurrent` the sections measured with the
/// thread's clock (rmp #291).
fn sections(
    f0: u64,
    c0: u64,
    f1: u64,
    c1: u64,
    marks: Option<&Marks>,
    concurrent: u64,
) -> FrameworkWork {
    match marks {
        Some(m) => FrameworkWork {
            sections: 2,
            runs: 1,
            elapsed_ns: (m.t0 - f0) + (f1 - m.t1),
            cpu_ns: m.cpu0.saturating_sub(c0) + c1.saturating_sub(m.cpu1),
            concurrent_sections: concurrent,
            clock_edges: m.clock_edges,
            clock_edge_ns: m.clock_edge_ns,
            window_thread_ns: m.window_thread_ns,
            ..FrameworkWork::default()
        },
        None => FrameworkWork {
            sections: 1,
            runs: 1,
            elapsed_ns: f1 - f0,
            cpu_ns: c1.saturating_sub(c0),
            concurrent_sections: concurrent.min(1),
            ..FrameworkWork::default()
        },
    }
}

/// `runAndMaybeStats`: runs `node`, recording its statistics when
/// `report` and the task records statistics. `scheduled` is the scheduled
/// start of a child of a rate-paced sequence (`CLOCK_MONOTONIC`, ns).
///
/// Everything outside the task logic is framework work: its allocations
/// are counted aside (rmp #246), and its time and CPU are measured per run
/// (rmp #272) and added to the enclosing run's `framework` figure. In a
/// serial section every thread counts aside and the section reads the
/// process's CPU clock, so that the lpg work it starts on lpg's threads is
/// the framework's ([`Section`], rmp #291); the section after the window
/// decides again, since a background task started inside the window may
/// still run.
///
/// `chain` links the sections of consecutive runs on one thread (rmp
/// #296): the run's entry section starts at the end `chain` holds, when
/// its clock is the same ([`open_chained`]), and the run leaves its exit
/// section's end there, so that its bookkeeping after that end is the
/// next section's work. A caller with no next section passes `&mut None`.
pub(crate) fn run_and_maybe_stats(
    node: &mut RunNode,
    report: bool,
    th: &mut Thread<'_>,
    scheduled: Option<u64>,
    chain: &mut Option<Edge>,
) -> Result<Done, TaskError> {
    let _fw = alloc::framework();
    let (mut entry, f0, c0) = open_chained(th, chain);
    let mut marks = None;
    let mut exit = None;
    let r = run_inner(
        node, report, th, scheduled, &mut marks, &mut entry, &mut exit,
    );
    // A joining section that no window end took (rmp #303): the clones'
    // exits are counted, not measured (rmp #346).
    if let Some(j) = th.tail.take() {
        j.section.finish();
    }
    let exit = exit.unwrap_or(entry);
    let c1 = exit.clock.now();
    let f1 = mono_ns();
    let concurrent = match &marks {
        Some(m) => m.concurrent + exit.concurrent(),
        None => exit.concurrent(),
    };
    let w = sections(f0, c0, f1, c1, marks.as_ref(), concurrent);
    *chain = Some(Edge {
        section: exit,
        mono: f1,
        cpu: c1,
    });
    if let Some(m) = marks.as_ref().filter(|m| m.recorded) {
        th.run.framework_runs().record(&w, m.edge_gap_ns);
    }
    framework_add(&w);
    r
}

fn run_inner(
    node: &mut RunNode,
    report: bool,
    th: &mut Thread<'_>,
    scheduled: Option<u64>,
    marks: &mut Option<Marks>,
    entry: &mut Section,
    exit: &mut Option<Section>,
) -> Result<Done, TaskError> {
    let run = th.run;
    let limit = node_limit(node, run)?;
    if !report || no_stats(node) {
        setup(node, th)?;
        // A child of `>` runs measured code without a window of its own;
        // a task that records no statistics is framework work throughout.
        let lpg = !no_stats(node);
        let cpu0 = if lpg { entry.clock.now() } else { 0 };
        let t0 = mono_ns();
        if lpg {
            // rmp #291: lpg's threads count the measured code's again.
            entry.close_counting();
            th.head = Some(Reading {
                mono: t0,
                cpu: cpu0,
                clock: entry.clock,
            });
        }
        let r = limited_logic(node, th, limit);
        th.head = None;
        let t1 = mono_ns();
        let elapsed = t1 - t0;
        if lpg {
            let x = Section::open(th);
            let cpu1 = x.clock.now();
            if let Some(j) = th.tail.take() {
                let c = if j.section.section.clock == x.clock {
                    cpu1
                } else {
                    j.section.section.clock.now()
                };
                // rmp #346: no reading of the process's clock ends this
                // run, so its clones' exits are counted, not measured.
                j.finish_at(t1, c, None);
            }
            *marks = Some(Marks {
                t0,
                cpu0,
                t1,
                cpu1,
                recorded: false,
                concurrent: entry.concurrent(),
                clock_edges: 0,
                clock_edge_ns: 0,
                window_thread_ns: window_thread_ns(node, entry.clock, x.clock, cpu0, cpu1),
                edge_gap_ns: 0,
            });
            *exit = Some(x);
        }
        // A run without statistics keeps no label: it must not reach the
        // enclosing sequence's statistics.
        th.label = None;
        let td = tear_down(node, th);
        if !matches!(r, Err(TaskError::Fatal(_) | TaskError::NoMoreData))
            && let Some(o) = timed_out(limit, elapsed, &r)
        {
            record_failure(node, th, o, elapsed);
            return Ok(Done::default());
        }
        return match r {
            Ok(d) => td.map(|()| d),
            Err(e) => match outcome_of(&e) {
                Some(o) => {
                    record_failure(node, th, o, elapsed);
                    Ok(Done::default())
                }
                None => Err(e),
            },
        };
    }
    let max_depth: usize = run
        .config()
        .get("task.max.depth.log", 0usize)
        .map_err(|e| TaskError::Fatal(e.to_string()))?;
    if node.depth() <= max_depth && !never_log_start(node) {
        run.log(&format!("------------> starting task: {}", node.name()));
    }
    // A stale label must not reach this run, but a label its `setup` sets
    // is the run's own (`SnbOp` and `SnbUpdate` choose their operation in
    // `setup`): clear before `setup`, never after it (rmp #129 FINDING).
    th.label = None;
    setup(node, th)?;
    let round = run.config().round();
    let pending = run.points().mark_start();
    let live0 = run.live_workers.load(Ordering::Relaxed);
    let started0 = run.started_workers.load(Ordering::Relaxed);
    let own0 = th.spawned;
    // Residency, extras and heap markers, outside the measured interval
    // (rmp #192, #193; `ext.rs`).
    let hook = crate::ext::before_run(
        run,
        &th.path,
        pending.run_num,
        matches!(node, RunNode::Leaf(_)),
    );
    publish_task_metrics(node);
    let probes = run.probes();
    let fw0 = framework_total();
    // rmp #291: inside the window every thread but the framework's counts
    // the measured code's allocations again.
    entry.close_counting();
    // rmp #308: the threads' off-CPU time is read for a window no other
    // run shares (a shared one has no process-wide figure, rmp #271).
    let s = probes.start_marked(
        entry.clock,
        hook.markers,
        !(th.concurrent || live0 > th.ancestor_workers),
    );
    let t0 = s.t0;
    let cpu0 = s.section_cpu;
    // rmp #346: with the thread's clock, the start edge on this thread is
    // from `cpu0` to this reading, right after the window's `getrusage`.
    let edge_end = s.edge_end.unwrap_or(cpu0);
    // rmp #303: a parallel block's first section starts at this reading.
    // rmp #343: where the section clock is this thread's, the window's
    // start reading of that clock precedes the window's `getrusage` and
    // its fold (`Probes::start_marked`): a block's section starting there
    // held that edge's CPU (15-36 µs per block with lpg open), outside the
    // block's CPU window, and the enclosing run also discloses that edge
    // as CPU in no section. A block's first section of this thread's clock
    // starts at the reading of it just after the window's start instead
    // (`Start::edge_end`, rmp #346).
    let parallel = matches!(node, RunNode::Seq(q) if q.spec.parallel);
    th.head = match entry.clock {
        SectionClock::Process => Some(Reading {
            mono: t0,
            cpu: cpu0,
            clock: entry.clock,
        }),
        SectionClock::Thread if parallel => Some(Reading {
            mono: t0,
            cpu: edge_end,
            clock: entry.clock,
        }),
        SectionClock::Thread => None,
    };
    let r = limited_logic(node, th, limit);
    th.head = None;
    // The buffer pool publishes its hit and miss counters only at
    // checkpoints; publishing them at both ends of the interval (outside
    // the measured figures) makes them the run's own (rmp #192 FINDING),
    // for the run's database and for a task's own engines (rmp #122).
    // The work directory is walked at the end of sequences and of shallow
    // tasks only (rmp #265).
    let space = matches!(node, RunNode::Seq(_)) || node.depth() <= 1;
    let end = probes.end_with(
        s,
        || {
            crate::ext::publish_pool_metrics(run);
            publish_task_metrics(node);
        },
        space,
    );
    // rmp #303: a parallel block's joining section ends at the window's
    // end reading, so that its clones' exit is in it; with this thread's
    // clock, the exits get their upper bound up to that reading (rmp
    // #346), whose `user + sys` is truncated to microseconds.
    if let Some(j) = th.tail.take() {
        let c = end.section_end(j.section.section.clock);
        let until = end
            .process_end()
            .map(|p| p + crate::probes::RUSAGE_TRUNCATION_NS);
        j.finish_at(end.t1, c, until);
    }
    let t1 = end.t1;
    let row_framework = framework_total().since(&fw0);
    // The exit section reads the entry section's clock at the window's end
    // (in `end_with`). When the two differ (a background task started in
    // the window still runs, or has ended), it starts where a section of
    // its clock that ran up to the window's end ends ([`End::section_end`],
    // rmp #343): the end reading itself for the process's clock, this
    // thread's clock just before it for the thread's (the fold after that
    // reading is outside the window; the system-call entry after the fold
    // is in the window and in this section, sub-µs); the end edge is then
    // in a section, the exit section, and not disclosed. It started at a
    // reading of its own clock after `end_with`, so that the end edge and
    // `end_with`'s work after it (about 120 µs per block with lpg open)
    // were in no section, or, with a parallel block's joining section of
    // the same clock, in that section, outside the block's window.
    let x = Section::open(th);
    let cpu1 = if x.clock == entry.clock {
        end.section_cpu
    } else {
        end.section_end(x.clock)
    };
    // rmp #304: an edge is one reading only where the section clock is the
    // process's and is the window's `getrusage` itself (rmp #296); where
    // the exit section's clock is not the entry section's, the end edge is
    // in the exit section (rmp #343).
    // rmp #346: each edge measured on this thread: the start edge from the
    // thread reading before the window's `getrusage` to the one after it,
    // the end edge from the thread reading before the end reading's fold
    // to the one after the end reading.
    let one = |c: SectionClock| c == SectionClock::Process;
    let start_edge = !one(entry.clock);
    let end_edge = start_edge && x.clock == entry.clock;
    let thread_end = end.section_end(SectionClock::Thread);
    let clock_edges = u64::from(start_edge) + u64::from(end_edge);
    let clock_edge_ns = if start_edge {
        edge_end.saturating_sub(cpu0)
    } else {
        0
    } + if end_edge {
        cpu1.saturating_sub(thread_end)
    } else {
        0
    };
    let mut resources = end.resources;
    resources.framework = Ok(row_framework);
    *marks = Some(Marks {
        t0,
        cpu0,
        t1,
        cpu1,
        recorded: false,
        concurrent: entry.concurrent(),
        clock_edges,
        clock_edge_ns,
        // rmp #346: between the thread readings just inside the edges.
        window_thread_ns: window_thread_ns(node, entry.clock, x.clock, edge_end, thread_end),
        edge_gap_ns: end.edge_gap_ns,
    });
    *exit = Some(x);
    let extras = crate::ext::after_run(run, &th.path, hook);
    let label = th.label.take();
    let started1 = run.started_workers.load(Ordering::Relaxed);
    let shared = th.concurrent
        || live0 > th.ancestor_workers
        || started1.wrapping_sub(started0) > th.spawned - own0;
    if shared {
        resources.off_cpu = Err(crate::probes::offcpu::SHARED.to_owned());
    }
    let elapsed_ns = t1 - t0;
    let late = if matches!(r, Err(TaskError::Fatal(_) | TaskError::NoMoreData)) {
        None
    } else {
        timed_out(limit, elapsed_ns, &r)
    };
    let (done, outcome) = match (late, r) {
        (Some(o), _) => (Done::default(), o),
        (None, r) => match r {
            Ok(d) => (d, Outcome::Ok),
            Err(TaskError::NoMoreData) => {
                // Not ended: Lucene keeps no figure of a run that hit the end
                // of its source.
                let _ = tear_down(node, th);
                return Err(TaskError::NoMoreData);
            }
            Err(e) => match outcome_of(&e) {
                Some(o) => (Done::default(), o),
                None => return Err(e),
            },
        },
    };
    let ok = outcome == Outcome::Ok;
    let stats = TaskStats {
        name: node.name().to_owned(),
        depth: node.depth(),
        line: node.line(),
        thread: th.path.clone(),
        tid: gettid(),
        run_num: pending.run_num,
        round: Some(round),
        start_ns: t0.saturating_sub(run.start_mono()),
        mono_start_ns: t0,
        mono_end_ns: t1,
        elapsed_ns,
        parallel_tasks: 0,
        records: done.count,
        num_runs: u64::from(ok),
        #[allow(clippy::cast_precision_loss)]
        elapsed: if ok {
            Welford::of(elapsed_ns as f64)
        } else {
            Welford::default()
        },
        counts_by_time: done.counts_by_time.clone(),
        resources,
        shared,
        needs_batching: ok && run.calibration().needs_batching(elapsed_ns),
        outcome,
        failed: u64::from(!ok),
        label,
    };
    run.ext().note_settings(&stats.name, round, &run.config());
    run.points()
        .mark_end_with(pending, stats, scheduled, extras);
    if let Some(m) = marks {
        m.recorded = true;
    }
    tear_down(node, th)?;
    Ok(done)
}

fn update_exhausted(child: &RunNode, d: &Done, exhausted: &mut bool, reset: &mut bool) {
    match child {
        RunNode::Leaf(l) if l.task.resets_inputs() => {
            *exhausted = false;
            *reset = true;
        }
        RunNode::Seq(_) => {
            if d.reset_exhausted {
                *exhausted = false;
                *reset = true;
            } else {
                *exhausted |= d.exhausted;
            }
        }
        RunNode::Leaf(_) => {}
    }
}

/// Sleeps until `CLOCK_MONOTONIC` reaches `at`, in slices of at most
/// 10 ms so that `stop` is seen; returns `false` when stopped.
fn sleep_until(at: u64, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let now = mono_ns();
        if now >= at {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_nanos((at - now).min(10_000_000)));
    }
}

fn run_seq(seq: &mut RunSeq, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    if seq.spec.parallel {
        run_parallel(seq, th)
    } else {
        run_serial(seq, th)
    }
}

/// A background task's result, its framework threads started, its
/// framework work, and its last readings ([`BgEnd`]).
type BgResult = (Result<Done, TaskError>, u64, FrameworkWork, BgEnd);

/// A background thread's id and its readings just before its last one
/// (rmp #346): `CLOCK_MONOTONIC` and the process's CPU clock, ns. Its exit
/// follows.
#[derive(Clone, Copy)]
struct BgEnd {
    tid: i32,
    mono: u64,
    process: u64,
}

/// How long the joining thread waits for a joined thread to leave
/// `/proc` before its exit is counted, not measured (rmp #346,
/// [`crate::probes::wait_released`]).
const RELEASE_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// A background task's thread and its stop token.
type BgHandle<'scope> = (
    std::thread::ScopedJoinHandle<'scope, BgResult>,
    Arc<AtomicBool>,
);

/// Signals that a new framework thread counts its allocations aside
/// (rmp #302).
struct Started {
    flag: AtomicBool,
    spawner: std::thread::Thread,
}

impl Started {
    fn set(&self) {
        self.flag.store(true, Ordering::Release);
        self.spawner.unpark();
    }

    fn wait(&self) {
        while !self.flag.load(Ordering::Acquire) {
            std::thread::park();
        }
    }
}

/// Starts the background task `child` of a serial sequence on a new
/// thread of `scope`, named `bpath`.
///
/// The spawning is a section of this thread's clock, concurrent with the
/// task's thread, whose first section starts at its creation (its clock,
/// rmp #301). std's start-up of a thread allocates before the thread runs
/// any code of ours (`thread_info::set_current_info`, rmp #302): when no
/// measured code can run elsewhere ([`serial`]), every thread counts aside
/// from before the spawn until the new thread does so itself.
fn spawn_background<'scope, 'a: 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    child: &RunNode,
    let_child: bool,
    th: &mut Thread<'a>,
    bpath: String,
) -> BgHandle<'scope> {
    // rmp #312: the spawning section starts before the task is cloned
    // for the thread, so that this thread's CPU of the spawn is in it.
    let mut spawning = Segments::new(Section::concurrent_now());
    let run = th.run;
    let mut clone = child.clone_for_thread();
    let token = Arc::new(AtomicBool::new(false));
    let ancestors = th.ancestor_workers + 1;
    let aside = serial(th).then(alloc::framework_all);
    let started = aside.as_ref().map(|_| {
        Arc::new(Started {
            flag: AtomicBool::new(false),
            spawner: std::thread::current(),
        })
    });
    let signal = started.clone();
    run.live_workers.fetch_add(1, Ordering::Relaxed);
    run.started_workers.fetch_add(1, Ordering::Relaxed);
    th.spawned += 1;
    let t = Arc::clone(&token);
    let spawn_at = mono_ns();
    // rmp #337: the windows whose edges fall before its first instruction
    // give no start-up figure.
    alloc::announce_start_up();
    let h = scope.spawn(move || {
        // rmp #333: std's start-up allocations, when counted as measured.
        alloc::note_start_up();
        let _fw = alloc::framework();
        if let Some(s) = signal {
            s.set();
        }
        // rmp #308: the thread reports its off-CPU time at its end.
        let life = crate::probes::offcpu::Life::start();
        let mut bth = Thread::new(run, bpath, t, true, ancestors);
        let mut chain = Some(Edge {
            section: Section::open(&bth),
            mono: spawn_at,
            cpu: 0,
        });
        let r = run_and_maybe_stats(&mut clone, let_child, &mut bth, None, &mut chain);
        // rmp #318: its exit tail (the readings below and its framework
        // total) starts at its last section's end: it is joined in a
        // section of the joining thread's clock, which does not hold it.
        let base = match close_chain(&mut chain) {
            Some((SectionClock::Thread, c1)) => c1,
            _ => crate::probes::thread_cpu_ns(),
        };
        // rmp #346: where its exit's bracket starts, in its tail.
        let last = BgEnd {
            tid: gettid(),
            process: crate::probes::process_cpu_ns_unfolded(),
            mono: mono_ns(),
        };
        let end = life.end_reading();
        // rmp #344: it leaves the live workers after its last reading,
        // which ends the tail. Another thread that sees it gone may open a
        // section of the process's clock at once, which holds this
        // thread's CPU from then on; when it left before that reading, its
        // CPU in between was in that section and in this tail (forced with
        // a 20 ms spin after the decrement: about 2.8 ms per round counted
        // twice).
        run.live_workers.fetch_sub(1, Ordering::Relaxed);
        let mut fw = framework_total();
        let tail = clone_tail(Some(base), end);
        fw.add(&FrameworkWork {
            cpu_ns: tail,
            exit_tail_ns: tail,
            ..FrameworkWork::default()
        });
        (r, bth.spawned, fw, last)
    });
    if let Some(s) = &started {
        // rmp #308: a wait for the new thread.
        let b = Blocked::start();
        s.wait();
        framework_add(&FrameworkWork {
            waits_ns: b.off_cpu_until(mono_ns()),
            ..FrameworkWork::default()
        });
    }
    drop(aside);
    spawning.elsewhere_ns += mono_ns() - spawn_at;
    spawning.finish();
    (h, token)
}

fn run_serial(seq: &mut RunSeq, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    let let_child = !seq.spec.no_child_stats;
    let mut by_time = (seq.log_by_time_ms != 0 && !let_child).then(|| CountsByTime {
        step_ms: seq.log_by_time_ms,
        counts: vec![0],
    });
    let t0 = mono_ns();
    let mut next_start = t0;
    let mut count = 0u64;
    let mut exhausted = false;
    let mut reset = false;
    let mut fatal: Option<TaskError> = None;
    let mut bg_count = 0u64;
    let path = th.path.clone();
    // rmp #296: the end of the last run's exit section, where the next
    // section on this thread starts.
    let mut chain: Option<Edge> = None;
    std::thread::scope(|scope| {
        let mut bg: Vec<BgHandle<'_>> = Vec::new();
        let mut k = 0u64;
        'outer: loop {
            let more = match seq.spec.repeat {
                Repeat::Count(n) => k < n,
                Repeat::Exhaust => !exhausted,
                Repeat::Seconds(_) => true,
            };
            if !more || th.stop.load(Ordering::Relaxed) {
                break;
            }
            for child in &mut seq.children {
                if child.background() {
                    // Measured code runs on the new thread from its start:
                    // the chained section (and its process-wide counting)
                    // ends before it is created (rmp #301).
                    let _ = close_chain(&mut chain);
                    let h = spawn_background(
                        scope,
                        child,
                        let_child,
                        th,
                        format!("{path}.b{k}.{}", bg.len()),
                    );
                    bg.push(h);
                    continue;
                }
                let scheduled = match seq.spec.rate {
                    Some(rate) => {
                        // rmp #301: the chained section ends at the pacing
                        // wait, which is a section of its own.
                        if !paced_wait(th, next_start, &mut chain) {
                            break 'outer;
                        }
                        let s = next_start;
                        // Aims at the average rate (`TaskSequence.java:261`).
                        next_start += rate.step_ns();
                        Some(s)
                    }
                    None => None,
                };
                match run_and_maybe_stats(child, let_child, th, scheduled, &mut chain) {
                    Ok(d) => {
                        count += d.count;
                        if let Some(b) = &mut by_time {
                            let slot = usize::try_from((mono_ns() - t0) / 1_000_000 / b.step_ms)
                                .unwrap_or(usize::MAX);
                            if slot >= b.counts.len() {
                                b.counts.resize(slot + 1, 0);
                            }
                            b.counts[slot] += d.count;
                        }
                        update_exhausted(child, &d, &mut exhausted, &mut reset);
                    }
                    Err(TaskError::NoMoreData) => exhausted = true,
                    Err(e) => {
                        fatal = Some(e);
                        break 'outer;
                    }
                }
            }
            if let Repeat::Seconds(secs) = seq.spec.repeat {
                #[allow(clippy::cast_precision_loss)]
                if (mono_ns() - t0) as f64 / 1e9 > secs {
                    break;
                }
            }
            k += 1;
        }
        // Background tasks stop at the end of their sequence; waiting for
        // them is no framework work.
        // rmp #312: stopping and joining the background tasks is a
        // section of this thread's clock (the tasks' threads may still
        // run measured code), its waits excluded from its time.
        let mut stopping = None;
        // `CLOCK_MONOTONIC` at the stopping section's start, ns.
        let mut stop_mono = u64::MAX;
        if !bg.is_empty() {
            let edge = close_chain_marked(&mut chain);
            let s = Segments::new(Section::concurrent_now());
            // A chain that ended on the process's clock: an edge read
            // with two clocks (rmp #304), measured (rmp #346).
            if let (Some((SectionClock::Process, _, t)), Some((_, c))) = (edge, s.open) {
                framework_add(&FrameworkWork {
                    clock_edges: 1,
                    clock_edge_ns: c.saturating_sub(t),
                    ..FrameworkWork::default()
                });
            }
            stop_mono = s.open.map_or(0, |(mono, _)| mono);
            stopping = Some(s);
        }
        // rmp #346: the background threads whose last readings fall in the
        // stopping section.
        // Each with this thread's clock read after its join, ns.
        let mut bracketed: Vec<(BgEnd, u64)> = Vec::new();
        for (_, token) in &bg {
            token.store(true, Ordering::Relaxed);
        }
        for (h, _) in bg {
            // rmp #308: this thread's wait.
            let b = Blocked::start();
            let joined = h.join();
            let off = b.off_cpu_until(mono_ns());
            if let Some(s) = &mut stopping {
                s.elsewhere_ns += off;
            }
            // rmp #312: the thread's exit after its last reading runs on a
            // clock that ends with it.
            framework_add(&FrameworkWork {
                waits_ns: off,
                thread_exits: 1,
                ..FrameworkWork::default()
            });
            match joined {
                Ok((r, spawned, fw, last)) => {
                    th.spawned += spawned;
                    framework_add(&fw);
                    // rmp #346: a thread whose last readings follow the
                    // stopping section's start exits while this thread is
                    // in that section, of its own clock, and no thread can
                    // open a section of the process's clock (this one is
                    // the only one that could, and the others are
                    // concurrent or wait for it): its exit runs in no
                    // section, bracketed by its reading and the one after
                    // the joins. One that ended before ran while this
                    // thread ran other sections and windows, possibly of
                    // the process's clock (rmp #344): counted, not
                    // measured.
                    if last.mono >= stop_mono {
                        bracketed.push((last, crate::probes::thread_cpu_ns()));
                    }
                    match r {
                        Ok(d) => bg_count += d.count,
                        Err(TaskError::NoMoreData) => {}
                        Err(e) => {
                            if fatal.is_none() {
                                fatal = Some(e);
                            }
                        }
                    }
                }
                Err(_) => {
                    if fatal.is_none() {
                        fatal = Some(TaskError::Fatal("a background task panicked".to_owned()));
                    }
                }
            }
        }
        // rmp #346: the bracketed exits' upper bound: once each thread has
        // left `/proc` (its whole exit then in the process's clock), the
        // process's CPU from the earliest of their readings to now, both
        // read without the fold ([`crate::probes::process_cpu_ns_unfolded`]),
        // less this thread's CPU since that thread's join, which is in the
        // stopping section and, under load, mostly the wait for the exits.
        // A thread still listed after the wait is counted, not measured.
        bracketed.retain(|(b, _)| crate::probes::wait_released(b.tid, RELEASE_WAIT));
        if let Some((from, joined)) = bracketed
            .iter()
            .map(|(b, joined)| (b.process, *joined))
            .min()
        {
            // Read before the process's clock, so that the CPU taken out
            // is in the interval.
            let own = crate::probes::thread_cpu_ns().saturating_sub(joined);
            framework_add(&FrameworkWork {
                thread_exits_bounded: bracketed.len() as u64,
                thread_exit_bound_ns: crate::probes::process_cpu_ns_unfolded()
                    .saturating_sub(from)
                    .saturating_sub(own),
                ..FrameworkWork::default()
            });
        }
        if let Some(s) = stopping {
            s.finish();
        }
    });
    // The sequence has ended: its tasks release what they hold
    // ([`PerfTask::close`]); a nested sequence closed its own when it
    // ended. The release is a framework section inside the sequence's
    // window (rmp #291): a micro benchmark's engines and directory, a
    // task's database, closed on this thread and on lpg's. It starts where
    // the last run's exit section ended (rmp #296).
    if seq.children.iter().any(|c| matches!(c, RunNode::Leaf(_))) {
        let (section, f0, c0) = open_chained(th, &mut chain);
        for child in &mut seq.children {
            if let RunNode::Leaf(l) = child {
                l.task.close();
            }
        }
        let (c1, f1) = (section.clock.now(), mono_ns());
        framework_add(&FrameworkWork {
            sections: 1,
            runs: 0,
            elapsed_ns: f1 - f0,
            cpu_ns: c1.saturating_sub(c0),
            concurrent_sections: section.concurrent(),
            ..FrameworkWork::default()
        });
    }
    drop(chain);
    if let Some(e) = fatal {
        return Err(e);
    }
    Ok(Done {
        count: count + bg_count,
        exhausted,
        reset_exhausted: reset,
        counts_by_time: by_time,
    })
}

/// A clone's result, its framework threads started, its task, its
/// framework work, its exit tail's CPU, ns ([`clone_tail`]), and its
/// thread id (rmp #346).
type ParResult = (
    Result<Done, TaskError>,
    u64,
    RunNode,
    FrameworkWork,
    u64,
    i32,
);

/// The CPU of a framework thread's exit tail, ns (rmp #318): `end`, its
/// thread clock's last reading (the one that ends its off-CPU life,
/// [`crate::probes::offcpu::Life::end_reading`]: no extra reading), less
/// `base`, where the tail starts. What follows that reading (the life's
/// retirement, the return, std's and the kernel's thread exit) is the
/// thread's exit ([`FrameworkWork::thread_exits`], bounded where readings
/// of the process's clock bracket it, rmp #346).
fn clone_tail(base: Option<u64>, end: u64) -> u64 {
    base.map_or(0, |b| end.saturating_sub(b))
}

/// How a parallel block starts its clones (rmp #302, #303).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spawn {
    /// One clone, no measured code running elsewhere: the clone's first
    /// section is a serial section that starts on this thread, at the
    /// block window's start, and holds every thread's allocations aside
    /// until the clone's window opens.
    Single,
    /// Several clones not rate-paced, no measured code running elsewhere:
    /// the spawning is a serial section of this thread, every thread's
    /// allocations aside, until every clone has started; then the clones
    /// run.
    Gated,
    /// Otherwise: the spawning is a section of this thread's clock,
    /// concurrent with the clones started before.
    Plain,
}

/// How a clone's first section starts.
enum CloneStart {
    /// At the spawning thread's reading.
    Chained(Edge),
    /// When the gated block lets it run.
    Gated,
    /// At its spawn (`CLOCK_MONOTONIC`, ns).
    Spawned(u64),
}

/// Runs a parallel block: one clone of each child per thread and
/// repetition, started together (or at the block's rate) and joined.
///
/// Creating and joining the threads is framework work (rmp #299, #302,
/// #303). The first section of the block starts at its window's start
/// reading and its joining section ends at its window's end reading. How
/// the clones start depends on [`Spawn`]: when no measured code can run
/// elsewhere, every thread's allocations are the framework's from before
/// the first spawn until each clone counts its own aside, since std's
/// start-up of a thread allocates before the thread runs any code of ours
/// (`thread_info::set_current_info`); a gated block's clones then wait
/// until every clone has started. This thread's and each clone's last
/// section before the joining ends just before the thread waits (rmp
/// #304); the clones wait, holding no CPU, until every clone has ended,
/// and the joining section (the thread exits, this thread's
/// wake-up and the joins) starts at the last clone's end, with the
/// process's clock when no measured code can run elsewhere. Waiting for
/// the clones is in no section.
fn run_parallel(seq: &mut RunSeq, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    let run = th.run;
    let let_child = !seq.spec.no_child_stats;
    let reps = match seq.spec.repeat {
        Repeat::Count(n) => n,
        // Refused by the parser (`: *`) and by `build` (`: Ns`).
        Repeat::Exhaust | Repeat::Seconds(_) => 1,
    };
    let n_children = seq.children.len() as u64;
    let threads = reps * n_children;
    th.execs += 1;
    let exec = th.execs;
    let ancestors = th.ancestor_workers + 1;
    let path = th.path.clone();
    let stop = Arc::clone(&th.stop);
    let mut count = 0u64;
    let mut exhausted = false;
    let mut reset = false;
    let mut by_time: Option<CountsByTime> = None;
    let mut fatal: Option<TaskError> = None;
    let mut spawned_total = 0u64;
    let head = th.head.take();
    let mode = match (serial(th), threads, seq.spec.rate) {
        (true, 1, _) => Spawn::Single,
        (true, 2.., None) => Spawn::Gated,
        _ => Spawn::Plain,
    };
    // The clones' sections take this thread's clock when several clones
    // run at once, and also in a block that starts with this thread's
    // clock (`Spawn::Plain`: this thread was not serial, or a paced block
    // of several clones), whatever `serial` says when a clone starts (rmp
    // #342). A framework worker that ended between this choice and a
    // clone's start made the clone's sections the process's while this
    // thread's section of its own clock could still run, so that this
    // thread's CPU in both was counted twice (forced with a 300 µs spin
    // after the spawn: 115-180 µs per block); and a clone that ended
    // before this thread's release set the joining section's start, which
    // the release moved past that clone's CPU until it blocked, in no
    // section (forced with a 2 ms sleep before the release: 20-48 µs per
    // block).
    let concurrent = th.concurrent || threads > 1 || mode == Spawn::Plain;
    // A section of this thread that starts at the window's start reading
    // when its clock is the window's.
    let from_head = |section: Section| match head {
        Some(h) if h.clock == section.clock => Segments::starting_at(section, h.mono, h.cpu),
        _ => Segments::new(section),
    };
    // rmp #299: the clones that have ended their last section.
    let rv = Rendezvous::default();
    // The waiters' list never grows on a clone (rmp #304).
    {
        let n = usize::try_from(threads).unwrap_or(0);
        let mut e = rv.lock();
        e.waiting.reserve(n + 1);
        e.blocked_at.reserve(n + 1);
        e.gated.reserve(n);
        e.at_go.reserve(n);
    }
    let rv = &rv;
    let joining = std::thread::scope(|scope| {
        let release = Release(rv);
        let mut handles: Vec<std::thread::ScopedJoinHandle<'_, ParResult>> = Vec::new();
        // rmp #308: this thread's blocked waits for the clones (and a
        // paced block's sleeps).
        let mut waits = 0u64;
        let mut next_start = mono_ns();
        let mut single = None;
        let mut spawning = match mode {
            Spawn::Single => {
                let section = Section::open(th);
                let (mono, cpu) = match head {
                    Some(h) if h.clock == section.clock => (h.mono, h.cpu),
                    _ => (mono_ns(), section.clock.now()),
                };
                single = Some(Edge { section, mono, cpu });
                None
            }
            Spawn::Gated => Some(from_head(Section::open(th))),
            // rmp #313: a rate-paced block of a serial thread: no measured
            // code runs until its first clone starts, so its spawning
            // section starts at the window's start reading on the
            // process's clock and switches to this thread's at the first
            // spawn; else this thread's clock from the start.
            Spawn::Plain if serial(th) => Some(from_head(Section::open(th))),
            Spawn::Plain => Some(from_head(Section::concurrent_now())),
        };
        for idx in 0..threads {
            let i = usize::try_from(idx % n_children.max(1)).unwrap_or(0);
            let scheduled = match seq.spec.rate {
                Some(rate) => {
                    // The time asleep is no framework time; the wait's CPU
                    // is in the spawning section (rmp #301).
                    let b = Blocked::start();
                    if !sleep_until(next_start, &stop) {
                        break;
                    }
                    let now = mono_ns();
                    waits += b.off_cpu_until(now);
                    if let Some(s) = &mut spawning {
                        s.elsewhere_ns += now - b.mono;
                    }
                    let s = next_start;
                    next_start += rate.step_ns();
                    Some(s)
                }
                None => None,
            };
            // rmp #313: the first clone may run measured code at once:
            // the process-clock part of a paced block's spawning ends
            // here, and a section of this thread's clock follows, an edge
            // read with two clocks (rmp #304).
            if mode == Spawn::Plain
                && let Some(mut sp) =
                    spawning.take_if(|sp| sp.section.clock == SectionClock::Process)
            {
                sp.section.close_counting();
                // rmp #346: this thread's section starts at its clock read
                // right after the process's: the edge's CPU is that read's
                // return alone, in no figure (0 measured).
                let (at, cpu) = sp.pause_marked();
                framework_add(&FrameworkWork {
                    clock_edges: 1,
                    ..FrameworkWork::default()
                });
                sp.finish();
                spawning = Some(Segments::starting_at(Section::concurrent_now(), at, cpu));
            }
            let mut clone = seq.children[i].clone_for_thread();
            let cpath = format!("{path}.{exec}.{idx}");
            let token = Arc::clone(&stop);
            run.live_workers.fetch_add(1, Ordering::Relaxed);
            run.started_workers.fetch_add(1, Ordering::Relaxed);
            spawned_total += 1;
            // A clone's first section starts at its spawn: the thread's
            // creation and its wait to be scheduled are in it, and not in
            // this thread's elapsed time (its CPU is this thread's).
            let spawn_at = mono_ns();
            let start = match mode {
                Spawn::Single => single
                    .take()
                    .map_or(CloneStart::Spawned(spawn_at), CloneStart::Chained),
                Spawn::Gated => CloneStart::Gated,
                Spawn::Plain => CloneStart::Spawned(spawn_at),
            };
            // rmp #337: see `spawn_background`.
            alloc::announce_start_up();
            handles.push(scope.spawn(move || {
                // rmp #333: std's start-up allocations, when counted as
                // measured.
                alloc::note_start_up();
                let _fw = alloc::framework();
                // rmp #308: the clone reports its off-CPU time since it
                // became runnable at its last instruction.
                let life = crate::probes::offcpu::Life::start();
                let mut chain = None;
                let mut start_up = 0;
                let mut gate = None;
                match start {
                    CloneStart::Chained(e) => chain = Some(e),
                    CloneStart::Spawned(at) => {
                        // With the thread's clock, the section starts at the
                        // thread's creation; with the process's, now, and
                        // the thread's CPU so far (its start-up, rmp #299)
                        // is added at the end.
                        let section = Section::open_serial(serial_of(run, concurrent, ancestors));
                        let cpu = match section.clock {
                            SectionClock::Thread => 0,
                            SectionClock::Process => {
                                let c = section.clock.now();
                                start_up = crate::probes::thread_cpu_ns();
                                c
                            }
                        };
                        chain = Some(Edge {
                            section,
                            mono: at,
                            cpu,
                        });
                    }
                    CloneStart::Gated => {
                        // rmp #304: its section starts at its clock when the
                        // block went, read by the spawning thread while it
                        // waited (the CPU before is the spawning section's);
                        // its time when the block goes.
                        let b = Blocked::start();
                        let (go, cpu) = rv.ready(gettid());
                        // rmp #308: it waited for the spawning thread until
                        // it runs again after the go, less its CPU.
                        framework_add(&FrameworkWork {
                            waits_ns: b.off_cpu_until(mono_ns()),
                            ..FrameworkWork::default()
                        });
                        gate = Some((go, cpu.unwrap_or_else(crate::probes::thread_cpu_ns)));
                    }
                }
                let tail = std::cell::Cell::new(0);
                let mut done = CloneDone {
                    rv,
                    tail_base: None,
                    tail: &tail,
                    open: None,
                    life: Some(life),
                };
                let mut cth = Thread::new(run, cpath, token, concurrent, ancestors);
                if let Some((go, cpu)) = gate {
                    let section = Section::open(&cth);
                    let cpu = match section.clock {
                        SectionClock::Thread => cpu,
                        SectionClock::Process => section.clock.now(),
                    };
                    chain = Some(Edge {
                        section,
                        mono: go,
                        cpu,
                    });
                }
                let r = run_and_maybe_stats(&mut clone, let_child, &mut cth, scheduled, &mut chain);
                run.live_workers.fetch_sub(1, Ordering::Relaxed);
                // Its last section ends in the rendezvous, after its
                // bookkeeping (rmp #304).
                done.open = chain.take().map(|e| (e, start_up));
                // The rendezvous, where it may wait to be let exit (rmp
                // #308: that wait is in its framework work).
                drop(done);
                (
                    r,
                    cth.spawned,
                    clone,
                    framework_total(),
                    tail.get(),
                    gettid(),
                )
            }));
            let born = mono_ns();
            if mode == Spawn::Plain
                && let Some(s) = &mut spawning
            {
                s.elsewhere_ns += born - spawn_at;
            }
        }
        let started = handles.len() as u64;
        // This thread's section until it waits for the clones (rmp #304):
        // the spawning section itself when its clock is this thread's; a
        // gated block's spawning (a serial section) ends when the clones
        // may run, and a section of this thread's clock, which starts just
        // before that end, follows it.
        let until_wait = match (spawning, mode) {
            (Some(mut s), Spawn::Gated) => {
                // rmp #302: every clone has started and counts aside; the
                // measured code may run.
                let b = Blocked::start();
                rv.wait_ready(started);
                waits += b.off_cpu_until(mono_ns());
                s.section.close_counting();
                // The process-clock section ends, then this thread's clock
                // starts: an edge read with two clocks (rmp #304).
                // rmp #346: as in a paced block's switch above (0 measured).
                let (go, cpu) = s.pause_marked();
                framework_add(&FrameworkWork {
                    clock_edges: 1,
                    ..FrameworkWork::default()
                });
                rv.go(go);
                s.finish();
                Some(Segments::starting_at(Section::concurrent_now(), go, cpu))
            }
            (s, _) => s,
        };
        // Waiting for the clones is no framework work. Once every clone
        // has ended its last section, the clones' thread exits, this
        // thread's wake-up and the joins are: with the process's clock,
        // from the last clone's end (nothing measured runs after it), so
        // that the exits are in it; with the thread's, from now.
        let last = {
            let mut e = rv.expect(started, until_wait);
            let b = (e.clones < started).then(Blocked::start);
            while e.clones < started {
                e = rv.all_ended.wait(e).unwrap_or_else(PoisonError::into_inner);
            }
            if let Some(b) = b {
                waits += b.off_cpu_until(mono_ns());
            }
            framework_add(&e.work);
            e.last
        };
        let section = Section::open(th);
        let mut joining = match (section.clock, last) {
            (SectionClock::Process, Some((mono, cpu))) => Segments::starting_at(section, mono, cpu),
            _ => Segments::new(section),
        };
        drop(release);
        let mut tails = 0u64;
        let mut tids = Vec::with_capacity(handles.len());
        for h in handles {
            let b = Blocked::start();
            let joined = h.join();
            waits += b.off_cpu_until(mono_ns());
            match joined {
                Ok((r, spawned, clone, fw, tail, tid)) => {
                    spawned_total += spawned;
                    tails += tail;
                    tids.push(tid);
                    framework_add(&fw);
                    match r {
                        Ok(d) => {
                            count += d.count;
                            if let Some(b) = &d.counts_by_time {
                                match &mut by_time {
                                    Some(a) => a.add(b),
                                    None => by_time = Some(b.clone()),
                                }
                            }
                            update_exhausted(&clone, &d, &mut exhausted, &mut reset);
                        }
                        Err(TaskError::NoMoreData) => exhausted = true,
                        Err(e) => {
                            if fatal.is_none() {
                                fatal = Some(e);
                            }
                        }
                    }
                }
                Err(_) => {
                    if fatal.is_none() {
                        fatal = Some(TaskError::Fatal("a parallel task panicked".to_owned()));
                    }
                }
            }
        }
        // rmp #308: this thread's waits; rmp
        // #311: joined in a section of this thread's clock, the clones'
        // exits after their last reading are in no section: counted, and
        // bounded at the block window's end (`Joining`, rmp #346) once
        // every clone has left `/proc`, so that the whole of each exit is
        // in that bound and none of it after the window.
        let exits = if joining.section.clock == SectionClock::Thread {
            started
        } else {
            0
        };
        let released = exits > 0
            && tids.len() as u64 == started
            && tids
                .iter()
                .all(|&t| crate::probes::wait_released(t, RELEASE_WAIT));
        // rmp #318: the clones' CPU after their last section until their
        // last reading is in a process-clock joining section; in one of
        // this thread's clock it is in none, so it is added, measured.
        let tail_cpu = if exits > 0 { tails } else { 0 };
        framework_add(&FrameworkWork {
            cpu_ns: tail_cpu,
            exit_tail_ns: tail_cpu,
            waits_ns: waits,
            thread_exits: exits,
            ..FrameworkWork::default()
        });
        // rmp #303: the joining section ends at the block window's end
        // reading (`run_inner`), after the clones' thread exits; its
        // process-wide counting ends here.
        joining.section.close_counting();
        Joining {
            section: joining,
            exits: last.filter(|_| released).map(|(_, from)| Exits {
                from,
                tails: tail_cpu,
                count: exits,
            }),
        }
    });
    th.tail = Some(joining);
    th.spawned += spawned_total;
    if let Some(e) = fatal {
        return Err(e);
    }
    Ok(Done {
        count,
        exhausted,
        reset_exhausted: reset,
        counts_by_time: by_time,
    })
}
