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

use crate::probes::metrics::HistDelta;
use crate::probes::{Measure, Resources};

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
    /// time add slot by slot. When either side holds a shared run (rmp
    /// #271), the process-wide resources are not summed: they become
    /// unavailable with [`crate::probes::SHARED_OVERLAP`], and only the
    /// per-thread framework figures and the work directory's space add;
    /// the level readings of such an aggregate are summed by [`Levels`]
    /// (rmp #280).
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
        // rmp #271: concurrent runs' process-wide deltas overlap (each
        // window counts the other runs' work), so their sum is no
        // quantity of any run: an aggregate with a shared run keeps
        // none of them, with the reason (`Resources::overlap`).
        if self.shared || o.shared {
            self.resources.add_overlapping(&o.resources);
        } else {
            self.resources.add(&o.resources);
        }
        self.shared |= o.shared;
        self.needs_batching |= o.needs_batching;
        self.failed += o.failed;
        if self.label != o.label {
            self.label = None;
        }
    }
}

/// The level readings of runs (rmp #280): the process's live heap at each
/// run's start, and its resident set at each run's end and start. A level
/// is a reading, not a change over the run, so concurrent runs do not
/// double it: the readings are summed over the runs, to be averaged per
/// run, also over shared runs, whose process-wide deltas
/// [`TaskStats::add`] drops. A reading unavailable in any run is
/// unavailable in the sum, with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Levels {
    /// Live heap bytes at the start, summed over the runs.
    pub heap_start: Measure<u64>,
    /// `VmRSS` at the end, KiB, summed over the runs.
    pub rss: Measure<u64>,
    /// `VmRSS` at the start, KiB, summed over the runs.
    pub rss_start: Measure<u64>,
    /// Runs summed.
    pub runs: u64,
}

impl Levels {
    /// The readings of `s`: one run's, or those an aggregate of runs that
    /// shared no window summed (an aggregate with a shared run has none:
    /// its levels are summed from its runs' with [`Levels::add`]).
    #[must_use]
    pub fn of(s: &TaskStats) -> Levels {
        let r = &s.resources;
        let alloc = r.alloc.as_ref().map_err(Clone::clone);
        let mem = r.memory.as_ref().map_err(Clone::clone);
        Levels {
            heap_start: alloc.map(|a| a.start_bytes),
            rss: mem.clone().map(|m| m.rss_kib),
            rss_start: mem.map(|m| m.start_rss_kib),
            runs: s.num_runs,
        }
    }

    /// Adds the readings of `o`.
    pub fn add(&mut self, o: &Levels) {
        fn sum(a: &mut Measure<u64>, b: &Measure<u64>) {
            match (a.as_mut(), b) {
                (Ok(x), Ok(y)) => *x += y,
                (Ok(_), Err(e)) => *a = Err(e.clone()),
                (Err(_), _) => {}
            }
        }
        sum(&mut self.heap_start, &o.heap_start);
        sum(&mut self.rss, &o.rss);
        sum(&mut self.rss_start, &o.rss_start);
        self.runs += o.runs;
    }

    /// The mean of a summed reading per run.
    ///
    /// # Errors
    ///
    /// The reading's reason when it is unavailable.
    pub fn mean(&self, sum: &Measure<u64>) -> Measure<u64> {
        sum.clone().map(|t| t / self.runs.max(1))
    }
}

/// Samples a distribution keeps raw before folding them into its buckets
/// (rmp #262): a name with few runs never builds buckets.
const LATENCY_FOLD: usize = 256;

/// One latency distribution (rmp #262): the exact count, minimum and
/// maximum, and the samples, raw until [`LATENCY_FOLD`] of them wait, then
/// folded into HdrHistogram buckets at 3 significant digits
/// ([`HistDelta`]). Its percentiles are those of
/// `hdrhistogram::Histogram::new(3)` holding the same samples
/// (`HistDelta::value_at_quantile`); its maximum is the exact largest
/// sample, not the bucket's highest equivalent value (rmp #259 FINDING
/// FD10).
#[derive(Debug, Clone, Default)]
pub struct Distribution {
    raw: Vec<u64>,
    folded: HistDelta,
    min: u64,
    max: u64,
}

impl Distribution {
    /// Records one sample.
    pub fn record(&mut self, v: u64) {
        if self.is_empty() {
            self.min = v;
            self.max = v;
        } else {
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
        self.raw.push(v);
        if self.raw.len() >= LATENCY_FOLD {
            self.folded.merge(&HistDelta::of_values(&mut self.raw));
            self.raw.clear();
        }
    }

    /// Adds every sample of `o`.
    pub fn merge(&mut self, o: &Distribution) {
        if o.is_empty() {
            return;
        }
        if self.is_empty() {
            self.clone_from(o);
            return;
        }
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
        self.folded.merge(&o.folded);
        for &v in &o.raw {
            self.raw.push(v);
        }
        if self.raw.len() >= LATENCY_FOLD {
            self.folded.merge(&HistDelta::of_values(&mut self.raw));
            self.raw.clear();
        }
    }

    /// Samples.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.folded.count + self.raw.len() as u64
    }

    /// Whether it has no sample.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The exact smallest sample; 0 when empty.
    #[must_use]
    pub fn min(&self) -> u64 {
        self.min
    }

    /// The exact largest sample; 0 when empty.
    #[must_use]
    pub fn max(&self) -> u64 {
        self.max
    }

    /// Every sample in buckets (the raw ones folded into a copy).
    #[must_use]
    pub fn buckets(&self) -> std::borrow::Cow<'_, HistDelta> {
        if self.raw.is_empty() {
            std::borrow::Cow::Borrowed(&self.folded)
        } else {
            let mut d = self.folded.clone();
            d.merge(&HistDelta::of_values(&mut self.raw.clone()));
            std::borrow::Cow::Owned(d)
        }
    }

    /// The value at `quantile`, as `Histogram::value_at_quantile` of an
    /// HdrHistogram at 3 significant digits holding the same samples.
    #[must_use]
    pub fn value_at_quantile(&self, quantile: f64) -> u64 {
        self.buckets().value_at_quantile(quantile)
    }

    /// The value at `quantile` as printed (rmp #292): one sample's exact
    /// value, else [`Distribution::value_at_quantile`] within the exact
    /// minimum and maximum. A bucket's highest equivalent value can exceed
    /// every sample in it, and a percentile above the largest sample
    /// printed beside it is false; the exact bounds are known, so the
    /// value is clamped to them, never estimated. 0 when empty.
    #[must_use]
    pub fn percentile(&self, quantile: f64) -> u64 {
        if self.is_empty() {
            return 0;
        }
        self.value_at_quantile(quantile).clamp(self.min, self.max)
    }
}

/// The latency distributions of a named task (DECISION 1571 on rmp #113;
/// rmp #116 DECISION, #262): service time from the actual start, and, for
/// a child of a rate-paced sequence, response time from the scheduled
/// start (empty, and holding no memory, when unpaced).
#[derive(Debug, Clone, Default)]
pub struct Latency {
    /// Service time, ns.
    pub service: Distribution,
    /// Response time from the scheduled start, ns; empty when unpaced.
    pub response: Distribution,
}

impl Latency {
    /// Adds every sample of `o`.
    pub fn merge(&mut self, o: &Latency) {
        self.service.merge(&o.service);
        self.response.merge(&o.response);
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
/// latency distributions (per task name, one per `ClearStats` epoch in
/// which the name ran; rmp #262) and 16 bytes of index per run.
#[derive(Debug, Default)]
pub struct Points {
    spool: crate::spool::Spool,
    next_run: u64,
    epoch: u64,
    /// Per task name, its distributions by the epoch its runs started in:
    /// the current epoch's are [`Points::latency`], all of them merged
    /// [`Points::latency_archive`] (rmp #262: one map, each sample kept
    /// once).
    latency: BTreeMap<String, Vec<(u64, Latency)>>,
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
            let epochs = match self.latency.get_mut(&stats.name) {
                Some(e) => e,
                None => self.latency.entry(stats.name.clone()).or_default(),
            };
            let l = match epochs.iter().position(|(e, _)| *e == p.epoch) {
                Some(i) => &mut epochs[i].1,
                None => {
                    epochs.push((p.epoch, Latency::default()));
                    &mut epochs.last_mut().expect("just pushed").1
                }
            };
            l.service.record(stats.elapsed_ns.max(1));
            if let Some(r) = response {
                l.response.record(r);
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

    /// The latency distributions of `name` since the last `ClearStats`.
    #[must_use]
    pub fn latency(&self, name: &str) -> Option<&Latency> {
        self.latency
            .get(name)?
            .iter()
            .find(|(e, _)| *e == self.epoch)
            .map(|(_, l)| l)
    }

    /// Every latency distribution of the process, epochs merged, for the
    /// results file.
    #[must_use]
    pub fn latency_archive(&self) -> BTreeMap<String, Latency> {
        self.latency
            .iter()
            .map(|(k, v)| {
                let mut l = Latency::default();
                for (_, x) in v {
                    l.merge(x);
                }
                (k.clone(), l)
            })
            .collect()
    }

    /// `ClearStats`: drops the runs and distributions from the current
    /// figures (the archive keeps them).
    pub fn clear(&mut self) {
        self.epoch += 1;
    }
}
