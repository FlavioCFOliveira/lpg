//! The `MetricsSink` aggregator (TS-30 Benchmark framework, Measurement
//! model; rmp #115): sums lpg's counters, keeps its gauges and its
//! histograms, and gives their change over a task (names in lpg's
//! `src/obs/mod.rs`).
//!
//! A counter or gauge is a relaxed atomic found under a read lock after its
//! first sample; a histogram is an `HdrHistogram` at 3 significant digits
//! behind a mutex, since lpg records few histogram samples (one per
//! commit, `transaction.commit_latency`). The lock is the sink's probe
//! cost inside lpg's own threads.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use hdrhistogram::Histogram;

/// The aggregator; lpg's `Options::with_metrics` takes it.
#[derive(Default)]
pub struct MetricsAggregator {
    counters: RwLock<HashMap<&'static str, Arc<AtomicU64>>>,
    gauges: RwLock<HashMap<&'static str, Arc<AtomicU64>>>,
    histograms: RwLock<HashMap<&'static str, Arc<Mutex<Histogram<u64>>>>>,
}

fn slot<T: Default>(map: &RwLock<HashMap<&'static str, Arc<T>>>, name: &'static str) -> Arc<T> {
    if let Some(v) = map.read().unwrap_or_else(PoisonError::into_inner).get(name) {
        return Arc::clone(v);
    }
    Arc::clone(
        map.write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name)
            .or_default(),
    )
}

impl lpg::obs::MetricsSink for MetricsAggregator {
    fn counter(&self, name: &'static str, delta: u64) {
        slot(&self.counters, name).fetch_add(delta, Ordering::Relaxed);
    }

    fn gauge(&self, name: &'static str, value: u64) {
        slot(&self.gauges, name).store(value, Ordering::Relaxed);
    }

    fn histogram(&self, name: &'static str, value: u64) {
        let h = {
            if let Some(v) = self
                .histograms
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(name)
            {
                Arc::clone(v)
            } else {
                Arc::clone(
                    self.histograms
                        .write()
                        .unwrap_or_else(PoisonError::into_inner)
                        .entry(name)
                        .or_insert_with(|| {
                            Arc::new(Mutex::new(
                                Histogram::new(3).expect("3 significant digits are valid"),
                            ))
                        }),
                )
            }
        };
        // A value beyond the auto-resized range cannot occur for u64
        // nanoseconds; a failure is ignored rather than panicking in lpg's
        // threads.
        let _ = h
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(value);
    }
}

/// The metrics at an instant.
#[derive(Clone, Default)]
pub struct MetricsSnapshot {
    counters: BTreeMap<&'static str, u64>,
    gauges: BTreeMap<&'static str, u64>,
    histograms: BTreeMap<&'static str, Histogram<u64>>,
}

/// The change of one metric over an interval.
#[derive(Debug, Clone, PartialEq)]
pub enum MetricDelta {
    /// A counter's increase.
    Counter(u64),
    /// A gauge's value at the end.
    Gauge(u64),
    /// The samples recorded in the interval.
    Histogram {
        /// Samples.
        count: u64,
        /// Median.
        p50: u64,
        /// 99th percentile.
        p99: u64,
        /// Maximum.
        max: u64,
    },
}

impl MetricDelta {
    /// Adds `o` (counters and sample counts add, gauges keep the latest,
    /// histogram percentiles keep the maximum, as an upper bound, since
    /// aggregates keep no samples).
    pub fn add(&mut self, o: &MetricDelta) {
        match (self, o) {
            (MetricDelta::Counter(a), MetricDelta::Counter(b)) => *a += b,
            (MetricDelta::Gauge(a), MetricDelta::Gauge(b)) => *a = *b,
            (
                MetricDelta::Histogram {
                    count,
                    p50,
                    p99,
                    max,
                },
                MetricDelta::Histogram {
                    count: c2,
                    p50: a2,
                    p99: b2,
                    max: m2,
                },
            ) => {
                *count += c2;
                *p50 = (*p50).max(*a2);
                *p99 = (*p99).max(*b2);
                *max = (*max).max(*m2);
            }
            _ => {}
        }
    }

    /// The value shown in a report column: the counter, the gauge, or the
    /// sample count.
    #[must_use]
    pub fn value(&self) -> u64 {
        match self {
            MetricDelta::Counter(v) | MetricDelta::Gauge(v) => *v,
            MetricDelta::Histogram { count, .. } => *count,
        }
    }
}

impl MetricsAggregator {
    /// The metrics now. Histograms are cloned only when `histograms`.
    #[must_use]
    pub fn snapshot(&self, histograms: bool) -> MetricsSnapshot {
        let read = |m: &RwLock<HashMap<&'static str, Arc<AtomicU64>>>| {
            m.read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(k, v)| (*k, v.load(Ordering::Relaxed)))
                .collect()
        };
        MetricsSnapshot {
            counters: read(&self.counters),
            gauges: read(&self.gauges),
            histograms: if histograms {
                self.histograms
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .map(|(k, v)| (*k, v.lock().unwrap_or_else(PoisonError::into_inner).clone()))
                    .collect()
            } else {
                BTreeMap::new()
            },
        }
    }
}

impl MetricsSnapshot {
    /// The change from `before` to `self`: every counter that moved, every
    /// gauge set, every histogram with samples.
    #[must_use]
    pub fn since(&self, before: &MetricsSnapshot) -> BTreeMap<String, MetricDelta> {
        let mut out = BTreeMap::new();
        for (k, v) in &self.counters {
            let d = v.wrapping_sub(before.counters.get(k).copied().unwrap_or(0));
            if d > 0 {
                out.insert((*k).to_owned(), MetricDelta::Counter(d));
            }
        }
        for (k, v) in &self.gauges {
            out.insert((*k).to_owned(), MetricDelta::Gauge(*v));
        }
        for (k, h) in &self.histograms {
            let mut d = h.clone();
            if let Some(b) = before.histograms.get(k) {
                // `subtract` fails only when `b` holds values `d` cannot
                // hold, which a later snapshot of the same histogram never
                // does; then the whole histogram is kept.
                if d.subtract(b).is_err() {
                    d = h.clone();
                }
            }
            if !d.is_empty() {
                out.insert(
                    (*k).to_owned(),
                    MetricDelta::Histogram {
                        count: d.len(),
                        p50: d.value_at_quantile(0.5),
                        p99: d.value_at_quantile(0.99),
                        max: d.max(),
                    },
                );
            }
        }
        out
    }
}
