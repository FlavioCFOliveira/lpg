//! `getrusage(RUSAGE_SELF)`: the process's user and system CPU, faults and
//! context switches (TS-30 Benchmark framework, Measurement model;
//! DECISION 1571 on rmp #113: the CPU of a task is the whole process's).
//!
//! **Resolution** (rmp #284). The sum `user + sys` is the scheduler's
//! runtime of every thread of the process (`sum_exec_runtime`, ns, printed
//! in µs): `thread_group_cputime` adds the calling thread's runtime pending
//! since its last tick or context switch, then
//! `thread_group_cputime_adjusted` scales the tick-sampled user and system
//! times to that runtime (`kernel/sched/cputime.c`, Linux v7.0;
//! `CONFIG_VIRT_CPU_ACCOUNTING_NATIVE` off, as on x86-64). It is the same
//! figure `CLOCK_PROCESS_CPUTIME_ID` gives (`kernel/time/posix-cpu-timers.c`
//! `cpu_clock_sample_group` calls the same `thread_group_cputime`). Another
//! thread of the process that is running on another CPU counts only up to
//! its last tick, context switch or CPU-clock read: the kernel does not add
//! its pending runtime (its comment in `thread_group_cputime`: updating it
//! "can affect syscall performance"), up to one tick (1 ms at
//! `CONFIG_HZ=1000`) behind per running thread; one spinning thread read
//! every 200 µs lagged by 201 µs on average (rmp #339 FINDING 3005). So
//! every reading here first reads the CPU clock of every other live thread
//! ([`super::fold_running_threads`], rmp #340), which adds each running
//! one's pending runtime: the sum then misses only what the other threads
//! ran between their clock read and the reading. One limit remains, stated
//! in the report: the **split** between user and system is apportioned
//! from tick samples (1 ms at `CONFIG_HZ=1000`), not measured per switch.

use nix::sys::resource::{UsageWho, getrusage};

/// One reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rusage {
    /// User CPU, µs.
    pub user_us: i64,
    /// System CPU, µs.
    pub sys_us: i64,
    /// Minor faults.
    pub minflt: i64,
    /// Major faults.
    pub majflt: i64,
    /// Voluntary context switches.
    pub nvcsw: i64,
    /// Involuntary context switches.
    pub nivcsw: i64,
}

impl Rusage {
    /// `self - before`.
    #[must_use]
    pub fn since(&self, b: &Rusage) -> Rusage {
        Rusage {
            user_us: self.user_us - b.user_us,
            sys_us: self.sys_us - b.sys_us,
            minflt: self.minflt - b.minflt,
            majflt: self.majflt - b.majflt,
            nvcsw: self.nvcsw - b.nvcsw,
            nivcsw: self.nivcsw - b.nivcsw,
        }
    }

    /// `user + sys`, ns: the process's CPU time at the reading, in the
    /// microseconds `getrusage` gives (module documentation, Resolution).
    #[must_use]
    pub fn cpu_ns(&self) -> u64 {
        u64::try_from(self.user_us + self.sys_us).unwrap_or(0) * 1_000
    }

    /// Takes `us` out of `user + sys`, in proportion to their split (at
    /// most what they hold).
    fn take_out_us(&mut self, us: u64) {
        let total = self.user_us + self.sys_us;
        let us = i64::try_from(us).unwrap_or(i64::MAX).min(total);
        if us <= 0 || total <= 0 {
            return;
        }
        let from_user =
            i64::try_from(i128::from(us) * i128::from(self.user_us) / i128::from(total))
                .unwrap_or(0);
        self.user_us -= from_user;
        self.sys_us -= us - from_user;
    }

    /// Adds `o`.
    pub fn add(&mut self, o: &Rusage) {
        self.user_us += o.user_us;
        self.sys_us += o.sys_us;
        self.minflt += o.minflt;
        self.majflt += o.majflt;
        self.nvcsw += o.nvcsw;
        self.nivcsw += o.nivcsw;
    }
}

/// Reads `getrusage(RUSAGE_SELF)`, after [`super::fold_running_threads`]
/// (rmp #340), so that the CPU of the other threads running at the
/// reading is in it up to their clock reads just before it (module
/// documentation, Resolution).
///
/// # Errors
///
/// The system call's error.
pub fn read() -> Result<Rusage, String> {
    super::fold_running_threads();
    of(UsageWho::RUSAGE_SELF)
}

/// Reads `getrusage(RUSAGE_SELF)` after the calling code has read the CPU
/// clock of every other live thread itself (rmp #340; a window's start
/// edge, [`super::Probes::start_marked`]).
///
/// # Errors
///
/// The system call's error.
pub fn read_folded() -> Result<Rusage, String> {
    of(UsageWho::RUSAGE_SELF)
}

/// Reads `getrusage(RUSAGE_SELF)` at a window's end (rmp #340): its
/// sampling point is now, before the other threads' clocks are read
/// ([`super::offcpu::read_end_clocks`] for those `off_cpu` holds, then
/// [`super::fold_ending`] for the rest, so that each is read once, as
/// soon as possible; rmp #347). `first`, the read of the hardware
/// counters, runs before them, so that their interval holds none of
/// those reads (rmp #348). The
/// calling thread's clock is read before and after all of it (the fold);
/// the CPU between those two reads, on this thread, is taken out of
/// `user + sys`, in proportion to the reading's split, so that a window
/// that ends here does not hold the fold's CPU, which falls after its end
/// with the framework's work. What remains between the second clock read
/// and the reading's own sampling point (one system-call entry) stays in
/// the window, with the other parts of the reads the calibration measures
/// on an empty interval; the other threads' CPU in it runs up to their
/// clock reads in the fold, so a thread that is running adds what it ran
/// between now and its read (at most up to [`Ending::folded_ns`]).
///
pub fn read_ending_with(first: impl FnOnce(), off_cpu: Option<&mut super::offcpu::Edge>) -> Ending {
    let c0 = super::thread_cpu_ns();
    first();
    match off_cpu {
        Some(a) => {
            super::offcpu::read_end_clocks(a);
            super::fold_ending(|tid| a.read_at_end(tid));
        }
        None => super::fold_ending(|_| false),
    }
    let folded_ns = super::mono_ns();
    let c1 = super::thread_cpu_ns();
    let cpu = of(UsageWho::RUSAGE_SELF).map(|mut r| {
        r.take_out_us(c1.saturating_sub(c0) / 1_000);
        r
    });
    Ending {
        cpu,
        thread_ns: c0,
        folded_ns,
    }
}

/// The readings of [`read_ending_with`].
#[derive(Debug)]
pub struct Ending {
    /// The process's reading, or the system call's error.
    pub cpu: Result<Rusage, String>,
    /// The calling thread's clock read before the fold, ns: this thread's
    /// CPU after it (the fold's) is taken out of the reading, so a section
    /// of this thread's clock that runs up to the window's end ends there,
    /// holding none of the reading's edge (rmp #343).
    pub thread_ns: u64,
    /// `CLOCK_MONOTONIC` once the last of the other threads' clocks is
    /// read, ns (rmp #347).
    pub folded_ns: u64,
}

fn of(who: UsageWho) -> Result<Rusage, String> {
    let u = getrusage(who).map_err(|e| format!("getrusage: {e}"))?;
    let us = |t: nix::sys::time::TimeVal| t.tv_sec() * 1_000_000 + t.tv_usec();
    Ok(Rusage {
        user_us: us(u.user_time()),
        sys_us: us(u.system_time()),
        minflt: u.minor_page_faults(),
        majflt: u.major_page_faults(),
        nvcsw: u.voluntary_context_switches(),
        nivcsw: u.involuntary_context_switches(),
    })
}
