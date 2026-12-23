//! The off-CPU time of the threads that ran in a window (rmp #308): the
//! numerator of the off-CPU share, OFF / (CPU + OFF).
//!
//! **Why off-CPU time, not lifetimes.** No lifetime the framework can read
//! bounds a thread's CPU: a new thread runs its start-up while the thread
//! that created it is still returning from the spawn, and its exit after
//! its last instruction and after its joiner has returned (measured: 4.5 µs
//! and 7.8 µs a thread against a 9.7 µs spawn-to-join lifetime; under
//! `perf record` the exit also tears down the inherited events after the
//! kernel's `EXIT` record; rmp #308 FINDING). A thread's off-CPU time over
//! a span is that span less its CPU clock over it, both readable exactly;
//! the process's CPU plus every thread's off-CPU time is then the threads'
//! lifetimes with their start-up and exit inside, and the share is in
//! [0, 1] by construction.
//!
//! **The threads of a window.** Every thread that ran in it, lpg's
//! included (rmp #308 FINDING: lpg's futures run on the tokio runtime's
//! worker, 1 292 of 2 109 µs of CPU of a one-thread `AddNodes` block):
//!
//! * the window's own thread: its span between two clock reads next to the
//!   window's edges, less its CPU over it;
//! * the threads the framework did not start (lpg's, the tokio runtime's):
//!   listed from `/proc/self/task` at both edges (the directory is kept
//!   open and rewound), each one's CPU clock read; one whose clock advanced
//!   ran, and counts the window's elapsed time less its CPU; one that
//!   started or ended inside the window makes the figure unavailable, with
//!   its thread id and name, since its span in the window is unknown;
//! * the threads that report their own life ([`Life`]: the clones of
//!   parallel blocks, background tasks' threads, the threads a task's own
//!   code starts): each one adds, at its last instruction, its off-CPU time
//!   since it became runnable to a process-wide sum, which both edges
//!   read; its start is `CLOCK_MONOTONIC − its CPU clock − its run-queue
//!   wait` at its first instruction ([`procfs::run_delay_ns`]), so the
//!   wait between its creation and its first run is in.
//!
//! **The edges' gaps** (rmp #331). The other threads' CPU clocks are read
//! outside the window: at the start before the section clock, `getrusage`
//! and the allocator window, at the end after them, so a thread's clock
//! advance between its two reads includes what it ran in those gaps. Each
//! read records `CLOCK_MONOTONIC` next to it (before it at the start,
//! after it at the end), and the threads known at the start are read at
//! the end before the directory is listed again, so that each gap holds
//! only the probes between the window's clock and the read. The summed
//! gaps of the threads counted are stated ([`OffCpu::edge_ns`]): what a
//! counted thread ran in them is at most that. **Limit:** a thread whose
//! clock advanced only in the gaps is counted for the whole window. The
//! clock reads cannot tell such a thread from one that ran inside: in
//! `micro-small.alg` the CPU clock of `lpg-gc` advanced by more than its
//! gaps in windows where `perf --switch-events` shows it on CPU only
//! after the window's end, and in `quick.alg` windows by less than its
//! gaps where perf shows it on CPU inside (rmp #331 FINDING); making the
//! figure unavailable when the advance fits the gaps, or leaving such a
//! thread out, each disagreed with perf on one of the two inputs.
//!
//! The framework threads' waits for one another are subtracted by the
//! caller (rmp #285, [`super::FrameworkWork::waits_ns`]). A window shared
//! with concurrent runs is not read: other runs' threads and waits are in
//! it ([`SHARED`]). A thread that is none of the above and both starts and
//! ends inside one window is seen by no edge (rmp #323). With the
//! thread-creation probe (`probe.spawns`) the kernel's `FORK` and `EXIT`
//! records give its lifetime ([`OffCpu::unseen_ns`]), and its off-CPU time
//! is that lifetime less its CPU, the process's CPU less that of the
//! threads seen; without it, a window whose process CPU exceeds the summed
//! time of the threads seen ([`OffCpu::span_ns`]) has such a thread, and
//! its share is unavailable (the attribution's check,
//! [`crate::attrib::run_off_ns`]). A window where such a thread ran only
//! briefly can still pass the check: the limit is stated in the report's
//! legend.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Measure, mono_ns, own_tid, procfs, thread_cpu_ns, thread_cpu_ns_of};

/// The name prefix of lpg-bench's own helper threads (calibration, digest
/// workers): framework threads that run outside every window, never
/// counted as lpg's. A helper joined just before a window opens can
/// still be listed in `/proc/self/task` at its start edge and be gone at
/// its end (measured: the allocation calibration's threads before the
/// first window), which would read as a thread ending inside the window.
pub const HELPER_PREFIX: &str = "lpgb-";

/// Spawns a helper thread in `sc`, named with [`HELPER_PREFIX`].
///
/// # Panics
///
/// When the thread cannot be created, as [`std::thread::Scope::spawn`].
pub fn spawn_helper<'scope, T, F>(
    sc: &'scope std::thread::Scope<'scope, '_>,
    f: F,
) -> std::thread::ScopedJoinHandle<'scope, T>
where
    F: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    std::thread::Builder::new()
        .name(format!("{HELPER_PREFIX}helper"))
        .spawn_scoped(sc, f)
        .expect("failed to spawn thread")
}

/// Why a window shared with concurrent runs has no off-CPU time.
pub const SHARED: &str = "the window is shared with concurrent runs, whose threads and waits are in \
     it; the enclosing block's figure holds them";

/// The framework's threads (never listed as lpg's): those registered
/// ([`register_current`], [`Life::start`]) and those that ended since the
/// last listing (a joined thread stays in `/proc/self/task` until the
/// kernel releases it), with the kept `/proc/self/task` directory.
struct Registry {
    live: BTreeSet<i32>,
    retired: BTreeSet<i32>,
    /// The other listed threads, and whether each is a helper
    /// ([`HELPER_PREFIX`], its name read once).
    helpers: std::collections::BTreeMap<i32, bool>,
    dir: Option<rustix::fs::Dir>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    live: BTreeSet::new(),
    retired: BTreeSet::new(),
    helpers: std::collections::BTreeMap::new(),
    dir: None,
});

/// The off-CPU time reported by threads that have ended ([`Life::end`]),
/// their number, and those whose start could not be read. Relaxed: each
/// is added by an ending thread before its join returns, and read by the
/// joining side after it.
static ENDED_OFF_NS: AtomicU64 = AtomicU64::new(0);
/// Their summed lifetimes, ns (rmp #323): span from start to end.
static ENDED_SPAN_NS: AtomicU64 = AtomicU64::new(0);
static ENDED: AtomicU64 = AtomicU64::new(0);
static UNREAD: AtomicU64 = AtomicU64::new(0);
static UNREAD_REASON: Mutex<Option<String>> = Mutex::new(None);

/// The thread-creation probe, when it is open (`probe.spawns`): the
/// creation times of new threads.
static FORKS: std::sync::OnceLock<std::sync::Arc<super::spawn::Spawns>> =
    std::sync::OnceLock::new();

/// Makes the thread-creation probe's creation times the start of each
/// reporting thread's life ([`Life::start`]).
pub fn set_forks(s: std::sync::Arc<super::spawn::Spawns>) {
    let _ = FORKS.set(s);
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Registers the calling thread as the framework's (the executor's main
/// thread): never counted as lpg's thread.
pub fn register_current() {
    registry().live.insert(own_tid());
}

/// The life of a thread that reports its own off-CPU time (module
/// documentation): started at its first instruction, ended at its last.
#[derive(Debug)]
pub struct Life {
    tid: i32,
    /// When it became runnable (`CLOCK_MONOTONIC`, ns), or why unknown.
    birth: Result<u64, String>,
    /// Whether it has ended ([`Life::end_reading`]).
    ended: bool,
}

impl Life {
    /// Registers the calling thread and reads its start: its creation time
    /// from the thread-creation probe when it is open (`probe.spawns`: the
    /// kernel's `FORK` record, exact); else `CLOCK_MONOTONIC` less its CPU
    /// so far less its run-queue wait so far. The thread has not blocked
    /// before its first instruction (nothing in thread start-up waits),
    /// so its time since it became runnable is that CPU and that wait,
    /// when the kernel counts the wait: it does not for a thread placed
    /// on an idle CPU (`run_delay` was 0 for 1 985 of 2 000 new threads
    /// on 8 CPUs, against 7.2 µs median from `FORK` to the first run under
    /// perf; rmp #308 FINDING), so without the probe that wait is not in
    /// the off-CPU time.
    #[must_use]
    pub fn start() -> Life {
        // Its reads are the framework's allocations (a task's own thread
        // starts it inside measured code).
        let _fw = super::alloc::framework();
        let tid = own_tid();
        registry().live.insert(tid);
        if let Some(t) = FORKS.get().and_then(|s| s.fork_time(tid)) {
            return Life {
                tid,
                birth: Ok(t),
                ended: false,
            };
        }
        let delay = procfs::run_delay_ns();
        let t = mono_ns();
        let c = thread_cpu_ns();
        Life {
            tid,
            birth: delay.map(|d| t.saturating_sub(c).saturating_sub(d)),
            ended: false,
        }
    }

    /// Ends the life now ([`Drop`]): call it, or drop the value, at the
    /// thread's last instruction.
    pub fn end(self) {
        drop(self);
    }

    /// [`Life::end`], returning the thread's CPU clock read at its end,
    /// ns: the last reading of a framework thread's clock, where its
    /// measured exit tail ends (rmp #318).
    #[must_use]
    pub fn end_reading(mut self) -> u64 {
        self.finish()
    }

    /// Adds the thread's off-CPU time since its start (its span less its
    /// CPU clock) to the process-wide sum, and retires it, once; returns
    /// the CPU clock read.
    fn finish(&mut self) -> u64 {
        if self.ended {
            return 0;
        }
        self.ended = true;
        let _fw = super::alloc::framework();
        let c = thread_cpu_ns();
        let t = mono_ns();
        match std::mem::replace(&mut self.birth, Ok(0)) {
            Ok(b) => {
                let span = t.saturating_sub(b);
                ENDED_SPAN_NS.fetch_add(span, Ordering::Relaxed);
                ENDED_OFF_NS.fetch_add(span.saturating_sub(c), Ordering::Relaxed);
            }
            Err(e) => {
                UNREAD.fetch_add(1, Ordering::Relaxed);
                UNREAD_REASON
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(e);
            }
        }
        ENDED.fetch_add(1, Ordering::Relaxed);
        let mut r = registry();
        r.live.remove(&self.tid);
        r.retired.insert(self.tid);
        c
    }
}

impl Drop for Life {
    /// [`Life::finish`] at the thread's last instruction: what follows
    /// (its return and exit) is on CPU, in the process's CPU.
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// One thread's CPU clock read at a window edge (rmp #331).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Clock {
    tid: i32,
    /// Its CPU clock, ns.
    cpu: u64,
    /// `CLOCK_MONOTONIC` next to the read, ns: before it at a window's
    /// start, after it at a window's end, so that the gap to the window's
    /// clock holds the read.
    mono: u64,
}

/// The readings of one window edge.
#[derive(Debug, Clone, Default)]
pub struct Edge {
    /// The threads that are not the framework's and their CPU clocks.
    others: Vec<Clock>,
    /// At a window's start, the end readings of the same threads, taken
    /// next to the window's end clock ([`read_end_clocks`]), and whether
    /// they were taken; allocated with the start's readings, so that the
    /// end edge allocates nothing before its reads.
    at_end: Vec<Clock>,
    end_read: bool,
    /// At a window's start, whether [`read_start_clocks`] has read the
    /// clocks of `others`.
    start_read: bool,
    /// This thread's `CLOCK_MONOTONIC` and CPU clock, ns.
    own_mono: u64,
    own_cpu: u64,
    /// [`ENDED_OFF_NS`], [`ENDED_SPAN_NS`], [`ENDED`], [`UNREAD`].
    ended_off_ns: u64,
    ended_span_ns: u64,
    ended: u64,
    unread: u64,
}

/// The off-CPU time of the threads that ran in a window, ns (module
/// documentation). Summed over aggregated runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OffCpu {
    /// The window's own thread.
    pub own_ns: u64,
    /// The threads the framework did not start that ran in the window.
    pub others_ns: u64,
    /// Their number.
    pub others: u64,
    /// Those of them that started inside the window (counted from their
    /// creation, [`delta`]).
    pub born: u64,
    /// The threads that reported their life and ended inside the window.
    pub ended_ns: u64,
    /// Their number.
    pub ended: u64,
    /// The summed time in the window of every thread above, ns (rmp
    /// #323): the own thread's span, the window (or from its creation) for
    /// each other thread counted, each reporting thread's life. The
    /// process's CPU over the window cannot exceed it but for threads seen
    /// by no edge ([`crate::attrib::run_off_ns`]).
    pub span_ns: u64,
    /// The threads that are not the framework's and both started and
    /// ended inside the window, by the kernel's task records (`FORK` and
    /// `EXIT`, only with the thread-creation probe, `probe.spawns`; rmp
    /// #323), and their summed lifetimes, ns.
    pub unseen: u64,
    /// See [`OffCpu::unseen`].
    pub unseen_ns: u64,
    /// The summed gaps between the window's clocks and the CPU-clock
    /// reads of the other threads counted (both edges for a thread
    /// listed at both, the end edge for one counted from its creation),
    /// ns (rmp #331, #334): the CPU those threads ran outside the window
    /// but inside their reads, which their off-CPU time leaves out and
    /// the window's CPU (`getrusage`, read nearer to the window) partly
    /// holds, is at most this.
    pub edge_ns: u64,
}

impl OffCpu {
    /// Adds `o`.
    pub fn add(&mut self, o: &OffCpu) {
        self.own_ns += o.own_ns;
        self.others_ns += o.others_ns;
        self.others += o.others;
        self.born += o.born;
        self.ended_ns += o.ended_ns;
        self.ended += o.ended;
        self.span_ns += o.span_ns;
        self.unseen += o.unseen;
        self.unseen_ns += o.unseen_ns;
        self.edge_ns += o.edge_ns;
    }

    /// The off-CPU time of every thread, ns, before the framework's waits
    /// are subtracted.
    #[must_use]
    pub fn total_ns(&self) -> u64 {
        self.own_ns + self.others_ns + self.ended_ns
    }
}

impl Edge {
    /// Whether [`read_end_clocks`] has read the clock of the thread `tid`.
    pub(super) fn read_at_end(&self, tid: i32) -> bool {
        self.at_end.iter().any(|c| c.tid == tid)
    }
}

/// The threads of this process that are not the framework's; prunes the
/// retired threads no longer listed.
fn others() -> Result<Vec<i32>, String> {
    let own = own_tid();
    let mut r = registry();
    if r.dir.is_none() {
        let fd = rustix::fs::open(
            "/proc/self/task",
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|e| format!("open /proc/self/task: {e}"))?;
        r.dir = Some(rustix::fs::Dir::new(fd).map_err(|e| format!("read /proc/self/task: {e}"))?);
    }
    let Registry {
        live,
        retired,
        helpers,
        dir,
    } = &mut *r;
    let Some(dir) = dir.as_mut() else {
        return Err("/proc/self/task is not open".to_owned());
    };
    dir.rewind();
    let mut listed = Vec::with_capacity(live.len() + retired.len() + 16);
    while let Some(e) = dir.read() {
        let e = e.map_err(|e| format!("list /proc/self/task: {e}"))?;
        if let Some(tid) = e
            .file_name()
            .to_str()
            .ok()
            .and_then(|n| n.parse::<i32>().ok())
        {
            listed.push(tid);
        }
    }
    retired.retain(|t| listed.contains(t));
    helpers.retain(|t, _| listed.contains(t));
    let mut out = Vec::with_capacity(listed.len());
    for tid in listed {
        if tid == own || live.contains(&tid) || retired.contains(&tid) {
            continue;
        }
        if *helpers
            .entry(tid)
            .or_insert_with(|| procfs::thread_name(tid).starts_with(HELPER_PREFIX))
        {
            continue;
        }
        out.push(tid);
    }
    Ok(out)
}

/// Reads the CPU clock of each thread of `tids` into `out`, with
/// `CLOCK_MONOTONIC` before the read (`before`, a window's start) or after
/// it (a window's end); a thread that ended before its read is left out.
/// Allocates nothing when `out` has room.
fn read_clocks(tids: impl Iterator<Item = i32>, before: bool, out: &mut Vec<Clock>) {
    for tid in tids {
        let m0 = if before { mono_ns() } else { 0 };
        if let Some(cpu) = thread_cpu_ns_of(tid) {
            let mono = if before { m0 } else { mono_ns() };
            out.push(Clock { tid, cpu, mono });
        }
    }
}

/// The listing at a window's start: the other threads, then this thread's
/// clocks. Their CPU clocks are read later, next to the window's start
/// clock, by [`read_start_clocks`] (rmp #331), which this edge needs
/// before [`delta`].
///
/// # Errors
///
/// `/proc/self/task` is unreadable.
pub fn read_start() -> Measure<Edge> {
    let tids = others()?;
    let others = tids
        .into_iter()
        .map(|tid| Clock {
            tid,
            cpu: 0,
            mono: 0,
        })
        .collect::<Vec<_>>();
    let at_end = Vec::with_capacity(others.len());
    let ended_off_ns = ENDED_OFF_NS.load(Ordering::Relaxed);
    let ended_span_ns = ENDED_SPAN_NS.load(Ordering::Relaxed);
    let ended = ENDED.load(Ordering::Relaxed);
    let unread = UNREAD.load(Ordering::Relaxed);
    let own_mono = mono_ns();
    let own_cpu = thread_cpu_ns();
    Ok(Edge {
        others,
        at_end,
        end_read: false,
        start_read: false,
        own_mono,
        own_cpu,
        ended_off_ns,
        ended_span_ns,
        ended,
        unread,
    })
}

/// Reads, at a window's start, the CPU clocks of the threads [`read_start`]
/// listed, each with `CLOCK_MONOTONIC` before it, after those of the
/// framework's threads ([`read_framework_clocks`]): the last reads before
/// the process's `getrusage` and the window's start clock, which they
/// also complete as [`super::fold_running_threads`] does (rmp #340). A
/// thread that ended since the listing is left out. Allocates nothing.
///
/// Reading them here, not at the listing, leaves between each read and
/// the window's start clock only the hardware counters' reads when they
/// are open (rmp #348), `getrusage` and the allocator window (rmp #331
/// FINDING: 4.8-11.1 µs of gap when read at the listing, before the heap
/// marker and the section clock).
pub fn read_start_clocks(start: &mut Edge) {
    read_framework_clocks();
    // A thread that ended since the listing is left out.
    start.others.retain_mut(|c| {
        c.mono = mono_ns();
        let read = thread_cpu_ns_of(c.tid);
        c.cpu = read.unwrap_or(0);
        read.is_some()
    });
    start.start_read = true;
}

/// Reads, at a window's end, the CPU clocks of the threads read at its
/// start, each with `CLOCK_MONOTONIC` after it: called first thing after
/// the window's end clock (inside the process CPU reading's fold,
/// [`super::rusage::read_ending_with`]), so that between the clock and
/// each read lie only the allocator window's close and the hardware
/// counters' reads when they are open (rmp #348; rmp #331 FINDING:
/// 12.3-30.0 µs of gap when read after `getrusage`, the counters and the
/// heap marker). [`read_end`] takes them. Allocates nothing.
pub fn read_end_clocks(start: &mut Edge) {
    let Edge { others, at_end, .. } = start;
    at_end.clear();
    read_clocks(others.iter().map(|c| c.tid), false, at_end);
    start.end_read = true;
}

/// Reads the CPU clock of every framework thread listed by the last
/// listing but the calling one (rmp #340): the registered ones, those that
/// ended since and the helpers. Called by [`read_start_clocks`] before it
/// reads every other thread's clock, it completes
/// [`super::fold_running_threads`] without listing the threads again.
/// Allocates nothing.
pub fn read_framework_clocks() {
    let own = own_tid();
    let r = registry();
    let helpers = r.helpers.iter().filter(|&(_, &h)| h).map(|(&t, _)| t);
    for tid in r
        .live
        .iter()
        .chain(r.retired.iter())
        .copied()
        .chain(helpers)
    {
        if tid != own {
            let _ = thread_cpu_ns_of(tid);
        }
    }
}

/// The readings at a window's end, `start` those at its start: this
/// thread's clocks first, then the CPU clocks of the threads listed at the
/// start as [`read_end_clocks`] read them next to the window's end clock
/// (read now when it was not called), then the threads listed now that
/// were not, and their clocks.
///
/// # Errors
///
/// `/proc/self/task` is unreadable.
pub fn read_end(start: &Edge) -> Measure<Edge> {
    let own_cpu = thread_cpu_ns();
    let own_mono = mono_ns();
    let ended_off_ns = ENDED_OFF_NS.load(Ordering::Relaxed);
    let ended_span_ns = ENDED_SPAN_NS.load(Ordering::Relaxed);
    let ended = ENDED.load(Ordering::Relaxed);
    let unread = UNREAD.load(Ordering::Relaxed);
    let mut clocks = Vec::with_capacity(start.others.len() + 4);
    if start.end_read {
        clocks.extend_from_slice(&start.at_end);
    } else {
        read_clocks(start.others.iter().map(|c| c.tid), false, &mut clocks);
    }
    let listed = others()?;
    read_clocks(
        listed
            .into_iter()
            .filter(|t| !start.others.iter().any(|c| c.tid == *t)),
        false,
        &mut clocks,
    );
    let others = clocks;
    Ok(Edge {
        others,
        at_end: Vec::new(),
        end_read: false,
        start_read: false,
        own_mono,
        own_cpu,
        ended_off_ns,
        ended_span_ns,
        ended,
        unread,
    })
}

/// The creation time of a thread that is not the framework's, when the
/// thread-creation probe is open (`probe.spawns`).
#[must_use]
pub fn creation(tid: i32) -> Option<u64> {
    FORKS.get().and_then(|s| s.creation(tid))
}

/// The off-CPU time of the window `t0`..`t1` (`CLOCK_MONOTONIC`, ns)
/// between the readings `start` and `end` (module documentation);
/// `name(tid)` names a thread for a reason and `born(tid)` gives a
/// thread's creation time when known (the thread-creation probe): a
/// thread that is not the framework's and started inside the window then
/// counts from its creation, its CPU all inside. Pure but for `name` and
/// `born`.
///
/// Each thread's off-CPU time is its span less its CPU over it; for the
/// other threads the span is the window and their CPU is read just
/// outside it, so a thread on CPU throughout reads a little more CPU than
/// the window and counts 0, not less.
///
/// # Errors
///
/// A thread that is not the framework's started or ended inside the
/// window, or a reporting thread's start was unreadable.
pub fn delta(
    start: &Edge,
    end: &Edge,
    (t0, t1): (u64, u64),
    name: impl Fn(i32) -> String,
    born: impl Fn(i32) -> Option<u64>,
) -> Measure<OffCpu> {
    if !start.start_read {
        return Err("the start edge's thread clocks were not read (read_start_clocks)".to_owned());
    }
    let elapsed_ns = t1.saturating_sub(t0);
    let unread = end.unread.wrapping_sub(start.unread);
    if unread > 0 {
        let why = UNREAD_REASON
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default();
        return Err(format!(
            "the run-queue wait before the first run of {unread} framework threads is unknown \
             ({why})"
        ));
    }
    let own_span = end.own_mono.saturating_sub(start.own_mono);
    let mut out = OffCpu {
        own_ns: own_span.saturating_sub(end.own_cpu.saturating_sub(start.own_cpu)),
        ended_ns: end.ended_off_ns.wrapping_sub(start.ended_off_ns),
        ended: end.ended.wrapping_sub(start.ended),
        span_ns: own_span + end.ended_span_ns.wrapping_sub(start.ended_span_ns),
        ..OffCpu::default()
    };
    for c0 in &start.others {
        let tid = c0.tid;
        match end.others.iter().find(|c| c.tid == tid) {
            Some(c1) => {
                let ran = c1.cpu.saturating_sub(c0.cpu);
                if ran > 0 {
                    let gaps = t0.saturating_sub(c0.mono) + c1.mono.saturating_sub(t1);
                    out.others += 1;
                    out.others_ns += elapsed_ns.saturating_sub(ran);
                    out.span_ns += elapsed_ns;
                    out.edge_ns += gaps;
                }
            }
            None => {
                return Err(format!(
                    "thread {tid} (not the framework's) ended inside the window: its time in \
                     the window is unknown"
                ));
            }
        }
    }
    for c in &end.others {
        let (tid, c1) = (c.tid, c.cpu);
        if start.others.iter().any(|s| s.tid == tid) {
            continue;
        }
        let Some(b) = born(tid) else {
            return Err(format!(
                "thread {tid} ({}, not the framework's) started inside the window: its time in \
                 the window is unknown without its creation time (probe.spawns)",
                name(tid)
            ));
        };
        out.others += 1;
        out.born += 1;
        let span = t1.saturating_sub(b.max(t0));
        out.others_ns += span.saturating_sub(c1);
        out.span_ns += span;
        out.edge_ns += c.mono.saturating_sub(t1);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An edge whose other threads' clocks are read at `at`.
    fn edge_at(others: &[(i32, u64)], mono: u64, cpu: u64, ended: (u64, u64), at: u64) -> Edge {
        Edge {
            others: others
                .iter()
                .map(|&(tid, cpu)| Clock { tid, cpu, mono: at })
                .collect(),
            at_end: Vec::new(),
            end_read: false,
            start_read: true,
            own_mono: mono,
            own_cpu: cpu,
            ended_off_ns: ended.0,
            ended_span_ns: ended.0 * 2,
            ended: ended.1,
            unread: 0,
        }
    }

    /// An edge read at the window's clock (no gap): the start edge of the
    /// window 5 000..6 000 when `mono` is below 2 000, else its end edge.
    fn edge(others: &[(i32, u64)], mono: u64, cpu: u64, ended: (u64, u64)) -> Edge {
        edge_at(
            others,
            mono,
            cpu,
            ended,
            if mono < 2_000 { 5_000 } else { 6_000 },
        )
    }

    /// The rule on fixed readings: the own thread's span less its CPU; an
    /// other thread that ran counts the window less its CPU, one that did
    /// not run counts nothing, one on CPU throughout counts 0; the reported
    /// lives in between; a thread that starts or ends inside is unknown.
    #[test]
    fn off_cpu_rule() {
        let n = |_| "x".to_owned();
        let none = |_| None;
        let a = edge(&[(10, 100), (11, 500), (12, 0)], 1_000, 50, (7, 2));
        let z = edge(&[(10, 400), (11, 500), (12, 1_200)], 2_100, 350, (907, 5));
        let d = delta(&a, &z, (5_000, 6_000), n, none).unwrap();
        assert_eq!(
            d,
            OffCpu {
                own_ns: 1_100 - 300,
                others_ns: 1_000 - 300,
                others: 2,
                born: 0,
                ended_ns: 900,
                ended: 3,
                span_ns: 1_100 + 2 * 1_000 + 1_800,
                unseen: 0,
                unseen_ns: 0,
                edge_ns: 0,
            }
        );
        assert_eq!(d.total_ns(), 800 + 700 + 900);
        let gone = edge(&[(10, 400)], 2_100, 350, (7, 2));
        assert!(
            delta(&a, &gone, (5_000, 6_000), n, none)
                .unwrap_err()
                .contains("thread 11")
        );
        let new = edge(&[(10, 1), (11, 1), (12, 1), (13, 1)], 2_100, 350, (7, 2));
        assert!(
            delta(&a, &new, (5_000, 6_000), n, none)
                .unwrap_err()
                .contains("thread 13 (x")
        );
        // With its creation time, a new thread counts from it: 600 ns in
        // the window less its 1 ns of CPU (thread 12 ran: 1 000 − 1).
        let d = delta(&a, &new, (5_000, 6_000), n, |t| (t == 13).then_some(5_400)).unwrap();
        assert_eq!((d.others, d.born, d.others_ns), (2, 1, 999 + 599));
        let mut u = z.clone();
        u.unread = 1;
        assert!(
            delta(&a, &u, (5_000, 6_000), n, none)
                .unwrap_err()
                .contains("run-queue")
        );
    }

    /// rmp #331: each counted thread's gaps between its reads and the
    /// window's clocks are summed (both edges for a thread listed at both,
    /// the end edge for one counted from its creation); a thread whose
    /// advance fits in them is still counted (module documentation, The
    /// edges' gaps, Limit).
    #[test]
    fn edge_gaps_are_summed() {
        let n = |_| "lpg-gc".to_owned();
        let none = |_| None;
        // Read 4 µs before t0 and 12 µs after t1: 16 µs of gaps.
        let a = edge_at(&[(10, 1_000)], 1_000, 0, (0, 0), 1_000_000 - 4_000);
        let ran_10 = edge_at(&[(10, 11_000)], 2_100, 0, (0, 0), 7_000_000 + 12_000);
        let d = delta(&a, &ran_10, (1_000_000, 7_000_000), n, none).unwrap();
        assert_eq!(
            (d.others, d.others_ns, d.edge_ns),
            (1, 6_000_000 - 10_000, 16_000)
        );
        // A thread born inside: its end gap.
        let born = edge_at(
            &[(10, 1_000), (11, 500)],
            2_100,
            0,
            (0, 0),
            7_000_000 + 3_000,
        );
        let d = delta(&a, &born, (1_000_000, 7_000_000), n, |t| {
            (t == 11).then_some(6_000_000)
        })
        .unwrap();
        assert_eq!((d.others, d.born, d.edge_ns), (1, 1, 3_000));
    }

    /// A thread that sleeps 20 ms in a window is counted as off CPU for
    /// about that long; one that did not run is not counted; a reporting
    /// thread's off-CPU time is read by the window it ends in.
    #[test]
    fn live_threads_are_read() {
        register_current();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = std::sync::Arc::clone(&stop);
        let idle = std::thread::spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut a = read_start().unwrap();
        read_start_clocks(&mut a);
        let t0 = mono_ns();
        std::thread::scope(|s| {
            s.spawn(|| {
                let l = Life::start();
                std::thread::sleep(std::time::Duration::from_millis(20));
                l.end();
            });
        });
        let t1 = mono_ns();
        read_end_clocks(&mut a);
        let z = read_end(&a).unwrap();
        let d = delta(&a, &z, (t0, t1), procfs_name, |_| None).unwrap();
        stop.store(true, Ordering::Relaxed);
        idle.join().unwrap();
        assert_eq!(d.ended, 1, "{d:?}");
        assert!(d.ended_ns >= 20_000_000, "{d:?}");
        assert!(d.own_ns >= 19_000_000, "{d:?}");
    }

    fn procfs_name(tid: i32) -> String {
        procfs::thread_name(tid)
    }
}
