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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rand::rngs::ChaCha8Rng;

use crate::alg::{Node, Repeat, SeqNode, TaskNode};
use crate::config::Config;
use crate::probes::mono_ns;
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
            let task = reg.make(&TaskSpec {
                name: t.name.clone(),
                params: t.params.clone(),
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
}

impl<'a> Thread<'a> {
    /// The main thread of a run.
    pub(crate) fn main(run: &'a PerfRunData) -> Thread<'a> {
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
fn record_failure(node: &RunNode, th: &Thread<'_>, outcome: Outcome) {
    let run = th.run;
    let round = run.config().round();
    let now = mono_ns();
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
        start_ns: now.saturating_sub(run.start_mono()),
        mono_start_ns: now,
        mono_end_ns: now,
        elapsed_ns: 0,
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

fn logic(node: &mut RunNode, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    match node {
        RunNode::Leaf(l) => {
            let n = l.task.do_logic(&mut ctx(th))?;
            Ok(Done {
                count: if l.spec.disable_count { 0 } else { n },
                ..Done::default()
            })
        }
        RunNode::Seq(s) => run_seq(s, th),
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

/// `runAndMaybeStats`: runs `node`, recording its statistics when
/// `report` and the task records statistics. `scheduled` is the scheduled
/// start of a child of a rate-paced sequence (`CLOCK_MONOTONIC`, ns).
pub(crate) fn run_and_maybe_stats(
    node: &mut RunNode,
    report: bool,
    th: &mut Thread<'_>,
    scheduled: Option<u64>,
) -> Result<Done, TaskError> {
    let run = th.run;
    if !report || no_stats(node) {
        setup(node, th)?;
        let r = logic(node, th);
        // A run without statistics keeps no label: it must not reach the
        // enclosing sequence's statistics.
        th.label = None;
        let td = tear_down(node, th);
        return match r {
            Ok(d) => td.map(|()| d),
            Err(e) => match outcome_of(&e) {
                Some(o) => {
                    record_failure(node, th, o);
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
    setup(node, th)?;
    th.label = None;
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
    let probes = run.probes();
    let s = probes.start();
    let t0 = s.t0;
    let r = logic(node, th);
    let (t1, resources) = probes.end(s);
    crate::ext::after_run(run, &th.path, pending.run_num, hook);
    let label = th.label.take();
    let started1 = run.started_workers.load(Ordering::Relaxed);
    let shared = th.concurrent
        || live0 > th.ancestor_workers
        || started1.wrapping_sub(started0) > th.spawned - own0;
    let elapsed_ns = t1 - t0;
    let (done, outcome) = match r {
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
    run.points().mark_end(pending, stats, scheduled);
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

type BgResult = (Result<Done, TaskError>, u64);

fn run_serial(seq: &mut RunSeq, th: &mut Thread<'_>) -> Result<Done, TaskError> {
    let run = th.run;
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
    std::thread::scope(|scope| {
        let mut bg: Vec<(std::thread::ScopedJoinHandle<'_, BgResult>, Arc<AtomicBool>)> =
            Vec::new();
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
                    let mut clone = child.clone_for_thread();
                    let token = Arc::new(AtomicBool::new(false));
                    let n = bg.len();
                    let bpath = format!("{path}.b{k}.{n}");
                    let ancestors = th.ancestor_workers + 1;
                    run.live_workers.fetch_add(1, Ordering::Relaxed);
                    run.started_workers.fetch_add(1, Ordering::Relaxed);
                    th.spawned += 1;
                    let t = Arc::clone(&token);
                    let h = scope.spawn(move || {
                        let mut bth = Thread::new(run, bpath, t, true, ancestors);
                        let r = run_and_maybe_stats(&mut clone, let_child, &mut bth, None);
                        run.live_workers.fetch_sub(1, Ordering::Relaxed);
                        (r, bth.spawned)
                    });
                    bg.push((h, token));
                    continue;
                }
                let scheduled = match seq.spec.rate {
                    Some(rate) => {
                        if !sleep_until(next_start, &th.stop) {
                            break 'outer;
                        }
                        let s = next_start;
                        // Aims at the average rate (`TaskSequence.java:261`).
                        next_start += rate.step_ns();
                        Some(s)
                    }
                    None => None,
                };
                match run_and_maybe_stats(child, let_child, th, scheduled) {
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
        // Background tasks stop at the end of their sequence.
        for (_, token) in &bg {
            token.store(true, Ordering::Relaxed);
        }
        for (h, _) in bg {
            match h.join() {
                Ok((r, spawned)) => {
                    th.spawned += spawned;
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
    });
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

type ParResult = (Result<Done, TaskError>, u64, RunNode);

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
    let concurrent = th.concurrent || threads > 1;
    let ancestors = th.ancestor_workers + 1;
    let path = th.path.clone();
    let stop = Arc::clone(&th.stop);
    let mut count = 0u64;
    let mut exhausted = false;
    let mut reset = false;
    let mut by_time: Option<CountsByTime> = None;
    let mut fatal: Option<TaskError> = None;
    let mut spawned_total = 0u64;
    std::thread::scope(|scope| {
        let mut handles: Vec<std::thread::ScopedJoinHandle<'_, ParResult>> = Vec::new();
        let mut next_start = mono_ns();
        for idx in 0..threads {
            let i = usize::try_from(idx % n_children.max(1)).unwrap_or(0);
            let scheduled = match seq.spec.rate {
                Some(rate) => {
                    if !sleep_until(next_start, &stop) {
                        break;
                    }
                    let s = next_start;
                    next_start += rate.step_ns();
                    Some(s)
                }
                None => None,
            };
            let mut clone = seq.children[i].clone_for_thread();
            let cpath = format!("{path}.{exec}.{idx}");
            let token = Arc::clone(&stop);
            run.live_workers.fetch_add(1, Ordering::Relaxed);
            run.started_workers.fetch_add(1, Ordering::Relaxed);
            spawned_total += 1;
            handles.push(scope.spawn(move || {
                let mut cth = Thread::new(run, cpath, token, concurrent, ancestors);
                let r = run_and_maybe_stats(&mut clone, let_child, &mut cth, scheduled);
                run.live_workers.fetch_sub(1, Ordering::Relaxed);
                (r, cth.spawned, clone)
            }));
        }
        for h in handles {
            match h.join() {
                Ok((r, spawned, clone)) => {
                    spawned_total += spawned;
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
    });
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
