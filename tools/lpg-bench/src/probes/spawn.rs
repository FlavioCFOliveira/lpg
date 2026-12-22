//! Thread creations (rmp #248): the number of threads the process created
//! in a measured interval.
//!
//! **Source.** The kernel keeps no cumulative count of a process's thread
//! creations in `/proc` (`proc(5)`: `/proc/self/status` `Threads` is the
//! current count; `/proc/self/task` lists the live threads, so a thread
//! created and ended inside an interval is not seen). It reports each one
//! as a `PERF_RECORD_FORK` record (`perf_event_open(2)`, `attr.task`), as
//! `perf record` reads them: a software `dummy` event with `task` and
//! `inherit` (and `inherit_thread`, so that child processes are not
//! followed) is opened on the calling thread before any other thread
//! exists, once per online CPU, each with a ring buffer. The kernel writes
//! a record into the buffer of the CPU the creating thread runs on
//! (inherited events send their output to the parent event's buffer,
//! `kernel/events/ring_buffer.c` `__perf_output_begin`); it refuses to map
//! a buffer for one inherited event on every CPU (`mmap` fails with
//! `EINVAL`, measured on Linux 7.0; `kernel/events/core.c` `perf_mmap`
//! refuses inherited per-task events with `cpu == -1`), which is why
//! `perf record` opens one per CPU too. No `perf_event_paranoid` exemption
//! is needed for one's own threads. Each probe read drains the buffers and
//! counts the `FORK` records whose new task shares the creator's process id (a
//! thread, not a process: `pid == ppid` in the record body, `perf_event_open(2)`
//! `PERF_RECORD_FORK`). The buffers are drained at every probe read, so
//! one fills only within one interval; the kernel then drops records and
//! writes a `PERF_RECORD_LOST` record with their number, and the interval's
//! figure is unavailable with that number. `clone3` calls that create
//! threads are what `strace -f -e trace=clone3` counts.
//!
//! **Creation times** (rmp #308). The events read `CLOCK_MONOTONIC`
//! (`use_clockid`), so a `FORK` record's `time` is the new thread's
//! creation on the clock of the elapsed times. Each one is kept until the
//! thread asks for it ([`Spawns::fork_time`]: a framework thread's start
//! of life for its off-CPU time, [`super::offcpu`]) or `FORKS_KEPT` (4 096)
//! newer ones are kept; not dropped at the thread's `EXIT` record, since a
//! thread that has ended can still be listed in `/proc/self/task` at a
//! window's end ([`Spawns::creation`]).
//!
//! **Lifetimes** (rmp #323). A thread whose creation time is still kept
//! when its `EXIT` record arrives never asked for it, so it is not one of
//! the framework's reporting threads; its lifetime, `EXIT` time less
//! `FORK` time, is summed ([`SpawnCount::lived_ns`]): the off-CPU figure
//! of a window in which such a thread started and ended, seen by no edge.
//!
//! Record layouts: `include/uapi/linux/perf_event.h` (`PERF_RECORD_LOST` =
//! 2, `PERF_RECORD_EXIT` = 4 with the `FORK` body, `PERF_RECORD_FORK` = 7, the `FORK` body `{ u32 pid, ppid; u32 tid,
//! ptid; u64 time; }`, the `LOST` body `{ u64 id; u64 lost; }`).

use std::collections::BTreeMap;
use std::sync::Mutex;

use perf_event::events::Software;
use perf_event::{Builder, Clock, Sampler};

const PERF_RECORD_LOST: u32 = 2;
const PERF_RECORD_EXIT: u32 = 4;
const PERF_RECORD_FORK: u32 = 7;

/// Creation times kept at most (threads that never ask for theirs): beyond
/// it the oldest are dropped.
const FORKS_KEPT: usize = 4096;

/// Bytes of each CPU's ring buffer: room for about 2 000 thread creations
/// and their exits (32 bytes per record) per CPU between two probe reads;
/// all CPUs together use a quarter of the unprivileged locked-memory budget
/// (`perf_event_mlock_kb`, 516 KiB per CPU), leaving the rest to `perf
/// record` (`--profile cpu`).
const BUFFER: usize = 128 << 10;

/// Bytes of a `FORK` or `EXIT` record (header and body).
const RECORD: usize = 32;

/// The cumulative counts of the process since the event was opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpawnCount {
    /// Threads created.
    pub threads: u64,
    /// Task records the kernel dropped because the buffer was full.
    pub lost: u64,
    /// Drains that found a CPU's buffer full or within two records of
    /// full: records may have been dropped there, and the kernel reports
    /// their number only in a later record.
    pub full: u64,
    /// Threads that ended (`EXIT` record) with their creation time still
    /// kept, that is, threads that never asked for it (none of the
    /// framework's reporting threads, [`Spawns::fork_time`]; rmp #323),
    /// and their summed lifetimes from `FORK` to `EXIT`, ns.
    pub lived: u64,
    /// See [`SpawnCount::lived`].
    pub lived_ns: u64,
}

/// The open events (one per CPU), their counts, and the creation times
/// of the threads that have not asked for theirs (tid → `CLOCK_MONOTONIC`
/// ns).
pub struct Spawns {
    inner: Mutex<Inner>,
}

/// The first `N` bytes of a record body that may wrap around the ring.
fn head<const N: usize>(parts: &[&[u8]]) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    let mut n = 0;
    for p in parts {
        let k = (N - n).min(p.len());
        out[n..n + k].copy_from_slice(&p[..k]);
        n += k;
        if n == N {
            return Some(out);
        }
    }
    None
}

/// `EXIT` records held per drain until every CPU's buffer is read (rmp
/// #323): a thread's `EXIT` can sit in a buffer read before the one that
/// holds its `FORK`. Preallocated: a drain never allocates; an exit beyond
/// it is not matched, and the window's lifetimes then miss it, which makes
/// its off-CPU figure unavailable rather than wrong.
const EXITS_HELD: usize = 1024;

/// The state a drain updates: the counts, the kept creation times, and the
/// exits held until the drain ends.
type Inner = (
    Vec<Sampler>,
    SpawnCount,
    BTreeMap<u32, Kept>,
    Vec<(u32, u64)>,
);

/// A kept creation time (`CLOCK_MONOTONIC`, ns) and the lifetime its
/// thread's `EXIT` added to [`SpawnCount::lived_ns`] (rmp #323; 0 before
/// it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    born: u64,
    counted: u64,
}

/// Adds the lifetimes of the held exits whose creation is kept (rmp #323),
/// once per thread, and empties them.
fn settle(c: &mut SpawnCount, forks: &mut BTreeMap<u32, Kept>, exits: &mut Vec<(u32, u64)>) {
    for (tid, time) in exits.drain(..) {
        if let Some(k) = forks.get_mut(&tid)
            && k.counted == 0
        {
            let lifetime = time.saturating_sub(k.born).max(1);
            k.counted = lifetime;
            c.lived += 1;
            c.lived_ns += lifetime;
        }
    }
}

/// Adds the meaning of one record to `c` and `forks` (type, body); holds
/// an `EXIT` in `exits` for [`settle`].
fn count(
    c: &mut SpawnCount,
    forks: &mut BTreeMap<u32, Kept>,
    exits: &mut Vec<(u32, u64)>,
    ty: u32,
    body: &[&[u8]],
) {
    let task = |body: &[&[u8]]| {
        head::<24>(body).map(|b| {
            let u = |i: usize| u32::from_ne_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            let mut t = [0u8; 8];
            t.copy_from_slice(&b[16..24]);
            (u(0), u(4), u(8), u64::from_ne_bytes(t))
        })
    };
    match ty {
        PERF_RECORD_FORK => {
            if let Some((pid, ppid, tid, time)) = task(body)
                && pid == ppid
            {
                c.threads += 1;
                forks.insert(
                    tid,
                    Kept {
                        born: time,
                        counted: 0,
                    },
                );
                if forks.len() > FORKS_KEPT
                    && let Some((&old, _)) = forks.iter().min_by_key(|(_, k)| k.born)
                {
                    forks.remove(&old);
                }
            }
        }
        // rmp #323: the `EXIT` body has the `FORK` layout; its `time` is the
        // thread's exit. Its `ppid` is the process's parent, not the
        // creating thread's process as in `FORK` (`kernel/events/core.c`
        // `perf_event_task_output`), so a thread of this process is the one
        // whose creation is kept.
        PERF_RECORD_EXIT => {
            if let Some((_, _, tid, time)) = task(body)
                && exits.len() < exits.capacity()
            {
                exits.push((tid, time));
            }
        }
        PERF_RECORD_LOST => {
            if let Some(b) = head::<16>(body) {
                let mut l = [0u8; 8];
                l.copy_from_slice(&b[8..16]);
                c.lost += u64::from_ne_bytes(l);
            }
        }
        _ => {}
    }
}

impl Spawns {
    /// Opens the event for the calling thread and the threads created
    /// after it (module documentation).
    ///
    /// # Errors
    ///
    /// The reason `perf_event_open` or the buffer mapping failed, with
    /// `/proc/sys/kernel/perf_event_paranoid`.
    pub fn open() -> Result<Spawns, String> {
        let paranoid = || {
            std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
                .map_or_else(|e| format!("unreadable ({e})"), |s| s.trim().to_owned())
        };
        let online = std::fs::read_to_string("/sys/devices/system/cpu/online")
            .map_err(|e| format!("read /sys/devices/system/cpu/online: {e}"))?;
        let cpus = crate::profile::parse_cpu_list(online.trim())?;
        let mut v = Vec::with_capacity(cpus.len());
        for cpu in cpus {
            let s = Builder::new(Software::DUMMY)
                .observe_self()
                .one_cpu(cpu)
                .inherit(true)
                .inherit_thread(true)
                .task(true)
                .clockid(Clock::MONOTONIC)
                .enabled(true)
                .build()
                .and_then(|c| c.sampled(BUFFER))
                .map_err(|e| {
                    format!(
                        "perf_event_open(dummy, task, cpu {cpu}) for thread creations failed: \
                         {e}; /proc/sys/kernel/perf_event_paranoid = {}",
                        paranoid()
                    )
                })?;
            v.push(s);
        }
        Ok(Spawns {
            inner: Mutex::new((
                v,
                SpawnCount::default(),
                BTreeMap::new(),
                Vec::with_capacity(EXITS_HELD),
            )),
        })
    }

    /// Drains the buffer and returns the counts so far. Reads shared
    /// memory only: no system call, no allocation.
    pub fn read(&self) -> SpawnCount {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::drain(&mut g);
        g.1
    }

    fn drain(g: &mut Inner) {
        let (samplers, c, forks, exits) = g;
        for s in samplers.iter_mut() {
            let mut bytes = 0;
            while let Some(r) = s.next_record() {
                bytes += r.len() + 8;
                count(c, forks, exits, r.ty(), r.data());
            }
            if bytes + 2 * RECORD > BUFFER {
                c.full += 1;
            }
        }
        settle(c, forks, exits);
    }

    /// The creation time of the thread `tid` (`CLOCK_MONOTONIC`, ns: its
    /// `FORK` record), kept for a later read; `None` as
    /// [`Spawns::fork_time`].
    pub fn creation(&self, tid: i32) -> Option<u64> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::drain(&mut g);
        g.2.get(&u32::try_from(tid).ok()?).map(|k| k.born)
    }

    /// The lifetime the `EXIT` record of the thread `tid` added to
    /// [`SpawnCount::lived_ns`] as of the last drain, ns (rmp #323), or
    /// `None` before it: a window that counted the thread from its creation
    /// at its end edge (listed there, though it may have ended) takes it
    /// out of its own unseen lifetimes. Does not drain.
    pub fn lived_ns(&self, tid: i32) -> Option<u64> {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.2.get(&u32::try_from(tid).ok()?)
            .map(|k| k.counted)
            .filter(|&n| n > 0)
    }

    /// The creation time of the thread `tid` (`CLOCK_MONOTONIC`, ns: its
    /// `FORK` record), once: the records are drained first. `None` when
    /// the record is not there (dropped, or the thread is not new).
    pub fn fork_time(&self, tid: i32) -> Option<u64> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::drain(&mut g);
        g.2.remove(&u32::try_from(tid).ok()?).map(|k| k.born)
    }
}

/// The threads created between `before` and `after`, or why the figure is
/// unavailable (records lost in between).
///
/// # Errors
///
/// The kernel dropped task records between the two readings.
pub fn delta(before: SpawnCount, after: SpawnCount) -> Result<u64, String> {
    if after.full > before.full {
        return Err(format!(
            "a CPU's {} KiB ring buffer of task records (thread creations and exits) filled in \
             this interval, so the kernel may have dropped records",
            BUFFER >> 10
        ));
    }
    let lost = after.lost.wrapping_sub(before.lost);
    if lost > 0 {
        return Err(format!(
            "the kernel dropped {lost} task records (thread creations and exits) in this \
             interval: a CPU's {} KiB ring buffer filled between two probe reads",
            BUFFER >> 10
        ));
    }
    Ok(after.threads.wrapping_sub(before.threads))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parser counts thread creations, not process creations, and the
    /// lost records, also across the ring's wrap-around.
    #[test]
    fn records_are_parsed() {
        let mut c = SpawnCount::default();
        let mut f = BTreeMap::new();
        let mut x = Vec::with_capacity(4);
        let fork = |pid: u32, ppid: u32| {
            let mut v = Vec::new();
            for x in [pid, ppid, pid + 1, ppid + 1] {
                v.extend_from_slice(&x.to_ne_bytes());
            }
            v.extend_from_slice(&7u64.to_ne_bytes());
            v
        };
        let t = fork(100, 100);
        count(&mut c, &mut f, &mut x, PERF_RECORD_FORK, &[&t]);
        count(
            &mut c,
            &mut f,
            &mut x,
            PERF_RECORD_FORK,
            &[&t[..3], &t[3..]],
        );
        count(&mut c, &mut f, &mut x, PERF_RECORD_FORK, &[&fork(200, 100)]);
        let mut lost = 1u64.to_ne_bytes().to_vec();
        lost.extend_from_slice(&5u64.to_ne_bytes());
        count(
            &mut c,
            &mut f,
            &mut x,
            PERF_RECORD_LOST,
            &[&lost[..9], &lost[9..]],
        );
        count(&mut c, &mut f, &mut x, 5, &[&t]);
        assert_eq!(
            c,
            SpawnCount {
                threads: 2,
                lost: 5,
                full: 0,
                lived: 0,
                lived_ns: 0,
            }
        );
        // rmp #323: an `EXIT` record of a kept thread adds its lifetime
        // (`time` 7 at creation, 19 at exit), also when it is read before
        // its `FORK` in one drain; one of an unknown thread does not.
        let mut exit = fork(100, 7);
        exit[16..24].copy_from_slice(&19u64.to_ne_bytes());
        let (mut c2, mut f2, mut x2) = (
            SpawnCount::default(),
            BTreeMap::new(),
            Vec::with_capacity(4),
        );
        let mut early = fork(500, 7);
        early[16..24].copy_from_slice(&30u64.to_ne_bytes());
        count(&mut c2, &mut f2, &mut x2, PERF_RECORD_EXIT, &[&early]);
        let mut late_fork = fork(500, 500);
        late_fork[16..24].copy_from_slice(&10u64.to_ne_bytes());
        count(&mut c2, &mut f2, &mut x2, PERF_RECORD_FORK, &[&late_fork]);
        settle(&mut c2, &mut f2, &mut x2);
        assert_eq!((c2.lived, c2.lived_ns), (1, 20));
        count(
            &mut c,
            &mut f,
            &mut x,
            PERF_RECORD_EXIT,
            &[&exit[..20], &exit[20..]],
        );
        count(&mut c, &mut f, &mut x, PERF_RECORD_EXIT, &[&fork(300, 300)]);
        settle(&mut c, &mut f, &mut x);
        assert_eq!((c.lived, c.lived_ns), (1, 12));
        // Each thread's creation time is kept (`time` 7 of thread
        // `pid + 1`).
        assert_eq!(f.get(&101).map(|k| k.born), Some(7));
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(delta(SpawnCount::default(), c).is_err());
        let full = SpawnCount {
            threads: 2,
            full: 1,
            ..SpawnCount::default()
        };
        assert!(delta(SpawnCount::default(), full).is_err());
        assert_eq!(
            delta(
                SpawnCount::default(),
                SpawnCount {
                    threads: 2,
                    ..SpawnCount::default()
                }
            ),
            Ok(2)
        );
    }

    /// Threads created by the opening thread and by its descendants are
    /// counted exactly.
    #[test]
    fn thread_creations_are_counted() {
        let s = match Spawns::open() {
            Ok(s) => s,
            // Unprivileged perf events are refused above paranoid level 2.
            Err(e) if e.contains("perf_event_paranoid = 3") || e.contains("= 4") => {
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        let a = s.read();
        std::thread::scope(|sc| {
            for _ in 0..5 {
                sc.spawn(|| {
                    std::thread::spawn(|| {}).join().unwrap();
                });
            }
        });
        let b = s.read();
        assert_eq!(delta(a, b), Ok(10));
    }
}
