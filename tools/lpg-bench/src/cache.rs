//! The cache diagnosis (TS-30 Benchmark framework, Cache diagnosis; rmp
//! #192): whether a task reads from disk and would gain from more cache,
//! and where more cache stops helping or should be invalidated.
//!
//! Two caches sit on every read path: lpg's buffer pool (`page_cache.*`
//! metrics, `src/obs/mod.rs`) and the OS page cache (`/proc/self/io`
//! `rchar`, bytes passed to `read` and `pread` whether or not the disk was
//! read, against `read_bytes`, bytes fetched from the storage layer; Linux
//! `Documentation/filesystems/proc.rst` § 3.3). Per task, from the probes,
//! outside the measured interval:
//!
//! | Figure | Formula |
//! |---|---|
//! | Pool hit ratio | `hits / (hits + page_faults)` |
//! | OS-cache hit ratio | `1 − read_bytes / rchar` |
//! | Evictions per fault | `evictions / page_faults` |
//! | Dirty flushes per eviction | `flushes / evictions` |
//! | Unused-eviction share (invalidation signal) | `evicted_unused / evictions` (rmp #197) |
//! | Same-statement re-read share | `rereads_same_statement / hits` (rmp #197) |
//! | Ring reuses | `ring_reuses`: frames a bulk read's ring reused (rmp #229) |
//!
//! A bulk read's reuse of its own ring frames (lpg TS-08 Ring) is not an
//! eviction: lpg counts it in `page_cache.ring_reuses`, apart from
//! `page_cache.evictions`, as PostgreSQL's `pg_stat_io` counts `reuses`
//! apart from `evictions` (rmp #229); the report shows it as its own
//! figure and no verdict reads it, so a scan that only cycles its ring is
//! neither `thrashing` nor `evicted unused`.
//!
//! A page counts as reused only when a statement other than the one that
//! loaded it hits it (lpg TS-08 Reuse accounting, DECISION 1708 on rmp
//! #197); a statement's own re-reads count in `rereads_same_statement`.
//!
//! **Verdict** (DECISION 1571 on rmp #113), first rule that holds, in this
//! precedence:
//!
//! 1. `thrashing`: evictions per fault ≥ `cache.thrash` and faults ≥
//!    `cache.min.faults`;
//! 2. `disk-bound`: `read_bytes > cache.disk.min × rchar` and pool hit
//!    ratio < `cache.hit.low`;
//! 3. `pool-bound`: pool hit ratio < `cache.hit.low` and `read_bytes ≤
//!    cache.disk.min × rchar`;
//! 4. `cached`: pool hit ratio ≥ `cache.hit.low` and `read_bytes ≤
//!    cache.disk.min × rchar`.
//!
//! A pool that is well hit while the disk is read (hit ratio ≥
//! `cache.hit.low` and `read_bytes > cache.disk.min × rchar`) matches no
//! rule: the disk is read for the pool's few faults (a cold OS cache) or
//! for other files (WAL, input files, spill files), which `read_bytes`,
//! process-wide, does not tell apart; the verdict says so with its figures
//! (report audit, rmp #192: on SNB IS1 after `EvictOsCache` the data-file
//! reads, 239 B per run, matched `read_bytes`, 247 B per run). A verdict whose inputs
//! are unavailable is printed unavailable with the reason (Reporting
//! honesty, rule 3). `read_bytes` and `rchar` are process-wide: they hold
//! every file the process reads in the interval.
//!
//! **Cache use** (rmp #192 report audit): whether the pages the task
//! used were worth keeping, first rule that holds:
//!
//! 1. `evicted unused`: evictions ≥ `cache.min.faults` and unused-eviction
//!    share ≥ `cache.unused.high`: most pages it loaded left the pool
//!    before a statement other than the loader hit them, so keeping them
//!    did not pay (the invalidation signal);
//! 2. `statement only`: same-statement re-reads ≥ `cache.hit.low` of the
//!    hits: the pool served the statement that loaded each page, not a
//!    later one;
//! 3. `reused`: the other hits were served to statements other than the
//!    loader, which the cache saved a read.
//!
//! **Miss-ratio curve** (`CacheSweep(task)`; PostgreSQL `pg_buffercache`
//! and `pg_stat_io` count hits and reads per context, R-PG
//! `contrib/pg_buffercache`, `src/backend/utils/activity/pgstat_io.c`;
//! Mattson et al. 1970 are the reference of rmp #192, not read): the named
//! task's faults per operation (`page_faults / records`) under the
//! `memory.cap` of each round, and **the knee**: the smallest cap whose
//! next step cuts faults per operation by less than `cache.knee.pct` %.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::config::Config;
use crate::probes::metrics::MetricDelta;
use crate::stats::TaskStats;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// The metric names (lpg `src/obs/mod.rs`, `names::cache`).
pub mod names {
    /// Pool hits.
    pub const HITS: &str = "page_cache.hits";
    /// Pool faults.
    pub const FAULTS: &str = "page_cache.page_faults";
    /// Evictions.
    pub const EVICTIONS: &str = "page_cache.evictions";
    /// Evictions of pages that served no hit of another statement since
    /// they were loaded.
    pub const EVICTED_UNUSED: &str = "page_cache.evicted_unused";
    /// Evictions of pages that served a hit of another statement.
    pub const EVICTED_REUSED: &str = "page_cache.evicted_reused";
    /// Hits served to the statement that loaded the page.
    pub const REREADS_SAME_STATEMENT: &str = "page_cache.rereads_same_statement";
    /// Dirty pages written.
    pub const FLUSHES: &str = "page_cache.flushes";
    /// Frames a bulk read's ring reused, not evictions (rmp #229).
    pub const RING_REUSES: &str = "page_cache.ring_reuses";
    /// Bytes written to spill files (lpg `src/obs/mod.rs`, `names::store`).
    pub const SPILL_BYTES: &str = "store.spill_bytes";
}

/// The thresholds of the verdict and the knee (TS-30 Properties).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// `cache.hit.low` (0.90).
    pub hit_low: f64,
    /// `cache.thrash` (0.9).
    pub thrash: f64,
    /// `cache.knee.pct` (5).
    pub knee_pct: f64,
    /// `cache.disk.min` (0.01).
    pub disk_min: f64,
    /// `cache.min.faults` (1 000).
    pub min_faults: u64,
    /// `cache.unused.high` (0.5).
    pub unused_high: f64,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds {
            hit_low: 0.90,
            thrash: 0.9,
            knee_pct: 5.0,
            disk_min: 0.01,
            min_faults: 1000,
            unused_high: 0.5,
        }
    }
}

impl Thresholds {
    /// The thresholds of `cfg`, the defaults for those not set.
    ///
    /// # Errors
    ///
    /// A malformed property.
    pub fn from_config(cfg: &Config) -> Result<Thresholds, String> {
        let d = Thresholds::default();
        let e = |x: crate::config::ConfigError| x.to_string();
        Ok(Thresholds {
            hit_low: cfg.get("cache.hit.low", d.hit_low).map_err(e)?,
            thrash: cfg.get("cache.thrash", d.thrash).map_err(e)?,
            knee_pct: cfg.get("cache.knee.pct", d.knee_pct).map_err(e)?,
            disk_min: cfg.get("cache.disk.min", d.disk_min).map_err(e)?,
            min_faults: cfg.get("cache.min.faults", d.min_faults).map_err(e)?,
            unused_high: cfg.get("cache.unused.high", d.unused_high).map_err(e)?,
        })
    }
}

/// The inputs of the figures of one task (counter changes over its runs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Pool hits.
    pub hits: u64,
    /// Pool faults.
    pub faults: u64,
    /// Evictions.
    pub evictions: u64,
    /// Dirty flushes.
    pub flushes: u64,
    /// Unused evictions; `None` when lpg emitted none of the two reuse
    /// counters while it evicted.
    pub evicted_unused: Option<u64>,
    /// `read_bytes`.
    pub read_bytes: u64,
    /// `rchar`.
    pub rchar: u64,
    /// The framework probes' read system calls that the process-wide
    /// `syscr` holds, and their bytes, which `rchar` holds (rmp #314).
    pub probe_reads: u64,
    /// See [`Counts::probe_reads`].
    pub probe_rchar: u64,
}

/// `a / b`, `None` when `b` is 0.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn ratio(a: u64, b: u64) -> Option<f64> {
    (b != 0).then(|| a as f64 / b as f64)
}

/// The pool hit ratio, `None` without a pool request.
#[must_use]
pub fn pool_hit_ratio(c: &Counts) -> Option<f64> {
    ratio(c.hits, c.hits + c.faults)
}

/// The OS-cache hit ratio, `None` without bytes read.
#[must_use]
pub fn os_hit_ratio(c: &Counts) -> Option<f64> {
    ratio(c.read_bytes, c.rchar).map(|r| 1.0 - r)
}

/// A verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Rule 1.
    Thrashing,
    /// Rule 2.
    DiskBound,
    /// Rule 3.
    PoolBound,
    /// Rule 4.
    Cached,
    /// No rule holds (pool well hit, disk read).
    None,
}

impl Verdict {
    /// Its name in reports.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Thrashing => "thrashing",
            Verdict::DiskBound => "disk-bound",
            Verdict::PoolBound => "pool-bound",
            Verdict::Cached => "cached",
            Verdict::None => "no rule",
        }
    }
}

/// A verdict with the rule and the figures that produced it, or why none
/// can be given.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnosis<V = Verdict> {
    /// The verdict, or the reason it is unavailable.
    pub verdict: Result<V, String>,
    /// The rule that held, as text.
    pub rule: String,
    /// The figures, as text.
    pub figures: String,
}

fn f3(x: Option<f64>) -> String {
    x.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.3}"))
}

/// The verdict of `c` under `t` (module documentation). Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn diagnose(c: &Counts, t: &Thresholds) -> Diagnosis {
    let hit = pool_hit_ratio(c);
    let epf = ratio(c.evictions, c.faults);
    let disk_limit = t.disk_min * c.rchar as f64;
    let disk = c.read_bytes as f64 > disk_limit;
    let figures = format!(
        "hits {} faults {} hit ratio {} evictions/fault {} read_bytes {} rchar {} (limit {:.0}; \
         process-wide: {} B of it in {} reads are the framework probes' own, rmp #314)",
        c.hits,
        c.faults,
        f3(hit),
        f3(epf),
        c.read_bytes,
        c.rchar,
        disk_limit,
        c.probe_rchar,
        c.probe_reads
    );
    let Some(hit) = hit else {
        return Diagnosis {
            verdict: Err("no buffer-pool request in the task (hits + faults = 0)".to_owned()),
            rule: String::new(),
            figures,
        };
    };
    let (v, rule) = if epf.is_some_and(|e| e >= t.thrash) && c.faults >= t.min_faults {
        (
            Verdict::Thrashing,
            format!(
                "evictions/fault ≥ cache.thrash {} and faults ≥ cache.min.faults {}",
                t.thrash, t.min_faults
            ),
        )
    } else if disk && hit < t.hit_low {
        (
            Verdict::DiskBound,
            format!(
                "read_bytes > cache.disk.min {} × rchar and hit ratio < cache.hit.low {}",
                t.disk_min, t.hit_low
            ),
        )
    } else if !disk && hit < t.hit_low {
        (
            Verdict::PoolBound,
            format!(
                "hit ratio < cache.hit.low {} and read_bytes ≤ cache.disk.min {} × rchar",
                t.hit_low, t.disk_min
            ),
        )
    } else if !disk {
        (
            Verdict::Cached,
            format!(
                "hit ratio ≥ cache.hit.low {} and read_bytes ≤ cache.disk.min {} × rchar",
                t.hit_low, t.disk_min
            ),
        )
    } else {
        (
            Verdict::None,
            format!(
                "hit ratio ≥ cache.hit.low {} while read_bytes > cache.disk.min {} × rchar: the \
                 pool is well hit and the disk is read, for the pool's few faults (a cold OS \
                 cache) or for other files (WAL, inputs, spill files); lpg's reads by file kind \
                 are in the task's memory and I/O line",
                t.hit_low, t.disk_min
            ),
        )
    };
    Diagnosis {
        verdict: Ok(v),
        rule,
        figures,
    }
}

fn counter(m: &BTreeMap<String, MetricDelta>, name: &str) -> Option<u64> {
    match m.get(name) {
        Some(MetricDelta::Counter(v)) => Some(*v),
        _ => None,
    }
}

/// The counts of a task stat (or of an aggregate), or why they are
/// unavailable.
///
/// # Errors
///
/// `/proc/self/io` unavailable in the run.
pub fn counts_of(s: &TaskStats) -> Result<Counts, String> {
    let io = s.resources.io.clone()?;
    let m = &s.resources.metrics;
    let evictions = counter(m, names::EVICTIONS).unwrap_or(0);
    let unused = counter(m, names::EVICTED_UNUSED);
    let reused = counter(m, names::EVICTED_REUSED);
    Ok(Counts {
        hits: counter(m, names::HITS).unwrap_or(0),
        faults: counter(m, names::FAULTS).unwrap_or(0),
        evictions,
        flushes: counter(m, names::FLUSHES).unwrap_or(0),
        evicted_unused: match (unused, reused) {
            (None, None) if evictions > 0 => None,
            (u, _) => Some(u.unwrap_or(0)),
        },
        read_bytes: io.read_bytes,
        rchar: io.rchar,
        probe_reads: io.probe_reads,
        probe_rchar: io.probe_rchar,
    })
}

/// The diagnosis of a task stat under the run's thresholds.
#[must_use]
pub fn diagnose_stats(s: &TaskStats, t: &Thresholds) -> Diagnosis {
    match counts_of(s) {
        Ok(c) => diagnose(&c, t),
        Err(e) => Diagnosis {
            verdict: Err(e),
            rule: String::new(),
            figures: String::new(),
        },
    }
}

/// Whether the pages a task used were worth keeping (module
/// documentation, Cache use).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Rule 1: evicted before another statement used them.
    EvictedUnused,
    /// Rule 2: hits by the loading statement only.
    StatementOnly,
    /// Rule 3: hits by other statements.
    Reused,
}

impl Use {
    /// Its name in reports.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Use::EvictedUnused => "evicted unused",
            Use::StatementOnly => "statement only",
            Use::Reused => "reused",
        }
    }

    /// What it means, in one clause.
    #[must_use]
    pub fn meaning(self) -> &'static str {
        match self {
            Use::EvictedUnused => {
                "keeping these pages did not pay: they should bypass the pool or be invalidated \
                 once read"
            }
            Use::StatementOnly => {
                "the cache served the statement that loaded each page, not later statements"
            }
            Use::Reused => "the cache saved later statements reads",
        }
    }
}

/// The cache use of `c` with `rereads` same-statement re-reads under `t`
/// (module documentation, Cache use), with its rule and figures, or why it
/// is unavailable. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn cache_use(c: &Counts, rereads: Option<u64>, t: &Thresholds) -> Diagnosis<Use> {
    let unused_share = c.evicted_unused.and_then(|u| ratio(u, c.evictions));
    let reread_share = rereads.and_then(|r| ratio(r, c.hits));
    let other_hits = rereads.map(|r| c.hits.saturating_sub(r));
    let figures = format!(
        "evictions {} unused-eviction share {} hits {} same-statement re-reads {} hits by other \
         statements {}",
        c.evictions,
        f3(unused_share),
        c.hits,
        rereads.map_or_else(|| "n/a".to_owned(), |r| r.to_string()),
        other_hits.map_or_else(|| "n/a".to_owned(), |r| r.to_string()),
    );
    let unavailable = |e: &str| Diagnosis {
        verdict: Err(e.to_owned()),
        rule: String::new(),
        figures: figures.clone(),
    };
    if c.hits + c.faults == 0 {
        return unavailable("no buffer-pool request in the task (hits + faults = 0)");
    }
    let (v, rule) = if c.evictions >= t.min_faults
        && unused_share.is_some_and(|u| u >= t.unused_high)
    {
        (
            Use::EvictedUnused,
            format!(
                "evictions ≥ cache.min.faults {} and unused-eviction share ≥ cache.unused.high {}",
                t.min_faults, t.unused_high
            ),
        )
    } else if c.evictions > 0 && c.evicted_unused.is_none() {
        return unavailable(
            "lpg emitted page_cache.evictions without page_cache.evicted_unused and \
             page_cache.evicted_reused",
        );
    } else if c.hits == 0 {
        return unavailable("no hit in the task: nothing was served from the pool");
    } else if rereads.is_none() {
        return unavailable("lpg emitted no page_cache.rereads_same_statement");
    } else if reread_share.is_some_and(|r| r >= t.hit_low) {
        (
            Use::StatementOnly,
            format!(
                "same-statement re-reads ≥ cache.hit.low {} of the hits",
                t.hit_low
            ),
        )
    } else {
        (
            Use::Reused,
            format!(
                "same-statement re-reads < cache.hit.low {} of the hits",
                t.hit_low
            ),
        )
    };
    Diagnosis {
        verdict: Ok(v),
        rule,
        figures,
    }
}

/// The same-statement re-reads of a task stat. lpg publishes
/// `page_cache.rereads_same_statement` together with `page_cache.hits` and
/// `page_cache.page_faults` (lpg `Pool::publish_metrics`,
/// `src/storage/pool.rs`), and a counter delta of 0 is not recorded
/// (`MetricsSnapshot::since`): with pool requests recorded, an absent
/// re-read counter is 0.
fn rereads_of(s: &TaskStats, c: &Counts) -> Option<u64> {
    counter(&s.resources.metrics, names::REREADS_SAME_STATEMENT)
        .or((c.hits + c.faults > 0).then_some(0))
}

/// The ring reuses of a task stat (rmp #229): as [`rereads_of`], an
/// absent counter is 0 once the task made pool requests. No verdict reads
/// it: a ring reuse is not an eviction.
#[must_use]
pub fn ring_reuses_of(s: &TaskStats, c: &Counts) -> Option<u64> {
    counter(&s.resources.metrics, names::RING_REUSES).or((c.hits + c.faults > 0).then_some(0))
}

/// [`cache_use`] of a task stat.
#[must_use]
pub fn cache_use_stats(s: &TaskStats, t: &Thresholds) -> Diagnosis<Use> {
    match counts_of(s) {
        Ok(c) => cache_use(&c, rereads_of(s, &c), t),
        Err(e) => Diagnosis {
            verdict: Err(e),
            rule: String::new(),
            figures: String::new(),
        },
    }
}

/// The knee of a miss-ratio curve.
#[derive(Debug, Clone, PartialEq)]
pub enum Knee {
    /// The cap of the knee.
    At(u64),
    /// Every step cut faults per operation by at least the threshold.
    NotReached,
    /// Fewer than two caps.
    TooFewPoints,
}

/// The knee of `points` (cap, faults per operation), sorted by cap here:
/// the smallest cap whose next step cuts faults per operation by less
/// than `pct` % (a cap with no fault cuts nothing more). Pure.
#[must_use]
pub fn knee(points: &[(u64, f64)], pct: f64) -> Knee {
    let mut p: Vec<(u64, f64)> = points.to_vec();
    p.sort_by_key(|x| x.0);
    if p.len() < 2 {
        return Knee::TooFewPoints;
    }
    for w in p.windows(2) {
        let (cap, f) = w[0];
        let cut_pct = if f == 0.0 {
            0.0
        } else {
            100.0 * (f - w[1].1) / f
        };
        if cut_pct < pct {
            return Knee::At(cap);
        }
    }
    Knee::NotReached
}

/// The steps after `knee_cap` (from cap, to cap, cut %) that still cut
/// faults per operation by at least `pct` %: when there is one, the curve
/// is not convex (a scan larger than the pool faults on every page until
/// the whole scan fits) and more cache pays back again past the knee.
/// Pure.
#[must_use]
pub fn steps_past_knee(points: &[(u64, f64)], knee_cap: u64, pct: f64) -> Vec<(u64, u64, f64)> {
    let mut p: Vec<(u64, f64)> = points.to_vec();
    p.sort_by_key(|x| x.0);
    p.windows(2)
        .filter(|w| w[0].0 >= knee_cap && w[0].1 > 0.0)
        .map(|w| (w[0].0, w[1].0, 100.0 * (w[0].1 - w[1].1) / w[0].1))
        .filter(|(_, _, cut)| *cut >= pct)
        .collect()
}

/// Human bytes.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut x = b as f64;
    let mut i = 0;
    while x >= 1024.0 && i < U.len() - 1 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{x:.1} {}", U[i])
    }
}

/// The cache section of the end-of-run report and its JSON (module
/// documentation): per task name, its figures and verdict; the residency
/// of every run that took it; the cost of the residency probes.
#[must_use]
pub fn section(run: &crate::run::PerfRunData) -> (String, serde_json::Value) {
    // The pass is made only when the thresholds read, as before rmp #335.
    if Thresholds::from_config(&run.config()).is_err() {
        return section_of(run, Sums::default(), Ok(()));
    }
    let mut sums = Sums::default();
    let mut recs = run.points().archive_records();
    for rec in recs.by_ref() {
        sums.take(rec);
    }
    let read = recs.finish();
    section_of(run, sums, read)
}

/// What the cache diagnosis reads from the run's records, in one pass
/// over the spool (rmp #124 FINDING), which [`crate::attrib::end_of_run`]
/// shares with the attribution (rmp #335): the completed runs since the
/// last `ClearStats` summed by name, and the residency of every run that
/// took it.
#[derive(Default)]
pub struct Sums {
    by_name: Vec<(String, TaskStats)>,
    taken: Vec<(u64, String, crate::ext::RunExtras)>,
}

impl Sums {
    /// Adds one record of [`crate::stats::Points::archive_records`].
    pub fn take(&mut self, rec: crate::spool::RunRecord) {
        let s = rec.stats;
        if let Some(e) = rec.extras
            && e.residency_before.is_some()
            && e.residency_after.is_some()
        {
            self.taken.push((s.run_num, s.name.clone(), e));
        }
        if !rec.current || s.outcome != crate::stats::Outcome::Ok {
            return;
        }
        match self.by_name.iter_mut().find(|(n, _)| *n == s.name) {
            Some((_, a)) => a.add(&s),
            None => self.by_name.push((s.name.clone(), s)),
        }
    }
}

/// [`section`] from the sums of every record and the result of reading
/// them.
pub fn section_of(
    run: &crate::run::PerfRunData,
    sums: Sums,
    read: Result<(), String>,
) -> (String, serde_json::Value) {
    let mut out = String::from("\n------------> Cache diagnosis (rmp #192)\n");
    let t = match Thresholds::from_config(&run.config()) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(out, "unavailable: {e}");
            return (
                out,
                serde_json::json!({ "type": "cache", "unavailable": e }),
            );
        }
    };
    let _ = writeln!(
        out,
        "thresholds: cache.hit.low {} cache.thrash {} cache.disk.min {} cache.min.faults {} \
         cache.knee.pct {} cache.unused.high {}",
        t.hit_low, t.thrash, t.disk_min, t.min_faults, t.knee_pct, t.unused_high
    );
    if run.environment().tmpfs() {
        out.push_str("read_bytes, rchar and the verdicts: tmpfs: not representative\n");
    }
    let Sums { by_name, taken } = sums;
    if let Err(e) = read {
        let _ = writeln!(out, "unavailable: {e}");
        return (
            out,
            serde_json::json!({ "type": "cache", "unavailable": e }),
        );
    }
    let mut rows = Vec::new();
    for (name, s) in &by_name {
        let d = diagnose_stats(s, &t);
        let c = counts_of(s).ok();
        let unused = c.as_ref().map(|c| match c.evicted_unused {
            Some(u) => f3(ratio(u, c.evictions)),
            None => "n/a (lpg emitted page_cache.evictions without the reuse counters)".into(),
        });
        let flush = c.as_ref().map(|c| f3(ratio(c.flushes, c.evictions)));
        // Read beside `Counts`, whose fields other code builds literally.
        let reread_share = c
            .as_ref()
            .and_then(|c| rereads_of(s, c).and_then(|r| ratio(r, c.hits)));
        let ring = c.as_ref().and_then(|c| ring_reuses_of(s, c));
        let os = c.as_ref().map(|c| f3(os_hit_ratio(c)));
        let verdict = match &d.verdict {
            Ok(v) => format!("{} [rule: {}]", v.name(), d.rule),
            Err(e) => format!("n/a: {e}"),
        };
        let u = cache_use_stats(s, &t);
        let use_text = match &u.verdict {
            Ok(v) => format!("{}: {} [rule: {}]", v.name(), v.meaning(), u.rule),
            Err(e) => format!("n/a: {e}"),
        };
        let _ = writeln!(
            out,
            "  {name}: {verdict}\n    cache use: {use_text}\n    {}; OS-cache hit ratio {}; \
             flushes/eviction {}; unused evictions {}; same-statement re-reads/hit {}; \
             ring reuses (not evictions) {}{}",
            d.figures,
            os.clone().unwrap_or_else(|| "n/a".into()),
            flush.clone().unwrap_or_else(|| "n/a".into()),
            unused.clone().unwrap_or_else(|| "n/a".into()),
            f3(reread_share),
            ring.map_or_else(|| "n/a".into(), |r| r.to_string()),
            if s.shared {
                " (shared with concurrent tasks)"
            } else {
                ""
            }
        );
        rows.push(serde_json::json!({
            "task": name,
            "verdict": d.verdict.as_ref().map(|v| v.name()).ok(),
            "unavailable": d.verdict.as_ref().err(),
            "rule": d.rule,
            "figures": d.figures,
            "pool_hit_ratio": c.as_ref().and_then(pool_hit_ratio),
            "os_hit_ratio": c.as_ref().and_then(os_hit_ratio),
            "evictions_per_fault": c.as_ref().and_then(|c| ratio(c.evictions, c.faults)),
            "flushes_per_eviction": c.as_ref().and_then(|c| ratio(c.flushes, c.evictions)),
            "unused_eviction_share": c.as_ref().and_then(|c| c.evicted_unused.and_then(|u| ratio(u, c.evictions))),
            "rereads_same_statement_share": reread_share,
            "ring_reuses": ring,
            "cache_use": u.verdict.as_ref().map(|v| v.name()).ok(),
            "cache_use_unavailable": u.verdict.as_ref().err(),
            "cache_use_rule": u.rule,
            "shared": s.shared,
        }));
    }
    let ext = run.ext();
    let mut residency = Vec::new();
    for (n, name, r) in &taken {
        let (Some(b), Some(a)) = (&r.residency_before, &r.residency_after) else {
            continue;
        };
        let tot =
            |m: &crate::probes::Measure<Vec<crate::ext::Residency>>| -> Result<(u64, u64), String> {
                m.as_ref().map_err(Clone::clone).map(|v| {
                    (
                        v.iter().map(|x| x.res_bytes).sum::<u64>(),
                        v.iter().map(|x| x.size).sum::<u64>(),
                    )
                })
            };
        let line = match (tot(b), tot(a)) {
            (Ok((rb, sb)), Ok((ra, sa))) => format!(
                "  run {n} {name}: resident before {} of {}, after {} of {}",
                human(rb),
                human(sb),
                human(ra),
                human(sa)
            ),
            (Err(e), _) | (_, Err(e)) => format!("  run {n} {name}: residency unavailable: {e}"),
        };
        out.push_str(&line);
        out.push('\n');
        let files =
            |m: &crate::probes::Measure<Vec<crate::ext::Residency>>| match m {
                Ok(v) => serde_json::json!(v
                .iter()
                .map(|x| serde_json::json!({
                    "file": x.file, "res_bytes": x.res_bytes, "pages": x.pages, "size": x.size
                }))
                .collect::<Vec<_>>()),
                Err(e) => serde_json::json!({ "unavailable": e }),
            };
        residency.push(serde_json::json!({
            "run": n, "task": name, "before": files(b), "after": files(a),
        }));
    }
    let probes = ext
        .residency_probes
        .load(std::sync::atomic::Ordering::Relaxed);
    if probes > 0 {
        #[allow(clippy::cast_precision_loss)]
        let ms = ext.residency_ns.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6;
        let _ = writeln!(
            out,
            "residency (fincore, util-linux): {probes} probes, {ms:.1} ms in all, outside each \
             task's measured interval but inside the interval of every enclosing sequence"
        );
    } else {
        out.push_str("residency: not taken (cache.residency=true takes it around each task)\n");
    }
    let json = serde_json::json!({
        "type": "cache",
        "thresholds": {
            "cache.hit.low": t.hit_low, "cache.thrash": t.thrash, "cache.disk.min": t.disk_min,
            "cache.min.faults": t.min_faults, "cache.knee.pct": t.knee_pct, "cache.unused.high": t.unused_high,
        },
        "tasks": rows,
        "residency": residency,
        "residency_probes": probes,
    });
    (out, json)
}

/// `CacheSweep(task)`: the miss-ratio curve of `task` over the rounds and
/// its knee (module documentation). It reads the runs already recorded,
/// so it follows the rounds it sweeps; it records no statistics itself.
#[derive(Clone)]
struct CacheSweep {
    task: String,
}

impl PerfTask for CacheSweep {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        let t = Thresholds::from_config(&run.config()).map_err(TaskError::Fatal)?;
        let caps = run.ext().caps();
        // One pass over the spool (rmp #124 FINDING): the swept task's
        // completed runs by round, and the names that start with it.
        let mut by_round: BTreeMap<usize, (u64, u64)> = BTreeMap::new();
        let mut ran = false;
        let mut near: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut recs = run.points().records();
        for rec in recs.by_ref() {
            let s = rec.stats;
            if s.name != self.task {
                if s.name.starts_with(&self.task) {
                    near.insert(s.name);
                }
                continue;
            }
            ran = true;
            if s.outcome != crate::stats::Outcome::Ok {
                continue;
            }
            let Some(r) = s.round else { continue };
            let faults = counter(&s.resources.metrics, names::FAULTS).unwrap_or(0);
            let e = by_round.entry(r).or_default();
            e.0 += faults;
            e.1 += s.records;
        }
        recs.finish().map_err(TaskError::Fatal)?;
        // A name no task ran is a mistake in the file, never a sweep with
        // "too few caps" (long-run step 2: `CacheSweep(ExpandCold)` named a
        // sequence the report calls `ExpandCold_200`).
        if !ran {
            return Err(TaskError::Fatal(format!(
                "CacheSweep({}): no task of that name ran{}",
                self.task,
                if near.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; names that start with it: {}",
                        near.into_iter().collect::<Vec<_>>().join(", ")
                    )
                }
            )));
        }
        let mut points = Vec::new();
        let mut out = format!(
            "\n------------> CacheSweep of {} (faults per operation against memory.cap)\n",
            self.task
        );
        let mut rows = Vec::new();
        for (r, (faults, records)) in &by_round {
            let cap = caps.iter().rev().find(|c| c.round == *r);
            let fpo = ratio(*faults, *records);
            match (cap, fpo) {
                (Some(c), Some(f)) => {
                    let _ = writeln!(
                        out,
                        "  round {r}: memory.cap {} = {} (database {}): {faults} faults / \
                         {records} operations = {f:.4}",
                        c.spec,
                        human(c.cap),
                        human(c.db_bytes)
                    );
                    points.push((c.cap, f));
                    rows.push(serde_json::json!({
                        "round": r, "cap": c.cap, "cap_spec": c.spec, "db_bytes": c.db_bytes,
                        "faults": faults, "operations": records, "faults_per_op": f,
                    }));
                }
                (None, _) => {
                    let _ = writeln!(out, "  round {r}: no database opened in this round");
                }
                (_, None) => {
                    let _ = writeln!(out, "  round {r}: no operation recorded");
                }
            }
        }
        let k = knee(&points, t.knee_pct);
        let ktext = match &k {
            Knee::At(c) => {
                let later = steps_past_knee(&points, *c, t.knee_pct);
                if later.is_empty() {
                    format!(
                        "knee at memory.cap {}: the next step cuts faults per operation by less \
                         than cache.knee.pct {} %; beyond it more cache does not pay back",
                        human(*c),
                        t.knee_pct
                    )
                } else {
                    format!(
                        "knee at memory.cap {}: the next step cuts faults per operation by less \
                         than cache.knee.pct {} %; but more cache pays back again past it: {} \
                         (the curve is not convex)",
                        human(*c),
                        t.knee_pct,
                        later
                            .iter()
                            .map(|(a, b, cut)| format!(
                                "{} → {} cuts faults per operation by {cut:.1} %",
                                human(*a),
                                human(*b)
                            ))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                }
            }
            Knee::NotReached => format!(
                "no knee within the sweep: every step cut faults per operation by at least {} %",
                t.knee_pct
            ),
            Knee::TooFewPoints => "no knee: fewer than two caps were measured".to_owned(),
        };
        let _ = writeln!(out, "  {ktext}");
        run.log(&out);
        run.push_report(serde_json::json!({
            "type": "cache_sweep",
            "task": self.task,
            "points": rows,
            "knee_cap": match k { Knee::At(c) => Some(c), _ => None },
            "knee": ktext,
            "cache.knee.pct": t.knee_pct,
        }));
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn should_not_record_stats(&self) -> bool {
        true
    }

    fn should_never_log_at_start(&self) -> bool {
        true
    }
}

/// Registers `CacheSweep`.
pub fn register(r: &mut Registry) {
    r.register("CacheSweep", |s: &TaskSpec| {
        let task = s
            .params
            .clone()
            .map(|p| p.trim().trim_matches('"').to_owned())
            .filter(|p| !p.is_empty())
            .ok_or("needs the name of the swept task: CacheSweep(Scan)")?;
        Ok(Box::new(CacheSweep { task }) as Box<dyn PerfTask>)
    });
}
