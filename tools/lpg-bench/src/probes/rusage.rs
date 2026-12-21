//! `getrusage(RUSAGE_SELF)`: the process's user and system CPU, faults and
//! context switches (TS-30 Benchmark framework, Measurement model;
//! DECISION 1571 on rmp #113: the CPU of a task is the whole process's).
//!
//! **Resolution** (rmp #284). The sum `user + sys` is the scheduler's
//! runtime of every thread of the process (`sum_exec_runtime`, ns, printed
//! in µs): `thread_group_cputime` first adds the calling thread's runtime
//! pending since its last tick or context switch, then
//! `thread_group_cputime_adjusted` scales the tick-sampled user and system
//! times to that runtime (`kernel/sched/cputime.c`, Linux v7.0;
//! `CONFIG_VIRT_CPU_ACCOUNTING_NATIVE` off, as on x86-64). So the sum is
//! exact for the calling thread, and the same figure
//! `CLOCK_PROCESS_CPUTIME_ID` gives (`kernel/time/posix-cpu-timers.c`
//! `cpu_clock_sample_group` calls the same `thread_group_cputime`). Two
//! limits remain, stated in the report: the **split** between user and
//! system is apportioned from tick samples (1 ms at `CONFIG_HZ=1000`), not
//! measured per switch; and another thread of the process that is running
//! on another CPU at a reading counts up to its last tick or switch, at
//! most one tick per running thread (the kernel's comment in
//! `thread_group_cputime`: updating their runtime "can affect syscall
//! performance").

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

/// Reads `getrusage(RUSAGE_SELF)`.
///
/// # Errors
///
/// The system call's error.
pub fn read() -> Result<Rusage, String> {
    of(UsageWho::RUSAGE_SELF)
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
