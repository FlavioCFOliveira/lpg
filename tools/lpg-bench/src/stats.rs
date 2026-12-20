//! Task statistics (TS-30 Benchmark framework, Measurement model; rmp
//! #115, #116).
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/stats/TaskStats.java` and `Points.java` @ `3d903e3`
//! (Apache-2.0, Copyright The Apache Software Foundation): one
//! [`TaskStats`] per task run (start, elapsed, round, run number, parallel
//! tasks, records, counts by time), `add` for aggregation
//! (`TaskStats.java:181-206`), and [`Points`], which numbers the runs and
//! keeps their statistics (`Points.java:55, 72`), here in a spool file
//! rather than the heap ([`crate::spool`]; rmp #124 FINDING). Elapsed time is in
//! nanoseconds (Lucene: milliseconds), and each run carries its resources
//! ([`Resources`]). Aggregates also keep the mean, variance and count of
//! the per-run elapsed time (Welford), so that every mean is reported with
//! its standard deviation, *n* and coefficient of variation (Reporting
//! honesty, rule 1).

use std::collections::BTreeMap;

use hdrhistogram::Histogram;

use crate::probes::Resources;

/// How a task run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It completed.
    Ok,
    /// It failed; the text is the error.
    Failed(String),
    /// lpg refused it (51N72, 51N73: a memory or spill limit).
    Refused(String),
    /// It ran past its time limit.
    TimedOut(String),
}

impl Outcome {
    /// Its name in reports.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Failed(_) => "failed",
            Outcome::Refused(_) => "refused",
            Outcome::TimedOut(_) => "timed out",
        }
    }

    /// The error text, if any.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match self {
            Outcome::Ok => None,
            Outcome::Failed(m) | Outcome::Refused(m) | Outcome::TimedOut(m) => Some(m),
        }
    }
}

/// Mean and variance by Welford's method, merged by Chan et al.'s formula.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Welford {
    /// Samples.
    pub n: u64,
    /// Mean.
    pub mean: f64,
    /// Sum of squared differences from the mean.
    pub m2: f64,
}

impl Welford {
    /// One sample.
    #[must_use]
    pub fn of(x: f64) -> Welford {
        Welford {
            n: 1,
            mean: x,
            m2: 0.0,
        }
    }

    /// Merges `o`.
    pub fn merge(&mut self, o: &Welford) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = *o;
            return;
        }
        #[allow(clippy::cast_precision_loss)]
        let (na, nb) = (self.n as f64, o.n as f64);
        let n = na + nb;
        let d = o.mean - self.mean;
        self.mean += d * nb / n;
        self.m2 += o.m2 + d * d * na * nb / n;
        self.n += o.n;
    }

    /// Sample standard deviation; `None` below two samples.
    #[must_use]
    pub fn sd(&self) -> Option<f64> {
        #[allow(clippy::cast_precision_loss)]
        (self.n >= 2).then(|| (self.m2 / (self.n - 1) as f64).sqrt())
    }

    /// Coefficient of variation, %; `None` below two samples or for a zero
    /// mean.
    #[must_use]
    pub fn cv_pct(&self) -> Option<f64> {
        let sd = self.sd()?;
        (self.mean != 0.0).then(|| 100.0 * sd / self.mean)
    }
}

/// Records per time slot (`report.time.step.msec`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountsByTime {
    /// The slot width, ms.
    pub step_ms: u64,
    /// Records per slot.
    pub counts: Vec<u64>,
}

impl CountsByTime {
    /// Adds `o` slot by slot, growing to the longer one.
    pub fn add(&mut self, o: &CountsByTime) {
        if self.counts.len() < o.counts.len() {
            self.counts.resize(o.counts.len(), 0);
        }
        for (a, b) in self.counts.iter_mut().zip(o.counts.iter()) {
            *a += b;
        }
    }
}

/// What a run of a task executed, set by the task itself
/// ([`crate::task::TaskCtx::set_label`]): the competition runner takes the
/// median per `task` and the mean per `category` (TS-30 Statistics,
/// luceneutil `benchUtil.py:759` `agg`). A query task of a task file sets
/// its entry's category and an identity of the query and its parameters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Label {
    /// The category (a task-file `Category:`).
    pub category: String,
    /// The task inside the category: the same text for the same query and
    /// parameters.
    pub task: String,
}

/// The statistics of one task run, or of aggregated runs.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskStats {
    /// The task's report name.
    pub name: String,
    /// Its depth in the tree.
    pub depth: usize,
    /// Its file line (0 for a programmatic tree).
    pub line: usize,
    /// The thread path that ran it (`0` is the main thread).
    pub thread: String,
    /// The operating-system thread id that ran it (`gettid`), to attribute
    /// profile samples (rmp #193).
    pub tid: i32,
    /// Its run number, in start order.
    pub run_num: u64,
    /// Its round; `None` for an aggregate over rounds (Lucene `-1`).
    pub round: Option<usize>,
    /// Start, ns since the run started.
    pub start_ns: u64,
    /// Start and end on `CLOCK_MONOTONIC`, ns: the task marks a profile is
    /// attributed with (rmp #193).
    pub mono_start_ns: u64,
    /// End on `CLOCK_MONOTONIC`, ns.
    pub mono_end_ns: u64,
    /// Elapsed time, ns (summed over aggregated runs, as Lucene sums).
    pub elapsed_ns: u64,
    /// Tasks that started while it ran (Lucene `numParallelTasks`).
    pub parallel_tasks: u64,
    /// Records.
    pub records: u64,
    /// Runs aggregated.
    pub num_runs: u64,
    /// Per-run elapsed time, ns.
    pub elapsed: Welford,
    /// Records per time slot, for a serial sequence without child
    /// statistics.
    pub counts_by_time: Option<CountsByTime>,
    /// Resources.
    pub resources: Resources,
    /// Whether other work ran in the process during the run, so that its
    /// process-wide figures are shared (DECISION 1571 on rmp #113).
    pub shared: bool,
    /// Whether a run was shorter than the batching threshold of the
    /// calibration.
    pub needs_batching: bool,
    /// How it ended (for an aggregate: `Ok`; failures are counted in
    /// `failed`).
    pub outcome: Outcome,
    /// Failed, refused or timed-out runs aggregated into this row.
    pub failed: u64,
    /// What the run executed, when the task set it (for an aggregate: the
    /// common label, `None` when the runs differ).
    pub label: Option<Label>,
}

impl TaskStats {
    /// Adds `o` (Lucene `TaskStats.add`): runs, elapsed time, records and
    /// resources add up; the round becomes `None` if it differs; counts by
    /// time add slot by slot.
    pub fn add(&mut self, o: &TaskStats) {
        self.num_runs += o.num_runs;
        self.elapsed_ns += o.elapsed_ns;
        self.records += o.records;
        self.elapsed.merge(&o.elapsed);
        if self.round != o.round {
            self.round = None;
        }
        match (&mut self.counts_by_time, &o.counts_by_time) {
            (Some(a), Some(b)) => a.add(b),
            (None, Some(b)) => self.counts_by_time = Some(b.clone()),
            _ => {}
        }
        self.resources.add(&o.resources);
        self.shared |= o.shared;
        self.needs_batching |= o.needs_batching;
        self.failed += o.failed;
        if self.label != o.label {
            self.label = None;
        }
    }
}

/// The two latency histograms of a named task (DECISION 1571 on rmp #113;
/// rmp #116 DECISION): service time from the actual start, and, for a
/// child of a rate-paced sequence, response time from the scheduled start.
#[derive(Debug, Clone)]
pub struct Latency {
    /// Service time, ns.
    pub service: Histogram<u64>,
    /// Response time from the scheduled start, ns; empty when unpaced.
    pub response: Histogram<u64>,
}

impl Latency {
    fn new() -> Latency {
        let h = || Histogram::new(3).expect("3 significant digits are valid");
        Latency {
            service: h(),
            response: h(),
        }
    }
}

/// A run in progress, between [`Points::mark_start`] and
/// [`Points::mark_end`].
#[derive(Debug, Clone, Copy)]
pub struct Pending {
    /// Its run number.
    pub run_num: u64,
    epoch: u64,
}

/// The statistics of a run (Lucene `Points`). Each ended run's record goes
/// to the spool ([`crate::spool`]): the heap keeps the run numbering, the
/// latency histograms (one pair per task name) and 16 bytes of index per
/// run.
#[derive(Debug, Default)]
pub struct Points {
    spool: crate::spool::Spool,
    next_run: u64,
    epoch: u64,
    latency: BTreeMap<String, Latency>,
    latency_archive: BTreeMap<String, Latency>,
}

impl Points {
    /// Points whose spool file is created in `dir` (the run's results
    /// directory), else in the system temporary directory.
    #[must_use]
    pub fn with_spool_dir(dir: Option<std::path::PathBuf>) -> Points {
        Points {
            spool: crate::spool::Spool::in_dir(dir),
            ..Points::default()
        }
    }

    /// Numbers a starting run (`markTaskStart`).
    pub fn mark_start(&mut self) -> Pending {
        let run_num = self.next_run;
        self.next_run += 1;
        Pending {
            run_num,
            epoch: self.epoch,
        }
    }

    /// Records an ended run (`markTaskEnd`) without extras
    /// ([`Points::mark_end_with`]).
    pub fn mark_end(&mut self, p: Pending, stats: TaskStats, scheduled_ns: Option<u64>) {
        self.mark_end_with(p, stats, scheduled_ns, None);
    }

    /// Records an ended run (`markTaskEnd`): `parallel_tasks` is the number
    /// of runs started since it started, and the latency histograms of its
    /// name get its service time and, when `scheduled_ns` is given, its
    /// response time; its record, with `extras`, goes to the spool. A run
    /// that started before the last `ClearStats` is kept only for the
    /// results file ([`Points::archive_records`]), as Lucene drops it from
    /// its points.
    pub fn mark_end_with(
        &mut self,
        p: Pending,
        mut stats: TaskStats,
        scheduled_ns: Option<u64>,
        extras: Option<crate::ext::RunExtras>,
    ) {
        stats.run_num = p.run_num;
        stats.parallel_tasks = self.next_run - 1 - p.run_num;
        if stats.outcome == Outcome::Ok {
            let response = scheduled_ns.map(|s| stats.mono_end_ns.saturating_sub(s).max(1));
            let maps: &mut [&mut BTreeMap<String, Latency>] = if p.epoch == self.epoch {
                &mut [&mut self.latency, &mut self.latency_archive]
            } else {
                &mut [&mut self.latency_archive]
            };
            for m in maps.iter_mut() {
                let l = match m.get_mut(&stats.name) {
                    Some(l) => l,
                    None => m.entry(stats.name.clone()).or_insert_with(Latency::new),
                };
                let _ = l.service.record(stats.elapsed_ns.max(1));
                if let Some(r) = response {
                    let _ = l.response.record(r);
                }
            }
        }
        self.spool.push(p.run_num, p.epoch, &stats, extras.as_ref());
    }

    /// The records of the runs since the last `ClearStats`, in start order,
    /// read one at a time ([`crate::spool::Records`]).
    pub fn records(&mut self) -> crate::spool::Records {
        self.spool.records(Some(self.epoch), self.epoch)
    }

    /// The records of every ended run of the process, in start order.
    pub fn archive_records(&mut self) -> crate::spool::Records {
        self.spool.records(None, self.epoch)
    }

    /// The runs since the last `ClearStats`, in start order, all in memory:
    /// for tests and small runs. The framework's own readers stream
    /// [`Points::records`].
    ///
    /// # Panics
    ///
    /// When the spool cannot be read (a failed write or read of the spool
    /// file).
    #[must_use]
    pub fn task_stats(&mut self) -> Vec<TaskStats> {
        let mut r = self.records();
        let v = r.by_ref().map(|x| x.stats).collect();
        if let Err(e) = r.finish() {
            panic!("the run's statistics cannot be read: {e}");
        }
        v
    }

    /// Every ended run of the process, in start order, all in memory: for
    /// tests and small runs ([`Points::archive_records`]).
    ///
    /// # Panics
    ///
    /// As [`Points::task_stats`].
    #[must_use]
    pub fn archive(&mut self) -> Vec<TaskStats> {
        let mut r = self.archive_records();
        let v = r.by_ref().map(|x| x.stats).collect();
        if let Err(e) = r.finish() {
            panic!("the run's statistics cannot be read: {e}");
        }
        v
    }

    /// The latency histograms since the last `ClearStats`.
    #[must_use]
    pub fn latency(&self) -> &BTreeMap<String, Latency> {
        &self.latency
    }

    /// Every latency histogram of the process, for the results file.
    #[must_use]
    pub fn latency_archive(&self) -> &BTreeMap<String, Latency> {
        &self.latency_archive
    }

    /// `ClearStats`: drops the runs and histograms (the archive stays).
    pub fn clear(&mut self) {
        self.latency.clear();
        self.epoch += 1;
    }
}
