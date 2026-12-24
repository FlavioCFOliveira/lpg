//! Hot spot attribution (TS-30 Benchmark framework, Hot spot attribution;
//! rmp #193): per named task, whether it is CPU-bound, waiting,
//! allocating, reading from disk or not scaling, in which phase and in
//! which functions; then the opportunity list. The framework only
//! measures and attributes: every figure is printed with its formula, an
//! unavailable one with its reason (Reporting honesty, rule 3), and the
//! opportunity list states facts only, no fix.
//!
//! | Figure | Formula |
//! |---|---|
//! | Cores used | process CPU (user + system, `getrusage`) / elapsed |
//! | Off-CPU share | OFF / (CPU + OFF), CPU the process's; *OFF* the off-CPU time of every thread that ran in each run's window (its time in the window less its CPU): the run's own thread, lpg's threads (the tokio runtime's included) whose CPU advanced, and each framework thread the run started and ended (the clones of parallel blocks, background tasks' threads, at any depth) from when it became runnable to its last instruction; less the time framework threads waited for one another (rmp #285). CPU + OFF is the threads' summed lifetimes, so the share is in [0, 1]. A run shared with concurrent runs, or with a thread that is not the framework's starting or ending inside it, has none (rmp #308, [`crate::probes::offcpu`]) |
//! | Per record | ns, instructions, cycles, cache misses, branch misses, bytes allocated, allocations, `read_bytes`, `Storage` operations, each / records |
//! | IPC | instructions / cycles |
//! | Speedup S(*p*) | T(1) / T(*p*), T the mean elapsed per run in the rounds of `concurrency` = *p* |
//! | Efficiency | S(*p*) / *p* |
//! | Karp–Flatt serial fraction | *e* = (1/S − 1/*p*) / (1 − 1/*p*), *p* > 1 (Karp and Flatt, CACM 33(5):539–543, 1990; the paper was not read, the formula is rmp #193's) |
//! | Growth exponent | least-squares slope of ln T (and ln peak bytes) against ln *n*, *n* the graph's elements (nodes + edges of `graph.source`, of the synthetic shape, or of the subgraph sample) of each round, with the slope's standard error |
//! | Growth over named sequences | the same fit over the sequences a property `growth.sizes.<group>=<sequence>@<n>, …` lists, *n* the size written for each; T a sequence's mean elapsed per run divided by its repetitions (the `_N` of its report name) |
//!
//! The dominant cause of a task is the larger of its on-CPU and off-CPU
//! shares (Brendan Gregg's USE method: utilisation first, then
//! saturation and errors; off-CPU analysis), with the figures that
//! describe it: IPC and cache misses for on-CPU time, voluntary context
//! switches, disk reads and the cache verdict for off-CPU time. Hot spots
//! (`--profile cpu|heap`) come from [`hot`].

pub mod hot;
pub mod phases;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::cache::{Diagnosis, Thresholds, Use, cache_use_stats, diagnose_stats};
use crate::probes::metrics::MetricDelta;
use crate::run::PerfRunData;
use crate::stats::{Outcome, TaskStats, Welford};

/// A mean per run printed with the precision it needs (rmp #327): an
/// integral value as an integer, else three significant digits (one
/// decimal from 100 up), so that a mean of counts below 1 never prints as
/// 0 beside the bytes it moved (`2048 B in 0 reads` for 0.05 reads). Pure.
#[must_use]
pub fn mean_text(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if (v - v.round()).abs() < 1e-9 {
        return format!("{v:.0}");
    }
    #[allow(clippy::cast_possible_truncation)]
    let decimals = if v.abs() >= 100.0 {
        1
    } else {
        (2 - v.abs().log10().floor() as i32).clamp(1, 9)
    };
    let t = format!("{v:.*}", usize::try_from(decimals).unwrap_or(1));
    let t = t.trim_end_matches('0');
    t.strip_suffix('.').unwrap_or(t).to_owned()
}

/// Cores used: process CPU over elapsed time. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn cores_used(cpu_us: i64, elapsed_ns: u64) -> Option<f64> {
    (elapsed_ns > 0).then(|| cpu_us as f64 * 1e3 / elapsed_ns as f64)
}

/// Off-CPU share: OFF / (CPU + OFF), `off_ns` the threads' off-CPU time
/// less the framework's waits (rmp #308), unclamped; `None` when CPU +
/// OFF is not positive. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn off_cpu_share(cpu_us: i64, off_ns: i64) -> Option<f64> {
    let total = cpu_us as f64 * 1e3 + off_ns as f64;
    (total > 0.0).then(|| off_ns as f64 / total)
}

/// [`off_cpu_share`] when it is a share (rmp #308): in [0, 1]. Both
/// terms are measured and non-negative by construction (a thread's
/// off-CPU time is its span less its CPU over it, and each framework
/// wait is a part of the waiting thread's off-CPU time); a negative OFF
/// would mean readings that contradict one another, and is unavailable
/// with that reason, never clamped. Pure.
///
/// # Errors
///
/// No thread time, a negative CPU or a negative OFF.
#[allow(clippy::cast_precision_loss)]
pub fn off_cpu_checked(cpu_us: i64, off_ns: i64) -> Result<f64, String> {
    if cpu_us < 0 || off_ns < 0 {
        return Err(format!(
            "inconsistent readings: CPU {cpu_us} µs, off-CPU time less the framework's waits \
             {:.1} µs",
            off_ns as f64 / 1e3
        ));
    }
    off_cpu_share(cpu_us, off_ns).ok_or_else(|| "no thread time".to_owned())
}

/// The CPU a run's process CPU can exceed the summed time of the threads
/// seen by without an unseen thread, ns (rmp #323): `getrusage` truncates
/// user and system time to µs each, so the difference of two readings
/// exceeds the CPU by less than 2 µs.
pub const UNSEEN_SLACK_NS: u64 = 2_000;

/// Per other thread seen ([`crate::probes::offcpu::OffCpu::others`]): its
/// CPU clock is read just outside the window, whose span it counts, while
/// `getrusage` is read between the window and those reads (rmp #323).
pub const UNSEEN_SLACK_PER_THREAD_NS: u64 = 1_000;

/// A run's off-CPU time less its framework waits, ns (rmp #308), or why
/// it is unknown. Pure.
///
/// * Its readings are unavailable.
/// * The thread-creation probe (`probe.spawns`) counts threads that
///   started and ended inside the window, seen by neither edge, and the
///   kernel's task records do not give the lifetime of each (rmp #323).
///   When they do, such a thread's off-CPU time is its lifetime less its
///   CPU, which is the process's CPU less that of the threads seen (their
///   summed time less their off-CPU time): measured, not estimated.
/// * The process's CPU exceeds the summed time of every thread seen (and
///   of the unseen ones the records give) by more than the readings'
///   resolution ([`UNSEEN_SLACK_NS`], [`UNSEEN_SLACK_PER_THREAD_NS`]):
///   threads seen by no edge ran in the window (rmp #321 FINDING 2840:
///   0.004 printed where the kernel gave 0.744). Without the
///   thread-creation probe, a window whose seen threads were off CPU for
///   longer than the unseen threads ran passes this check, and the unseen
///   threads' off-CPU time is missing from its share: the report's legend
///   states this limit.
///
/// # Errors
///
/// The reason the figure is unknown.
#[allow(clippy::cast_possible_wrap)]
pub fn run_off_ns(r: &crate::probes::Resources) -> Result<i64, String> {
    let f = r.framework.as_ref().map_err(Clone::clone)?;
    let o = r.off_cpu.as_ref().map_err(Clone::clone)?;
    let cpu_ns = r.cpu.as_ref().ok().map(|c| (c.user_us + c.sys_us) * 1_000);
    let mut unseen_off = 0i64;
    let mut unseen_span = 0u64;
    if let Ok(n) = r.spawns
        && n > o.ended + o.born
    {
        let missing = n - o.ended - o.born;
        let Some(cpu) = cpu_ns.filter(|_| o.unseen == missing) else {
            return Err(format!(
                "{missing} threads started and ended inside the window without reporting their \
                 off-CPU time (thread creations {n}; reported at their end {}; counted from their \
                 creation {}; lifetimes from the kernel's exit records {})",
                o.ended, o.born, o.unseen
            ));
        };
        let cpu_seen = o.span_ns.saturating_sub(o.total_ns()) as i64;
        unseen_off = o.unseen_ns as i64 - (cpu - cpu_seen);
        unseen_span = o.unseen_ns;
    }
    if let Some(cpu) = cpu_ns {
        let bound =
            o.span_ns + unseen_span + UNSEEN_SLACK_NS + o.others * UNSEEN_SLACK_PER_THREAD_NS;
        if cpu > bound as i64 {
            #[allow(clippy::cast_precision_loss)]
            let us = |ns: u64| ns as f64 / 1e3;
            return Err(format!(
                "process CPU {} µs exceeds the summed time of every thread seen in the window, \
                 {:.1} µs: threads that are not the framework's started and ended inside it, \
                 seen by no edge (probe.spawns=true times them from the kernel's task records)",
                cpu / 1_000,
                us(o.span_ns + unseen_span)
            ));
        }
    }
    Ok(o.total_ns() as i64 + unseen_off - f.waits_ns as i64)
}

/// The off-CPU share of a panel's runs with process CPU `cpu_us`
/// ([`off_cpu_checked`]), or why it is unavailable.
fn panel_off(p: &Panel, cpu_us: i64) -> Result<f64, String> {
    if let Some(e) = &p.off_unknown {
        return Err(format!("off-CPU time unknown: {e}"));
    }
    off_cpu_checked(cpu_us, p.off_ns)
}

/// Whether process CPU over an interval can be read as cores used: CPU
/// above `elapsed × hw_threads` is physically impossible, so it proves
/// that the interval is shorter than the resolution of process CPU
/// accounting (`getrusage`), and every CPU share of the task is then
/// unavailable (Reporting honesty, rule 3). `Err` holds the reason with
/// its figures; `hw_threads` `None` (unknown) leaves the figure as
/// computed. Pure.
///
/// # Errors
///
/// The CPU exceeds `elapsed × hw_threads`.
#[allow(clippy::cast_precision_loss)]
pub fn cpu_resolved(cpu_us: i64, elapsed_ns: u64, hw_threads: Option<u64>) -> Result<(), String> {
    match hw_threads {
        Some(t)
            if t > 0
                && cpu_us > 0
                && (cpu_us as u128) * 1000 > u128::from(elapsed_ns) * u128::from(t) =>
        {
            Err(format!(
                "process CPU {cpu_us} µs exceeds elapsed {:.3} µs × {t} hardware threads: the \
                 interval is below the resolution of process CPU accounting (getrusage); \
                 measure it in a batch {{ X > : N",
                elapsed_ns as f64 / 1e3
            ))
        }
        _ => Ok(()),
    }
}

/// Whether process CPU over runs of mean length `elapsed_ns / num_runs`
/// can be read at all: an empty interval already shows
/// `residual_cpu_us` of process CPU (the probe calibration), so a run
/// shorter than 100 times that residual, the rule TS-30 applies to every
/// probe cost, has CPU figures made of accounting resolution rather than
/// of the task (long-run step 3: `SetProp` at 0.000 s printed "on-CPU
/// 1272 % … lpg's own threads ran in parallel"). `Err` holds the reason
/// with its figures; an unknown or zero residual leaves the figure as
/// computed. Pure.
///
/// # Errors
///
/// The mean run is shorter than 100 × the residual.
#[allow(clippy::cast_precision_loss)]
pub fn cpu_above_floor(
    elapsed_ns: u64,
    num_runs: u64,
    residual_cpu_us: Option<i64>,
) -> Result<(), String> {
    match residual_cpu_us {
        Some(r) if r > 0 && num_runs > 0 => {
            let floor_ns = u128::from(r.unsigned_abs()) * 100 * 1000;
            let mean_ns = u128::from(elapsed_ns) / u128::from(num_runs);
            if mean_ns < floor_ns {
                Err(format!(
                    "the mean run, {:.3} µs, is shorter than 100 × the {r} µs of process CPU an \
                     empty interval shows (probe calibration): process CPU accounting \
                     (getrusage) cannot resolve it; measure it in a batch {{ X > : N",
                    mean_ns as f64 / 1e3
                ))
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// The reason the CPU shares of `p` are unavailable, if they are
/// ([`cpu_resolved`], [`cpu_above_floor`]).
fn cpu_unavailable(p: &Panel, s: &TaskStats, cpu_us: i64) -> Option<String> {
    cpu_resolved(cpu_us, s.elapsed_ns, p.hw_threads)
        .and_then(|()| cpu_above_floor(s.elapsed_ns, s.num_runs, p.cpu_residual_us))
        .err()
}

/// `x / records`. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn per_record(x: f64, records: u64) -> Option<f64> {
    (records > 0).then(|| x / records as f64)
}

/// Speedup T(1) / T(p). Pure.
#[must_use]
pub fn speedup(t1: f64, tp: f64) -> Option<f64> {
    (tp > 0.0).then(|| t1 / tp)
}

/// The Karp–Flatt serial fraction of speedup `s` on `p` processors. Pure.
#[must_use]
pub fn karp_flatt(s: f64, p: f64) -> Option<f64> {
    (p > 1.0 && s > 0.0).then(|| (1.0 / s - 1.0 / p) / (1.0 - 1.0 / p))
}

/// The exponent a stated time complexity gives in the input size n + m
/// (nodes plus edges, the size the growth panel fits against), when the
/// bound is a polynomial in `n` and `m` alone: `O(n + m)` → 1, `O(n²)` → 2,
/// `O(n · m)` → 2, `O((n + m) log n)` → 1 (log factors dropped), `O(n^1.14)`
/// → 1.14. `None` for any other symbol (a diameter `D`, iterations `I`, a
/// degree `Δ`, …), which no single exponent in n + m expresses. The
/// reading assumes that n and m grow in proportion across the sizes, as
/// they do in the size rounds of a subgraph or synthetic sweep. Pure.
#[must_use]
pub fn stated_exponent(text: &str) -> Option<f64> {
    let start = text.find("O(")? + 2;
    let mut depth = 1usize;
    let mut end = None;
    for (i, c) in text[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + i);
                    break;
                }
            }
            _ => {}
        }
    }
    poly_degree(&text[start..end?])
}

fn poly_degree(expr: &str) -> Option<f64> {
    // Log factors do not change the polynomial degree.
    let mut e = expr.to_owned();
    for l in ["log n", "log m", "log(n)", "log(m)", "log V", "log E"] {
        e = e.replace(l, "");
    }
    let mut terms = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in e.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            '+' if depth == 0 => {
                terms.push(&e[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    terms.push(&e[start..]);
    let mut best: Option<f64> = None;
    for t in terms {
        let d = term_degree(t.trim())?;
        best = Some(best.map_or(d, |b: f64| b.max(d)));
    }
    best
}

fn term_degree(t: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut rest = t.trim();
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', '·', '*']);
        if rest.is_empty() {
            break;
        }
        if let Some(inner) = rest.strip_prefix('(') {
            let mut depth = 1usize;
            let mut close = None;
            for (i, c) in inner.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let close = close?;
            total += poly_degree(&inner[..close])?;
            rest = &inner[close + 1..];
            continue;
        }
        let mut chars = rest.chars();
        let v = chars.next()?;
        if v != 'n' && v != 'm' {
            return None;
        }
        let after = chars.as_str();
        let (pow, used) = if let Some(r) = after.strip_prefix('²') {
            (2.0, after.len() - r.len())
        } else if let Some(r) = after.strip_prefix('³') {
            (3.0, after.len() - r.len())
        } else if let Some(r) = after.strip_prefix('^') {
            let digits: String = r
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            (digits.parse().ok()?, 1 + digits.len())
        } else {
            (1.0, 0)
        };
        // A variable is a whole word: `n` of `nodes` is not.
        let next = after[used..].chars().next();
        if next.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            return None;
        }
        total += pow;
        rest = &after[used..];
    }
    (total > 0.0).then_some(total)
}

/// The stated complexities of the Algorithm runs inside the sequences of a
/// named sweep (by time window of each sequence run), distinct, sorted;
/// two passes over the spool.
fn named_stated(run: &PerfRunData, points: &[SweepPoint]) -> Result<Vec<String>, String> {
    let seqs: Vec<&str> = points.iter().map(|(s, _, _)| s.as_str()).collect();
    let mut windows: Vec<(u64, u64)> = Vec::new();
    let mut recs = run.points().records();
    for rec in recs.by_ref() {
        let s = &rec.stats;
        if seqs.iter().any(|q| {
            s.name
                .strip_prefix(q)
                .is_some_and(|r| r.is_empty() || r.starts_with('_'))
        }) {
            windows.push((s.mono_start_ns, s.mono_end_ns));
        }
    }
    recs.finish()?;
    let mut out = std::collections::BTreeSet::new();
    let mut recs = run.points().records();
    for rec in recs.by_ref() {
        let s = &rec.stats;
        if !windows
            .iter()
            .any(|(a, b)| s.mono_start_ns >= *a && s.mono_end_ns <= *b)
        {
            continue;
        }
        if let Some(c) = rec
            .extras
            .as_ref()
            .and_then(|e| e.extras.texts.get("complexity"))
        {
            out.insert(c.clone());
        }
    }
    recs.finish()?;
    Ok(out.into_iter().collect())
}

/// The growth panel's comparison of a fitted exponent with the stated
/// complexity `stated` of the task (rmp #128 study table), as text.
#[must_use]
pub fn stated_text(stated: Option<&str>, fitted: Option<f64>) -> String {
    match stated {
        None => "stated complexity: none (not an Algorithm entry of the rmp #128 study table)"
            .to_owned(),
        Some(s) => match stated_exponent(s) {
            Some(k) => format!(
                "stated complexity {s} (rmp #128 study table): exponent {k} in the size n + m \
                 (log factors dropped; n and m assumed to grow together){}",
                fitted.map_or_else(String::new, |f| format!(
                    "; fitted − stated = {:+.3}",
                    f - k
                ))
            ),
            None => format!(
                "stated complexity {s} (rmp #128 study table): not a polynomial in n and m alone, \
                 so no single exponent to compare"
            ),
        },
    }
}

/// A least-squares line through log–log points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    /// The slope: the growth exponent.
    pub slope: f64,
    /// The intercept.
    pub intercept: f64,
    /// The slope's standard error; `None` below three points.
    pub se: Option<f64>,
    /// Points.
    pub n: usize,
}

/// The least-squares fit of ln y against ln x over `points` with x, y > 0;
/// `None` below two distinct x. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn fit_loglog(points: &[(f64, f64)]) -> Option<Fit> {
    let pts: Vec<(f64, f64)> = points
        .iter()
        .filter(|(x, y)| *x > 0.0 && *y > 0.0)
        .map(|(x, y)| (x.ln(), y.ln()))
        .collect();
    let n = pts.len();
    if n < 2 {
        return None;
    }
    let nf = n as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / nf;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / nf;
    let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if sxx == 0.0 {
        return None;
    }
    let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let slope = sxy / sxx;
    let intercept = my - slope * mx;
    let se = (n >= 3).then(|| {
        let ssr: f64 = pts
            .iter()
            .map(|p| (p.1 - (intercept + slope * p.0)).powi(2))
            .sum();
        (ssr / (nf - 2.0) / sxx).sqrt()
    });
    Some(Fit {
        slope,
        intercept,
        se,
        n,
    })
}

/// The framework threads that ran `s`: the distinct child thread paths
/// (`<path>.<exec>.<i>` of a parallel sequence, `<path>.b<k>.<n>` of a
/// background task) among the runs inside its interval, or 1. Pure.
#[must_use]
pub fn threads_of(s: &TaskStats, all: &[TaskStats]) -> u64 {
    let prefix = format!("{}.", s.thread);
    let mut set = std::collections::BTreeSet::new();
    for o in all {
        if o.mono_start_ns >= s.mono_start_ns
            && o.mono_end_ns <= s.mono_end_ns
            && let Some(rest) = o.thread.strip_prefix(&prefix)
        {
            let mut parts = rest.split('.');
            if let (Some(a), Some(b)) = (parts.next(), parts.next()) {
                set.insert(format!("{a}.{b}"));
            }
        }
    }
    (set.len() as u64).max(1)
}

/// What [`structure`] reads of a run: its thread path, depth and interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunShape {
    /// The thread path.
    pub thread: String,
    /// The depth in the tree.
    pub depth: usize,
    /// Start on `CLOCK_MONOTONIC`, ns.
    pub mono_start_ns: u64,
    /// End on `CLOCK_MONOTONIC`, ns.
    pub mono_end_ns: u64,
}

impl RunShape {
    /// The shape of `s`.
    #[must_use]
    pub fn of(s: &TaskStats) -> RunShape {
        RunShape {
            thread: s.thread.clone(),
            depth: s.depth,
            mono_start_ns: s.mono_start_ns,
            mono_end_ns: s.mono_end_ns,
        }
    }
}

/// What [`structure`] finds of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunStructure {
    /// Its framework threads, as [`threads_of`].
    pub threads: u64,
    /// Whether it is a sequence (a run of greater depth starts inside it
    /// on its thread, or it ran several threads).
    pub sequence: bool,
}

/// For each run of `stats` (in start order): its [`RunStructure`]. Each
/// child thread path is looked up by its parent path, so the cost is
/// O(*n* log *n*), not O(*n*²). Pure.
///
/// A run's off-CPU time is not derived from the shapes (rmp #308): the
/// runs of a framework thread do not cover its start-up and exit, which
/// its CPU holds; the probes measure it ([`crate::probes::offcpu`]).
#[must_use]
pub fn structure(stats: &[RunShape]) -> Vec<RunStructure> {
    // Parent thread path → (start, end, child thread id), by start.
    let mut kids: BTreeMap<&str, Vec<(u64, u64, &str)>> = BTreeMap::new();
    for o in stats {
        let segs: Vec<&str> = o.thread.rsplitn(3, '.').collect();
        if segs.len() == 3 {
            let parent = segs[2];
            let id = &o.thread[parent.len() + 1..];
            kids.entry(parent)
                .or_default()
                .push((o.mono_start_ns, o.mono_end_ns, id));
        }
    }
    for v in kids.values_mut() {
        v.sort_unstable();
    }
    // Next run on the same thread, in start order.
    let mut next_on: BTreeMap<&str, usize> = BTreeMap::new();
    let mut next = vec![None; stats.len()];
    for (i, o) in stats.iter().enumerate().rev() {
        next[i] = next_on.get(o.thread.as_str()).copied();
        next_on.insert(&o.thread, i);
    }
    stats
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let threads = kids.get(s.thread.as_str()).map_or(1, |v| {
                let lo = v.partition_point(|k| k.0 < s.mono_start_ns);
                let set: std::collections::BTreeSet<&str> = v[lo..]
                    .iter()
                    .take_while(|k| k.0 <= s.mono_end_ns)
                    .filter(|k| k.1 <= s.mono_end_ns)
                    .map(|k| k.2)
                    .collect();
                (set.len() as u64).max(1)
            });
            let child = next[i].is_some_and(|j| {
                let o = &stats[j];
                o.depth > s.depth
                    && o.mono_start_ns >= s.mono_start_ns
                    && o.mono_end_ns <= s.mono_end_ns
            });
            RunStructure {
                threads,
                sequence: threads > 1 || child,
            }
        })
        .collect()
}

/// The split of a task's elapsed time between the algorithm phases lpg
/// measured and the rest of the call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseSplit {
    /// Σ elapsed, Σ projection and Σ compute time of the runs, ns.
    pub elapsed_ns: f64,
    /// Σ projection time, ns.
    pub projection_ns: f64,
    /// Σ compute time, ns.
    pub compute_ns: f64,
    /// Projection / elapsed; `None` for 0 elapsed.
    pub projection_share: Option<f64>,
}

/// [`PhaseSplit`] of `elapsed_ns`, `projection_ns` and `compute_ns`, sums
/// over the same runs. Pure.
#[must_use]
pub fn phase_split(elapsed_ns: f64, projection_ns: f64, compute_ns: f64) -> PhaseSplit {
    PhaseSplit {
        elapsed_ns,
        projection_ns,
        compute_ns,
        projection_share: (elapsed_ns > 0.0).then(|| projection_ns / elapsed_ns),
    }
}

impl PhaseSplit {
    /// The shares, and the time outside both phases, per run over `runs`
    /// runs: elapsed − projection − compute, printed as computed (it can
    /// be below 0 if the phases overlap the probes' interval).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn text(&self, runs: u64) -> String {
        if self.elapsed_ns <= 0.0 {
            return "shares of elapsed: n/a (0 elapsed)".to_owned();
        }
        let other = self.elapsed_ns - self.projection_ns - self.compute_ns;
        format!(
            "of elapsed: projection {:.1} %, compute {:.1} %, outside both (bind, plan, result \
             rows, API) {:.1} % = {:.3} ms per run (elapsed − projection − compute)",
            100.0 * self.projection_ns / self.elapsed_ns,
            100.0 * self.compute_ns / self.elapsed_ns,
            100.0 * other / self.elapsed_ns,
            other / runs.max(1) as f64 / 1e6
        )
    }
}

/// The share of a serial sequence's elapsed time its children's measured
/// runs account for, and the rest: their unmeasured setup and tear-down
/// (`gql:` values, inputs) and the probes between them (report audit, rmp
/// #193: `107-overlap_50` ranked 16.3 s in the opportunity list while its
/// 50 measured calls took 0.17 ms each). `None` for a task, a parallel
/// sequence or a sequence with no completed run.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn children_text(p: &Panel) -> Option<String> {
    let (kids, own) = p.children_ns;
    if !p.sequence || own == 0 {
        return None;
    }
    let rest = own.saturating_sub(kids);
    Some(format!(
        "children: their measured runs are {:.1} % of the sequence's elapsed time; the other \
         {:.3} s are outside them (the children's unmeasured setup and tear-down, such as `gql:` \
         values, and the probes between runs)",
        100.0 * kids as f64 / own as f64,
        rest as f64 / 1e9
    ))
}

/// The CPUs this process may run on (its affinity mask and cgroup quota,
/// `std::thread::available_parallelism`); `None` when unknown.
#[must_use]
pub fn cpus_allowed() -> Option<u64> {
    std::thread::available_parallelism()
        .ok()
        .map(|n| n.get() as u64)
}

/// The note of a scaling point whose `p` exceeds the CPUs the process may
/// run on (`taskset`, a cgroup quota): its threads share fewer CPUs than
/// `p`, so S(p) is not a scaling result (report audit, rmp #193: a run
/// pinned to one CPU printed "serial fraction 1.12 at p = 16"). Empty
/// otherwise.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn above_cpus(p: f64, allowed: Option<u64>) -> String {
    match allowed {
        Some(n) if p > n as f64 => {
            format!(" [p above the {n} CPUs this process may run on: not a scaling result]")
        }
        _ => String::new(),
    }
}

/// Why the I/O wait time of a task is not reported: Linux counts it per
/// task only with delay accounting (`delayacct_blkio_ticks`, field 42 of
/// `/proc/<pid>/stat`, `Documentation/filesystems/proc.rst` § 1.2,
/// Table 1-4), which `kernel.task_delayacct` turns on.
#[must_use]
pub fn io_wait_unavailable() -> String {
    match std::fs::read_to_string("/proc/sys/kernel/task_delayacct") {
        Ok(v) if v.trim() == "0" => "unavailable: delay accounting is off \
            (/proc/sys/kernel/task_delayacct = 0; turning it on needs root); the off-CPU share and \
            the voluntary context switches include I/O waits"
            .to_owned(),
        Ok(_) => "not recorded: lpg-bench does not read delayacct_blkio_ticks; the off-CPU share \
                  and the voluntary context switches include I/O waits"
            .to_owned(),
        Err(e) => format!(
            "unavailable: /proc/sys/kernel/task_delayacct: {e}; the off-CPU share and the \
             voluntary context switches include I/O waits"
        ),
    }
}

/// The heap clause's disclosure of std's start-up allocations of
/// framework threads held in its figures (rmp #333, #337): their totals
/// over the task's runs, as the report's notes give them; empty when there
/// are none.
fn start_up_clause(a: &crate::probes::alloc::AllocDelta, runs: u64) -> String {
    match a.start_up() {
        Ok((n, b)) if n > 0 => format!(
            "; {} in its {runs} runs, in the heap figures, not subtracted",
            crate::report::start_up_text(n, b)
        ),
        Ok(_) => String::new(),
        Err(e) => format!("; {} ({e})", crate::report::START_UP_NA_NOTE),
    }
}

/// The memory and I/O line of a task's panel, per run: peak RSS, heap,
/// lpg's storage reads and writes by file kind, the process's bytes read
/// and written, spill bytes, I/O wait. Each figure whose source is
/// unavailable carries its reason.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn memory_io_text(s: &TaskStats, io_wait: &str) -> String {
    let runs = s.num_runs.max(1) as f64;
    let mut parts = Vec::new();
    parts.push(
        match (
            &s.resources.memory,
            crate::probes::procfs::peak_per_interval(),
        ) {
            (Ok(m), Ok(())) => format!(
                "peak RSS {:.1} MiB above the run's start, from {:.1} MiB at the start (VmHWM and \
             VmRSS of each run, mean)",
                m.peak_above_start_kib() as f64 / runs / 1024.0,
                m.start_rss_kib as f64 / runs / 1024.0
            ),
            (Ok(_), Err(e)) => format!("peak RSS n/a (VmHWM is the process's peak: {e})"),
            (Err(e), _) => format!("peak RSS n/a ({e})"),
        },
    );
    parts.push(match &s.resources.alloc {
        Ok(a) => {
            format!(
                "heap: {} B allocated in {} allocations, peak {} above the run's start, from \
             {} B live at the start; framework allocations inside the window {} B in \
             {} allocations (rmp #246, not in the figures before)",
                mean_text(a.bytes as f64 / runs),
                mean_text(a.count as f64 / runs),
                match a.peak_above_start_measured() {
                    Ok(p) => format!("{} B", mean_text(p as f64 / runs)),
                    Err(e) => format!("n/a ({e})"),
                },
                mean_text(a.start_bytes as f64 / runs),
                mean_text(a.framework_bytes as f64 / runs),
                mean_text(a.framework_count as f64 / runs),
            ) + &start_up_clause(a, s.num_runs.max(1))
        }
        Err(e) => format!("heap n/a ({e})"),
    });
    parts.push(match &s.resources.storage {
        Ok(st) => {
            let kinds: Vec<String> = crate::probes::storage::FileKind::ALL
                .iter()
                .zip(&st.kinds)
                .filter(|(_, k)| k.reads + k.writes + k.syncs > 0)
                .map(|(f, k)| {
                    format!(
                        "{} read {} B in {} reads, wrote {} B in {} writes, {} syncs",
                        f.name(),
                        mean_text(k.read_bytes as f64 / runs),
                        mean_text(k.reads as f64 / runs),
                        mean_text(k.write_bytes as f64 / runs),
                        mean_text(k.writes as f64 / runs),
                        mean_text(k.syncs as f64 / runs)
                    )
                })
                .collect();
            if kinds.is_empty() {
                "lpg storage: no read or write".to_owned()
            } else {
                format!("lpg storage: {}", kinds.join("; "))
            }
        }
        Err(e) => format!("lpg storage n/a ({e})"),
    });
    parts.push(match &s.resources.io {
        // rmp #314: process-wide, the framework's own reads included and
        // shown, never subtracted.
        Ok(io) => format!(
            "process (whole process, the framework's I/O included): rchar {} B (page cache or \
             disk; of it {} B in {} reads are the framework probes' own, and report tasks' \
             reads of the record spool are in it, not counted apart, rmp #327), syscr {}, \
             read_bytes {} B (disk), write_bytes {} B",
            mean_text(io.rchar as f64 / runs),
            mean_text(io.probe_rchar as f64 / runs),
            mean_text(io.probe_reads as f64 / runs),
            mean_text(io.syscr as f64 / runs),
            mean_text(io.read_bytes as f64 / runs),
            mean_text(io.write_bytes as f64 / runs)
        ),
        Err(e) => format!("process I/O n/a ({e})"),
    });
    parts.push(
        match s.resources.metrics.get(crate::cache::names::SPILL_BYTES) {
            Some(MetricDelta::Counter(v)) => {
                format!(
                    "spill {:.0} B (store.spill_bytes: spill files removed in the run)",
                    *v as f64 / runs
                )
            }
            Some(_) => "spill n/a (store.spill_bytes is not a counter)".to_owned(),
            None => "spill n/a (lpg emitted no store.spill_bytes)".to_owned(),
        },
    );
    parts.push(format!("I/O wait {io_wait}"));
    parts.join("; ")
}

/// Bytes of spill-file reads from which [`spill_reread`] reports them.
pub const SPILL_REREAD_MIN: u64 = 64 << 20;

/// The opportunity fact of a task that read its spill files (projection
/// arrays, sort runs) many times over: spill bytes read ≥
/// [`SPILL_REREAD_MIN`] and ≥ 10 × the spill bytes it wrote (report audit,
/// rmp #193: ALG-181 read 503 GB of spill files per run, served by the OS
/// page cache, while its pool verdict was `cached`). `None` otherwise.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn spill_reread(s: &TaskStats) -> Option<String> {
    let st = s.resources.storage.as_ref().ok()?;
    let i = crate::probes::storage::FileKind::ALL
        .iter()
        .position(|k| *k == crate::probes::storage::FileKind::Spill)?;
    let k = &st.kinds[i];
    if k.read_bytes < SPILL_REREAD_MIN || k.read_bytes < 10 * k.write_bytes {
        return None;
    }
    let runs = s.num_runs.max(1) as f64;
    let disk = s.resources.io.as_ref().map_or_else(
        |e| format!("n/a ({e})"),
        |io| format!("{} B", io.read_bytes),
    );
    Some(format!(
        "reads its spill files {} the bytes it wrote: {:.0} B in {:.0} reads per run, {:.0} B \
         written per run (lpg storage, spill kind); process read_bytes (disk) {disk} in all",
        if k.write_bytes == 0 {
            "with none of".to_owned()
        } else {
            format!("{:.0} ×", k.read_bytes as f64 / k.write_bytes as f64)
        },
        k.read_bytes as f64 / runs,
        k.reads as f64 / runs,
        k.write_bytes as f64 / runs
    ))
}

/// The exact sum and the count of a histogram metric's samples in a run
/// (rmp #247: the delta keeps the sum, so runs with several samples, such
/// as the `*Rounds` sequences, are split too).
///
/// # Errors
///
/// The metric is not a histogram.
pub fn hist_sum(
    m: &BTreeMap<String, MetricDelta>,
    name: &str,
) -> Result<Option<(u64, u64)>, String> {
    match m.get(name) {
        None => Ok(None),
        Some(MetricDelta::Histogram(h)) => Ok(Some((h.sum, h.count))),
        Some(_) => Err(format!("{name} is not a histogram")),
    }
}

/// Threads the process created per run (rmp #248), or why unavailable.
#[allow(clippy::cast_precision_loss)]
fn threads_created_text(s: &TaskStats) -> String {
    match &s.resources.spawns {
        Ok(n) => {
            let per = *n as f64 / s.num_runs.max(1) as f64;
            if s.shared {
                format!("{per:.1} (process-wide: shared with concurrent tasks)")
            } else {
                format!("{per:.1}")
            }
        }
        Err(e) => format!("n/a ({e})"),
    }
}

/// The panel of one task name.
#[derive(Debug, Clone)]
pub struct Panel {
    /// The task name.
    pub name: String,
    /// Whether it is a sequence.
    pub sequence: bool,
    /// The aggregate of its completed runs.
    pub stats: Option<TaskStats>,
    /// Off-CPU time, ns: Σ over its runs of the off-CPU time of the
    /// threads that ran in the run's window, less the time framework
    /// threads waited for one another in it (rmp #285, #308;
    /// [`crate::probes::offcpu`]).
    pub off_ns: i64,
    /// Why the off-CPU time of a run is unknown, if so.
    pub off_unknown: Option<String>,
    /// The extras of its runs, summed.
    pub extras: crate::ext::Extras,
    /// Runs whose extras were recorded.
    pub extras_runs: u64,
    /// Failed, refused and timed-out runs: run, outcome, message.
    pub failures: Vec<(u64, String, String)>,
    /// Σ elapsed of those runs, ns.
    pub failed_ns: u64,
    /// The cache diagnosis.
    pub cache: Option<Diagnosis>,
    /// The cache use (whether its pages were worth keeping).
    pub cache_use: Option<Diagnosis<Use>>,
    /// Phase lines.
    pub phases: Vec<String>,
    /// For a serial sequence: Σ elapsed of its children's completed runs
    /// (one level down, same thread) and Σ of its own elapsed over the
    /// same runs, ns.
    pub children_ns: (u64, u64),
    /// The share of its elapsed time in the algorithm projection build,
    /// when lpg's phase figures were recorded.
    pub projection_share: Option<f64>,
    /// Scaling points: p, T(p) Welford.
    pub scaling: Vec<(f64, Welford)>,
    /// The by-round settings shared by the rounds of [`Panel::scaling`]
    /// (empty when no other property changes by round).
    pub scaling_settings: Vec<String>,
    /// Growth points: n, mean elapsed, mean peak bytes.
    pub growth: Vec<(f64, f64, Option<f64>)>,
    /// The host's hardware threads, the bound of [`cpu_resolved`]
    /// (`None` when the fingerprint could not read them).
    pub hw_threads: Option<u64>,
    /// The process CPU of an empty interval, µs (probe calibration), the
    /// floor of [`cpu_above_floor`].
    pub cpu_residual_us: Option<i64>,
}

fn welford_text(w: &Welford) -> String {
    let sd = w
        .sd()
        .map_or_else(|| "n/a".to_owned(), |s| format!("{:.3}", s / 1e6));
    let cv = w
        .cv_pct()
        .map_or_else(|| "n/a".to_owned(), |c| format!("{c:.1}"));
    format!("{:.3} ± {sd} ms (n {}, cv {cv} %)", w.mean / 1e6, w.n)
}

/// The panels of every task name of the runs since the last `ClearStats`,
/// in order of first appearance.
///
/// # Errors
///
/// The run's records cannot be read.
pub fn panels(run: &PerfRunData) -> Result<Vec<Panel>, String> {
    // Two passes over the spool (rmp #124 FINDING): the shapes of every
    // run (thread, depth, interval: a few tens of bytes each), then the
    // records one at a time.
    let mut recs = run.points().records();
    let shapes: Vec<RunShape> = recs.by_ref().map(|r| RunShape::of(&r.stats)).collect();
    recs.finish()?;
    panels_of(run, &shapes)
}

/// [`panels`] from the shapes of the runs since the last `ClearStats`, in
/// start order, read by a pass the caller shares (rmp #335,
/// [`end_of_run`]).
fn panels_of(run: &PerfRunData, shapes: &[RunShape]) -> Result<Vec<Panel>, String> {
    let shape = structure(shapes);
    let t = Thresholds::from_config(&run.config()).ok();
    let mut out: Vec<Panel> = Vec::new();
    let mut by_round: BTreeMap<(String, usize), Welford> = BTreeMap::new();
    let mut scale_round: BTreeMap<(String, usize), Welford> = BTreeMap::new();
    let mut peak_by_round: BTreeMap<(String, usize), (u64, u64)> = BTreeMap::new();
    // Rounds with a run whose peak is not measured (rmp #275): a mean of
    // the others would not be the round's mean, so the round has none.
    let mut peak_unmeasured: std::collections::BTreeSet<(String, usize)> =
        std::collections::BTreeSet::new();
    let mut phase_err: BTreeMap<String, String> = BTreeMap::new();
    // Per name: Σ and samples of the projection duration, projection peak,
    // compute duration and compute peak metrics.
    let mut alg_phase: BTreeMap<String, [(u64, u64); 4]> = BTreeMap::new();
    let mut recs = run.points().records();
    // The serial sequence run open at each (thread, depth): its panel, end.
    // Records come in start order, a parent before its children.
    let mut open: BTreeMap<(String, usize), (usize, u64)> = BTreeMap::new();
    for (idx, rec) in recs.by_ref().enumerate() {
        let s = &rec.stats;
        // A run recorded after the first pass is in neither.
        let Some(&RunStructure { threads, sequence }) = shape.get(idx) else {
            break;
        };
        // A child's measured run counts for the serial sequence it ran in,
        // failed and timed-out runs included: their time is measured too
        // (`trees.alg`: two Steiner runs stopped at 600 s were counted as
        // time outside the children).
        if let Some(d) = s.depth.checked_sub(1)
            && let Some(&(pi, end)) = open.get(&(s.thread.clone(), d))
            && s.mono_end_ns <= end
        {
            out[pi].children_ns.0 += s.elapsed_ns;
        }
        let i = match out.iter().position(|p| p.name == s.name) {
            Some(i) => i,
            None => {
                out.push(Panel {
                    name: s.name.clone(),
                    sequence: false,
                    stats: None,
                    off_ns: 0,
                    off_unknown: None,
                    extras: crate::ext::Extras::default(),
                    extras_runs: 0,
                    failures: Vec::new(),
                    failed_ns: 0,
                    cache: None,
                    cache_use: None,
                    phases: Vec::new(),
                    children_ns: (0, 0),
                    projection_share: None,
                    scaling: Vec::new(),
                    scaling_settings: Vec::new(),
                    growth: Vec::new(),
                    hw_threads: run.environment().fingerprint.threads.clone().ok(),
                    cpu_residual_us: Some(run.calibration().residual_cpu_us),
                });
                out.len() - 1
            }
        };
        let p = &mut out[i];
        if s.outcome != Outcome::Ok {
            p.failed_ns += s.elapsed_ns;
            p.failures.push((
                s.run_num,
                s.outcome.kind().to_owned(),
                s.outcome.message().unwrap_or("").to_owned(),
            ));
            continue;
        }
        p.sequence |= sequence;
        if sequence && threads <= 1 {
            p.children_ns.1 += s.elapsed_ns;
            open.insert((s.thread.clone(), s.depth), (i, s.mono_end_ns));
        }
        // rmp #308: the off-CPU time of every thread that ran in the
        // window, less the time framework threads waited for one another
        // (rmp #285: not lpg's).
        match run_off_ns(&s.resources) {
            Ok(off) => p.off_ns += off,
            Err(e) => {
                p.off_unknown.get_or_insert(e);
            }
        }
        match &mut p.stats {
            Some(a) => a.add(s),
            None => p.stats = Some(s.clone()),
        }
        if let Some(e) = &rec.extras {
            p.extras.add(&e.extras);
            p.extras_runs += 1;
        }
        if let Some(r) = s.round {
            by_round
                .entry((s.name.clone(), r))
                .or_default()
                .merge(&s.elapsed);
            // Scaling compares whole jobs: a run that shared the process
            // with concurrent tasks (a clone of a parallel sequence, whose
            // run is one batch of the job) is no T(p) (long-run step 2:
            // `engine/commit.alg` printed S(2) = 16.6).
            if !s.shared {
                scale_round
                    .entry((s.name.clone(), r))
                    .or_default()
                    .merge(&s.elapsed);
            }
            // rmp #275: a peak below the counting resolution is not
            // measured, so it adds no value to its round's mean.
            match s
                .resources
                .alloc
                .as_ref()
                .map(|a| a.peak_above_start_measured())
            {
                Ok(Ok(p)) => {
                    let e = peak_by_round.entry((s.name.clone(), r)).or_default();
                    e.0 += p;
                    e.1 += 1;
                }
                _ => {
                    peak_unmeasured.insert((s.name.clone(), r));
                }
            }
        }
        // Algorithm phases of a CALL, from lpg's metrics.
        let m = &s.resources.metrics;
        let names = [
            "algorithm.projection.duration",
            "algorithm.projection.peak_bytes",
            "algorithm.compute.duration",
            "algorithm.compute.peak_bytes",
        ];
        for (j, n) in names.iter().enumerate() {
            match hist_sum(m, n) {
                Ok(Some((v, c))) => {
                    let e = &mut alg_phase.entry(s.name.clone()).or_default()[j];
                    e.0 = e.0.saturating_add(v);
                    e.1 += c;
                }
                Ok(None) => {}
                Err(e) => {
                    phase_err.entry(s.name.clone()).or_insert(e);
                }
            }
        }
    }
    recs.finish()?;
    for p in &mut out {
        let Some(s) = &p.stats else { continue };
        if let Some(t) = &t {
            p.cache = Some(diagnose_stats(s, t));
            p.cache_use = Some(cache_use_stats(s, t));
        }
        let runs = s.num_runs.max(1);
        #[allow(clippy::cast_precision_loss)]
        let per_run = |x: f64| x / runs as f64;
        let f = &p.extras.figures;
        if let Some(ns) = f.get("profile.time_ns") {
            #[allow(clippy::cast_precision_loss)]
            let outside = s.elapsed_ns as f64 - ns;
            p.phases.push(format!(
                "query execute (Σ operator time_ns of PROFILE) {:.3} ms per run; outside the \
                 operators (parse, bind, plan, API) {:.3} ms per run = elapsed − operator time",
                per_run(*ns) / 1e6,
                per_run(outside) / 1e6
            ));
        }
        if let Some(ns) = f.get("phase.projection_ns") {
            let computes = f.get("phase.computes").copied().unwrap_or(0.0);
            let cns = f.get("phase.compute_ns").copied().unwrap_or(0.0);
            #[allow(clippy::cast_precision_loss)]
            let split = phase_split(s.elapsed_ns as f64, *ns, cns);
            p.projection_share = split.projection_share;
            p.phases.push(format!(
                "algorithm projection {:.3} ms per run (peak {:.0} B); compute {} per computation \
                 (peak {:.0} B per run), {computes} computations (lpg::bench::algo Phase); {}",
                per_run(*ns) / 1e6,
                per_run(f.get("phase.projection_peak_bytes").copied().unwrap_or(0.0)),
                if computes > 0.0 {
                    format!("{:.3} ms", cns / computes / 1e6)
                } else {
                    "n/a (no computation)".to_owned()
                },
                per_run(f.get("phase.compute_peak_bytes").copied().unwrap_or(0.0)),
                split.text(runs),
            ));
        }
        // A phase task's own figures (above) already split it: the metric
        // line would only repeat its split.
        let own_split = f.contains_key("phase.projection_ns");
        if let Some(e) = phase_err.get(&p.name)
            && !own_split
        {
            p.phases.push(format!(
                "algorithm phases from the metrics: unavailable: {e}"
            ));
        } else if !own_split && let Some(v) = alg_phase.get(&p.name) {
            #[allow(clippy::cast_precision_loss)]
            let split = phase_split(s.elapsed_ns as f64, v[0].0 as f64, v[2].0 as f64);
            p.projection_share = split.projection_share;
            #[allow(clippy::cast_precision_loss)]
            let mean = |(sum, n): (u64, u64)| {
                if n == 0 {
                    "n/a (no sample)".to_owned()
                } else {
                    format!("{:.0} B", sum as f64 / n as f64)
                }
            };
            #[allow(clippy::cast_precision_loss)]
            p.phases.push(format!(
                "algorithm projection {:.3} ms per run ({} samples; peak {} per sample), \
                 compute {:.3} ms per run ({} samples; peak {} per sample) (sums of the \
                 metrics algorithm.projection.* and algorithm.compute.*); {}",
                per_run(v[0].0 as f64) / 1e6,
                v[0].1,
                mean(v[1]),
                per_run(v[2].0 as f64) / 1e6,
                v[2].1,
                mean(v[3]),
                split.text(runs),
            ));
        }
        // A query run without PROFILE: its time is not split, but the plan
        // cache says how many runs parsed, bound and planned (report audit,
        // rmp #193).
        if p.phases.is_empty() {
            let pc = |n: &str| match s.resources.metrics.get(n) {
                Some(MetricDelta::Counter(v)) => *v,
                _ => 0,
            };
            let (hits, misses) = (pc("query.plan_cache.hits"), pc("query.plan_cache.misses"));
            if hits + misses > 0 {
                p.phases.push(format!(
                    "query parse, bind and plan against execute: unavailable: the task ran without \
                     PROFILE (a PROFILE run splits it); plan cache {hits} hits, {misses} misses \
                     (query.plan_cache.*: a miss parses, binds and plans, a hit reuses the plan)"
                ));
            }
        }
        // Scaling over the rounds' `concurrency`, between rounds whose
        // other by-round settings are equal (a round of another
        // transaction size, say, is no T(1) for this one).
        let cfg = run.config();
        let mut groups: BTreeMap<Vec<String>, BTreeMap<u64, Welford>> = BTreeMap::new();
        for ((name, r), w) in &scale_round {
            if *name != p.name {
                continue;
            }
            let (c, settings) = comparable(run, &cfg, name, *r);
            if let Some(c) = c.and_then(|v| v.trim().parse::<u64>().ok()) {
                groups
                    .entry(settings)
                    .or_default()
                    .entry(c)
                    .or_default()
                    .merge(w);
            }
        }
        // The group with the most concurrency values, one with T(1)
        // first; the first in settings order on a tie.
        let (settings, by_p) = groups
            .into_iter()
            .max_by(|(ka, a), (kb, b)| {
                (a.contains_key(&1), a.len())
                    .cmp(&(b.contains_key(&1), b.len()))
                    .then_with(|| kb.cmp(ka))
            })
            .unwrap_or_default();
        p.scaling_settings = settings;
        let mut sizes: Vec<(f64, f64, Option<f64>)> = Vec::new();
        for ((name, r), w) in &by_round {
            if *name != p.name {
                continue;
            }
            growth_point(
                &mut sizes,
                run,
                &cfg,
                *r,
                w,
                peak_by_round
                    .get(&(name.clone(), *r))
                    .filter(|_| !peak_unmeasured.contains(&(name.clone(), *r))),
            );
        }
        p.scaling = by_p
            .into_iter()
            .map(|(c, w)| {
                #[allow(clippy::cast_precision_loss)]
                (c as f64, w)
            })
            .collect();
        p.growth = sizes;
    }
    Ok(out)
}

/// Adds the growth point of round `r` (helper of [`panels`]).
/// The `concurrency` of a run of `name` in round `r` and the other
/// settings that must be equal for two rounds to be compared: the by-round
/// properties in effect when the run was recorded (a later `SetProp`
/// changes the end-of-run ones), with the properties that only shape the
/// loaded graph (`graph.source`, `synthetic.*`, `sizes.*`) replaced by the
/// elements of the graph the round ran on, when a load recorded them. Every
/// family file sweeps sizes and caps by round besides `concurrency`, which
/// split each concurrency into a group of its own and left S(p) unreported
/// (report audit, rmp #193).
fn comparable(
    run: &PerfRunData,
    cfg: &crate::config::Config,
    name: &str,
    r: usize,
) -> (Option<String>, Vec<String>) {
    let (c, mut settings) = run.ext().settings_of(name, r).unwrap_or_else(|| {
        (
            cfg.get_str_in("concurrency", r).map(str::to_owned),
            cfg.round_settings_except("concurrency", r),
        )
    });
    if let Some(n) = run.ext().size_in_round(r) {
        settings.retain(|s| {
            let k = s.split('=').next().unwrap_or("");
            !(k == "graph.source" || k.starts_with("synthetic.") || k.starts_with("sizes."))
        });
        settings.push(format!("graph elements={n}"));
    }
    (c, settings)
}

fn growth_point(
    sizes: &mut Vec<(f64, f64, Option<f64>)>,
    run: &PerfRunData,
    cfg: &crate::config::Config,
    r: usize,
    w: &Welford,
    peak: Option<&(u64, u64)>,
) {
    // A subgraph sample whose size changes by round (rmp #207).
    if let Some(n) = crate::feeds::subgraph::size_in_round(run, cfg, r) {
        #[allow(clippy::cast_precision_loss)]
        let pk = peak.map(|(b, c)| *b as f64 / (*c).max(1) as f64);
        sizes.push((n, w.mean, pk));
        return;
    }
    // Only rounds where the source's size is a by-round property count:
    // a source fixed for the whole run gives one size.
    let by_round = ["graph.source", "synthetic.nodes", "synthetic.edges"]
        .iter()
        .any(|k| cfg.is_by_round(k));
    // The graph the round's tasks ran on, as its load recorded it: the
    // end-of-run properties can name another source, set by a later
    // `SetProp` (report audit, rmp #193: every family file's SizeRounds
    // printed no growth exponent).
    if by_round && let Some(n) = run.ext().size_in_round(r) {
        #[allow(clippy::cast_precision_loss)]
        let pk = peak.map(|(b, c)| *b as f64 / (*c).max(1) as f64);
        #[allow(clippy::cast_precision_loss)]
        sizes.push((n as f64, w.mean, pk));
        return;
    }
    if !by_round {
        return;
    }
    let src = crate::feeds::scale::source_in(cfg, r).ok().flatten();
    let size = if src.as_deref() == Some("synthetic") {
        let n: Option<f64> = cfg
            .get_str_in("synthetic.nodes", r)
            .and_then(|v| v.parse().ok());
        let e: Option<f64> = cfg
            .get_str_in("synthetic.edges", r)
            .and_then(|v| v.parse().ok());
        n.zip(e).map(|(n, e)| n + e)
    } else {
        src.and_then(|s| {
            crate::feeds::graph_source::GraphSource::open(run.datasets_dir(), &s)
                .ok()
                .map(|g| {
                    #[allow(clippy::cast_precision_loss)]
                    let x = (g.nodes + g.edges) as f64;
                    x
                })
        })
    };
    if let Some(n) = size {
        #[allow(clippy::cast_precision_loss)]
        let pk = peak.map(|(b, c)| *b as f64 / (*c).max(1) as f64);
        sizes.push((n, w.mean, pk));
    }
}

/// One point of a named-sequence sweep: the sequence, its size, and its
/// mean elapsed per repetition and mean peak bytes, or why they are
/// unavailable.
pub type SweepPoint = (String, f64, Result<(f64, Option<f64>), String>);

/// The sweeps of the properties `growth.sizes.<group>` (module
/// documentation): by group, its points, or the property's error.
#[must_use]
pub fn named_sweeps(run: &PerfRunData) -> Vec<(String, Result<Vec<SweepPoint>, String>)> {
    let props: Vec<(String, String)> = run
        .config()
        .resolved()
        .into_iter()
        .filter(|(k, _)| k.starts_with("growth.sizes."))
        .collect();
    if props.is_empty() {
        return Vec::new();
    }
    // Only the runs of the named sequences, from the spool (rmp #124
    // FINDING): `sweep_points` reads no other.
    let seqs: Vec<String> = props
        .iter()
        .flat_map(|(_, v)| {
            v.split(',')
                .filter_map(|i| i.trim().rsplit_once('@').map(|(s, _)| s.trim().to_owned()))
        })
        .collect();
    let mut stats = Vec::new();
    let mut recs = run.points().records();
    for rec in recs.by_ref() {
        if seqs.iter().any(|q| {
            rec.stats
                .name
                .strip_prefix(q.as_str())
                .is_some_and(|r| r.is_empty() || r.starts_with('_'))
        }) {
            stats.push(rec.stats);
        }
    }
    let read = recs.finish();
    props
        .into_iter()
        .map(|(k, v)| {
            let group = k["growth.sizes.".len()..].to_owned();
            let points = match &read {
                Ok(()) => sweep_points(&k, &v, &stats),
                Err(e) => Err(e.clone()),
            };
            (group, points)
        })
        .collect()
}

/// The repetitions a report name's suffix states: `<seq>_<N>…` gives N.
fn reps_of(rest: &str) -> u64 {
    rest.strip_prefix('_')
        .map(|r| {
            r.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|d| d.parse().ok())
        .unwrap_or(1)
}

fn sweep_points(key: &str, value: &str, stats: &[TaskStats]) -> Result<Vec<SweepPoint>, String> {
    let mut out = Vec::new();
    for item in value.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        let (seq, n) = item
            .rsplit_once('@')
            .ok_or_else(|| format!("{key}: {item:?} is not <sequence>@<size>"))?;
        let (seq, n) = (seq.trim(), n.trim());
        let size: f64 = n
            .parse()
            .ok()
            .filter(|x: &f64| x.is_finite() && *x > 0.0)
            .ok_or_else(|| format!("{key}: size {n:?} of {seq} is not a number > 0"))?;
        // The sequence's report name: the name, then `_N`, a rate, `_Par`.
        let names: std::collections::BTreeSet<&str> = stats
            .iter()
            .map(|s| s.name.as_str())
            .filter(|nm| {
                nm.strip_prefix(seq)
                    .is_some_and(|r| r.is_empty() || (r.starts_with('_') && !r.contains(' ')))
            })
            .collect();
        let point = match names.len() {
            0 => Err(format!("no run of a sequence named {seq}")),
            1 => {
                let name = *names.iter().next().expect("one");
                let reps = reps_of(&name[seq.len()..]).max(1);
                let mut w = Welford::default();
                let (mut peak, mut peaks, mut unmeasured) = (0u64, 0u64, false);
                for s in stats
                    .iter()
                    .filter(|s| s.name == name && s.outcome == Outcome::Ok)
                {
                    w.merge(&s.elapsed);
                    match s
                        .resources
                        .alloc
                        .as_ref()
                        .map(|a| a.peak_above_start_measured())
                    {
                        Ok(Ok(p)) => {
                            peak += p;
                            peaks += 1;
                        }
                        _ => unmeasured = true,
                    }
                }
                if w.n == 0 {
                    Err(format!("{name}: no completed run"))
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    Ok((
                        w.mean / reps as f64,
                        (peaks > 0 && !unmeasured).then(|| peak as f64 / peaks as f64),
                    ))
                }
            }
            _ => Err(format!(
                "several sequences match {seq}: {}",
                names.into_iter().collect::<Vec<_>>().join(", ")
            )),
        };
        out.push((seq.to_owned(), size, point));
    }
    Ok(out)
}

fn fmt_opt(x: Option<f64>, digits: usize) -> String {
    x.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.digits$}"))
}

/// The panel's per-record figures: name, value. `ovh` is the calibrated
/// counting overhead: the ns per record it adds sit beside the ns per
/// record (rmp #122 DECISION).
fn per_record_figures(
    s: &TaskStats,
    ovh: &Result<crate::probes::calibrate::AllocOverhead, String>,
) -> Vec<(&'static str, Result<f64, String>)> {
    let rec = s.records;
    let pr = |x: f64| per_record(x, rec).ok_or_else(|| "0 records".to_owned());
    let mut v: Vec<(&'static str, Result<f64, String>)> = Vec::new();
    #[allow(clippy::cast_precision_loss)]
    {
        v.push(("ns", pr(s.elapsed_ns as f64)));
        v.push((
            "ns of the counting allocator",
            match (ovh, &s.resources.alloc) {
                (Ok(o), Ok(a)) => pr(o.of(a.count, s.shared)),
                (Err(e), _) | (_, Err(e)) => Err(e.clone()),
            },
        ));
        match &s.resources.hw {
            Ok(h) => {
                for (i, (n, _)) in crate::probes::hw::EVENTS.iter().enumerate() {
                    v.push((n, pr(h.values[i].count as f64)));
                }
            }
            Err(e) => v.push(("hardware counters", Err(e.clone()))),
        }
        match &s.resources.alloc {
            Ok(a) => {
                v.push(("bytes allocated", pr(a.bytes as f64)));
                v.push(("allocations", pr(a.count as f64)));
            }
            Err(e) => v.push(("allocations", Err(e.clone()))),
        }
        match &s.resources.io {
            Ok(i) => v.push(("read_bytes", pr(i.read_bytes as f64))),
            Err(e) => v.push(("read_bytes", Err(e.clone()))),
        }
        match &s.resources.storage {
            Ok(c) => v.push(("Storage operations", pr(c.operations() as f64))),
            Err(e) => v.push(("Storage operations", Err(e.clone()))),
        }
    }
    v
}

fn ipc(s: &TaskStats) -> Result<f64, String> {
    let h = s.resources.hw.as_ref().map_err(Clone::clone)?;
    let (cyc, ins) = (h.values[0].count, h.values[1].count);
    crate::cache::ratio(ins, cyc).ok_or_else(|| "0 cycles".to_owned())
}

/// One entry of the opportunity list.
#[derive(Debug, Clone)]
pub struct Opportunity {
    /// The task name.
    pub task: String,
    /// Its total elapsed time, ns.
    pub cost_ns: u64,
    /// The text lines (facts and figures).
    pub lines: Vec<String>,
}

/// The dominant cause and its figures (module documentation). Pure on
/// the panel.
#[must_use]
pub fn dominant(p: &Panel) -> String {
    let Some(s) = &p.stats else {
        return "no completed run".to_owned();
    };
    let cpu = s.resources.cpu.as_ref().ok().map(|c| c.user_us + c.sys_us);
    if let Some(e) = cpu.and_then(|c| cpu_unavailable(p, s, c)) {
        return format!("CPU shares unavailable: {e}");
    }
    let off = cpu.map(|c| panel_off(p, c));
    let cores = cpu.and_then(|c| cores_used(c, s.elapsed_ns));
    let Some(off) = off else {
        return format!(
            "unavailable: {}",
            s.resources
                .cpu
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_else(|| "0 elapsed".into())
        );
    };
    if let Ok(off) = off
        && off > 0.5
    {
        let vcsw = s.resources.cpu.as_ref().map_or(0, |c| c.nvcsw);
        let (rb, rc) = s
            .resources
            .io
            .as_ref()
            .map_or((0, 0), |i| (i.read_bytes, i.rchar));
        let cache = p
            .cache
            .as_ref()
            .map(|d| match &d.verdict {
                Ok(v) => v.name().to_owned(),
                Err(e) => format!("n/a ({e})"),
            })
            .unwrap_or_else(|| "n/a".into());
        format!(
            "off-CPU {:.0} % of the threads' time: {vcsw} voluntary context switches, \
             read_bytes {rb} of rchar {rc}, cache {cache}",
            100.0 * off
        )
    } else {
        let ipc_t = ipc(s).map_or_else(|e| format!("n/a ({e})"), |v| format!("{v:.2}"));
        let miss = s
            .resources
            .hw
            .as_ref()
            .ok()
            .and_then(|h| crate::cache::ratio(h.values[3].count * 1000, h.values[1].count));
        // rmp #308: a share outside [0, 1] is never printed.
        let share = match &off {
            Ok(off) => format!("{:.0} % of the threads' time", 100.0 * (1.0 - off)),
            Err(e) => format!("(off-CPU share n/a: {e})"),
        };
        format!(
            "on-CPU {share} (cores used {}): IPC {ipc_t}, {} cache misses per 1 000 instructions",
            fmt_opt(cores, 2),
            fmt_opt(miss, 2)
        )
    }
}

/// The attribution section of the end-of-run report, its JSON, and the
/// opportunity list (module documentation).
#[must_use]
pub fn section(run: &PerfRunData) -> (String, Value, Vec<Opportunity>) {
    section_of(run, panels(run))
}

/// [`section`] from the panels.
fn section_of(
    run: &PerfRunData,
    panels: Result<Vec<Panel>, String>,
) -> (String, Value, Vec<Opportunity>) {
    let mut out = String::from("\n------------> Hot spot attribution (rmp #193)\n");
    let panels = match panels {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "unavailable: {e}");
            return (
                out,
                json!({ "type": "attribution", "unavailable": e }),
                Vec::new(),
            );
        }
    };
    out.push_str(
        "formulas: cores used = CPU / elapsed; off-CPU share = OFF / (CPU + OFF), OFF = Σ over \
         runs of the off-CPU time (time less CPU) of every thread that ran in the run's window: \
         its own thread, lpg's threads whose CPU advanced (the window each), and each framework \
         thread it started and ended (from when it became runnable to its last instruction), \
         less the time framework threads waited for one another (a parallel block's spawning \
         thread for its clones, a clone for the go and for the others' end, joins, a paced \
         block's sleeps between spawns; rmp #285, #308); CPU + OFF is the threads' summed \
         lifetimes, so the share is in [0, 1]; n/a for runs shared with concurrent runs and \
         runs in which a thread that is not the framework's started or ended; lpg's threads' CPU \
         clocks are read just outside the window, so a thread that ran only in the gaps between \
         those reads and the window's clocks (summed: edge_ns in the results) is counted for the \
         whole window, and what a counted thread ran in them is left out of OFF (rmp #331); a \
         thread that is \
         not the framework's and both starts and ends inside a window is seen by no edge: with \
         probe.spawns=true its lifetime comes from the kernel's FORK and EXIT records and its \
         off-CPU time is that lifetime less its CPU (the process's CPU less the seen threads'), \
         without it the share is n/a when the process's CPU exceeds the seen threads' summed \
         time, and when it does not, such threads' off-CPU time is missing and the share reads \
         low (rmp #323); without probe.spawns a framework thread's wait between its creation \
         and its first instruction is counted only when the kernel accounts it (run_delay; \
         measured 0 for 98 % of new threads, about 2 µs per thread missing from OFF, which \
         shows in blocks whose OFF less the waits is a few µs, such as rate-paced no-op \
         blocks; rmp #323); \
         per record = figure / records; IPC = instructions / cycles; S(p) = T(1) / \
         T(p); efficiency = S / p; Karp–Flatt e = (1/S − 1/p) / (1 − 1/p); growth = slope of ln \
         T against ln n (least squares, ± standard error). CPU is process-wide (DECISION 1571).\n",
    );
    let io_wait = io_wait_unavailable();
    let t = Thresholds::from_config(&run.config()).ok();
    let allowed = cpus_allowed();
    let mut tasks = Vec::new();
    let mut opps = Vec::new();
    let total: u64 = panels
        .iter()
        .filter(|p| !p.sequence)
        .filter_map(|p| p.stats.as_ref().map(|s| s.elapsed_ns))
        .sum();
    for p in &panels {
        let _ = writeln!(
            out,
            "  {}{}:",
            p.name,
            if p.sequence { " (sequence)" } else { "" }
        );
        let mut j = serde_json::Map::new();
        j.insert("task".into(), json!(p.name));
        j.insert("sequence".into(), json!(p.sequence));
        if let Some(s) = &p.stats {
            let cpu = s.resources.cpu.as_ref().ok().map(|c| c.user_us + c.sys_us);
            let unresolved = cpu.and_then(|c| cpu_unavailable(p, s, c));
            let cpu = if unresolved.is_some() { None } else { cpu };
            let cores = cpu.and_then(|c| cores_used(c, s.elapsed_ns));
            // rmp #308: a share outside [0, 1] is unavailable, with why.
            let off_r = cpu.map(|c| panel_off(p, c));
            let off = off_r.as_ref().and_then(|r| r.as_ref().ok().copied());
            let vcsw = s.resources.cpu.as_ref().ok().map(|c| c.nvcsw);
            let unavailable = |x: Option<f64>| {
                unresolved
                    .as_ref()
                    .map_or_else(|| fmt_opt(x, 3), |e| format!("n/a ({e})"))
            };
            let off_text = match &off_r {
                Some(Err(e)) if unresolved.is_none() => format!("n/a ({e})"),
                _ => unavailable(off),
            };
            if let Some(e) = &unresolved {
                j.insert("cpu_unavailable".into(), json!(e));
            }
            if let Some(Err(e)) = &off_r {
                j.insert("off_cpu_unavailable".into(), json!(e));
            }
            // rmp #325: the writers' retry back-off sleep, inside the
            // window, beside the elapsed time and never subtracted.
            let slept = p
                .extras
                .figures
                .get(crate::tasks::ingest::RETRY_SLEEP_MS)
                .map(|ms| {
                    #[allow(clippy::cast_precision_loss)]
                    let per = ms / p.extras_runs.max(1) as f64;
                    let ms_text = mean_text(per);
                    j.insert("retry_sleep_ms_per_run".into(), json!(per));
                    format!(
                        " (of which {ms_text} ms retry back-off sleep: lpg-bench's retry policy, \
                         after the Neo4j Java driver's, inside the window, not subtracted, rmp \
                         #325)"
                    )
                })
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    elapsed per run {}{slept}; records {}; cores used {}; threads created per \
                 run {}; off-CPU share {} (voluntary context switches {}){}",
                welford_text(&s.elapsed),
                s.records,
                unavailable(cores),
                threads_created_text(s),
                off_text,
                vcsw.map_or_else(|| "n/a".into(), |v| v.to_string()),
                if s.shared {
                    "; shared with concurrent tasks"
                } else {
                    ""
                }
            );
            let mut pr_line = Vec::new();
            let mut prj = serde_json::Map::new();
            for (n, v) in per_record_figures(s, &run.calibration().alloc_overhead) {
                match v {
                    Ok(x) => {
                        pr_line.push(format!("{n} {x:.2}"));
                        prj.insert(n.into(), json!(x));
                    }
                    Err(e) => {
                        pr_line.push(format!("{n} n/a ({e})"));
                        prj.insert(n.into(), json!({ "unavailable": e }));
                    }
                }
            }
            let ipc_v = ipc(s);
            let _ = writeln!(
                out,
                "    per record: {}; IPC {}",
                pr_line.join(", "),
                ipc_v
                    .as_ref()
                    .map_or_else(|e| format!("n/a ({e})"), |v| format!("{v:.2}"))
            );
            for ph in &p.phases {
                let _ = writeln!(out, "    phase: {ph}");
            }
            if let Some(t) = children_text(p) {
                let _ = writeln!(out, "    {t}");
            }
            let mem_io = memory_io_text(s, &io_wait);
            let _ = writeln!(out, "    memory and I/O per run: {mem_io}");
            j.insert("memory_io".into(), json!(mem_io));
            // Every figure the task recorded itself (the PROFILE counters,
            // lpg's phase figures, unchecked reads), per run: without this
            // line only `profile.time_ns` reached the report (rmp #120
            // FINDING).
            if !p.extras.figures.is_empty() {
                #[allow(clippy::cast_precision_loss)]
                let runs = p.extras_runs.max(1) as f64;
                let figs: Vec<String> = p
                    .extras
                    .figures
                    .iter()
                    .map(|(k, v)| format!("{k} {}", mean_text(v / runs)))
                    .collect();
                let _ = writeln!(
                    out,
                    "    task figures per run ({} runs): {}",
                    p.extras_runs,
                    figs.join(", ")
                );
                j.insert(
                    "task_figures_per_run".into(),
                    json!(
                        p.extras
                            .figures
                            .iter()
                            .map(|(k, v)| (k.clone(), v / runs))
                            .collect::<BTreeMap<_, _>>()
                    ),
                );
            }
            if let Some(d) = &p.cache {
                let _ = writeln!(
                    out,
                    "    cache: {}",
                    match &d.verdict {
                        Ok(v) => format!("{} [rule: {}]", v.name(), d.rule),
                        Err(e) => format!("n/a: {e}"),
                    }
                );
            }
            if let Some(u) = &p.cache_use {
                let _ = writeln!(
                    out,
                    "    cache use: {}",
                    match &u.verdict {
                        Ok(v) => format!(
                            "{}: {} [rule: {}; {}]",
                            v.name(),
                            v.meaning(),
                            u.rule,
                            u.figures
                        ),
                        Err(e) => format!("n/a: {e}"),
                    }
                );
            }
            let mut sc = Vec::new();
            if !p.scaling.is_empty() && !p.scaling_settings.is_empty() {
                let _ = writeln!(
                    out,
                    "    scaling over the rounds with {} (runs shared with concurrent tasks \
                     excluded)",
                    p.scaling_settings.join(", ")
                );
            }
            if let Some((_, t1)) = p.scaling.iter().find(|(c, _)| *c == 1.0) {
                for (c, w) in &p.scaling {
                    let s_p = speedup(t1.mean, w.mean);
                    let eff = s_p.map(|s| s / c);
                    let e = s_p.and_then(|s| karp_flatt(s, *c));
                    let _ = writeln!(
                        out,
                        "    scaling p {c}: T {}; S {}; efficiency {}; Karp–Flatt e {}{}",
                        welford_text(w),
                        fmt_opt(s_p, 3),
                        fmt_opt(eff, 3),
                        fmt_opt(e, 3),
                        above_cpus(*c, allowed)
                    );
                    sc.push(
                        json!({ "p": c, "t_mean_ns": w.mean, "t_sd_ns": w.sd(), "n": w.n,
                        "speedup": s_p, "efficiency": eff, "karp_flatt": e }),
                    );
                }
            } else if !p.scaling.is_empty() {
                out.push_str("    scaling: unavailable: no round with concurrency = 1 (T(1))\n");
            }
            let fit_t = fit_loglog(&p.growth.iter().map(|g| (g.0, g.1)).collect::<Vec<_>>());
            let fit_m = fit_loglog(
                &p.growth
                    .iter()
                    .filter_map(|g| g.2.map(|m| (g.0, m)))
                    .collect::<Vec<_>>(),
            );
            let fit_text = |f: Option<Fit>| {
                f.map_or_else(
                    || "n/a (fewer than two distinct sizes)".to_owned(),
                    |f| format!("{:.3} ± {} ({} sizes)", f.slope, fmt_opt(f.se, 3), f.n),
                )
            };
            let stated = p.extras.texts.get("complexity").map(String::as_str);
            if !p.growth.is_empty() {
                let _ = writeln!(
                    out,
                    "    growth exponent: time {}, peak memory {}; {}",
                    fit_text(fit_t),
                    fit_text(fit_m),
                    stated_text(stated, fit_t.map(|f| f.slope))
                );
            }
            j.insert("elapsed_mean_ns".into(), json!(s.elapsed.mean));
            j.insert("elapsed_sd_ns".into(), json!(s.elapsed.sd()));
            j.insert("n".into(), json!(s.elapsed.n));
            j.insert("records".into(), json!(s.records));
            j.insert("cores_used".into(), json!(cores));
            j.insert(
                "threads_created_per_run".into(),
                match &s.resources.spawns {
                    #[allow(clippy::cast_precision_loss)]
                    Ok(n) => json!(*n as f64 / s.num_runs.max(1) as f64),
                    Err(e) => json!({ "unavailable": e }),
                },
            );
            j.insert("off_cpu_share".into(), json!(off));
            j.insert("vcsw".into(), json!(vcsw));
            j.insert("per_record".into(), Value::Object(prj));
            j.insert("ipc".into(), json!(ipc_v.ok()));
            j.insert("phases".into(), json!(p.phases));
            j.insert(
                "cache".into(),
                json!(
                    p.cache
                        .as_ref()
                        .and_then(|d| d.verdict.as_ref().ok().map(|v| v.name()))
                ),
            );
            j.insert(
                "cache_use".into(),
                json!(
                    p.cache_use
                        .as_ref()
                        .and_then(|d| d.verdict.as_ref().ok().map(|v| v.name()))
                ),
            );
            j.insert("projection_share".into(), json!(p.projection_share));
            j.insert("scaling".into(), json!(sc));
            j.insert("scaling_settings".into(), json!(p.scaling_settings));
            j.insert(
                "growth".into(),
                json!({
                    "time": fit_t.map(|f| json!({ "slope": f.slope, "se": f.se, "n": f.n })),
                    "memory": fit_m.map(|f| json!({ "slope": f.slope, "se": f.se, "n": f.n })),
                    "stated_complexity": stated,
                    "stated_exponent": stated.and_then(stated_exponent),
                }),
            );
            j.insert("shared".into(), json!(s.shared));
            let mut lines = vec![dominant(p)];
            #[allow(clippy::cast_precision_loss)]
            if let Ok(a) = &s.resources.alloc
                && s.records > 0
            {
                lines.push(format!(
                    "{:.0} B allocated per record ({:.2} allocations per record; framework \
                     allocations inside the window, not counted there: {:.0} B, {:.2} per \
                     record; {})",
                    a.bytes as f64 / s.records as f64,
                    a.count as f64 / s.records as f64,
                    a.framework_bytes as f64 / s.records as f64,
                    a.framework_count as f64 / s.records as f64,
                    match run.calibration().alloc_overhead_of(a.count, s.shared) {
                        Ok(ns) => format!(
                            "the counting allocator adds about {:.0} ns per record",
                            ns / s.records as f64
                        ),
                        Err(e) => format!("counting overhead unavailable: {e}"),
                    }
                ));
            }
            if let Some((c, w)) = p.scaling.last()
                && let Some((_, t1)) = p.scaling.iter().find(|(c, _)| *c == 1.0)
                && *c > 1.0
                && let Some(sp) = speedup(t1.mean, w.mean)
            {
                lines.push(format!(
                    "serial fraction {} at p = {c} (speedup {sp:.2}){}",
                    fmt_opt(karp_flatt(sp, *c), 2),
                    above_cpus(*c, allowed)
                ));
            }
            if let Some(f) = fit_t {
                lines.push(format!(
                    "growth exponent {:.2} ± {} over {} sizes; {}",
                    f.slope,
                    fmt_opt(f.se, 2),
                    f.n,
                    stated_text(stated, Some(f.slope))
                ));
            }
            if let Some(d) = &p.cache
                && let Ok(v) = d.verdict
            {
                lines.push(format!("cache {} ({})", v.name(), d.figures));
            }
            if let Some(u) = &p.cache_use
                && let Ok(v) = u.verdict
                && v == Use::EvictedUnused
            {
                lines.push(format!(
                    "cache use {}: {} ({})",
                    v.name(),
                    v.meaning(),
                    u.figures
                ));
            }
            if let Some(sh) = p.projection_share
                && sh >= 0.5
            {
                lines.push(format!(
                    "the algorithm projection build is {:.1} % of the elapsed time",
                    100.0 * sh
                ));
            }
            #[allow(clippy::cast_precision_loss)]
            if let Ok(io) = &s.resources.io
                && let Some(t) = &t
                && io.read_bytes as f64 > t.disk_min * io.rchar as f64
            {
                lines.push(format!(
                    "reads {} B from disk (read_bytes) of {} B read (rchar)",
                    io.read_bytes, io.rchar
                ));
            }
            if let Some(f) = spill_reread(s) {
                lines.push(f);
            }
            #[allow(clippy::cast_precision_loss)]
            if p.children_ns.1 > 0
                && (p.children_ns.0 as f64) < 0.5 * p.children_ns.1 as f64
                && let Some(t) = children_text(p)
            {
                lines.push(t);
            }
            #[allow(clippy::cast_precision_loss)]
            if let Ok(m) = &s.resources.memory {
                lines.push(format!(
                    "peak RSS {:.1} MiB per run (VmHWM)",
                    m.hwm_kib as f64 / s.num_runs.max(1) as f64 / 1024.0
                ));
            }
            if !p.failures.is_empty() {
                lines.push(format!(
                    "{} failed, refused or timed-out runs",
                    p.failures.len()
                ));
            }
            // A timed-out run is listed with its elapsed time and limit.
            for (n, k, m) in p.failures.iter().filter(|f| f.1 == "timed out") {
                lines.push(format!("run {n} {k}: {m}"));
            }
            opps.push(Opportunity {
                task: p.name.clone(),
                cost_ns: s.elapsed_ns,
                lines,
            });
        } else {
            out.push_str("    no completed run\n");
        }
        for (n, k, m) in &p.failures {
            let _ = writeln!(out, "    run {n}: {k}: {m}");
        }
        j.insert(
            "failures".into(),
            json!(
                p.failures
                    .iter()
                    .map(|(n, k, m)| json!({ "run": n, "outcome": k, "message": m }))
                    .collect::<Vec<_>>()
            ),
        );
        if p.stats.is_none() && !p.failures.is_empty() {
            opps.push(Opportunity {
                task: p.name.clone(),
                // A task that never completed ranks by the time its failed
                // and timed-out runs took.
                cost_ns: p.failed_ns,
                lines: p
                    .failures
                    .iter()
                    .map(|(n, k, m)| format!("run {n} {k}: {m}"))
                    .collect(),
            });
        }
        tasks.push(Value::Object(j));
    }
    // Growth over named-sequence sweeps (`growth.sizes.<group>`).
    let mut named = Vec::new();
    for (group, r) in named_sweeps(run) {
        let _ = writeln!(out, "  growth over named sequences {group}:");
        match r {
            Err(e) => {
                let _ = writeln!(out, "    unavailable: {e}");
                named.push(json!({ "group": group, "unavailable": e }));
            }
            Ok(points) => {
                let mut pj = Vec::new();
                for (seq, n, p) in &points {
                    match p {
                        Ok((t, pk)) => {
                            let _ = writeln!(
                                out,
                                "    {seq}: n {n}; {:.3} ms per repetition; peak {}",
                                t / 1e6,
                                pk.map_or_else(|| "n/a".to_owned(), |b| format!("{b:.0} B"))
                            );
                            pj.push(json!({ "sequence": seq, "n": n, "t_mean_ns": t, "peak_bytes": pk }));
                        }
                        Err(e) => {
                            let _ = writeln!(out, "    {seq}: n {n}; unavailable: {e}");
                            pj.push(json!({ "sequence": seq, "n": n, "unavailable": e }));
                        }
                    }
                }
                let ok: Vec<(f64, f64, Option<f64>)> = points
                    .iter()
                    .filter_map(|(_, n, p)| p.as_ref().ok().map(|(t, pk)| (*n, *t, *pk)))
                    .collect();
                let fit_t = fit_loglog(&ok.iter().map(|g| (g.0, g.1)).collect::<Vec<_>>());
                let fit_m = fit_loglog(
                    &ok.iter()
                        .filter_map(|g| g.2.map(|m| (g.0, m)))
                        .collect::<Vec<_>>(),
                );
                let txt = |f: Option<Fit>| {
                    f.map_or_else(
                        || "n/a (fewer than two sizes with a figure)".to_owned(),
                        |f| format!("{:.3} ± {} ({} sizes)", f.slope, fmt_opt(f.se, 3), f.n),
                    )
                };
                let (stated, stated_err) = match named_stated(run, &points) {
                    Ok(v) => (v, None),
                    Err(e) => (Vec::new(), Some(e)),
                };
                let _ = writeln!(
                    out,
                    "    growth exponent: time {}, peak memory {}; {}",
                    txt(fit_t),
                    txt(fit_m),
                    if let Some(e) = &stated_err {
                        format!("stated complexity: unavailable: {e}")
                    } else if stated.is_empty() {
                        "stated complexity: none (no Algorithm entry of the rmp #128 study table ran \
                         in these sequences)"
                            .to_owned()
                    } else {
                        format!(
                            "stated complexity of the entries run (rmp #128 study table): {}; the size \
                             is the value growth.sizes gives, so the exponent compares with the bound's \
                             exponent in that size",
                            stated.join("; ")
                        )
                    }
                );
                named.push(json!({
                    "group": group,
                    "stated_complexity": stated,
                    "points": pj,
                    "time": fit_t.map(|f| json!({ "slope": f.slope, "se": f.se, "n": f.n })),
                    "memory": fit_m.map(|f| json!({ "slope": f.slope, "se": f.se, "n": f.n })),
                }));
            }
        }
    }
    opps.sort_by_key(|a| std::cmp::Reverse(a.cost_ns));
    let off_cpu = hot::off_cpu_status();
    let _ = writeln!(
        out,
        "off-CPU stacks: {}",
        match &off_cpu {
            Ok(()) => "the host allows perf sched without root, but lpg-bench does not record \
                       off-CPU stacks yet"
                .to_owned(),
            Err(e) => format!("unavailable: {e}"),
        }
    );
    let json = json!({
        "type": "attribution",
        "tasks": tasks,
        "total_task_elapsed_ns": total,
        "named_growth": named,
        "opportunities": opps.iter().enumerate().map(|(i, o)| json!({
            "rank": i + 1, "task": o.task, "cost_ns": o.cost_ns, "facts": o.lines,
        })).collect::<Vec<_>>(),
        "off_cpu_stacks": off_cpu.err(),
    });
    (out, json, opps)
}

/// The opportunity list as text; `top` gives the top functions or
/// allocation sites of a task, when a profile was taken.
#[must_use]
pub fn render_opportunities(
    opps: &[(String, u64, Vec<String>)],
    top: &dyn Fn(&str) -> Option<Vec<String>>,
    hint: &str,
) -> String {
    let mut out = String::from(
        "\n------------> Opportunity list (tasks by total elapsed time; facts only, no fix; a \
         sequence includes its children)\n",
    );
    if opps.is_empty() {
        out.push_str("  no task recorded statistics\n");
    }
    for (i, (task, cost, lines)) in opps.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let _ = writeln!(out, "  {}. {task}: {:.3} s", i + 1, *cost as f64 / 1e9);
        for l in lines {
            let _ = writeln!(out, "     - {l}");
        }
        match top(task) {
            Some(t) if !t.is_empty() => {
                let _ = writeln!(out, "     - top: {}", t.join("; "));
            }
            _ => {
                let _ = writeln!(out, "     - top functions: {hint}");
            }
        }
    }
    out
}

/// The cache diagnosis ([`crate::cache::section`]) and the attribution
/// ([`section`]) of the end of a run, from one pass over the spool that
/// feeds the cache sums and the shapes of the attribution's panels, which
/// the two sections read in separate passes before (rmp #335); the
/// output is the same as theirs (tested).
#[must_use]
pub fn sections(run: &PerfRunData) -> ((String, Value), (String, Value, Vec<Opportunity>)) {
    let mut cache = crate::cache::Sums::default();
    let mut shapes: Vec<RunShape> = Vec::new();
    let mut recs = run.points().archive_records();
    for rec in recs.by_ref() {
        // The panels read the runs since the last `ClearStats`
        // (`Points::records`).
        if rec.current {
            shapes.push(RunShape::of(&rec.stats));
        }
        cache.take(rec);
    }
    let read = recs.finish();
    let c = crate::cache::section_of(run, cache, read.clone());
    let panels = read.and_then(|()| panels_of(run, &shapes));
    drop(shapes);
    (c, section_of(run, panels))
}

/// The end-of-run sections: cache diagnosis, attribution and the
/// opportunity list, printed and kept for the results file.
pub fn end_of_run(run: &PerfRunData) {
    if let Some((rtext, rjson)) = crate::ext::read_checks_section(run) {
        run.log(&rtext);
        run.push_report(rjson);
    }
    let ((ctext, cjson), (atext, ajson, opps)) = sections(run);
    run.log(&ctext);
    run.push_report(cjson);
    run.log(&atext);
    run.push_report(ajson);
    let hint = if std::env::var_os(crate::ext::PROFILED).is_some() {
        "in the profile post-processing after this run"
    } else {
        "unavailable: run with --profile cpu (functions) or --profile heap (allocation sites)"
    };
    let list: Vec<(String, u64, Vec<String>)> = opps
        .into_iter()
        .map(|o| (o.task, o.cost_ns, o.lines))
        .collect();
    run.log(&render_opportunities(&list, &|_| None, hint));
}
