//! The run records of a benchmark run, kept in a file instead of the heap
//! (rmp #124 FINDING, long-run step 2): every ended run's statistics and
//! extras ([`RunRecord`]) are encoded into an unlinked spool file when the
//! run ends, and read back, one record at a time, by the reports, the
//! end-of-run sections and the results file ([`Records`]).
//!
//! **Why.** Lucene keeps every run's `TaskStats` in memory
//! (`Points.java:55`, `taskStats`); lpg-bench did the same with a larger
//! record (every lpg metric delta by name, and a second copy for the
//! results file), and its memory grew by about 11.8 KB per task run:
//! 3.67 GB for the 312 350 runs of `ldbc-snb/interactive-mix.alg`, and the
//! SF1 run came within 5 % of its 8 GiB cap. A heaptrack profile of 20 000
//! repetitions of a one-task sequence attributed the retained heap to
//! `Points::mark_end` (the two vectors of `TaskStats`), the metric maps of
//! each `TaskStats` and their clones, and the extras map of `RunExt`. With
//! the spool, the heap keeps 16 bytes per run (the index) and nothing
//! else per run.
//!
//! **Where.** The file is created in the run's results directory
//! (`RunOptions::spool_dir`), else in the system temporary directory, and
//! unlinked at once: the operating system frees it when the run ends,
//! also after a crash. A results directory on persistent storage keeps the
//! records out of RAM (a tmpfs file is memory charged to the process's
//! cgroup).
//!
//! **Format.** Each record is `[u64 epoch][payload]`, the payload a fixed
//! field order of little-endian integers, floats as their bits (so a
//! record reads back exactly) and length-prefixed strings; the index holds
//! each run's offset and length by run number, so records read back in
//! start order. The encoder destructures every struct, so a new field
//! fails to compile until it is encoded.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ext::{Extras, Residency, RunExtras};
use crate::probes::alloc::AllocDelta;
use crate::probes::hw::{HwDelta, HwValue};
use crate::probes::metrics::{HistDelta, MetricDelta};
use crate::probes::offcpu::OffCpu;
use crate::probes::procfs::{Io, Memory};
use crate::probes::rusage::Rusage;
use crate::probes::storage::{KindCounts, StorageCounts};
use crate::probes::{FrameworkWork, Measure, Resources};
use crate::stats::{CountsByTime, Label, Outcome, TaskStats, Welford};

/// Bytes buffered before a write to the spool file.
const FLUSH_BYTES: usize = 1 << 20;

/// Bytes read from the spool file at once (rmp #335): the records of a
/// run lie in end order, near their start order, so one read serves the
/// next records too. Before, each record was one `pread`: 1.4 % of the
/// process's CPU per pass over the 95 287 records of a no-op suite (rmp
/// #330 FINDING 2918, flame graph).
const READ_AHEAD_BYTES: u64 = 256 << 10;

/// One ended run: its statistics and what it left besides them.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    /// Its statistics.
    pub stats: TaskStats,
    /// Its extras and residency (`crate::ext`), when it left any.
    pub extras: Option<RunExtras>,
    /// Whether it started after the last `ClearStats`.
    pub current: bool,
}

/// The spool file and its index.
#[derive(Debug, Default)]
pub(crate) struct Spool {
    dir: Option<PathBuf>,
    file: Option<Arc<File>>,
    /// Bytes written to the file.
    written: u64,
    /// Encoded records not written yet; they follow `written`.
    buf: Vec<u8>,
    /// Offset and length of each run's record by run number; length 0 for
    /// a run that ended without a record.
    index: Vec<(u64, u32)>,
    /// The first write error; every later read reports it.
    error: Option<String>,
}

impl Spool {
    /// A spool whose file will be created in `dir` (else the system
    /// temporary directory) at the first record.
    pub(crate) fn in_dir(dir: Option<PathBuf>) -> Spool {
        Spool {
            dir,
            ..Spool::default()
        }
    }

    fn open(&mut self) -> Result<Arc<File>, String> {
        if let Some(f) = &self.file {
            return Ok(Arc::clone(f));
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = self.dir.clone().unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let path = dir.join(format!(
            ".lpg-bench-runs-{}-{}.spool",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("create the run spool {}: {e}", path.display()))?;
        // Unlinked at once: the file lives as long as the handle.
        if let Err(e) = std::fs::remove_file(&path) {
            eprintln!(
                "lpg-bench: could not unlink the run spool {}: {e}",
                path.display()
            );
        }
        let f = Arc::new(f);
        self.file = Some(Arc::clone(&f));
        Ok(f)
    }

    fn flush(&mut self) {
        if self.buf.is_empty() || self.error.is_some() {
            return;
        }
        let r = self.open().and_then(|f| {
            f.write_all_at(&self.buf, self.written)
                .map_err(|e| e.to_string())
        });
        match r {
            Ok(()) => {
                self.written += self.buf.len() as u64;
                self.buf.clear();
            }
            Err(e) => self.error = Some(format!("write the run spool: {e}")),
        }
    }

    /// Appends the record of run `run_num` started in `epoch`.
    pub(crate) fn push(
        &mut self,
        run_num: u64,
        epoch: u64,
        stats: &TaskStats,
        extras: Option<&RunExtras>,
    ) {
        if self.error.is_some() {
            return;
        }
        let start = self.buf.len();
        let mut w = W(std::mem::take(&mut self.buf));
        w.u64(epoch);
        enc_stats(&mut w, stats);
        w.opt(extras, enc_run_extras);
        self.buf = w.0;
        let len = self.buf.len() - start;
        let Ok(len32) = u32::try_from(len) else {
            self.error = Some(format!("run {run_num}: a record of {len} bytes"));
            return;
        };
        let offset = self.written + start as u64;
        let i = usize::try_from(run_num).unwrap_or(usize::MAX);
        if i >= self.index.len() {
            self.index.resize(i.saturating_add(1), (0, 0));
        }
        self.index[i] = (offset, len32);
        if self.buf.len() >= FLUSH_BYTES {
            self.flush();
        }
    }

    /// The records in start order: those of `epoch` only, or every one.
    pub(crate) fn records(&mut self, epoch: Option<u64>, current: u64) -> Records {
        self.flush();
        let entries: Vec<(u64, u32)> = self.index.iter().copied().filter(|e| e.1 > 0).collect();
        Records {
            file: if entries.is_empty() {
                None
            } else {
                self.file.clone()
            },
            entries,
            next: 0,
            only: epoch,
            current,
            buf: Vec::new(),
            buf_at: 0,
            end: self.written,
            error: self.error.clone(),
        }
    }
}

/// The records of a run in start order, read one at a time from the
/// spool. An error ends the iteration; [`Records::finish`] returns it, so
/// that no figure is reported from an incomplete set (Reporting honesty,
/// rule 2).
pub struct Records {
    file: Option<Arc<File>>,
    entries: Vec<(u64, u32)>,
    next: usize,
    only: Option<u64>,
    current: u64,
    /// The bytes of the file from `buf_at` (rmp #335, [`READ_AHEAD_BYTES`]).
    buf: Vec<u8>,
    buf_at: u64,
    /// The file's length when the reading started.
    end: u64,
    error: Option<String>,
}

impl Records {
    /// Ends the reading: the error that ended it early, if any.
    ///
    /// # Errors
    ///
    /// A spool that could not be written or read.
    pub fn finish(self) -> Result<(), String> {
        match self.error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn read(&mut self, offset: u64, len: u32) -> Result<Option<RunRecord>, String> {
        let len64 = u64::from(len);
        let inside = offset >= self.buf_at && offset + len64 <= self.buf_at + self.buf.len() as u64;
        if !inside {
            let file = self.file.as_ref().ok_or("the run spool has no file")?;
            let n = READ_AHEAD_BYTES
                .min(self.end.saturating_sub(offset))
                .max(len64);
            self.buf
                .resize(usize::try_from(n).map_err(|e| e.to_string())?, 0);
            self.buf_at = offset;
            if let Err(e) = file.read_exact_at(&mut self.buf, offset) {
                self.buf.clear();
                return Err(format!("read the run spool at {offset}: {e}"));
            }
        }
        // Inside `buf` by the check or the read above.
        #[allow(clippy::cast_possible_truncation)]
        let from = (offset - self.buf_at) as usize;
        let mut r = R {
            b: &self.buf[from..from + len as usize],
            p: 0,
        };
        let epoch = r.u64()?;
        if self.only.is_some_and(|e| e != epoch) {
            return Ok(None);
        }
        let stats = dec_stats(&mut r)?;
        let extras = r.opt(dec_run_extras)?;
        if r.p != r.b.len() {
            return Err(format!(
                "a run record at {offset} has {} bytes left",
                r.b.len() - r.p
            ));
        }
        Ok(Some(RunRecord {
            stats,
            extras,
            current: epoch == self.current,
        }))
    }
}

impl Iterator for Records {
    type Item = RunRecord;

    fn next(&mut self) -> Option<RunRecord> {
        if self.error.is_some() {
            return None;
        }
        while let Some(&(offset, len)) = self.entries.get(self.next) {
            self.next += 1;
            match self.read(offset, len) {
                Ok(Some(r)) => return Some(r),
                Ok(None) => {}
                Err(e) => {
                    self.error = Some(e);
                    return None;
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------
// The codec.

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn str(&mut self, v: &str) {
        self.usize(v.len());
        self.0.extend_from_slice(v.as_bytes());
    }
    fn opt<T: ?Sized>(&mut self, v: Option<&T>, f: impl FnOnce(&mut W, &T)) {
        match v {
            None => self.u8(0),
            Some(x) => {
                self.u8(1);
                f(self, x);
            }
        }
    }
    fn measure<T>(&mut self, m: &Measure<T>, f: impl FnOnce(&mut W, &T)) {
        match m {
            Ok(x) => {
                self.u8(0);
                f(self, x);
            }
            Err(e) => {
                self.u8(1);
                self.str(e);
            }
        }
    }
}

struct R<'a> {
    b: &'a [u8],
    p: usize,
}

impl R<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len());
        let end =
            end.ok_or_else(|| format!("a run record ends at byte {} of {}", self.p, self.b.len()))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        let mut a = [0u8; 4];
        a.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(a))
    }
    fn arr8(&mut self) -> Result<[u8; 8], String> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(a)
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.arr8()?))
    }
    fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.arr8()?))
    }
    fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn usize(&mut self) -> Result<usize, String> {
        usize::try_from(self.u64()?).map_err(|e| e.to_string())
    }
    fn bool(&mut self) -> Result<bool, String> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(format!("a run record has the boolean {b}")),
        }
    }
    fn str(&mut self) -> Result<String, String> {
        let n = self.usize()?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|e| e.to_string())
    }
    fn opt<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => f(self).map(Some),
            b => Err(format!("a run record has the option tag {b}")),
        }
    }
    fn measure<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<Measure<T>, String> {
        match self.u8()? {
            0 => f(self).map(Ok),
            1 => Ok(Err(self.str()?)),
            b => Err(format!("a run record has the measure tag {b}")),
        }
    }
}

fn enc_stats(w: &mut W, s: &TaskStats) {
    let TaskStats {
        name,
        depth,
        line,
        thread,
        tid,
        run_num,
        round,
        start_ns,
        mono_start_ns,
        mono_end_ns,
        elapsed_ns,
        parallel_tasks,
        records,
        num_runs,
        elapsed,
        counts_by_time,
        resources,
        shared,
        needs_batching,
        outcome,
        failed,
        label,
    } = s;
    w.str(name);
    w.usize(*depth);
    w.usize(*line);
    w.str(thread);
    w.i64(i64::from(*tid));
    w.u64(*run_num);
    w.opt(round.as_ref(), |w, r| w.usize(*r));
    for v in [
        *start_ns,
        *mono_start_ns,
        *mono_end_ns,
        *elapsed_ns,
        *parallel_tasks,
        *records,
        *num_runs,
    ] {
        w.u64(v);
    }
    let Welford { n, mean, m2 } = elapsed;
    w.u64(*n);
    w.f64(*mean);
    w.f64(*m2);
    w.opt(counts_by_time.as_ref(), |w, c| {
        let CountsByTime { step_ms, counts } = c;
        w.u64(*step_ms);
        w.usize(counts.len());
        for v in counts {
            w.u64(*v);
        }
    });
    enc_resources(w, resources);
    w.bool(*shared);
    w.bool(*needs_batching);
    match outcome {
        Outcome::Ok => w.u8(0),
        Outcome::Failed(m) => {
            w.u8(1);
            w.str(m);
        }
        Outcome::Refused(m) => {
            w.u8(2);
            w.str(m);
        }
        Outcome::TimedOut(m) => {
            w.u8(3);
            w.str(m);
        }
    }
    w.u64(*failed);
    w.opt(label.as_ref(), |w, l| {
        let Label { category, task } = l;
        w.str(category);
        w.str(task);
    });
}

fn dec_stats(r: &mut R<'_>) -> Result<TaskStats, String> {
    let name = r.str()?;
    let depth = r.usize()?;
    let line = r.usize()?;
    let thread = r.str()?;
    let tid = i32::try_from(r.i64()?).map_err(|e| e.to_string())?;
    let run_num = r.u64()?;
    let round = r.opt(R::usize)?;
    let mut v = [0u64; 7];
    for x in &mut v {
        *x = r.u64()?;
    }
    let [
        start_ns,
        mono_start_ns,
        mono_end_ns,
        elapsed_ns,
        parallel_tasks,
        records,
        num_runs,
    ] = v;
    let elapsed = Welford {
        n: r.u64()?,
        mean: r.f64()?,
        m2: r.f64()?,
    };
    let counts_by_time = r.opt(|r| {
        let step_ms = r.u64()?;
        let n = r.usize()?;
        let counts = (0..n).map(|_| r.u64()).collect::<Result<Vec<_>, _>>()?;
        Ok(CountsByTime { step_ms, counts })
    })?;
    let resources = dec_resources(r)?;
    let shared = r.bool()?;
    let needs_batching = r.bool()?;
    let outcome = match r.u8()? {
        0 => Outcome::Ok,
        1 => Outcome::Failed(r.str()?),
        2 => Outcome::Refused(r.str()?),
        3 => Outcome::TimedOut(r.str()?),
        b => return Err(format!("a run record has the outcome tag {b}")),
    };
    let failed = r.u64()?;
    let label = r.opt(|r| {
        Ok(Label {
            category: r.str()?,
            task: r.str()?,
        })
    })?;
    Ok(TaskStats {
        name,
        depth,
        line,
        thread,
        tid,
        run_num,
        round,
        start_ns,
        mono_start_ns,
        mono_end_ns,
        elapsed_ns,
        parallel_tasks,
        records,
        num_runs,
        elapsed,
        counts_by_time,
        resources,
        shared,
        needs_batching,
        outcome,
        failed,
        label,
    })
}

fn enc_resources(w: &mut W, x: &Resources) {
    let Resources {
        cpu,
        alloc,
        memory,
        io,
        storage,
        space,
        metrics,
        hw,
        threads,
        spawns,
        framework,
        off_cpu,
        overlap,
    } = x;
    w.measure(cpu, enc_rusage);
    w.measure(alloc, |w, a| {
        let AllocDelta {
            count,
            bytes,
            framework_count,
            framework_bytes,
            freed_bytes,
            start_bytes,
            peak_bytes,
            peak_available,
            live_blocks,
            peak_stripes,
            peak_unresolved_runs,
            start_up_count,
            start_up_bytes,
            start_up_unresolved_runs,
        } = a;
        for v in [
            *count,
            *bytes,
            *framework_count,
            *framework_bytes,
            *freed_bytes,
            *start_bytes,
            *peak_bytes,
            *peak_stripes,
            *peak_unresolved_runs,
            *start_up_count,
            *start_up_bytes,
        ] {
            w.u64(v);
        }
        w.u32(*start_up_unresolved_runs);
        w.bool(*peak_available);
        w.i64(*live_blocks);
    });
    w.measure(memory, |w, m| {
        let Memory {
            rss_kib,
            hwm_kib,
            start_rss_kib,
            threads,
            start_threads,
        } = m;
        w.u64(*rss_kib);
        w.u64(*hwm_kib);
        w.u64(*start_rss_kib);
        w.u64(*threads);
        w.u64(*start_threads);
    });
    w.measure(io, |w, i| {
        let Io {
            rchar,
            wchar,
            syscr,
            syscw,
            read_bytes,
            write_bytes,
            probe_reads,
            probe_rchar,
        } = i;
        for v in [
            *rchar,
            *wchar,
            *syscr,
            *syscw,
            *read_bytes,
            *write_bytes,
            *probe_reads,
            *probe_rchar,
        ] {
            w.u64(v);
        }
    });
    w.measure(storage, |w, s| {
        let StorageCounts { kinds, sync_dir } = s;
        for k in kinds {
            let KindCounts {
                reads,
                read_bytes,
                writes,
                write_bytes,
                syncs,
            } = k;
            for v in [*reads, *read_bytes, *writes, *write_bytes, *syncs] {
                w.u64(v);
            }
        }
        w.u64(*sync_dir);
    });
    w.measure(space, |w, v| w.u64(*v));
    w.usize(metrics.len());
    for (k, m) in metrics {
        w.str(k);
        match m {
            MetricDelta::Counter(v) => {
                w.u8(0);
                w.u64(*v);
            }
            MetricDelta::Gauge(v) => {
                w.u8(1);
                w.u64(*v);
            }
            MetricDelta::Histogram(h) => {
                let HistDelta {
                    count,
                    sum,
                    buckets,
                    lo,
                    hi,
                } = h;
                w.u8(2);
                w.u64(*count);
                w.u64(*sum);
                w.u64(*lo);
                w.u64(*hi);
                w.usize(buckets.len());
                for (v, n) in buckets {
                    w.u64(*v);
                    w.u64(*n);
                }
            }
        }
    }
    w.measure(hw, |w, h| {
        let HwDelta { values } = h;
        for v in values {
            let HwValue {
                count,
                enabled_ns,
                running_ns,
            } = v;
            w.u64(*count);
            w.u64(*enabled_ns);
            w.u64(*running_ns);
        }
    });
    w.usize(threads.len());
    for (n, u, s) in threads {
        w.str(n);
        w.u64(*u);
        w.u64(*s);
    }
    w.measure(spawns, |w, v| w.u64(*v));
    w.measure(framework, |w, f| {
        let FrameworkWork {
            sections,
            runs,
            elapsed_ns,
            cpu_ns,
            concurrent_sections,
            clock_edges,
            clock_edge_ns,
            waits_ns,
            thread_exits,
            thread_exits_bounded,
            thread_exit_bound_ns,
            exit_tail_ns,
            window_thread_ns,
        } = f;
        w.u64(*sections);
        w.u64(*runs);
        w.u64(*elapsed_ns);
        w.u64(*cpu_ns);
        w.u64(*concurrent_sections);
        w.u64(*clock_edges);
        w.u64(*clock_edge_ns);
        w.u64(*waits_ns);
        w.u64(*thread_exits);
        w.u64(*thread_exits_bounded);
        w.u64(*thread_exit_bound_ns);
        w.u64(*exit_tail_ns);
        w.u64(*window_thread_ns);
    });
    w.measure(off_cpu, |w, o| {
        let OffCpu {
            own_ns,
            others_ns,
            others,
            born,
            ended_ns,
            ended,
            span_ns,
            unseen,
            unseen_ns,
            edge_ns,
        } = o;
        w.u64(*own_ns);
        w.u64(*others_ns);
        w.u64(*others);
        w.u64(*born);
        w.u64(*ended_ns);
        w.u64(*ended);
        w.u64(*span_ns);
        w.u64(*unseen);
        w.u64(*unseen_ns);
        w.u64(*edge_ns);
    });
    w.bool(*overlap);
}

fn enc_rusage(w: &mut W, c: &Rusage) {
    let Rusage {
        user_us,
        sys_us,
        minflt,
        majflt,
        nvcsw,
        nivcsw,
    } = c;
    for v in [*user_us, *sys_us, *minflt, *majflt, *nvcsw, *nivcsw] {
        w.i64(v);
    }
}

fn dec_rusage(r: &mut R<'_>) -> Result<Rusage, String> {
    Ok(Rusage {
        user_us: r.i64()?,
        sys_us: r.i64()?,
        minflt: r.i64()?,
        majflt: r.i64()?,
        nvcsw: r.i64()?,
        nivcsw: r.i64()?,
    })
}

fn dec_resources(r: &mut R<'_>) -> Result<Resources, String> {
    let cpu = r.measure(dec_rusage)?;
    let alloc = r.measure(|r| {
        Ok(AllocDelta {
            count: r.u64()?,
            bytes: r.u64()?,
            framework_count: r.u64()?,
            framework_bytes: r.u64()?,
            freed_bytes: r.u64()?,
            start_bytes: r.u64()?,
            peak_bytes: r.u64()?,
            peak_stripes: r.u64()?,
            peak_unresolved_runs: r.u64()?,
            start_up_count: r.u64()?,
            start_up_bytes: r.u64()?,
            start_up_unresolved_runs: r.u32()?,
            peak_available: r.bool()?,
            live_blocks: r.i64()?,
        })
    })?;
    let memory = r.measure(|r| {
        Ok(Memory {
            rss_kib: r.u64()?,
            hwm_kib: r.u64()?,
            start_rss_kib: r.u64()?,
            threads: r.u64()?,
            start_threads: r.u64()?,
        })
    })?;
    let io = r.measure(|r| {
        Ok(Io {
            rchar: r.u64()?,
            wchar: r.u64()?,
            syscr: r.u64()?,
            syscw: r.u64()?,
            read_bytes: r.u64()?,
            write_bytes: r.u64()?,
            probe_reads: r.u64()?,
            probe_rchar: r.u64()?,
        })
    })?;
    let storage = r.measure(|r| {
        let mut kinds = [KindCounts::default(); 5];
        for k in &mut kinds {
            *k = KindCounts {
                reads: r.u64()?,
                read_bytes: r.u64()?,
                writes: r.u64()?,
                write_bytes: r.u64()?,
                syncs: r.u64()?,
            };
        }
        Ok(StorageCounts {
            kinds,
            sync_dir: r.u64()?,
        })
    })?;
    let space = r.measure(R::u64)?;
    let mut metrics = BTreeMap::new();
    for _ in 0..r.usize()? {
        let k = r.str()?;
        let m = match r.u8()? {
            0 => MetricDelta::Counter(r.u64()?),
            1 => MetricDelta::Gauge(r.u64()?),
            2 => {
                let count = r.u64()?;
                let sum = r.u64()?;
                let lo = r.u64()?;
                let hi = r.u64()?;
                let n = r.usize()?;
                let mut buckets = Vec::with_capacity(n);
                for _ in 0..n {
                    buckets.push((r.u64()?, r.u64()?));
                }
                MetricDelta::Histogram(HistDelta {
                    count,
                    sum,
                    buckets,
                    lo,
                    hi,
                })
            }
            b => return Err(format!("a run record has the metric tag {b}")),
        };
        metrics.insert(k, m);
    }
    let hw = r.measure(|r| {
        let mut values = [HwValue::default(); 5];
        for v in &mut values {
            *v = HwValue {
                count: r.u64()?,
                enabled_ns: r.u64()?,
                running_ns: r.u64()?,
            };
        }
        Ok(HwDelta { values })
    })?;
    let mut threads = Vec::new();
    for _ in 0..r.usize()? {
        threads.push((r.str()?, r.u64()?, r.u64()?));
    }
    let spawns = r.measure(R::u64)?;
    let framework = r.measure(|r| {
        Ok(FrameworkWork {
            sections: r.u64()?,
            runs: r.u64()?,
            elapsed_ns: r.u64()?,
            cpu_ns: r.u64()?,
            concurrent_sections: r.u64()?,
            clock_edges: r.u64()?,
            clock_edge_ns: r.u64()?,
            waits_ns: r.u64()?,
            thread_exits: r.u64()?,
            thread_exits_bounded: r.u64()?,
            thread_exit_bound_ns: r.u64()?,
            exit_tail_ns: r.u64()?,
            window_thread_ns: r.u64()?,
        })
    })?;
    let off_cpu = r.measure(|r| {
        Ok(OffCpu {
            own_ns: r.u64()?,
            others_ns: r.u64()?,
            others: r.u64()?,
            born: r.u64()?,
            ended_ns: r.u64()?,
            ended: r.u64()?,
            span_ns: r.u64()?,
            unseen: r.u64()?,
            unseen_ns: r.u64()?,
            edge_ns: r.u64()?,
        })
    })?;
    let overlap = r.bool()?;
    Ok(Resources {
        cpu,
        alloc,
        memory,
        io,
        storage,
        space,
        metrics,
        hw,
        threads,
        spawns,
        framework,
        off_cpu,
        overlap,
    })
}

fn enc_residency(w: &mut W, m: &Measure<Vec<Residency>>) {
    w.measure(m, |w, v| {
        w.usize(v.len());
        for x in v {
            let Residency {
                file,
                res_bytes,
                pages,
                size,
            } = x;
            w.str(file);
            w.u64(*res_bytes);
            w.u64(*pages);
            w.u64(*size);
        }
    });
}

fn dec_residency(r: &mut R<'_>) -> Result<Measure<Vec<Residency>>, String> {
    r.measure(|r| {
        let n = r.usize()?;
        (0..n)
            .map(|_| {
                Ok(Residency {
                    file: r.str()?,
                    res_bytes: r.u64()?,
                    pages: r.u64()?,
                    size: r.u64()?,
                })
            })
            .collect()
    })
}

fn enc_run_extras(w: &mut W, x: &RunExtras) {
    let RunExtras {
        extras,
        residency_before,
        residency_after,
    } = x;
    let Extras { figures, texts } = extras;
    w.usize(figures.len());
    for (k, v) in figures {
        w.str(k);
        w.f64(*v);
    }
    w.usize(texts.len());
    for (k, v) in texts {
        w.str(k);
        w.str(v);
    }
    w.opt(residency_before.as_ref(), enc_residency);
    w.opt(residency_after.as_ref(), enc_residency);
}

fn dec_run_extras(r: &mut R<'_>) -> Result<RunExtras, String> {
    let mut figures = BTreeMap::new();
    for _ in 0..r.usize()? {
        let k = r.str()?;
        figures.insert(k, r.f64()?);
    }
    let mut texts = BTreeMap::new();
    for _ in 0..r.usize()? {
        let k = r.str()?;
        texts.insert(k, r.str()?);
    }
    Ok(RunExtras {
        extras: Extras { figures, texts },
        residency_before: r.opt(dec_residency)?,
        residency_after: r.opt(dec_residency)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(name: &str, run: u64) -> TaskStats {
        let mut metrics = BTreeMap::new();
        metrics.insert("page_cache.hits".to_owned(), MetricDelta::Counter(7));
        metrics.insert("memory.used".to_owned(), MetricDelta::Gauge(9));
        metrics.insert(
            "transaction.commit_latency".to_owned(),
            MetricDelta::Histogram(HistDelta {
                count: 3,
                sum: u64::MAX,
                buckets: vec![(4, 1), (1 << 40, 2)],
                lo: 4,
                hi: (1 << 40) + 5,
            }),
        );
        let mut kinds = [KindCounts::default(); 5];
        kinds[2].read_bytes = 8192;
        let mut values = [HwValue::default(); 5];
        values[1].running_ns = 11;
        TaskStats {
            name: name.to_owned(),
            depth: 2,
            line: 17,
            thread: "0.1.3".to_owned(),
            tid: -5,
            run_num: run,
            round: Some(1),
            start_ns: 1,
            mono_start_ns: 2,
            mono_end_ns: 3,
            elapsed_ns: 4,
            parallel_tasks: 5,
            records: 6,
            num_runs: 1,
            // A mean whose decimal text would not read back exactly.
            elapsed: Welford {
                n: 3,
                mean: 0.1 + 0.2,
                m2: f64::MIN_POSITIVE,
            },
            counts_by_time: Some(CountsByTime {
                step_ms: 10,
                counts: vec![1, 0, 2],
            }),
            resources: Resources {
                cpu: Ok(Rusage {
                    user_us: -1,
                    sys_us: 2,
                    minflt: 3,
                    majflt: 4,
                    nvcsw: 5,
                    nivcsw: 6,
                }),
                alloc: Ok(AllocDelta {
                    count: 1,
                    bytes: 2,
                    framework_count: 7,
                    framework_bytes: 8,
                    freed_bytes: 3,
                    start_bytes: 9,
                    peak_bytes: 4,
                    peak_available: true,
                    live_blocks: -2,
                    peak_stripes: 5,
                    peak_unresolved_runs: 1,
                    start_up_count: 10,
                    start_up_bytes: 11,
                    start_up_unresolved_runs: 12,
                }),
                memory: Err("no /proc".to_owned()),
                io: Ok(Io {
                    rchar: 1,
                    wchar: 2,
                    syscr: 3,
                    syscw: 4,
                    read_bytes: 5,
                    write_bytes: 6,
                    probe_reads: 7,
                    probe_rchar: 8,
                }),
                storage: Ok(StorageCounts { kinds, sync_dir: 3 }),
                space: Ok(u64::MAX),
                metrics,
                hw: Ok(HwDelta { values }),
                threads: vec![("lpg-cleaner".to_owned(), 1, 2)],
                spawns: Ok(12),
                framework: Ok(FrameworkWork {
                    sections: 4,
                    runs: 2,
                    elapsed_ns: 5,
                    cpu_ns: 6,
                    concurrent_sections: 7,
                    clock_edges: 8,
                    clock_edge_ns: 9,
                    waits_ns: 11,
                    thread_exits: 12,
                    thread_exits_bounded: 10,
                    thread_exit_bound_ns: 13,
                    exit_tail_ns: 20,
                    window_thread_ns: 21,
                }),
                off_cpu: Ok(OffCpu {
                    own_ns: 14,
                    others_ns: 15,
                    others: 16,
                    born: 19,
                    ended_ns: 17,
                    ended: 18,
                    span_ns: 21,
                    unseen: 22,
                    unseen_ns: 23,
                    edge_ns: 24,
                }),
                overlap: true,
            },
            shared: true,
            needs_batching: false,
            outcome: Outcome::Refused("51N72 ü".to_owned()),
            failed: 1,
            label: Some(Label {
                category: "IS1".to_owned(),
                task: "IS1 | 42".to_owned(),
            }),
        }
    }

    fn extras() -> RunExtras {
        let mut e = Extras::default();
        e.figures.insert("profile.time_ns".to_owned(), 1.0 / 3.0);
        e.texts.insert("checksum".to_owned(), "abc".to_owned());
        RunExtras {
            extras: e,
            residency_before: Some(Ok(vec![Residency {
                file: "data.1".to_owned(),
                res_bytes: 1,
                pages: 2,
                size: 3,
            }])),
            residency_after: Some(Err("fincore is not installed".to_owned())),
        }
    }

    /// Every field reads back exactly, in start order, with the epoch
    /// filter of `ClearStats`.
    #[test]
    fn records_read_back_exactly_in_start_order() {
        let dir = std::env::temp_dir().join(format!("lpg-bench-spool-{}", std::process::id()));
        let mut s = Spool::in_dir(Some(dir.clone()));
        let a = stats("A", 0);
        let b = stats("B", 1);
        let c = stats("C", 2);
        // End order differs from start order, as for a sequence and its child.
        s.push(1, 0, &b, None);
        s.flush();
        s.push(0, 0, &a, Some(&extras()));
        s.push(2, 1, &c, None);
        let mut all = s.records(None, 1);
        let got: Vec<RunRecord> = all.by_ref().collect();
        all.finish().expect("read the spool");
        assert_eq!(
            got,
            vec![
                RunRecord {
                    stats: a,
                    extras: Some(extras()),
                    current: false
                },
                RunRecord {
                    stats: b,
                    extras: None,
                    current: false
                },
                RunRecord {
                    stats: c.clone(),
                    extras: None,
                    current: true
                },
            ]
        );
        let mut cur = s.records(Some(1), 1);
        let got: Vec<RunRecord> = cur.by_ref().collect();
        cur.finish().expect("read the spool");
        assert_eq!(
            got,
            vec![RunRecord {
                stats: c,
                extras: None,
                current: true
            }]
        );
        drop(s);
        // The file was unlinked when it was created.
        let left = std::fs::read_dir(&dir).map(Iterator::count).unwrap_or(0);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, 0, "no spool file left in {}", dir.display());
    }

    /// rmp #335: the read-ahead returns every record exactly, whatever its
    /// place in the file: records in end order far from start order (a
    /// root sequence that ends after 2 000 children), records larger than
    /// the read-ahead, records still in the write buffer, and two passes.
    #[test]
    fn read_ahead_returns_every_record_exactly() {
        let dir = std::env::temp_dir().join(format!("lpg-bench-spool-ra-{}", std::process::id()));
        let mut s = Spool::in_dir(Some(dir.clone()));
        let n = 2_001u64;
        let mut want: Vec<RunRecord> = Vec::new();
        for i in 0..n {
            let mut st = stats("X", i);
            // Every 500th record is larger than the read-ahead.
            if i % 500 == 7 {
                st.name = "L".repeat(usize::try_from(READ_AHEAD_BYTES).unwrap() + 3);
            }
            want.push(RunRecord {
                stats: st,
                extras: (i % 3 == 0).then(extras),
                current: true,
            });
        }
        // Run 0 (the root) ends last; the others in start order.
        for i in (1..n).chain(std::iter::once(0)) {
            let r = &want[usize::try_from(i).unwrap()];
            s.push(i, 0, &r.stats, r.extras.as_ref());
        }
        for _ in 0..2 {
            let mut all = s.records(None, 0);
            let got: Vec<RunRecord> = all.by_ref().collect();
            all.finish().expect("read the spool");
            assert_eq!(got.len(), want.len());
            assert!(got == want, "a record read back differs");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
