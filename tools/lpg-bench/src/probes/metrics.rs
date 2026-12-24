//! The `MetricsSink` aggregator (TS-30 Benchmark framework, Measurement
//! model; rmp #115): sums lpg's counters, keeps its gauges, and gives
//! their change and the histogram samples of each measured interval
//! (names in lpg's `src/obs/mod.rs`).
//!
//! **Lookups** (rmp #266). lpg calls the sink with `&'static str` names
//! on every counter update, inside its own threads and the measured
//! intervals. Each name resolves once to its slot; later calls find the
//! slot in a fixed table keyed by the string's address and length, read
//! with one acquire load per probe (`OnceLock::get`) and no lock: a
//! metric handle resolved once and kept, as the Prometheus Go client
//! advises for `GetMetricWithLabelValues` ("keeping the Counter for later
//! use is possible (and should be considered if performance is
//! critical)", `prometheus/counter.go`). Two copies of one name at different addresses
//! resolve to the same slot through the name map, which the first call of
//! each address takes under a mutex. The first call's allocations are
//! counted as the framework's ([`super::alloc::framework`]).
//!
//! **Histograms** (rmp #247, #263). The aggregator keeps no histogram of
//! its own: each open measurement interval registers a window, and every
//! sample lpg records goes to the windows open at that moment: one push of
//! the raw value per window, under one lock. A window folds each batch of
//! [`FOLD`] raw values, and the rest at its close, into an exact sum and
//! HdrHistogram buckets at 3 significant digits (those of
//! `hdrhistogram::Histogram::new(3)`). An interval therefore
//! costs no histogram copy at its start or end (before, both ends cloned
//! every histogram and the end cloned it again to subtract: 39-51 % of the
//! probe CPU, rmp #258 FINDING F6), and its delta keeps the sum and the
//! buckets, so that deltas merge exactly on aggregation and percentiles of
//! an aggregate are those of the merged samples (rmp #259 FINDING FD9).
//! Percentiles follow `Histogram::value_at_quantile` exactly (the highest
//! value equivalent to the bucket that reaches the quantile's count), and
//! are printed within the exact smallest and largest samples, which each
//! delta keeps and merges (rmp #292); the printed maximum is the exact
//! largest sample. Bookkeeping in lpg's threads is counted as the
//! framework's allocations.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use hdrhistogram::Histogram;

/// Slots of the address-keyed lookup table (a power of two); lpg defines
/// fewer than 200 metric names.
const CACHE: usize = 1024;

/// Slots probed from a name's hash before the slow path.
const PROBES: usize = 8;

/// A cached slot: the name's address and length, and the slot.
type Entry<T> = OnceLock<(usize, usize, Arc<T>)>;

/// One kind of metric slot by name, with the lock-free address cache.
struct Table<T> {
    by_name: Mutex<BTreeMap<&'static str, Arc<T>>>,
    cache: Box<[Entry<T>]>,
}

impl<T> Default for Table<T> {
    fn default() -> Table<T> {
        Table {
            by_name: Mutex::new(BTreeMap::new()),
            cache: (0..CACHE).map(|_| OnceLock::new()).collect(),
        }
    }
}

/// A slot found in the cache (borrowed) or on the slow path (owned).
enum Slot<'a, T> {
    Cached(&'a T),
    Owned(Arc<T>),
}

impl<T> std::ops::Deref for Slot<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Slot::Cached(t) => t,
            Slot::Owned(t) => t,
        }
    }
}

fn hash(addr: usize) -> usize {
    // Fibonacci hashing of the address (Knuth, TAOCP vol. 3, § 6.4).
    (addr as u64 >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize
}

impl<T: Default> Table<T> {
    fn get(&self, name: &'static str) -> Slot<'_, T> {
        self.get_with(name, |_| T::default())
    }
}

impl<T> Table<T> {
    /// The slot of `name`, made by `make` the first time (under the name
    /// map's lock, so once per name).
    fn get_with(&self, name: &'static str, make: impl FnOnce(&'static str) -> T) -> Slot<'_, T> {
        let key = (name.as_ptr() as usize, name.len());
        let h = hash(key.0);
        for i in 0..PROBES {
            match self.cache[(h.wrapping_add(i)) & (CACHE - 1)].get() {
                Some((a, l, v)) if (*a, *l) == key => return Slot::Cached(v),
                Some(_) => {}
                None => break,
            }
        }
        self.slow(name, key, h, make)
    }

    #[cold]
    fn slow(
        &self,
        name: &'static str,
        key: (usize, usize),
        h: usize,
        make: impl FnOnce(&'static str) -> T,
    ) -> Slot<'_, T> {
        let _fw = super::alloc::framework();
        let v = Arc::clone(
            self.by_name
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name)
                .or_insert_with(|| Arc::new(make(name))),
        );
        for i in 0..PROBES {
            let e = &self.cache[(h.wrapping_add(i)) & (CACHE - 1)];
            let (a, l, c) = e.get_or_init(|| (key.0, key.1, Arc::clone(&v)));
            if (*a, *l) == key {
                return Slot::Cached(c);
            }
        }
        // Every probed slot holds another address: served from the map.
        Slot::Owned(v)
    }

    fn contains(&self, name: &str) -> bool {
        self.by_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(name)
    }

    fn read(&self, f: impl Fn(&T) -> u64) -> Vec<(&'static str, u64)> {
        self.by_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (*k, f(v)))
            .collect()
    }
}

/// Samples a window keeps raw per histogram before folding them into its
/// buckets: recording is one push, and the fold sorts a batch at once.
const FOLD: usize = 1024;

/// The histogram samples of one open window, by histogram id.
#[derive(Default)]
struct Window {
    raw: Vec<Vec<u64>>,
    folded: Vec<HistDelta>,
}

impl Window {
    fn fold_all(&mut self) {
        for id in 0..self.raw.len() {
            if !self.raw[id].is_empty() {
                self.fold(id);
            }
        }
    }

    fn fold(&mut self, id: usize) {
        if self.folded.len() <= id {
            self.folded.resize_with(id + 1, HistDelta::default);
        }
        let mut v = std::mem::take(&mut self.raw[id]);
        self.folded[id].merge(&HistDelta::of_values(&mut v));
        v.clear();
        self.raw[id] = v;
    }
}

/// A histogram's name and id.
struct HistName {
    id: usize,
}

/// The aggregator; lpg's `Options::with_metrics` takes it.
#[derive(Default)]
pub struct MetricsAggregator {
    counters: Table<AtomicU64>,
    gauges: Table<AtomicU64>,
    hists: Table<HistName>,
    /// Histogram names by id.
    hist_names: Mutex<Vec<&'static str>>,
    windows: Mutex<Vec<Option<Window>>>,
    /// Windows open now (read without the lock by the sink).
    open: AtomicUsize,
}

impl lpg::obs::MetricsSink for MetricsAggregator {
    fn counter(&self, name: &'static str, delta: u64) {
        self.counters.get(name).fetch_add(delta, Ordering::Relaxed);
    }

    fn gauge(&self, name: &'static str, value: u64) {
        self.gauges.get(name).store(value, Ordering::Relaxed);
    }

    fn histogram(&self, name: &'static str, value: u64) {
        if self.open.load(Ordering::Acquire) == 0 {
            return;
        }
        let id = self
            .hists
            .get_with(name, |n| {
                let mut names = self
                    .hist_names
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                names.push(n);
                HistName {
                    id: names.len() - 1,
                }
            })
            .id;
        let _fw = super::alloc::framework();
        let mut w = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        for win in w.iter_mut().flatten() {
            if win.raw.len() <= id {
                win.raw.resize_with(id + 1, Vec::new);
            }
            win.raw[id].push(value);
            if win.raw[id].len() >= FOLD {
                win.fold(id);
            }
        }
    }
}

/// The kind of an lpg metric (rmp #274), which sets what a report column
/// of it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// A counter: the column shows its increase.
    Counter,
    /// A gauge: the column shows its value at the end.
    Gauge,
    /// A histogram: the columns show its sample count and percentiles.
    Histogram,
}

impl MetricsAggregator {
    /// The kind of the metric `name` lpg emitted in this process, or
    /// `None` when it emitted none of that name: no counter update, no
    /// gauge, and no histogram sample while a measurement interval was
    /// open (samples outside every interval are not kept, rmp #263).
    #[must_use]
    pub fn kind_of(&self, name: &str) -> Option<MetricKind> {
        if self.counters.contains(name) {
            Some(MetricKind::Counter)
        } else if self.gauges.contains(name) {
            Some(MetricKind::Gauge)
        } else if self.hists.contains(name) {
            Some(MetricKind::Histogram)
        } else {
            None
        }
    }
}

/// The 3-significant-digit bucket layout of `Histogram::new(3)`: its
/// equivalence functions depend only on the precision, not on the counts.
static LAYOUT: LazyLock<Histogram<u64>> =
    LazyLock::new(|| Histogram::new(3).expect("3 significant digits are valid"));

/// The samples of one histogram over an interval: their count, their exact
/// sum, their exact smallest and largest values (rmp #292), and their
/// HdrHistogram buckets (lowest equivalent value, count) in ascending
/// order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistDelta {
    /// Samples.
    pub count: u64,
    /// Exact sum of the samples (saturating).
    pub sum: u64,
    /// Non-empty buckets: (lowest equivalent value, samples), ascending.
    pub buckets: Vec<(u64, u64)>,
    /// The exact smallest sample (rmp #292); 0 when empty.
    pub lo: u64,
    /// The exact largest sample (rmp #292); 0 when empty.
    pub hi: u64,
}

impl HistDelta {
    /// The delta of `values` (sorted in place).
    #[must_use]
    pub fn of_values(values: &mut [u64]) -> HistDelta {
        values.sort_unstable();
        let mut d = HistDelta {
            lo: values.first().copied().unwrap_or(0),
            hi: values.last().copied().unwrap_or(0),
            ..HistDelta::default()
        };
        for &v in values.iter() {
            let b = LAYOUT.lowest_equivalent(v);
            d.count += 1;
            d.sum = d.sum.saturating_add(v);
            match d.buckets.last_mut() {
                Some(last) if last.0 == b => last.1 += 1,
                _ => d.buckets.push((b, 1)),
            }
        }
        d
    }

    /// Records one sample.
    pub fn record(&mut self, value: u64) {
        if self.count == 0 {
            (self.lo, self.hi) = (value, value);
        } else {
            self.lo = self.lo.min(value);
            self.hi = self.hi.max(value);
        }
        self.record_n(LAYOUT.lowest_equivalent(value), 1, value);
    }

    fn record_n(&mut self, bucket: u64, n: u64, sum: u64) {
        self.count += n;
        self.sum = self.sum.saturating_add(sum);
        match self.buckets.binary_search_by_key(&bucket, |b| b.0) {
            Ok(i) => self.buckets[i].1 += n,
            Err(i) => self.buckets.insert(i, (bucket, n)),
        }
    }

    /// Merges `o`: counts, sums and buckets add; the exact smallest and
    /// largest are those of both (rmp #292).
    pub fn merge(&mut self, o: &HistDelta) {
        if self.buckets.is_empty() {
            self.clone_from(o);
            return;
        }
        if o.count > 0 {
            self.lo = self.lo.min(o.lo);
            self.hi = self.hi.max(o.hi);
        }
        let mut out = Vec::with_capacity(self.buckets.len() + o.buckets.len());
        let (mut a, mut b) = (self.buckets.iter().peekable(), o.buckets.iter().peekable());
        loop {
            match (a.peek(), b.peek()) {
                (Some(x), Some(y)) if x.0 == y.0 => {
                    out.push((x.0, x.1 + y.1));
                    a.next();
                    b.next();
                }
                (Some(x), Some(y)) if x.0 < y.0 => {
                    out.push(**x);
                    a.next();
                }
                (_, Some(y)) => {
                    out.push(**y);
                    b.next();
                }
                (Some(x), None) => {
                    out.push(**x);
                    a.next();
                }
                (None, None) => break,
            }
        }
        self.buckets = out;
        self.count += o.count;
        self.sum = self.sum.saturating_add(o.sum);
    }

    /// The value at `quantile` (0 < q ≤ 1), as `Histogram::value_at_quantile`
    /// computes it: the highest value equivalent to the first bucket whose
    /// cumulative count reaches ⌈q × count⌉ (at least 1); 0 when empty.
    #[must_use]
    pub fn value_at_quantile(&self, quantile: f64) -> u64 {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let target = ((quantile.min(1.0) * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for &(v, n) in &self.buckets {
            seen += n;
            if seen >= target {
                return if quantile == 0.0 {
                    v
                } else {
                    LAYOUT.highest_equivalent(v)
                };
            }
        }
        0
    }

    /// The highest value equivalent to the largest sample, as
    /// `Histogram::max`; 0 when empty.
    #[must_use]
    pub fn max(&self) -> u64 {
        self.buckets
            .last()
            .map_or(0, |&(v, _)| LAYOUT.highest_equivalent(v))
    }

    /// The non-empty buckets as `Histogram::iter_recorded` yields them for
    /// a histogram holding these samples: `[value_iterated_to, count]`,
    /// the bucket's highest equivalent value and its samples (rmp #289:
    /// the results file wrote them by recording every bucket into a new
    /// `Histogram` first; tested equal).
    #[must_use]
    pub fn recorded(&self) -> Vec<[u64; 2]> {
        self.buckets
            .iter()
            .map(|&(v, n)| [LAYOUT.highest_equivalent(v), n])
            .collect()
    }

    /// The value of every sample, when the delta determines it exactly
    /// (rmp #288): the sum of a single sample; for samples that all fall
    /// in one bucket, the bucket's lowest (highest) equivalent value when
    /// the sum is the count times it, since no sample of the bucket is
    /// below (above) it. `None` otherwise, and when empty.
    #[must_use]
    pub fn exact_value(&self) -> Option<u64> {
        match self.buckets.as_slice() {
            _ if self.count == 1 => Some(self.sum),
            // rmp #292: every sample equals the exact smallest and largest.
            _ if self.count > 0 && self.lo == self.hi => Some(self.lo),
            [(lo, n)] if *n == self.count => {
                let hi = LAYOUT.highest_equivalent(*lo);
                let all = |v: u64| v.checked_mul(self.count) == Some(self.sum);
                if all(*lo) {
                    Some(*lo)
                } else if all(hi) {
                    Some(hi)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// The value at `quantile` as printed (rmp #288, #292): the exact value
    /// when the delta determines it ([`HistDelta::exact_value`]), else
    /// [`HistDelta::value_at_quantile`] within the exact smallest and
    /// largest samples: a bucket's highest equivalent value can exceed
    /// every sample, and the exact bounds are known, so the value is
    /// clamped to them, never estimated. 0 when empty.
    #[must_use]
    pub fn quantile(&self, quantile: f64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        self.exact_value()
            .unwrap_or_else(|| self.value_at_quantile(quantile).clamp(self.lo, self.hi))
    }

    /// The largest sample as printed: exact (rmp #292); 0 when empty.
    #[must_use]
    pub fn largest(&self) -> u64 {
        self.hi
    }
}

/// The change of one metric over an interval.
#[derive(Debug, Clone, PartialEq)]
pub enum MetricDelta {
    /// A counter's increase.
    Counter(u64),
    /// A gauge's value at the end.
    Gauge(u64),
    /// The samples recorded in the interval.
    Histogram(HistDelta),
}

impl MetricDelta {
    /// Adds `o`: counters add, gauges keep the latest, histograms merge
    /// their samples.
    pub fn add(&mut self, o: &MetricDelta) {
        match (self, o) {
            (MetricDelta::Counter(a), MetricDelta::Counter(b)) => *a += b,
            (MetricDelta::Gauge(a), MetricDelta::Gauge(b)) => *a = *b,
            (MetricDelta::Histogram(a), MetricDelta::Histogram(b)) => a.merge(b),
            _ => {}
        }
    }

    /// The counter, the gauge, or the sample count (the report shows each
    /// under its own label, rmp #274).
    #[must_use]
    pub fn value(&self) -> u64 {
        match self {
            MetricDelta::Counter(v) | MetricDelta::Gauge(v) => *v,
            MetricDelta::Histogram(h) => h.count,
        }
    }
}

/// The metrics at the start of an interval, with its histogram window;
/// the window closes at [`MetricsStart::end`] or when dropped.
pub struct MetricsStart {
    agg: Arc<MetricsAggregator>,
    counters: Vec<(&'static str, u64)>,
    slot: Option<usize>,
}

impl MetricsAggregator {
    /// Opens an interval: reads every counter and opens a histogram window.
    #[must_use]
    pub fn start(self: &Arc<Self>) -> MetricsStart {
        let slot = {
            let mut w = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
            let i = w.iter().position(Option::is_none).unwrap_or_else(|| {
                w.push(None);
                w.len() - 1
            });
            w[i] = Some(Window::default());
            self.open.fetch_add(1, Ordering::Release);
            i
        };
        MetricsStart {
            agg: Arc::clone(self),
            counters: self.counters.read(|v| v.load(Ordering::Relaxed)),
            slot: Some(slot),
        }
    }

    fn close(&self, slot: usize) -> Vec<(&'static str, HistDelta)> {
        let win = {
            let mut w = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
            let d = w.get_mut(slot).and_then(Option::take);
            self.open.fetch_sub(1, Ordering::Release);
            d
        };
        let Some(mut win) = win else {
            return Vec::new();
        };
        win.fold_all();
        let names = self
            .hist_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        win.folded
            .into_iter()
            .enumerate()
            .filter(|(_, d)| d.count > 0)
            .filter_map(|(i, d)| names.get(i).map(|n| (*n, d)))
            .collect()
    }
}

impl MetricsStart {
    /// Closes the interval: every counter that moved, every gauge set,
    /// every histogram with samples in it.
    #[must_use]
    pub fn end(mut self) -> BTreeMap<String, MetricDelta> {
        let hists = self
            .slot
            .take()
            .map(|s| self.agg.close(s))
            .unwrap_or_default();
        let mut out = BTreeMap::new();
        for (k, v) in self.agg.counters.read(|v| v.load(Ordering::Relaxed)) {
            let before = self
                .counters
                .binary_search_by_key(&k, |c| c.0)
                .map_or(0, |i| self.counters[i].1);
            let d = v.wrapping_sub(before);
            if d > 0 {
                out.insert(k.to_owned(), MetricDelta::Counter(d));
            }
        }
        for (k, v) in self.agg.gauges.read(|v| v.load(Ordering::Relaxed)) {
            out.insert(k.to_owned(), MetricDelta::Gauge(v));
        }
        for (k, h) in hists {
            out.insert(k.to_owned(), MetricDelta::Histogram(h));
        }
        out
    }
}

impl Drop for MetricsStart {
    fn drop(&mut self) {
        if let Some(s) = self.slot.take() {
            drop(self.agg.close(s));
        }
    }
}

#[cfg(test)]
mod tests {
    use lpg::obs::MetricsSink as _;
    use rand::{RngExt as _, SeedableRng as _};

    use super::*;

    /// rmp #247: a delta's percentiles and maximum equal those of an
    /// `HdrHistogram` holding the same samples, its sum is exact, and
    /// merged deltas give the percentiles of all their samples together.
    #[test]
    fn deltas_match_hdrhistogram_and_merge_exactly() {
        let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(247);
        let mut all = Histogram::<u64>::new(3).unwrap();
        let mut merged = HistDelta::default();
        let mut sum = 0u64;
        for part in 0..5 {
            let mut h = Histogram::<u64>::new(3).unwrap();
            let mut d = HistDelta::default();
            for _ in 0..(50 + part * 37) {
                let v = rng.random_range(1..10_000_000_000u64);
                h.record(v).unwrap();
                all.record(v).unwrap();
                d.record(v);
                sum += v;
            }
            for q in [0.5, 0.9, 0.99, 1.0] {
                assert_eq!(d.value_at_quantile(q), h.value_at_quantile(q), "q {q}");
            }
            assert_eq!(d.max(), h.max());
            assert_eq!(d.count, h.len());
            merged.merge(&d);
        }
        assert_eq!(merged.sum, sum);
        assert_eq!(merged.count, all.len());
        for q in [0.5, 0.99] {
            assert_eq!(merged.value_at_quantile(q), all.value_at_quantile(q));
        }
        assert_eq!(merged.max(), all.max());
    }

    /// rmp #263: a histogram sample reaches every window open when it is
    /// recorded and no other; counters and gauges keep their semantics.
    #[test]
    fn windows_get_the_samples_of_their_own_span() {
        let a = Arc::new(MetricsAggregator::default());
        a.histogram("h", 5);
        a.counter("c", 2);
        let outer = a.start();
        a.histogram("h", 10);
        let inner = a.start();
        a.histogram("h", 20);
        a.counter("c", 3);
        a.gauge("g", 7);
        let i = inner.end();
        a.histogram("h", 40);
        let o = outer.end();
        let h = |m: &BTreeMap<String, MetricDelta>| match m.get("h") {
            Some(MetricDelta::Histogram(h)) => (h.count, h.sum),
            x => panic!("{x:?}"),
        };
        assert_eq!(h(&i), (1, 20));
        assert_eq!(h(&o), (3, 70));
        assert_eq!(i.get("c"), Some(&MetricDelta::Counter(3)));
        assert_eq!(o.get("c"), Some(&MetricDelta::Counter(3)));
        assert_eq!(i.get("g"), Some(&MetricDelta::Gauge(7)));
        assert_eq!(a.open.load(Ordering::Relaxed), 0);
        // A dropped start closes its window.
        drop(a.start());
        assert_eq!(a.open.load(Ordering::Relaxed), 0);
    }

    /// rmp #266: counters updated from many threads, through names at
    /// different addresses with the same text, sum exactly.
    #[test]
    fn concurrent_counters_sum_exactly() {
        const THREADS: u64 = 16;
        const N: u64 = 20_000;
        let a = Arc::new(MetricsAggregator::default());
        // The same text at two addresses: one leaked copy.
        let other: &'static str = Box::leak(String::from("tx.committed").into_boxed_str());
        let s = a.start();
        std::thread::scope(|sc| {
            for t in 0..THREADS {
                let a = &a;
                sc.spawn(move || {
                    for i in 0..N {
                        let name = if (t + i) % 2 == 0 {
                            "tx.committed"
                        } else {
                            other
                        };
                        a.counter(name, 1);
                        a.counter("bytes", 3);
                    }
                });
            }
        });
        let d = s.end();
        assert_eq!(
            d.get("tx.committed"),
            Some(&MetricDelta::Counter(THREADS * N))
        );
        assert_eq!(d.get("bytes"), Some(&MetricDelta::Counter(3 * THREADS * N)));
    }

    /// rmp #266: more names than the probe chain holds still resolve
    /// (the slow path serves them) and count exactly.
    #[test]
    fn names_beyond_the_cache_still_count() {
        let a = Arc::new(MetricsAggregator::default());
        let names: Vec<&'static str> = (0..CACHE + 50)
            .map(|i| &*Box::leak(format!("m{i}").into_boxed_str()))
            .collect();
        let s = a.start();
        for n in &names {
            a.counter(n, 1);
            a.counter(n, 1);
        }
        let d = s.end();
        assert_eq!(d.len(), names.len());
        assert!(d.values().all(|v| *v == MetricDelta::Counter(2)));
    }

    /// A window holding more samples than one fold batch reports the same
    /// delta as recording each sample.
    #[test]
    fn folded_batches_equal_direct_recording() {
        let a = Arc::new(MetricsAggregator::default());
        let s = a.start();
        let mut direct = HistDelta::default();
        for i in 0..(3 * FOLD as u64 + 17) {
            let v = (i * 7919) % 5_000_000 + 1;
            a.histogram("h", v);
            direct.record(v);
        }
        match s.end().get("h") {
            Some(MetricDelta::Histogram(h)) => assert_eq!(*h, direct),
            x => panic!("{x:?}"),
        }
    }
}
