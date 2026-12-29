//! The measurement probes of a task run (TS-30 Benchmark framework,
//! Measurement model; rmp #115).
//!
//! Every figure is process-wide (DECISION 1571 on rmp #113). A probe whose
//! source cannot give a figure yields `Err(reason)`, which reports print as
//! unavailable with that reason (Reporting honesty, rule 3).
//!
//! **Order.** Probe reads sit outside the measured interval where the
//! source allows. At the start: per-thread CPU by name (optional),
//! `/proc/self/status`, lpg metrics, `Storage` counters, thread creations,
//! `/proc/self/io`, the listing of the threads for the off-CPU time, the
//! section clock (the calling thread's CPU clock; [`SectionClock`]), the
//! CPU clocks of the other threads, the hardware counters, the process's
//! `getrusage`, the allocator window, then the clock. At the end: the
//! clock, the allocator window, the calling thread's CPU clock, the
//! hardware counters, the CPU clocks of the other threads, `getrusage`,
//! the section clock, then the others in reverse. The hardware counters
//! are read inside the other threads' clock reads, whose number follows
//! the thread count (rmp #348), and every `/proc` read and listing (rmp
//! #326): what remains in their interval (the other counters' reads, the
//! clock and `getrusage` reads, the allocator window) does not depend on
//! the threads alive, is calibrated on empty intervals
//! ([`calibrate::Calibration::residual_hw`]) and printed beside the
//! counters, never subtracted. `/proc/self/io` is read outside the two process `getrusage`
//! readings, so that its reads add no CPU to the interval (rmp #272; rmp
//! #259 FINDING FD5). What remains inside — the two clock reads, the
//! allocator window, the parts of the `getrusage` reads that fall between
//! their own sampling points, and the bytes the start read of
//! `/proc/self/io` adds to `rchar` after sampling it — is the residual
//! overhead the calibration measures on an empty interval ([`calibrate`]).
//!
//! **Exact process CPU at an edge** (rmp #340). Each process CPU reading
//! (`getrusage`, [`process_cpu_ns`]) follows a read of every other live
//! thread's CPU clock ([`fold_running_threads`]), without which a thread
//! running on another CPU counts only up to its last scheduler tick. At a
//! window's start the reads come before `getrusage`, outside the window;
//! at its end the window's reading is taken at the calling thread's clock
//! read before them ([`rusage::read_ending_with`]), so that their CPU on
//! this thread is not the window's either.
//!
//! **Other running threads at an edge** (rmp #347). A thread that runs
//! across an edge adds to the window the CPU it ran between its clock read
//! and the window's clock, always outside the window. The reads are
//! therefore the last before `getrusage` at the start and the first after
//! the calling thread's clock at the end ([`fold_ending`]), and each
//! thread is read once per edge. What remains is at most the time from
//! the first of those reads to the window's start clock and from its end
//! clock to the last read: measured at every window
//! ([`End::edge_gap_ns`]) and printed ([`FrameworkRuns::edge_gap_text`]),
//! never subtracted, since no clock tells how much of it a thread ran.
//!
//! **One reading per edge** (rmp #296). When the section clock is the
//! process's ([`SectionClock::Process`]), the window's own `getrusage`
//! reading is the section clock's reading at that edge: `user + sys` is
//! the same `sum_exec_runtime` sum `CLOCK_PROCESS_CPUTIME_ID` reads
//! ([`rusage`]), so the framework section before the window ends, and the
//! one after it starts, exactly where the window's CPU does, and no CPU
//! between two readings falls outside both.
//!
//! **Framework allocations** are counted aside on the executor's threads
//! ([`alloc::framework`]); the probes themselves run in that mode.

pub mod alloc;
pub mod calibrate;
pub mod hw;
pub mod metrics;
pub mod offcpu;
pub mod procfs;
pub mod rusage;
pub mod spawn;
pub mod storage;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use self::alloc::{AllocDelta, AllocStart};
use self::hw::{HwCounters, HwDelta, HwValue};
use self::metrics::{MetricDelta, MetricsAggregator, MetricsStart};
use self::offcpu::OffCpu;
use self::procfs::{Io, Memory, ThreadCpu};
use self::rusage::Rusage;
use self::spawn::{SpawnCount, Spawns};
use self::storage::{StorageCounters, StorageCounts};

/// A figure, or the exact reason its source cannot give it.
pub type Measure<T> = Result<T, String>;

/// `CLOCK_MONOTONIC` in nanoseconds: the clock of elapsed times and of the
/// task marks a profile is attributed with (std's `Instant` reads the same
/// clock on Linux, by its documentation).
#[must_use]
pub fn mono_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    #[allow(clippy::cast_sign_loss)]
    let ns = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
    ns
}

/// `CLOCK_THREAD_CPUTIME_ID` in nanoseconds: the calling thread's CPU
/// time (rmp #284). The kernel samples it with `task_sched_runtime`, which
/// adds the runtime pending since the last tick or context switch
/// (`kernel/time/posix-cpu-timers.c` `cpu_clock_sample`, Linux v7.0), so a
/// short interval reads its exact CPU time. `getrusage(RUSAGE_THREAD)`
/// reads the runtime as of the last tick or switch instead
/// (`kernel/sys.c` `getrusage`, `task_cputime_adjusted`): 354 of 400
/// readings of a 118 µs busy interval were 0 (rmp #283 FINDING 2552).
#[must_use]
pub fn thread_cpu_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    #[allow(clippy::cast_sign_loss)]
    let ns = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
    ns
}

/// The CPU clock of the thread `tid` of this process in nanoseconds, read
/// from any thread (rmp #304): its clock id is
/// `MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED)` = `(!tid << 3) | 6`, the
/// Linux ABI value glibc's `pthread_getcpuclockid` returns
/// (`include/linux/posix-timers_types.h`, `CPUCLOCK_PERTHREAD_MASK` 4,
/// `CPUCLOCK_SCHED` 2). A blocked thread's reading is its runtime until it
/// blocked. `None` when the thread has exited or the read fails.
#[must_use]
pub fn thread_cpu_ns_of(tid: i32) -> Option<u64> {
    let id = nix::time::ClockId::from_raw(((!tid) << 3) | 6);
    let t = nix::time::clock_gettime(id).ok()?;
    #[allow(clippy::cast_sign_loss)]
    let ns = t.tv_sec() as u64 * 1_000_000_000 + t.tv_nsec() as u64;
    Some(ns)
}

/// The calling thread's id, read from the kernel once per thread.
#[must_use]
pub fn own_tid() -> i32 {
    thread_local! {
        static TID: i32 = rustix::thread::gettid().as_raw_nonzero().get();
    }
    TID.with(|t| *t)
}

/// Waits until the thread `tid` of this process, joined, is gone from
/// `/proc/self/task`, at most `limit`; returns whether it is (rmp #346).
///
/// `pthread_join` returns when the kernel clears the thread's
/// `clear_child_tid` word, in `do_exit` → `exit_mm` → `mm_release`, before
/// the rest of its exit; the thread leaves `/proc` in `release_task` →
/// `__exit_signal`, which adds its runtime to the process's
/// (`sum_sched_runtime`) and unhashes it under the same lock (`kernel/
/// exit.c`, Linux v7.0). Once it is gone, every reading of the process's
/// clock holds all of its CPU that any reading ever will.
#[must_use]
pub fn wait_released(tid: i32, limit: std::time::Duration) -> bool {
    use std::io::Write;
    let mut buf = [0u8; 40];
    let len = {
        let mut w = &mut buf[..];
        if write!(w, "/proc/self/task/{tid}").is_err() {
            return false;
        }
        40 - w.len()
    };
    let Ok(path) = std::str::from_utf8(&buf[..len]) else {
        return false;
    };
    let gone = || {
        matches!(
            rustix::fs::accessat(
                rustix::fs::CWD,
                path,
                rustix::fs::Access::EXISTS,
                rustix::fs::AtFlags::empty(),
            ),
            Err(rustix::io::Errno::NOENT)
        )
    };
    if gone() {
        return true;
    }
    let t0 = std::time::Instant::now();
    loop {
        std::thread::yield_now();
        if gone() {
            return true;
        }
        if t0.elapsed() >= limit {
            return false;
        }
    }
}

/// The threads [`fold_running_threads`] and [`fold_ending`] read: the kept
/// `/proc/self/task` directory, the buffer its entries are read into, the
/// thread ids it listed last, those it listed before ([`fold_ending`]) and
/// the directory's link count then.
struct Tasks {
    fd: rustix::fd::OwnedFd,
    buf: Vec<u8>,
    tids: Vec<i32>,
    before: Vec<i32>,
    nlink: u64,
}

static TASKS: Mutex<Option<Tasks>> = Mutex::new(None);

/// Bytes of one `getdents64` read of `/proc/self/task`: a thread's entry
/// takes 24 to 32 bytes, so one read lists up to 128 threads; more take
/// more reads.
const TASK_DIR_BUF: usize = 4096;

/// The thread ids kept without growing the list.
const TASKS_KEPT: usize = 256;

impl Tasks {
    fn open() -> rustix::io::Result<Tasks> {
        let fd = rustix::fs::open(
            "/proc/self/task",
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        let mut t = Tasks {
            fd,
            buf: Vec::with_capacity(TASK_DIR_BUF),
            tids: Vec::with_capacity(TASKS_KEPT),
            before: Vec::with_capacity(TASKS_KEPT),
            nlink: 0,
        };
        t.list()?;
        Ok(t)
    }

    /// Lists the threads, with the directory's link count before the
    /// listing: 2 plus the number of threads (`fs/proc/base.c`
    /// `proc_task_getattr` adds `get_nr_threads`), so that a thread that
    /// starts during the listing changes the count the next call reads.
    fn list(&mut self) -> rustix::io::Result<()> {
        self.nlink = self.links()?;
        self.tids.clear();
        rustix::fs::seek(&self.fd, rustix::fs::SeekFrom::Start(0))?;
        let mut dir = rustix::fs::RawDir::new(&self.fd, self.buf.spare_capacity_mut());
        while let Some(e) = dir.next() {
            let e = e?;
            let name = e.file_name().to_bytes();
            let mut tid: i32 = 0;
            let mut digits = !name.is_empty();
            for &b in name {
                if b.is_ascii_digit() {
                    tid = tid.saturating_mul(10).saturating_add(i32::from(b - b'0'));
                } else {
                    digits = false;
                    break;
                }
            }
            if digits {
                self.tids.push(tid);
            }
        }
        Ok(())
    }

    /// Whether the number of threads has changed since the last listing.
    fn changed(&self) -> bool {
        self.links() != Ok(self.nlink)
    }

    /// The link count of the directory.
    // `st_nlink` has 64 bits on x86-64 and 32 on AArch64.
    #[allow(clippy::useless_conversion)]
    fn links(&self) -> rustix::io::Result<u64> {
        Ok(u64::from(rustix::fs::fstat(&self.fd)?.st_nlink))
    }

    /// Reads the CPU clock of every listed thread but those `skip` names;
    /// `false` when a read failed (the thread has ended).
    fn read(&self, skip: impl Fn(i32) -> bool) -> bool {
        let mut all = true;
        for &tid in &self.tids {
            if !skip(tid) && thread_cpu_ns_of(tid).is_none() {
                all = false;
            }
        }
        all
    }
}

/// The kept [`Tasks`], opened at the first call; `None` when the directory
/// cannot be opened or listed.
fn tasks(kept: &mut Option<Tasks>) -> Option<&mut Tasks> {
    if kept.is_none() {
        *kept = Tasks::open().ok();
    }
    kept.as_mut()
}

/// Makes every process CPU reading that follows hold the CPU of the
/// process's other running threads up to now (rmp #340): reads the CPU
/// clock of every other live thread.
///
/// `getrusage(RUSAGE_SELF)` and `CLOCK_PROCESS_CPUTIME_ID` add only the
/// calling thread's runtime pending since its last tick or context
/// switch; another thread running on another CPU counts up to its own
/// last tick or switch, up to 1 ms behind at `CONFIG_HZ=1000` (Linux
/// `kernel/sched/cputime.c` `thread_group_cputime`: "we skip account those
/// pending times"; rmp #339 FINDING 3005). Reading a thread's CPU clock
/// samples it with `task_sched_runtime`, which adds a running thread's
/// pending runtime to its total (`kernel/time/posix-cpu-timers.c`
/// `cpu_clock_sample`, `kernel/sched/core.c` `task_sched_runtime`), so a
/// process reading right after this one misses only what the other
/// threads ran between their read and it.
///
/// The threads are those `/proc/self/task` listed last, listed again when
/// the directory's link count (2 plus the number of threads) has changed
/// since, or when a read fails (a thread has ended, so another may have
/// started in its place). A thread that starts after the listing and
/// before the reading is not read: in its place, a thread that started
/// while another ended since the last listing and whose ended
/// predecessor's read still succeeded (it has not been released) is read
/// from the next call on.
///
/// The directory is opened, and the buffers allocated, at the first call
/// ([`Probes::new`] makes it outside every window); later calls allocate
/// nothing unless the process has more than 256 threads. A failure to open
/// or list the directory leaves the readings as the kernel gives them.
pub fn fold_running_threads() {
    let own = own_tid();
    let mut g = TASKS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(t) = tasks(&mut g) else { return };
    if t.changed() && t.list().is_err() {
        return;
    }
    if !t.read(|tid| tid == own) && t.list().is_ok() {
        let _ = t.read(|tid| tid == own);
    }
}

/// [`fold_running_threads`] at a window's end (rmp #347), where a running
/// thread adds to the window what it runs until its clock is read: reads
/// the threads listed last first, and only then checks the directory's
/// link count; when it has changed, or a read failed, lists the threads
/// again and reads those the first pass did not. A thread is never read
/// twice, since the second read would add its CPU since the first; nor is
/// one that `done` names, which the caller has read at this edge.
pub fn fold_ending(done: impl Fn(i32) -> bool) {
    let own = own_tid();
    let mut g = TASKS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(t) = tasks(&mut g) else { return };
    let all = t.read(|tid| tid == own || done(tid));
    if all && !t.changed() {
        return;
    }
    std::mem::swap(&mut t.tids, &mut t.before);
    if t.list().is_ok() {
        let _ = t.read(|tid| tid == own || done(tid) || t.before.contains(&tid));
    }
}

/// `CLOCK_PROCESS_CPUTIME_ID` in nanoseconds: the CPU time of every
/// thread of the process, those that have exited included (rmp #291),
/// read after [`fold_running_threads`] (rmp #340). The kernel adds the
/// calling thread's pending runtime and every other thread's runtime as of
/// its last tick, context switch or clock read
/// (`kernel/time/posix-cpu-timers.c` `cpu_clock_sample_group`,
/// `kernel/sched/cputime.c` `thread_group_cputime`, Linux v7.0); the fold
/// makes that last read just before this one for every thread listed, so
/// an interval misses only what other threads ran between their read and
/// this one, and the CPU of a thread started after the listing until its
/// first tick or switch.
#[must_use]
pub fn process_cpu_ns() -> u64 {
    fold_running_threads();
    process_clock_ns()
}

/// [`process_cpu_ns`], also returning the calling thread's clock read
/// after the fold and just before the process's clock, ns (rmp #346):
/// where a section of this thread's clock ends before this reading and a
/// section of the process's clock starts at it, the edge's CPU on this
/// thread is this thread reading less the section's end (the fold
/// included), and the process clock's read itself is in neither.
#[must_use]
pub fn process_cpu_ns_after_thread() -> (u64, u64) {
    fold_running_threads();
    let t = thread_cpu_ns();
    (process_clock_ns(), t)
}

/// [`process_cpu_ns`], also returning the calling thread's clock read
/// just after the process's clock, ns (rmp #346): where a section of the
/// process's clock ends at this reading and a section of this thread's
/// clock starts after it, the edge's CPU on this thread is that
/// section's start less this thread reading, and the process clock's
/// read itself is in neither.
#[must_use]
pub fn process_cpu_ns_then_thread() -> (u64, u64) {
    let p = process_cpu_ns();
    (p, thread_cpu_ns())
}

/// `CLOCK_PROCESS_CPUTIME_ID` in nanoseconds without the fold of
/// [`process_cpu_ns`] (rmp #346): the calling thread's CPU up to now, and
/// every other thread's up to its last tick, context switch or clock read,
/// an exited thread's whole. For the two ends of an upper bound of an
/// exited thread's CPU after a reading on that thread: each thread's term
/// of the difference is never negative, and the exited thread's is exact.
#[must_use]
pub fn process_cpu_ns_unfolded() -> u64 {
    process_clock_ns()
}

fn process_clock_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    #[allow(clippy::cast_sign_loss)]
    let ns = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
    ns
}

/// The CPU clock of a framework section (rmp #291).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionClock {
    /// The running thread's ([`thread_cpu_ns`]): a section during which
    /// measured code can run on another thread.
    Thread,
    /// The process's ([`process_cpu_ns`]): a section during which no
    /// measured code can run on another thread, so that the lpg work it
    /// starts on lpg's threads is in it (with lpg's background work of
    /// that time).
    Process,
}

impl SectionClock {
    /// [`SectionClock::Process`] when `serial`, else
    /// [`SectionClock::Thread`].
    #[must_use]
    pub fn of(serial: bool) -> SectionClock {
        if serial {
            SectionClock::Process
        } else {
            SectionClock::Thread
        }
    }

    /// The clock's reading, ns.
    #[must_use]
    pub fn now(self) -> u64 {
        match self {
            SectionClock::Thread => thread_cpu_ns(),
            SectionClock::Process => process_cpu_ns(),
        }
    }

    /// The clock's reading and the calling thread's clock read at it, ns
    /// (rmp #346): for the thread's clock, that reading twice; for the
    /// process's, [`process_cpu_ns_then_thread`], where a section of this
    /// thread's clock that follows can start.
    #[must_use]
    pub fn now_marked(self) -> (u64, u64) {
        match self {
            SectionClock::Thread => {
                let t = thread_cpu_ns();
                (t, t)
            }
            SectionClock::Process => process_cpu_ns_then_thread(),
        }
    }

    /// The clock's reading at a window edge whose process `getrusage`
    /// reading is `ru`, ns (rmp #296): the process's clock is `ru` itself
    /// (`user + sys`, [`Rusage::cpu_ns`]), so that the edge has one
    /// sampling point; the thread's clock, or the process's when `ru` is
    /// unavailable, is read now.
    #[must_use]
    pub fn at_edge(self, ru: &Measure<Rusage>) -> u64 {
        match (self, ru) {
            (SectionClock::Process, Ok(r)) => r.cpu_ns(),
            _ => self.now(),
        }
    }
}

/// The resources of one task run, or their sum over aggregated runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Resources {
    /// `getrusage` change.
    pub cpu: Measure<Rusage>,
    /// Heap change.
    pub alloc: Measure<AllocDelta>,
    /// `VmRSS` at the end and the peak resident set size of the run
    /// ([`procfs::peak_close`]), summed over aggregated runs.
    pub memory: Measure<Memory>,
    /// `/proc/self/io` change.
    pub io: Measure<Io>,
    /// Counting `Storage` change.
    pub storage: Measure<StorageCounts>,
    /// Bytes of the work directory at the end (summed over aggregated
    /// runs).
    pub space: Measure<u64>,
    /// lpg metric changes.
    pub metrics: BTreeMap<String, MetricDelta>,
    /// Hardware counter changes.
    pub hw: Measure<HwDelta>,
    /// CPU ticks per thread name (user, system); empty unless
    /// `probe.threads` is on.
    pub threads: Vec<(String, u64, u64)>,
    /// Threads the process created ([`spawn`]; rmp #248).
    pub spawns: Measure<u64>,
    /// The framework's own work inside the interval, on the threads that
    /// ran it: the sections of its child runs outside their own windows
    /// (rmp #272). Zero sections for a task run.
    pub framework: Measure<FrameworkWork>,
    /// The off-CPU time of the threads that ran in the window (rmp #308,
    /// [`offcpu`]), before the framework's waits are subtracted.
    pub off_cpu: Measure<OffCpu>,
    /// Whether this is an aggregate of concurrent (shared) runs whose
    /// process-wide figures were not summed ([`Resources::overlap`]; rmp
    /// #271): the metric deltas and per-thread-name ticks are then empty
    /// for that reason, not because nothing moved.
    pub overlap: bool,
}

/// Why an aggregate of concurrent runs has no process-wide figure (rmp
/// #271, rmp #259 FINDING FD1): each run's window counts the other runs'
/// work too, so their sum is no quantity of any run.
pub const SHARED_OVERLAP: &str = "concurrent runs' process-wide deltas overlap; the enclosing run holds them \
     once (an aggregate of shared runs sums no process-wide figure, rmp #271)";

/// The framework's work in measured sections (rmp #272): the part of each
/// child run outside its own window (set-up and tear-down, hooks, probes,
/// statistics and spool), the release of a sequence's tasks at its
/// end (rmp #291), and the creation and joining of a parallel block's
/// threads (rmp #299), timed by the clock and a CPU clock at both ends of
/// each section: the process's when no measured code can run on another
/// thread meanwhile, so that the lpg work the section starts on lpg's
/// threads is in it, else the running thread's ([`SectionClock`]; rmp
/// #284, #291). Never subtracted from any figure; reported beside them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameworkWork {
    /// Sections measured (two per child run: before and after its window;
    /// one per release of a sequence's tasks; per parallel block, one for
    /// creating its clones, one for joining them, and one per clone for
    /// its thread's end, rmp #299).
    pub sections: u64,
    /// Child runs they belong to.
    pub runs: u64,
    /// Elapsed time, ns, summed over the sections (over threads too).
    pub elapsed_ns: u64,
    /// The sections' CPU time, ns, exact: the process's for a serial
    /// section, the running thread's otherwise ([`SectionClock`]; rmp
    /// #284, #291). It also holds the exit tails of the framework threads
    /// joined in a section of the joining thread's clock (rmp #318): each
    /// one's CPU after its last section until its last reading, read with
    /// its own clock; what follows that reading is the thread's exit
    /// ([`FrameworkWork::thread_exits`]).
    pub cpu_ns: u64,
    /// Sections that ran while measured code could run on another thread
    /// (parallel or background tasks; rmp #291): their CPU is the running
    /// thread's, and the lpg work they started on lpg's threads counts in
    /// the enclosing windows as measured code.
    pub concurrent_sections: u64,
    /// Window edges with two clock reads (rmp #304): a window whose
    /// section clock is the thread's (a clone of a parallel block of
    /// several threads, a background task) reads that clock and the
    /// process's `getrusage` at an edge, and the CPU between the two reads
    /// is in no section and no window, so it is counted in the enclosing
    /// windows' CPU and in no `fwkCPU`; likewise where a section of one
    /// clock follows a section of the other. Counted here, with their
    /// measured CPU ([`FrameworkWork::clock_edge_ns`]); never subtracted.
    pub clock_edges: u64,
    /// The CPU of those edges, ns, measured (rmp #346): per edge, on the
    /// thread that read both clocks, its clock's reading on the far side
    /// of the other clock's reading less its reading on the near side, so
    /// that each edge holds, besides the CPU between the two sections or
    /// between a section and a window, part of one clock read (the
    /// process clock's read and, before it, the fold of the other threads'
    /// clocks, [`fold_running_threads`], with the hardware counters' reads
    /// when they are open, rmp #348). Never subtracted.
    pub clock_edge_ns: u64,
    /// The time framework threads spent blocked (off CPU: each wait's
    /// elapsed time less the CPU its thread ran meanwhile, read by the
    /// waiting thread once it runs again) waiting for other framework
    /// threads inside the interval, ns (rmp #308): a parallel block's
    /// spawning thread waiting for its clones to be ready and to end, a
    /// gated clone waiting for the block to go, a clone waiting in the
    /// rendezvous to be let exit, every join of a clone or of a background
    /// task's thread, the spawn handshake of a background task and a paced
    /// block's sleeps. The off-CPU time leaves it out (rmp #285): the
    /// waiting thread is not waiting for lpg ([`offcpu`]).
    pub waits_ns: u64,
    /// Framework threads joined in a section of the joining thread's
    /// clock (background tasks' threads, the clones of a parallel block
    /// started by a clone; rmp #311, #312): each one's exit after its last
    /// reading is counted in the enclosing windows' CPU, and its clock
    /// ends with it. Counted here; never subtracted.
    pub thread_exits: u64,
    /// Of those exits, the ones that readings of the process's clock
    /// bracket with no section of the process's clock in between (rmp
    /// #346): a parallel block's clones, from the last clone's end
    /// reading to the block window's end reading; background threads
    /// whose last reading falls inside the joining thread's section, from
    /// that reading to the end of the joins. The others (a background
    /// thread that ended before that section, while other sections and
    /// windows ran, possibly of the process's clock; a block with no
    /// window end reading) are counted, not measured.
    pub thread_exits_bounded: u64,
    /// An upper bound of the CPU of the bounded exits, ns (rmp #346): the
    /// process's CPU between the bracketing readings less the framework
    /// sections and exit tails measured in that interval, so that it also
    /// holds any other CPU of that interval in no section. Never
    /// subtracted.
    pub thread_exit_bound_ns: u64,
    /// The measured exit tails of those threads, ns (rmp #318): each one's
    /// CPU after its last section until its last reading, read with its
    /// own clock. Part of [`FrameworkWork::cpu_ns`], shown apart.
    pub exit_tail_ns: u64,
    /// The CPU of the thread of each task window whose section clock is
    /// the thread's at both edges (a clone of a parallel block of several
    /// threads, a background task), ns, measured between the thread
    /// readings just inside the window's edges (rmp #341, #346): the
    /// task's own CPU on its thread; its two edges are in
    /// [`FrameworkWork::clock_edge_ns`]. In no section; never subtracted.
    /// Counted for tasks only, not sequences, whose thread CPU between
    /// their edges holds their children's sections and windows. It
    /// completes a block's CPU thread by thread: in a block row, the
    /// window's CPU less `cpu_ns`, this and `clock_edge_ns` is the CPU of
    /// the clones' exits and of threads that are not the framework's while
    /// measured code may run, and the CPU no clock read; never less than
    /// zero, beyond the part of a clock read each measured edge holds,
    /// unless some CPU is counted twice.
    pub window_thread_ns: u64,
}

impl FrameworkWork {
    /// Adds `o`.
    pub fn add(&mut self, o: &FrameworkWork) {
        self.sections += o.sections;
        self.runs += o.runs;
        self.elapsed_ns += o.elapsed_ns;
        self.cpu_ns += o.cpu_ns;
        self.concurrent_sections += o.concurrent_sections;
        self.clock_edges += o.clock_edges;
        self.clock_edge_ns += o.clock_edge_ns;
        self.waits_ns += o.waits_ns;
        self.thread_exits += o.thread_exits;
        self.thread_exits_bounded += o.thread_exits_bounded;
        self.thread_exit_bound_ns += o.thread_exit_bound_ns;
        self.exit_tail_ns += o.exit_tail_ns;
        self.window_thread_ns += o.window_thread_ns;
    }

    /// `self - before`.
    #[must_use]
    pub fn since(&self, before: &FrameworkWork) -> FrameworkWork {
        FrameworkWork {
            sections: self.sections - before.sections,
            runs: self.runs - before.runs,
            elapsed_ns: self.elapsed_ns - before.elapsed_ns,
            cpu_ns: self.cpu_ns - before.cpu_ns,
            concurrent_sections: self.concurrent_sections - before.concurrent_sections,
            clock_edges: self.clock_edges - before.clock_edges,
            clock_edge_ns: self.clock_edge_ns - before.clock_edge_ns,
            waits_ns: self.waits_ns - before.waits_ns,
            thread_exits: self.thread_exits - before.thread_exits,
            thread_exits_bounded: self.thread_exits_bounded - before.thread_exits_bounded,
            thread_exit_bound_ns: self.thread_exit_bound_ns - before.thread_exit_bound_ns,
            exit_tail_ns: self.exit_tail_ns - before.exit_tail_ns,
            window_thread_ns: self.window_thread_ns - before.window_thread_ns,
        }
    }
}

/// Why a run's space is not measured (rmp #265).
pub const SPACE_NOT_MEASURED: &str = "the work directory is walked at the end of sequence runs and of tasks at depth 0 or 1 only (rmp #265: a walk at every run end took 11-15 % of the probe time)";

impl Default for Resources {
    fn default() -> Resources {
        fn none<T>() -> Measure<T> {
            Err("not measured".to_owned())
        }
        Resources {
            cpu: none(),
            alloc: none(),
            memory: none(),
            io: none(),
            storage: none(),
            space: none(),
            metrics: BTreeMap::new(),
            hw: none(),
            threads: Vec::new(),
            spawns: none(),
            framework: none(),
            off_cpu: none(),
            overlap: false,
        }
    }
}

fn add_measure<T: Clone>(a: &mut Measure<T>, b: &Measure<T>, f: impl FnOnce(&mut T, &T)) {
    match (a.as_mut(), b) {
        (Ok(x), Ok(y)) => f(x, y),
        (Ok(_), Err(e)) => *a = Err(e.clone()),
        (Err(_), _) => {}
    }
}

impl Resources {
    /// Adds `o` (Lucene `TaskStats.add`): changes add up; end gauges add up
    /// too, to be averaged per run. A figure unavailable in either side is
    /// unavailable in the sum.
    pub fn add(&mut self, o: &Resources) {
        add_measure(&mut self.cpu, &o.cpu, Rusage::add);
        add_measure(&mut self.alloc, &o.alloc, AllocDelta::add);
        add_measure(&mut self.memory, &o.memory, |a, b| {
            a.rss_kib += b.rss_kib;
            a.hwm_kib += b.hwm_kib;
            a.start_rss_kib += b.start_rss_kib;
        });
        add_measure(&mut self.io, &o.io, Io::add);
        add_measure(&mut self.storage, &o.storage, StorageCounts::add);
        add_measure(&mut self.space, &o.space, |a, b| *a += b);
        for (k, v) in &o.metrics {
            match self.metrics.get_mut(k) {
                Some(m) => m.add(v),
                None => {
                    self.metrics.insert(k.clone(), v.clone());
                }
            }
        }
        add_measure(&mut self.hw, &o.hw, HwDelta::add);
        for (n, u, s) in &o.threads {
            match self.threads.iter_mut().find(|t| &t.0 == n) {
                Some(t) => {
                    t.1 += u;
                    t.2 += s;
                }
                None => self.threads.push((n.clone(), *u, *s)),
            }
        }
        add_measure(&mut self.spawns, &o.spawns, |a, b| *a += b);
        add_measure(&mut self.framework, &o.framework, FrameworkWork::add);
        add_measure(&mut self.off_cpu, &o.off_cpu, OffCpu::add);
    }

    /// Makes `self` the aggregate of runs that include a shared one (rmp
    /// #271): every process-wide figure (CPU, heap, resident set, I/O,
    /// `Storage` counts, hardware counters, thread creations, lpg metric
    /// deltas, per-thread-name ticks) becomes unavailable with
    /// [`SHARED_OVERLAP`], so that no overlapping delta is ever summed.
    /// The framework's per-thread sections and the work directory's space
    /// are kept; the caller adds them.
    pub fn overlap(&mut self) {
        fn e<T>() -> Measure<T> {
            Err(SHARED_OVERLAP.to_owned())
        }
        self.cpu = e();
        self.alloc = e();
        self.memory = e();
        self.io = e();
        self.storage = e();
        self.hw = e();
        self.spawns = e();
        self.off_cpu = e();
        self.metrics.clear();
        self.threads.clear();
        self.overlap = true;
    }

    /// [`Resources::overlap`] plus `o`'s framework sections and space.
    pub fn add_overlapping(&mut self, o: &Resources) {
        self.overlap();
        add_measure(&mut self.space, &o.space, |a, b| *a += b);
        add_measure(&mut self.framework, &o.framework, FrameworkWork::add);
    }
}

/// `f(after, before)` when both readings exist, else the first reason.
fn diff<T, U>(before: &Measure<T>, after: Measure<T>, f: impl FnOnce(&T, &T) -> U) -> Measure<U> {
    match (before, after) {
        (Ok(b), Ok(a)) => Ok(f(&a, b)),
        (Err(e), _) => Err(e.clone()),
        (_, Err(e)) => Err(e),
    }
}

/// The probes of a run.
pub struct Probes {
    storage: Arc<StorageCounters>,
    metrics: Arc<MetricsAggregator>,
    hw: Mutex<Measure<HwCounters>>,
    spawns: Measure<Arc<Spawns>>,
    work_dir: Option<PathBuf>,
    threads: bool,
}

/// The probe readings at the start of an interval.
pub struct Start {
    threads: Option<Measure<Vec<ThreadCpu>>>,
    metrics: MetricsStart,
    storage: StorageCounts,
    hw: Measure<[HwValue; 5]>,
    spawns: Option<SpawnCount>,
    /// The off-CPU readings at the start (rmp #308), when asked for.
    off_cpu: Option<Measure<offcpu::Edge>>,
    /// The section clock at the window's start, ns: the end of the
    /// framework section before the window (rmp #272, #284, #291). The
    /// thread's clock is read before the process's `getrusage`; the
    /// process's clock is that `getrusage` reading itself (rmp #296,
    /// module documentation, One reading per edge).
    pub section_cpu: u64,
    /// The thread's clock read right after the process's `getrusage`
    /// when the section clock is the thread's (rmp #346): the window's
    /// start edge on this thread is from `section_cpu` to this reading,
    /// and the window's own CPU on this thread starts here.
    pub edge_end: Option<u64>,
    /// `CLOCK_MONOTONIC` before the first of the other threads' clocks is
    /// read, ns (rmp #347).
    fold_start: u64,
    clock: SectionClock,
    cpu: Measure<Rusage>,
    io: Measure<Io>,
    alloc: AllocStart,
    peak: procfs::PeakWindow,
    /// The heap-profiling marker to place at the end (rmp #309).
    end_marker: Option<usize>,
    /// `CLOCK_MONOTONIC` at the start, ns.
    pub t0: u64,
}

impl Probes {
    /// The probes. `hw` and `spawns` are the results of opening the
    /// hardware counters and the thread-creation event (both done before
    /// any thread is created), or why they are not open.
    #[must_use]
    pub fn new(
        hw: Measure<HwCounters>,
        spawns: Measure<Spawns>,
        work_dir: Option<PathBuf>,
        threads: bool,
    ) -> Probes {
        // rmp #340: opens the kept `/proc/self/task` outside every window.
        fold_running_threads();
        Probes {
            storage: Arc::new(StorageCounters::default()),
            metrics: Arc::new(MetricsAggregator::default()),
            hw: Mutex::new(hw),
            spawns: spawns.map(|s| {
                // rmp #308: the framework threads' creation times.
                let s = Arc::new(s);
                offcpu::set_forks(Arc::clone(&s));
                s
            }),
            work_dir,
            threads,
        }
    }

    /// The counters every database storage of the run counts into.
    #[must_use]
    pub fn storage_counters(&self) -> Arc<StorageCounters> {
        Arc::clone(&self.storage)
    }

    /// The metrics sink of the run's databases.
    #[must_use]
    pub fn metrics(&self) -> Arc<MetricsAggregator> {
        Arc::clone(&self.metrics)
    }

    /// Whether the hardware counters are open, or why not.
    pub fn hw_status(&self) -> Measure<()> {
        self.hw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|_| ())
            .map_err(Clone::clone)
    }

    /// Reads the hardware counters; `Err` with an empty reason, which
    /// allocates nothing, when they are not open: read at a window's edge
    /// between the heap markers (rmp #326), the reason is filled in after
    /// them ([`Probes::hw_status`]).
    fn read_hw(&self) -> Measure<[HwValue; 5]> {
        match self
            .hw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            Ok(c) => c.read(),
            Err(_) => Err(String::new()),
        }
    }

    /// Whether thread creations are counted, or why not.
    pub fn spawns_status(&self) -> Measure<()> {
        self.spawns.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    /// Opens an interval (module documentation, Order), reading the
    /// calling thread's CPU clock as the section clock.
    #[must_use]
    pub fn start(&self) -> Start {
        self.start_with(SectionClock::Thread)
    }

    /// [`Probes::start`], reading `clock` as the section clock at both
    /// ends of the interval (rmp #291).
    #[must_use]
    pub fn start_with(&self, clock: SectionClock) -> Start {
        self.start_marked(clock, None, false)
    }

    /// [`Probes::start_with`], placing the heap-profiling markers of sizes
    /// `markers` (start, end; rmp #309) next to the allocation window: the
    /// start marker after every probe that allocates and before the
    /// process's CPU reading, the end marker after the CPU reading and
    /// before every probe that allocates, so that the markers enclose the
    /// window's allocations and nothing of the framework's on this thread,
    /// and their own CPU is in no window ([`alloc::marker`]). With
    /// `off_cpu`, the threads' off-CPU readings ([`offcpu`], rmp #308) are
    /// taken next to the CPU reading, outside the window.
    #[must_use]
    pub fn start_marked(
        &self,
        clock: SectionClock,
        markers: Option<(usize, usize)>,
        off_cpu: bool,
    ) -> Start {
        let _fw = alloc::framework();
        let threads = self.threads.then(procfs::threads);
        let peak = procfs::peak_open();
        let metrics = self.metrics.start();
        let storage = self.storage.snapshot();
        let spawns = self.spawns.as_ref().ok().map(|s| s.read());
        let io = procfs::io();
        let mut off_cpu = off_cpu.then(offcpu::read_start);
        // rmp #309: after every probe that allocates (the off-CPU listing
        // included, rmp #322).
        if let Some((m, _)) = markers {
            alloc::marker(m);
        }
        let thread_cpu = (clock == SectionClock::Thread).then(thread_cpu_ns);
        // rmp #340, #331: the off-CPU readings listed the threads; every
        // thread's clock is read here, the framework's then lpg's, as the
        // last reads before `getrusage` and the window's start clock but
        // for the hardware counters'.
        let fold_start = mono_ns();
        if let Some(Ok(a)) = off_cpu.as_mut() {
            offcpu::read_start_clocks(a);
        } else {
            fold_running_threads();
        }
        // rmp #326, #348: after the other threads' clock reads, so that the
        // counters hold none of them; allocates nothing.
        let hw = self.read_hw();
        let cpu = rusage::read_folded();
        // rmp #346: the end of the start edge read with two clocks.
        let edge_end = thread_cpu.map(|_| thread_cpu_ns());
        let section_cpu = thread_cpu.unwrap_or_else(|| clock.at_edge(&cpu));
        let alloc = alloc::start();
        let t0 = mono_ns();
        Start {
            threads,
            metrics,
            storage,
            hw,
            spawns,
            off_cpu,
            section_cpu,
            edge_end,
            fold_start,
            clock,
            cpu,
            io,
            alloc,
            peak,
            end_marker: markers.map(|m| m.1),
            t0,
        }
    }

    /// Closes an interval, with the work directory's space: the end time
    /// (`CLOCK_MONOTONIC`, ns) and the resources.
    #[must_use]
    pub fn end(&self, s: Start) -> End {
        self.end_with(s, || {}, true)
    }

    /// [`Probes::end`], running `before_metrics` after every other probe
    /// is read and before the metrics are: outside the elapsed time,
    /// the CPU, allocation, I/O and storage figures. The executor publishes
    /// the buffer pool's counters there (rmp #192). The work directory is
    /// walked only when `space` ([`SPACE_NOT_MEASURED`]).
    #[must_use]
    pub fn end_with(&self, mut s: Start, before_metrics: impl FnOnce(), space: bool) -> End {
        let t1 = mono_ns();
        let alloc = alloc::end(s.alloc);
        let _fw = alloc::framework();
        // rmp #348: the hardware counters before the other threads' clocks,
        // as at the start; allocates nothing. rmp #331, #347: then lpg's
        // threads' clocks, next to the end clock.
        let mut hw = Err(String::new());
        let rusage::Ending {
            cpu,
            thread_ns: thread_end,
            folded_ns,
        } = rusage::read_ending_with(
            || hw = self.read_hw(),
            s.off_cpu.as_mut().and_then(|a| a.as_mut().ok()),
        );
        let process_end = cpu.as_ref().ok().map(Rusage::cpu_ns);
        let section_cpu = s.clock.at_edge(&cpu);
        // rmp #309: before every probe that allocates.
        if let Some(m) = s.end_marker {
            alloc::marker(m);
        }
        // rmp #323: the threads counted from their creation at this edge.
        let born = std::cell::RefCell::new(Vec::new());
        let mut off_cpu = match s.off_cpu {
            None => Err("not read".to_owned()),
            Some(Err(e)) => Err(e),
            Some(Ok(a)) => offcpu::read_end(&a).and_then(|z| {
                offcpu::delta(&a, &z, (s.t0, t1), procfs::thread_name, |tid| {
                    let c = offcpu::creation(tid);
                    if c.is_some() {
                        born.borrow_mut().push(tid);
                    }
                    c
                })
            }),
        };
        // The reason the counters are not open, read after the markers.
        let (hw_start, hw) = match self.hw_status() {
            Ok(()) => (s.hw, hw),
            Err(e) => (Err(e.clone()), Err(e)),
        };
        let io = procfs::io();
        let after = self.spawns.as_ref().ok().map(|sp| sp.read());
        let spawns = match (&self.spawns, s.spawns, after) {
            (Ok(_), Some(b), Some(a)) => spawn::delta(b, a),
            (Err(e), _, _) => Err(e.clone()),
            _ => Err("thread creations were not read at the start".to_owned()),
        };
        // rmp #323: the threads that are not the framework's and started
        // and ended in the window, by the kernel's task records.
        // A thread this edge counted from its creation and whose `EXIT`
        // was read too (it ended just before the listing) is not unseen.
        if let (Ok(o), Ok(_), Some(b), Some(a), Ok(sp)) =
            (&mut off_cpu, &spawns, s.spawns, after, &self.spawns)
        {
            o.unseen = a.lived.wrapping_sub(b.lived);
            o.unseen_ns = a.lived_ns.wrapping_sub(b.lived_ns);
            for &tid in born.borrow().iter() {
                if let Some(n) = sp.lived_ns(tid) {
                    o.unseen = o.unseen.wrapping_sub(1);
                    o.unseen_ns = o.unseen_ns.wrapping_sub(n);
                }
            }
        }
        let storage = self.storage.snapshot();
        before_metrics();
        let metrics = s.metrics.end();
        let memory = procfs::peak_close(s.peak);
        let threads = match (s.threads, self.threads.then(procfs::threads)) {
            (Some(Ok(b)), Some(Ok(a))) => procfs::thread_delta(&b, &a),
            _ => Vec::new(),
        };
        let space = match &self.work_dir {
            Some(_) if !space => Err(SPACE_NOT_MEASURED.to_owned()),
            Some(d) => storage::space(d).map_err(|e| format!("size of {}: {e}", d.display())),
            None => Err("no work directory (LPG_BENCH_WORK_DIR) in this run".to_owned()),
        };
        let res = Resources {
            cpu: diff(&s.cpu, cpu, |a, b| a.since(b)),
            alloc,
            memory,
            io: diff(&s.io, io, |a, b| a.since(b)),
            storage: Ok(storage.since(&s.storage)),
            space,
            metrics,
            hw: diff(&hw_start, hw, |a, b| hw::delta(b, a)),
            threads,
            spawns,
            framework: Ok(FrameworkWork::default()),
            off_cpu,
            overlap: false,
        };
        End {
            t1,
            resources: res,
            edge_gap_ns: s.t0.saturating_sub(s.fold_start) + folded_ns.saturating_sub(t1),
            section_cpu,
            thread_end,
            process_end,
        }
    }
}

/// The readings at the end of an interval.
pub struct End {
    /// `CLOCK_MONOTONIC` at the end, ns.
    pub t1: u64,
    /// The resources of the interval.
    pub resources: Resources,
    /// The most CPU another thread that ran across both edges adds to the
    /// interval's process CPU beyond what it ran inside, ns (rmp #347): the
    /// time from before the first read of the other threads' clocks to the
    /// start clock, and from the end clock to after the last read.
    pub edge_gap_ns: u64,
    /// The section clock of [`Probes::start_with`] at the window's end,
    /// ns: the start of the framework section after the window (rmp #272,
    /// #284, #291). The thread's clock is read after the process's
    /// `getrusage`; the process's clock is that `getrusage` reading itself
    /// (rmp #296).
    pub section_cpu: u64,
    /// The calling thread's clock read before the window's end reading
    /// and its fold ([`rusage::read_ending_with`]), ns.
    thread_end: u64,
    /// The process's CPU of the window's end reading itself, ns, when it
    /// was read.
    process_end: Option<u64>,
}

impl End {
    /// Where a framework section of `clock` that runs up to the window's
    /// end ends, ns (rmp #343): at or before the window's end reading, so
    /// that none of its CPU falls after the window, in the window edge's
    /// CPU that the enclosing run discloses as in no section. The
    /// process's clock is the end reading itself; the thread's, this
    /// thread's clock read just before it ([`rusage::read_ending_with`]). A
    /// process reading that failed is replaced by a reading now.
    #[must_use]
    pub fn section_end(&self, clock: SectionClock) -> u64 {
        match (clock, self.process_end) {
            (SectionClock::Thread, _) => self.thread_end,
            (SectionClock::Process, Some(c)) => c,
            (SectionClock::Process, None) => process_cpu_ns(),
        }
    }

    /// The process's CPU of the window's end reading, ns, when it was read
    /// (rmp #346): `user + sys` of `getrusage`, each truncated to whole
    /// microseconds, so up to [`RUSAGE_TRUNCATION_NS`] below the CPU at
    /// its sampling point.
    #[must_use]
    pub fn process_end(&self) -> Option<u64> {
        self.process_end
    }
}

/// How far below the process's CPU at its sampling point a `getrusage`
/// reading's `user + sys` can be, ns (rmp #346): the kernel converts each
/// of the two to a `timeval`, truncating it to whole microseconds.
pub const RUSAGE_TRUNCATION_NS: u64 = 2_000;

/// The framework work of every recorded run, one value per run (rmp #272):
/// the time and thread CPU of the run's two sections outside its window.
/// The gap between two consecutive runs on a thread is the second section
/// of the first plus the first section of the second, so the median per
/// run is the median gap a reader computes from the records
/// (`mono_end_ns` to the next `mono_start_ns`).
#[derive(Debug, Clone)]
pub struct FrameworkRuns {
    elapsed_ns: hdrhistogram::Histogram<u64>,
    cpu_ns: hdrhistogram::Histogram<u64>,
    /// [`End::edge_gap_ns`] of the runs' windows (rmp #347).
    edge_gap_ns: hdrhistogram::Histogram<u64>,
    /// The exact largest values (rmp #274: a histogram's `max` is its
    /// bucket's highest equivalent value).
    max_elapsed_ns: u64,
    max_cpu_ns: u64,
    max_edge_gap_ns: u64,
}

impl Default for FrameworkRuns {
    fn default() -> FrameworkRuns {
        let h = || hdrhistogram::Histogram::new(3).expect("3 significant digits are valid");
        FrameworkRuns {
            elapsed_ns: h(),
            cpu_ns: h(),
            edge_gap_ns: h(),
            max_elapsed_ns: 0,
            max_cpu_ns: 0,
            max_edge_gap_ns: 0,
        }
    }
}

impl FrameworkRuns {
    /// Records one run's sections and its window's [`End::edge_gap_ns`].
    pub fn record(&mut self, w: &FrameworkWork, edge_gap_ns: u64) {
        let _ = self.edge_gap_ns.record(edge_gap_ns);
        self.max_edge_gap_ns = self.max_edge_gap_ns.max(edge_gap_ns);
        let _ = self.elapsed_ns.record(w.elapsed_ns);
        let _ = self.cpu_ns.record(w.cpu_ns);
        self.max_elapsed_ns = self.max_elapsed_ns.max(w.elapsed_ns);
        self.max_cpu_ns = self.max_cpu_ns.max(w.cpu_ns);
    }

    /// Runs recorded.
    #[must_use]
    pub fn runs(&self) -> u64 {
        self.elapsed_ns.len()
    }

    /// The median per run: elapsed ns and CPU ns.
    #[must_use]
    pub fn median(&self) -> (u64, u64) {
        (self.elapsed_at(0.5), self.cpu_at(0.5))
    }

    /// The elapsed time at `q`, ns: the histogram's value, at most the
    /// exact largest (rmp #292: a bucket's highest equivalent value can
    /// exceed every sample).
    fn elapsed_at(&self, q: f64) -> u64 {
        self.elapsed_ns
            .value_at_quantile(q)
            .min(self.max_elapsed_ns)
    }

    /// The CPU time at `q`, ns, at most the exact largest (rmp #292).
    fn cpu_at(&self, q: f64) -> u64 {
        self.cpu_ns.value_at_quantile(q).min(self.max_cpu_ns)
    }

    /// The edge gap at `q`, ns, at most the exact largest.
    fn edge_gap_at(&self, q: f64) -> u64 {
        self.edge_gap_ns
            .value_at_quantile(q)
            .min(self.max_edge_gap_ns)
    }

    /// The line of the report header on the other threads that run at a
    /// window's edges (rmp #347).
    #[must_use]
    pub fn edge_gap_text(&self) -> String {
        if self.runs() == 0 {
            return "other threads at the window edges: no run recorded yet".to_owned();
        }
        #[allow(clippy::cast_precision_loss)]
        let us = |ns: u64| ns as f64 / 1e3;
        format!(
            "other threads at the window edges (measured, rmp #347): each thread that runs across \
             both edges of a window adds to its user[ms] + sys[ms] the CPU it ran between its \
             clock read and the window's clock: at most median +{:.1} µs per window (p90 {:.1}, \
             max {:.1}) over {} windows, always too much, never subtracted",
            us(self.edge_gap_at(0.5)),
            us(self.edge_gap_at(0.9)),
            us(self.max_edge_gap_ns),
            self.runs(),
        )
    }

    /// The line of the report header.
    #[must_use]
    pub fn text(&self) -> String {
        if self.runs() == 0 {
            return "framework between runs: no run recorded yet".to_owned();
        }
        #[allow(clippy::cast_precision_loss)]
        let us = |ns: u64| ns as f64 / 1e3;
        format!(
            "framework between runs (measured, rmp #272): per run, outside its window (set-up, \
             tear-down, hooks, probes, statistics): median {:.1} µs elapsed (p90 {:.1}, max \
             {:.1}), median {:.1} µs CPU (p90 {:.1}, max {:.1}; CLOCK_PROCESS_CPUTIME_ID when no \
             measured code can run on another thread, which includes the lpg work the section \
             starts on lpg's threads and lpg's background work meanwhile, rmp #291, and which \
             at a window's edge is the window's own getrusage reading of the same runtime, in \
             µs, rmp #296, else the running thread's CLOCK_THREAD_CPUTIME_ID, rmp #284), over \
             {} runs; contained in \
             every enclosing sequence's figures (columns fwk[ms] and fwkCPU[ms]), never \
             subtracted",
            us(self.elapsed_at(0.5)),
            us(self.elapsed_at(0.9)),
            us(self.max_elapsed_ns),
            us(self.cpu_at(0.5)),
            us(self.cpu_at(0.9)),
            us(self.max_cpu_ns),
            self.runs(),
        )
    }

    /// The figures as JSON.
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "runs": self.runs(),
            "elapsed_ns": { "p50": self.elapsed_at(0.5),
                "p90": self.elapsed_at(0.9), "max": self.max_elapsed_ns },
            "cpu_ns": { "p50": self.cpu_at(0.5),
                "p90": self.cpu_at(0.9), "max": self.max_cpu_ns },
            "edge_gap_ns": { "p50": self.edge_gap_at(0.5),
                "p90": self.edge_gap_at(0.9), "max": self.max_edge_gap_ns },
        })
    }
}
