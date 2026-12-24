//! Hardware counters (TS-30 Benchmark framework, Measurement model;
//! property `perf.counters`; rmp #115).
//!
//! `perf_event_open` through the `perf-event2` crate (0.7.4, MIT OR
//! Apache-2.0): one counter per event, each opened once per process with
//! `inherit`, so that threads created later are counted (DECISION 1571 on
//! rmp #113). The kernel does not allow `inherit` with a group read
//! (`perf_event_open(2)`: "inherit does not work for some combinations of
//! read_format values, such as PERF_FORMAT_GROUP"; perf-event2
//! `Builder::inherit` documents the same limit), so the counters are not a
//! group: each is read alone, with its enabled and running times, and a
//! counter the kernel multiplexed reports its running fraction instead of
//! a scaled value. `inherit_thread` (Linux 5.13) limits the inheritance
//! to threads, so that the processes the run starts (`findmnt`, `lsblk`,
//! the samplers) are not counted. User space only (`exclude_kernel`, the crate's default,
//! needed at `perf_event_paranoid` 2).

use perf_event::events::Hardware;
use perf_event::{Builder, Counter, ReadFormat};

/// The events, with their report names.
pub const EVENTS: [(&str, Hardware); 5] = [
    ("cycles", Hardware::CPU_CYCLES),
    ("instructions", Hardware::INSTRUCTIONS),
    ("cache_references", Hardware::CACHE_REFERENCES),
    ("cache_misses", Hardware::CACHE_MISSES),
    ("branch_misses", Hardware::BRANCH_MISSES),
];

/// The open counters of the process.
pub struct HwCounters {
    counters: Vec<Counter>,
}

/// The bytes one `read` of a counter returns with this module's read
/// format (`TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING`, no group): the value
/// and the two times, three u64 (perf_event_open(2), "Reading results").
const HW_READ_BYTES: u64 = 3 * 8;

/// One reading of one counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HwValue {
    /// The count.
    pub count: u64,
    /// Time enabled, ns.
    pub enabled_ns: u64,
    /// Time on the PMU, ns.
    pub running_ns: u64,
}

/// The change of every counter over an interval, in [`EVENTS`] order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HwDelta {
    /// Per event.
    pub values: [HwValue; 5],
}

impl HwDelta {
    /// Adds `o`.
    pub fn add(&mut self, o: &HwDelta) {
        for (a, b) in self.values.iter_mut().zip(o.values.iter()) {
            a.count += b.count;
            a.enabled_ns += b.enabled_ns;
            a.running_ns += b.running_ns;
        }
    }

    /// Whether any counter ran for less time than it was enabled
    /// (multiplexed by the kernel).
    #[must_use]
    pub fn multiplexed(&self) -> bool {
        self.values.iter().any(|v| v.running_ns < v.enabled_ns)
    }
}

fn paranoid() -> String {
    std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .map_or_else(|e| format!("unreadable ({e})"), |s| s.trim().to_owned())
}

impl HwCounters {
    /// Opens every counter, enabled, with `inherit`, for the calling
    /// thread and the threads it creates afterwards.
    ///
    /// # Errors
    ///
    /// The exact reason the first counter could not be opened, with the
    /// value of `/proc/sys/kernel/perf_event_paranoid`.
    pub fn open() -> Result<HwCounters, String> {
        let mut counters = Vec::with_capacity(EVENTS.len());
        for (name, ev) in EVENTS {
            let c = Builder::new(ev)
                .observe_self()
                .any_cpu()
                .inherit(true)
                .inherit_thread(true)
                .enabled(true)
                .read_format(ReadFormat::TOTAL_TIME_ENABLED | ReadFormat::TOTAL_TIME_RUNNING)
                .build()
                .map_err(|e| {
                    format!(
                        "perf_event_open({name}) failed: {e}; /proc/sys/kernel/perf_event_paranoid \
                         = {}",
                        paranoid()
                    )
                })?;
            counters.push(c);
        }
        Ok(HwCounters { counters })
    }

    /// Reads every counter.
    ///
    /// # Errors
    ///
    /// The first read error.
    pub fn read(&mut self) -> Result<[HwValue; 5], String> {
        let mut out = [HwValue::default(); 5];
        for (i, c) in self.counters.iter_mut().enumerate() {
            let d = c
                .read_full()
                .map_err(|e| format!("read {}: {e}", EVENTS[i].0))?;
            // rmp #314: one `read` of the counter's value, time enabled
            // and time running (perf_event_open(2), read_format without
            // PERF_FORMAT_GROUP: three u64).
            super::procfs::count_probe_read(HW_READ_BYTES);
            let ns = |t: Option<std::time::Duration>| {
                t.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            };
            out[i] = HwValue {
                count: d.count(),
                enabled_ns: ns(d.time_enabled()),
                running_ns: ns(d.time_running()),
            };
        }
        Ok(out)
    }
}

/// `after - before`, counter by counter.
#[must_use]
pub fn delta(before: &[HwValue; 5], after: &[HwValue; 5]) -> HwDelta {
    let mut d = HwDelta::default();
    for i in 0..5 {
        d.values[i] = HwValue {
            count: after[i].count.wrapping_sub(before[i].count),
            enabled_ns: after[i].enabled_ns.wrapping_sub(before[i].enabled_ns),
            running_ns: after[i].running_ns.wrapping_sub(before[i].running_ns),
        };
    }
    d
}
