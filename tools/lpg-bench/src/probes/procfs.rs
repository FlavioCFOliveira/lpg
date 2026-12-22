//! `/proc/self/status`, `/proc/self/io` and `/proc/self/task/*/stat`
//! (TS-30 Benchmark framework, Measurement model; rmp #115). The parsers
//! are pure functions of the file text; the readers fill a stack buffer,
//! so that a probe inside a measured interval allocates nothing.
//!
//! **Kept descriptors** (rmp #289). Each thread opens `/proc/self/status`
//! and `/proc/self/io` once and reads them again with `pread` at offset 0:
//! opening, reading and closing `status` took 12.5 µs against 7.95 µs for
//! a `pread` of a kept descriptor, and the probes read it twice per run
//! (rmp #283 FINDING 2560 E1). Both are sequence files of procfs: a read
//! at offset 0 generates the whole text afresh, so a kept descriptor reads
//! the values of now, as a new one does (the unit test
//! `kept_descriptors_read_current_values` checks it against fresh opens).
//! A descriptor per thread, not per process, so that concurrent probes do
//! not share one file position.
//!
//! **Probe reads** (rmp #314). The kernel's `rchar` and `syscr` count every
//! read system call of the process, the probes' own: `/proc/self/status`,
//! `/proc/self/io`, `/proc/self/task/*/stat` and the hardware counters'
//! `read`. Each such read is counted here as it returns ([`probe_reads`]),
//! and [`io`] takes the count with the counters, so that an interval's
//! [`Io::probe_reads`] and [`Io::probe_rchar`] are the probe reads its
//! `syscr` and `rchar` hold. Shown beside them, never subtracted. A read
//! in flight on another thread at an interval's edge may fall on either
//! side of it.

use std::cell::OnceCell;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The probes' read system calls so far, and the bytes they returned
/// (module documentation, Probe reads).
static PROBE_READS: AtomicU64 = AtomicU64::new(0);
static PROBE_RCHAR: AtomicU64 = AtomicU64::new(0);

/// Counts one read system call of a probe that returned `bytes` (module
/// documentation, Probe reads). Relaxed: a count, read by the probes'
/// own thread or after a join.
pub fn count_probe_read(bytes: u64) {
    PROBE_READS.fetch_add(1, Ordering::Relaxed);
    PROBE_RCHAR.fetch_add(bytes, Ordering::Relaxed);
}

/// The probes' read system calls so far and their bytes.
#[must_use]
pub fn probe_reads() -> (u64, u64) {
    (
        PROBE_READS.load(Ordering::Relaxed),
        PROBE_RCHAR.load(Ordering::Relaxed),
    )
}

thread_local! {
    /// This thread's `/proc/self/status`, opened at its first reading.
    static STATUS: OnceCell<Result<File, String>> = const { OnceCell::new() };
    /// This thread's `/proc/self/io`, opened at its first reading.
    static IO: OnceCell<Result<File, String>> = const { OnceCell::new() };
}

/// Reads the whole of `path` into `buf` with `pread` from offset 0, on
/// this thread's kept descriptor `cell` (module documentation, Kept
/// descriptors); returns the text read.
fn pread_into<'b>(
    cell: &'static std::thread::LocalKey<OnceCell<Result<File, String>>>,
    path: &str,
    buf: &'b mut [u8],
) -> Result<&'b str, String> {
    let n = cell.with(|c| {
        let f = c
            .get_or_init(|| File::open(path).map_err(|e| format!("open {path}: {e}")))
            .as_ref()
            .map_err(Clone::clone)?;
        let mut n = 0;
        loop {
            if n == buf.len() {
                return Err(format!(
                    "{path} is larger than the {}-byte probe buffer",
                    buf.len()
                ));
            }
            let want = buf.len() - n;
            let k = f
                .read_at(&mut buf[n..], n as u64)
                .map_err(|e| format!("read {path}: {e}"))?;
            count_probe_read(k as u64);
            n += k;
            // A sequence file returns the whole text it generated, up to
            // the buffer: a short read is its end, which saves the read
            // that would return 0 (the unit test compares with a read to
            // the end of a fresh descriptor).
            if k < want {
                return Ok(n);
            }
        }
    })?;
    std::str::from_utf8(&buf[..n]).map_err(|e| format!("{path}: {e}"))
}

/// `VmRSS` and `VmHWM`, in KiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    /// Resident set size.
    pub rss_kib: u64,
    /// Peak resident set size: of the interval from a probe interval
    /// ([`peak_close`]), else of the process.
    pub hwm_kib: u64,
    /// Resident set size at the start of the interval (rmp #275); equal
    /// to `rss_kib` for a single reading.
    pub start_rss_kib: u64,
    /// Threads of the process (`Threads:`) at the reading, or at the
    /// interval's end.
    pub threads: u64,
    /// Threads at the start of the interval; equal to `threads` for a
    /// single reading.
    pub start_threads: u64,
}

impl Memory {
    /// The peak above the resident set size at the start (rmp #275):
    /// `hwm_kib - start_rss_kib`, both read from `/proc/self/status`.
    #[must_use]
    pub fn peak_above_start_kib(&self) -> u64 {
        self.hwm_kib.saturating_sub(self.start_rss_kib)
    }
}

/// Parses `/proc/self/status`.
///
/// # Errors
///
/// A missing or malformed `VmRSS`, `VmHWM` or `Threads` line.
pub fn parse_status(text: &str) -> Result<Memory, String> {
    let field = |name: &str| -> Result<u64, String> {
        let line = text
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .ok_or_else(|| format!("/proc/self/status has no {name} line"))?;
        let v = line.trim().trim_end_matches("kB").trim();
        v.parse()
            .map_err(|e| format!("/proc/self/status {name} {v:?}: {e}"))
    };
    let rss_kib = field("VmRSS:")?;
    let threads = field("Threads:")?;
    Ok(Memory {
        rss_kib,
        hwm_kib: field("VmHWM:")?,
        start_rss_kib: rss_kib,
        threads,
        start_threads: threads,
    })
}

/// Reads `/proc/self/status`.
///
/// # Errors
///
/// The file cannot be read or parsed.
pub fn memory() -> Result<Memory, String> {
    let mut buf = [0u8; 8192];
    parse_status(pread_into(&STATUS, "/proc/self/status", &mut buf)?)
}

/// Peak resident set size per interval (rmp #115, #217): the kernel keeps
/// one high-water mark per process, `VmHWM`, which writing `5` to
/// `/proc/self/clear_refs` resets to the current resident set size (Linux
/// `Documentation/filesystems/proc.rst` § 3.4 "/proc/<pid>/clear_refs",
/// lines 674-677 at commit `741be8d29b7e`; `fs/proc/task_mmu.c:1785-1790`,
/// `reset_mm_hiwater_rss`). An interval resets it when it opens, after
/// raising the peak of every interval already open to the mark so far, so
/// nested and concurrent intervals each keep the peak of their own span;
/// at its end an interval's peak is the larger of its raised value and
/// `VmHWM`. The kernel raises its mark only when it is about to lower the
/// resident set (`task_mmu.c` `task_mem` comment), so a rise and fall
/// between an interval's read of `VmHWM` and its reset, a few microseconds,
/// would be lost.
///
/// **Skipped reset** (rmp #265). The kernel prints `VmHWM` as the larger of
/// its mark and the current resident set (`task_mmu.c` `task_mem`). When
/// the two readings are equal at an interval's open, the mark is at most
/// the current resident set, so every later reading is the high-water mark
/// from that instant on, exactly as after a reset: the interval skips the
/// write to `clear_refs`, and the open intervals need no raise, since the
/// mark is not lowered.
static PEAKS: std::sync::Mutex<Vec<Option<u64>>> = std::sync::Mutex::new(Vec::new());

/// Whether `VmHWM` can be reset, or why not: probed once.
static RESET: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();

fn reset_hwm() -> Result<(), String> {
    std::fs::write("/proc/self/clear_refs", b"5")
        .map_err(|e| format!("write 5 to /proc/self/clear_refs: {e}"))
}

/// Whether the peak resident set size is measured per interval, or why it
/// is the process's peak instead.
///
/// # Errors
///
/// Why `VmHWM` cannot be reset.
pub fn peak_per_interval() -> Result<(), String> {
    RESET.get_or_init(reset_hwm).clone()
}

/// An open interval of [`peak_open`]: its slot (when `VmHWM` is per
/// interval), and the resident set size (KiB) and thread count at its
/// open.
#[derive(Debug)]
pub struct PeakWindow(Option<usize>, Option<(u64, u64)>);

/// Opens a peak interval: raises the open intervals' peaks to `VmHWM`,
/// then resets it, unless `VmHWM` equals `VmRSS` (module documentation of
/// [`PEAKS`], Skipped reset). Without the reset ([`peak_per_interval`])
/// the interval reports the process's `VmHWM`.
#[must_use]
pub fn peak_open() -> PeakWindow {
    if peak_per_interval().is_err() {
        return PeakWindow(None, memory().ok().map(|m| (m.rss_kib, m.threads)));
    }
    let mut w = PEAKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Ok(m) = memory() else {
        return PeakWindow(None, None);
    };
    if m.hwm_kib > m.rss_kib {
        for p in w.iter_mut().flatten() {
            *p = (*p).max(m.hwm_kib);
        }
        if reset_hwm().is_err() {
            return PeakWindow(None, Some((m.rss_kib, m.threads)));
        }
    }
    let slot = w.iter().position(Option::is_none).unwrap_or_else(|| {
        w.push(None);
        w.len() - 1
    });
    w[slot] = Some(0);
    PeakWindow(Some(slot), Some((m.rss_kib, m.threads)))
}

/// Closes a peak interval: `VmRSS` now, the interval's peak (`VmHWM`
/// for an interval opened without the reset) and `VmRSS` at its open.
///
/// # Errors
///
/// `/proc/self/status` cannot be read or parsed, now or at the open.
pub fn peak_close(p: PeakWindow) -> Result<Memory, String> {
    let mut w = PEAKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let m = memory();
    let raised = p.0.and_then(|slot| w.get_mut(slot).and_then(Option::take));
    let m = m?;
    let (start_rss_kib, start_threads) =
        p.1.ok_or("/proc/self/status could not be read at the interval's start")?;
    Ok(Memory {
        rss_kib: m.rss_kib,
        hwm_kib: raised.map_or(m.hwm_kib, |r| r.max(m.hwm_kib)),
        start_rss_kib,
        threads: m.threads,
        start_threads,
    })
}

/// The counters of `/proc/self/io` (Linux `Documentation/filesystems/
/// proc.rst` § 3.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Io {
    /// Bytes passed to `read` and `pread`, cached or not.
    pub rchar: u64,
    /// Bytes passed to `write` and `pwrite`.
    pub wchar: u64,
    /// Read system calls.
    pub syscr: u64,
    /// Write system calls.
    pub syscw: u64,
    /// The kernel's `read_bytes`: bytes this process caused to be fetched
    /// from the storage layer (block device reads), not the bytes lpg
    /// read.
    pub read_bytes: u64,
    /// The kernel's `write_bytes`: bytes of page-cache folios this process
    /// dirtied, charged when a folio is dirtied, for the whole folio (rmp
    /// #259 FINDING FD11: 230.9 MB charged for 18.75 MB that lpg wrote, on
    /// ext4 with large folios). Not the bytes lpg wrote: those are the
    /// counting `Storage` bytes (rmp #270).
    pub write_bytes: u64,
    /// The probes' own read system calls that `syscr` holds (module
    /// documentation, Probe reads; rmp #314): counted by the framework.
    pub probe_reads: u64,
    /// The bytes those reads returned, which `rchar` holds.
    pub probe_rchar: u64,
}

impl Io {
    /// `self - before`.
    #[must_use]
    pub fn since(&self, before: &Io) -> Io {
        Io {
            rchar: self.rchar.wrapping_sub(before.rchar),
            wchar: self.wchar.wrapping_sub(before.wchar),
            syscr: self.syscr.wrapping_sub(before.syscr),
            syscw: self.syscw.wrapping_sub(before.syscw),
            read_bytes: self.read_bytes.wrapping_sub(before.read_bytes),
            write_bytes: self.write_bytes.wrapping_sub(before.write_bytes),
            probe_reads: self.probe_reads.wrapping_sub(before.probe_reads),
            probe_rchar: self.probe_rchar.wrapping_sub(before.probe_rchar),
        }
    }

    /// Adds `o`.
    pub fn add(&mut self, o: &Io) {
        self.rchar += o.rchar;
        self.wchar += o.wchar;
        self.syscr += o.syscr;
        self.syscw += o.syscw;
        self.read_bytes += o.read_bytes;
        self.write_bytes += o.write_bytes;
        self.probe_reads += o.probe_reads;
        self.probe_rchar += o.probe_rchar;
    }
}

/// Parses `/proc/self/io`.
///
/// # Errors
///
/// A missing or malformed field.
pub fn parse_io(text: &str) -> Result<Io, String> {
    let field = |name: &str| -> Result<u64, String> {
        let v = text
            .lines()
            .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(':')))
            .ok_or_else(|| format!("/proc/self/io has no {name} line"))?
            .trim();
        v.parse()
            .map_err(|e| format!("/proc/self/io {name} {v:?}: {e}"))
    };
    Ok(Io {
        rchar: field("rchar")?,
        wchar: field("wchar")?,
        syscr: field("syscr")?,
        syscw: field("syscw")?,
        read_bytes: field("read_bytes")?,
        write_bytes: field("write_bytes")?,
        probe_reads: 0,
        probe_rchar: 0,
    })
}

/// Reads `/proc/self/io`.
///
/// # Errors
///
/// The file cannot be read or parsed.
pub fn io() -> Result<Io, String> {
    let mut buf = [0u8; 1024];
    // Before the read: the counters it returns hold the probe reads that
    // returned before it, not itself (module documentation, Probe reads).
    let (reads, rchar) = probe_reads();
    let mut io = parse_io(pread_into(&IO, "/proc/self/io", &mut buf)?)?;
    io.probe_reads = reads;
    io.probe_rchar = rchar;
    Ok(io)
}

/// The CPU of one thread, in clock ticks (`/proc/self/task/<tid>/stat`
/// fields 14 and 15, `proc(5)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadCpu {
    /// The thread id.
    pub tid: u32,
    /// Its `comm` name.
    pub name: String,
    /// User time, ticks.
    pub utime: u64,
    /// System time, ticks.
    pub stime: u64,
}

/// Parses one `stat` line: the name is between the first `(` and the last
/// `)`, since it may hold spaces and parentheses.
///
/// # Errors
///
/// A malformed line.
pub fn parse_thread_stat(text: &str) -> Result<ThreadCpu, String> {
    let open = text.find('(').ok_or("stat: no `(`")?;
    let close = text.rfind(')').ok_or("stat: no `)`")?;
    let tid = text[..open]
        .trim()
        .parse()
        .map_err(|e| format!("stat pid: {e}"))?;
    let name = text[open + 1..close].to_owned();
    // After `)`: field 3 (state) is the first; utime is field 14.
    let rest: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let get = |field: usize| -> Result<u64, String> {
        rest.get(field - 3)
            .ok_or_else(|| format!("stat: no field {field}"))?
            .parse()
            .map_err(|e| format!("stat field {field}: {e}"))
    };
    Ok(ThreadCpu {
        tid,
        name,
        utime: get(14)?,
        stime: get(15)?,
    })
}

/// The CPU of every thread of the process. A thread that exits while the
/// directory is read is skipped.
///
/// # Errors
///
/// `/proc/self/task` cannot be listed.
pub fn threads() -> Result<Vec<ThreadCpu>, String> {
    let dir = Path::new("/proc/self/task");
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("list /proc/self/task: {e}"))? {
        let Ok(e) = e else { continue };
        let Ok(text) = read_counted(&e.path().join("stat")) else {
            continue;
        };
        out.push(parse_thread_stat(&text)?);
    }
    out.sort_by_key(|t| t.tid);
    Ok(out)
}

/// The whole of `path`, each read system call counted as a probe read
/// (module documentation, Probe reads).
fn read_counted(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut f = File::open(path)?;
    let mut v = Vec::with_capacity(512);
    let mut buf = [0u8; 512];
    loop {
        let k = f.read(&mut buf)?;
        count_probe_read(k as u64);
        if k == 0 {
            break;
        }
        v.extend_from_slice(&buf[..k]);
    }
    String::from_utf8(v).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// The calling thread's run-queue wait so far, ns: the second field of
/// `/proc/thread-self/schedstat` (`run_delay`: time spent runnable and
/// waiting for a CPU, Linux `Documentation/scheduler/sched-stats.rst`,
/// "/proc/<pid>/schedstat"; kept with `CONFIG_SCHED_INFO`). At a new
/// thread's first instruction it is the wait between its creation and its
/// first run (rmp #308). The read is a probe read (module documentation).
///
/// # Errors
///
/// The file is unreadable or malformed.
pub fn run_delay_ns() -> Result<u64, String> {
    let text = read_counted(Path::new("/proc/thread-self/schedstat"))
        .map_err(|e| format!("read /proc/thread-self/schedstat: {e}"))?;
    parse_run_delay(&text)
}

/// The `run_delay` field of a `schedstat` line (`<runtime> <run_delay>
/// <timeslices>`, ns). Pure.
///
/// # Errors
///
/// Fewer than two fields, or a field that is not a number.
pub fn parse_run_delay(text: &str) -> Result<u64, String> {
    text.split_whitespace()
        .nth(1)
        .ok_or_else(|| format!("schedstat {text:?}: no run_delay field"))?
        .parse()
        .map_err(|e| format!("schedstat {text:?}: run_delay: {e}"))
}

/// The name (`comm`) of the thread `tid` of this process, for a reason
/// text; `?` when it is gone.
#[must_use]
pub fn thread_name(tid: i32) -> String {
    read_counted(
        &Path::new("/proc/self/task")
            .join(tid.to_string())
            .join("comm"),
    )
    .map_or_else(|_| "?".to_owned(), |s| s.trim_end().to_owned())
}

/// The CPU each thread name used between `before` and `after`, in ticks,
/// summed over the threads of that name; threads created in between count
/// from zero.
#[must_use]
pub fn thread_delta(before: &[ThreadCpu], after: &[ThreadCpu]) -> Vec<(String, u64, u64)> {
    let mut by_name: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
    for a in after {
        let (bu, bs) = before
            .iter()
            .find(|b| b.tid == a.tid)
            .map_or((0, 0), |b| (b.utime, b.stime));
        let e = by_name.entry(a.name.clone()).or_default();
        e.0 += a.utime.saturating_sub(bu);
        e.1 += a.stime.saturating_sub(bs);
    }
    by_name
        .into_iter()
        .filter(|(_, (u, s))| u + s > 0)
        .map(|(n, (u, s))| (n, u, s))
        .collect()
}
