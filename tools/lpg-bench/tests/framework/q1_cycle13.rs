//! Batch Q (rmp #341): no CPU of a parallel block is counted twice, in two
//! framework sections or in a section and a task window's own thread.

use lpg_bench::Benchmark;
use lpg_bench::probes::RUSAGE_TRUNCATION_NS;
use lpg_bench::task::Registry;

use crate::f1_cycle4::cpu_us;
use crate::support::{self, stats_of};

/// Asserts, for every row `name` (a parallel block of `clones` clones of a
/// task, started together from a serial parent), that the block's CPU
/// less its framework sections (`fwkCPU`) and less its clones' own-thread
/// CPU between their windows' section readings (`window_thread_ns`) is
/// never negative, and returns that remainder per block, ns.
///
/// The block's CPU is the process's between its window's two readings;
/// its spawning section (process clock) starts at the first and its
/// joining section (process clock) ends at the second, so both cancel and
/// the remainder is exact to the ns: the process CPU from the spawning
/// section's end to the joining section's start that no thread-clock
/// section and no clone's window thread holds. That is the two edges read
/// with two clocks on the threads that let the clones run and that
/// release them, the CPU of threads that are not the framework's
/// meanwhile (lpg's), and the CPU no clock read, less any CPU counted
/// twice. It also checks that the clones' thread CPU was measured and that
/// every block discloses its `edges` two-clock edges (a gated block's
/// 2 × clones + 2: two per clone window, the go and the release).
pub(crate) fn remainders(b: &Benchmark, name: &str, edges: u64, blocks: usize) -> Vec<i64> {
    let out = non_negative_remainders(b, name, blocks);
    for r in &stats_of(b, name) {
        let f = r.resources.framework.as_ref().unwrap();
        assert_eq!(f.clock_edges, edges, "{name}: {f:?}");
        assert!(f.window_thread_ns > 0, "{name}: {f:?}");
    }
    out
}

/// Asserts that every row `name` (`rows` of them) has a non-negative
/// remainder: its CPU less its framework sections (`fwkCPU`) and less the
/// own-thread CPU of the task windows in it (`window_thread_ns`); returns
/// the remainders, ns. Exact to the ns where the row's window edges are
/// read on the process's clock ([`remainders`]).
pub(crate) fn non_negative_remainders(b: &Benchmark, name: &str, rows: usize) -> Vec<i64> {
    let stats = stats_of(b, name);
    assert_eq!(stats.len(), rows, "{name}");
    let mut out = Vec::with_capacity(rows);
    let mut negative = Vec::new();
    for r in &stats {
        let f = r.resources.framework.as_ref().unwrap();
        let cpu = cpu_us(r) * 1_000;
        let fwk = i64::try_from(f.cpu_ns + f.window_thread_ns).unwrap();
        let rem = cpu - fwk;
        if rem < 0 {
            negative.push((r.run_num, rem, *f));
        }
        out.push(rem);
    }
    let mut s = out.clone();
    s.sort_unstable();
    eprintln!(
        "{name}: CPU - fwkCPU - window_thread_ns per row, ns: min {} p50 {} max {} over {}",
        s[0],
        s[s.len() / 2],
        s[s.len() - 1],
        s.len()
    );
    assert!(
        negative.is_empty(),
        "{name}: CPU counted twice in {} of {rows} rows (run, remainder ns, framework): {negative:?}",
        negative.len()
    );
    out
}

/// Asserts that every row `name` (`rows` of them) has its CPU less its
/// framework sections, its task windows' own-thread CPU
/// (`window_thread_ns`), its measured window-edge CPU (`clock_edge_ns`)
/// and its thread exits' upper bound (`thread_exit_bound_ns`) no lower
/// than the reading error ([`reading_error_ns`]); returns that remainder
/// per row, ns (rmp #346).
///
/// Every term is measured on the CPU it names, and none overlaps another:
/// a window's edge runs between the thread readings just outside and just
/// inside the window (`window_thread_ns` starts and ends at the inner
/// ones), an edge between two sections between the section's end and the
/// thread reading next to the other clock's read, and the exits' bound is
/// the process's CPU from the last clone's end reading to the block's end
/// reading less the sections and tails measured in it. What remains is
/// the clock reads' own parts at the edges between sections (about 1.6 µs
/// per block in the debug test profile), the CPU of threads that are not
/// the framework's, and the CPU no clock read, less any CPU counted twice.
/// It catches one window edge's CPU counted in a section too (14-48 µs
/// with lpg open, rmp #343 FINDING 3043).
///
/// `background`: a background thread ends inside the row while a block
/// joins its clones. That block's bound, an upper bound, then also holds
/// that thread's CPU, which its own sections and tail hold too in this
/// row, so the bound is left out of the sum (it is not disjoint: with it,
/// 182 of 320 runs under load read up to 191 µs low with nothing counted
/// twice, rmp #346).
pub(crate) fn tight_remainders(
    b: &Benchmark,
    name: &str,
    rows: usize,
    background: bool,
) -> Vec<i64> {
    let stats = stats_of(b, name);
    assert_eq!(stats.len(), rows, "{name}");
    let mut out = Vec::with_capacity(rows);
    let mut low = Vec::new();
    for r in &stats {
        let f = r.resources.framework.as_ref().unwrap();
        let cpu = cpu_us(r) * 1_000;
        let exits = if background {
            0
        } else {
            f.thread_exit_bound_ns
        };
        let held = f.cpu_ns + f.window_thread_ns + f.clock_edge_ns + exits;
        let rem = cpu - i64::try_from(held).unwrap();
        if rem < -reading_error_ns(f) {
            low.push((r.run_num, rem, *f));
        }
        out.push(rem);
    }
    let mut s = out.clone();
    s.sort_unstable();
    eprintln!(
        "{name}: CPU - fwkCPU - window_thread_ns - clock_edge_ns{} per \
         row, ns: min {} p50 {} max {} over {}",
        if background {
            ""
        } else {
            " - thread_exit_bound_ns"
        },
        s[0],
        s[s.len() / 2],
        s[s.len() - 1],
        s.len()
    );
    assert!(
        low.is_empty(),
        "{name}: CPU counted twice in {} of {rows} rows (run, remainder ns, framework): {low:?}",
        low.len()
    );
    out
}

/// How far below the CPU it holds a row's remainder of
/// [`tight_remainders`] can read without any CPU counted twice, ns: the
/// row's CPU is the difference of two `getrusage` readings whose `user`
/// and `sys` are each truncated to whole microseconds (up to
/// [`RUSAGE_TRUNCATION_NS`] low at each end, so the difference reads up to
/// that much low), and each block's exit bound adds that truncation to
/// its end reading (counted per bounded exit, at least one per block).
fn reading_error_ns(f: &lpg_bench::probes::FrameworkWork) -> i64 {
    let t = i64::try_from(RUSAGE_TRUNCATION_NS).unwrap();
    t + t * i64::try_from(f.thread_exits_bounded).unwrap()
}

/// rmp #341: on a real graph, with the database and its sessions open
/// (lpg's threads alive), no CPU of a parallel block of two or four
/// clones is counted twice ([`remainders`]): for clones that run no lpg
/// work (`Wait(0s)`), where the remainder is only the two edges and any
/// CPU no clock read, and for clones that scan the graph, where lpg's
/// threads' CPU while the clones run is in it too. Before the fix, when
/// every clone had ended before the spawning thread counted them, the
/// spawning thread's CPU from the joining section's start to its own
/// section's end was in both: every such block -2.7 to -16.6 µs (forced
/// with a 2 ms sleep; rmp #341 FINDING 3024). Measured (debug test
/// profile): `Wait(0s)` blocks 4.9-14.7 µs per block, scan blocks
/// 1.3-4.4 ms.
#[test]
fn no_cpu_of_a_parallel_block_is_counted_twice() {
    let work = support::Scratch::ram("q1-double-count");
    let text = support::synthetic(2_000, 4_000)
        + "CreateDatabase\nBulkImport\nOpenSession\n\
           { \"W2\" [ \"Two\" Wait(0s) ] : 2 } : 100\n\
           { \"W4\" [ \"Four\" Wait(0s) ] : 4 } : 100\n\
           { \"S2\" [ \"ScanTwo\" ScanLabel(label=N) ] : 2 } : 20\n\
           { \"S4\" [ \"ScanFour\" ScanLabel(label=N) ] : 4 } : 20\n\
           CloseSession\nCloseDatabase\n";
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    for (name, clones, blocks) in [
        ("Two_2_Par", 2, 100),
        ("Four_4_Par", 4, 100),
        ("ScanTwo_2_Par", 2, 20),
        ("ScanFour_4_Par", 4, 20),
    ] {
        let _ = remainders(&b, name, 2 * clones + 2, blocks);
        let _ = tight_remainders(&b, name, blocks, false);
    }
}

/// A background task and a parallel block's task that end it from the
/// block's spawning thread (rmp #342): `Hold` runs in the background
/// until released; `Flip`'s copy for the block's thread
/// (`PerfTask::clone_task`, which the executor makes after it has chosen
/// how the block starts and before it starts the clone) releases it and
/// waits until its thread has exited, so that the block's spawning thread
/// was not serial when the block started (a framework worker alive) while
/// no framework worker but the clone is alive when the clone starts.
mod flip {
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError};

    #[derive(Default)]
    struct State {
        /// The background thread's tid, while it holds.
        holder: Option<String>,
        released: bool,
        /// The blocks whose clone started after the holder had exited.
        flipped: u64,
    }

    #[derive(Default)]
    pub(crate) struct Shared {
        state: Mutex<State>,
        cv: Condvar,
    }

    impl Shared {
        pub(crate) fn flipped(&self) -> u64 {
            self.state.lock().unwrap().flipped
        }
    }

    const LIMIT: Duration = Duration::from_secs(30);

    /// This thread's tid, from `/proc/thread-self` (`<pid>/task/<tid>`).
    fn tid() -> String {
        let l = std::fs::read_link("/proc/thread-self").unwrap();
        l.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[derive(Clone)]
    struct Hold(Arc<Shared>);

    impl PerfTask for Hold {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            let mut s = self.0.state.lock().unwrap();
            s.holder = Some(tid());
            s.released = false;
            self.0.cv.notify_all();
            let t0 = Instant::now();
            while !s.released {
                if t0.elapsed() > LIMIT {
                    return Err(TaskError::Failed("Hold: never released".to_owned()));
                }
                s = self.0.cv.wait_timeout(s, LIMIT).unwrap().0;
            }
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            Box::new(self.clone())
        }
    }

    struct Flip(Arc<Shared>);

    impl PerfTask for Flip {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            let mut s = self.0.state.lock().unwrap();
            let t0 = Instant::now();
            while s.holder.is_none() && t0.elapsed() < LIMIT {
                s = self.0.cv.wait_timeout(s, LIMIT).unwrap().0;
            }
            if let Some(holder) = s.holder.take() {
                s.released = true;
                self.0.cv.notify_all();
                drop(s);
                // Its thread has exited, so it is no longer counted as a
                // live framework worker.
                let path = format!("/proc/self/task/{holder}");
                while std::path::Path::new(&path).exists() && t0.elapsed() < LIMIT {
                    std::thread::sleep(Duration::from_micros(200));
                }
                if !std::path::Path::new(&path).exists() {
                    self.0.state.lock().unwrap().flipped += 1;
                }
            }
            Box::new(Flip(Arc::clone(&self.0)))
        }
    }

    /// Releases the background `Hold` from a parallel block's task copy
    /// (rmp #343, #344), like [`Flip`], but waits only [`SETTLE`] after the
    /// release, not until the holder's thread has exited: the holder has
    /// then ended its run and left the live framework workers, so that the
    /// block's joining section, after the clone, reads the process's
    /// clock, while the holder's thread may still be ending.
    struct Free(Arc<Shared>);

    /// How long [`Free`] lets the holder end its run after the release.
    const SETTLE: Duration = Duration::from_millis(1);

    impl PerfTask for Free {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            let mut s = self.0.state.lock().unwrap();
            let t0 = Instant::now();
            while s.holder.is_none() && t0.elapsed() < LIMIT {
                s = self.0.cv.wait_timeout(s, LIMIT).unwrap().0;
            }
            if s.holder.take().is_some() {
                s.released = true;
                self.0.cv.notify_all();
                s.flipped += 1;
                drop(s);
                std::thread::sleep(SETTLE);
            }
            Box::new(Free(Arc::clone(&self.0)))
        }
    }

    /// A task whose `tear_down`, which runs in the framework section after
    /// its window, sleeps [`NAP`] (rmp #344): run on the round's thread
    /// right after `Free` has released `Hold`, that section reads the
    /// process's clock (no other framework worker alive) and lasts while
    /// `Hold`'s thread ends, so that any CPU of that thread's end counted
    /// in its own framework work is counted twice.
    struct Nap;

    /// How long [`Nap`]'s `tear_down` sleeps.
    const NAP: Duration = Duration::from_millis(2);

    impl PerfTask for Nap {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            Ok(1)
        }
        fn tear_down(&mut self, _: &mut TaskCtx<'_>) -> Result<(), TaskError> {
            std::thread::sleep(NAP);
            Ok(())
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            Box::new(Nap)
        }
    }

    /// The builtin registry with `Hold`, `Flip`, `Free` and `Nap` over
    /// `shared`.
    pub(crate) fn registry(shared: &Arc<Shared>) -> Registry {
        let mut r = Registry::builtin();
        let h = Arc::clone(shared);
        r.register("Hold", move |_| {
            Ok(Box::new(Hold(Arc::clone(&h))) as Box<dyn PerfTask>)
        });
        let f = Arc::clone(shared);
        r.register("Flip", move |_| {
            Ok(Box::new(Flip(Arc::clone(&f))) as Box<dyn PerfTask>)
        });
        let g = Arc::clone(shared);
        r.register("Free", move |_| {
            Ok(Box::new(Free(Arc::clone(&g))) as Box<dyn PerfTask>)
        });
        r.register("Nap", |_| Ok(Box::new(Nap) as Box<dyn PerfTask>));
        r
    }
}

/// rmp #342: a single-clone block whose spawning thread was not serial
/// when it started (a background task alive), where that background task
/// ends before the clone starts (forced by `Flip`, [`flip`]), on a real
/// graph with the database and its session open.
///
/// Each round's row (window edges on the process's clock, so its
/// remainder is exact, [`non_negative_remainders`]) holds no CPU twice,
/// and every block discloses its three two-clock edges (the clone
/// window's two and the release), which it has only when the clone's
/// sections read the clone's own clock. Before the fix the clone's
/// sections took the process's clock: 0 edges in every block; with the
/// spawning thread kept on CPU 300 µs after the spawn, its CPU in the
/// clone's sections, 115-180 µs per block, was counted twice and every
/// round's remainder was negative (-60 to -138 µs); with the spawning
/// thread asleep 2 ms before its release, the clone's CPU from its last
/// reading until it blocked (20-48 µs per block) was in no section, and
/// 1 edge per block (rmp #342 TEST comments). The block rows, whose
/// parent is not serial, hold no edge CPU outside their window either
/// (rmp #343, [`blocks_of_a_non_serial_parent_count_their_edges_once`]).
#[test]
fn a_single_clone_block_after_a_background_end_counts_no_cpu_twice() {
    const ROUNDS: usize = 40;
    let work = support::Scratch::ram("q1-flip");
    let shared = std::sync::Arc::new(flip::Shared::default());
    let text = support::synthetic(2_000, 4_000)
        + &format!(
            "CreateDatabase\nBulkImport\nOpenSession\n\
             {{ \"Rounds\" {{ \"Round\" Hold &\n[ \"One\" Flip ] : 1 }} }} : {ROUNDS}\n\
             CloseSession\nCloseDatabase\n"
        );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &flip::registry(&shared),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    assert_eq!(
        shared.flipped(),
        ROUNDS as u64,
        "every clone started after the holder exited"
    );
    let _ = non_negative_remainders(&b, "Round", ROUNDS);
    let _ = non_negative_remainders(&b, "One_Par", ROUNDS);
    let _ = tight_remainders(&b, "One_Par", ROUNDS, false);
    let blocks = stats_of(&b, "One_Par");
    assert_eq!(blocks.len(), ROUNDS);
    for r in &blocks {
        let f = r.resources.framework.as_ref().unwrap();
        assert_eq!(f.clock_edges, 3, "One_Par: {f:?}");
    }
}

/// rmp #343, #344: blocks whose parent is not serial (a background task
/// alive when they start), on a real graph with the database and its
/// session open. Each round runs `Hold` in the background (blocked, no
/// CPU), five blocks of two `Wait(0s)` clones, and a one-clone block whose
/// task copy releases `Hold` ([`flip`], `Free`), so that this block's
/// joining section reads the process's clock while its window started on
/// the thread's.
///
/// Every block row holds its window-edge CPU in one row only: its
/// sections start at or after its window's start reading and end at or
/// before its end reading, so its CPU less its framework sections and its
/// clones' own-thread window CPU is never negative
/// ([`non_negative_remainders`]); each round's row (window edges on the
/// process's clock, exact) holds no CPU twice, also when the background
/// thread ends while the round's thread runs a process-clock section
/// (`Nap`, [`flip`]).
///
/// Before rmp #343 a block's first section of the spawning thread's clock
/// started at the window's start reading of that clock, before the
/// window's `getrusage` (14-48 µs per block outside the window), and its
/// joining section ended after the end reading (30-55 µs with the
/// thread's clock, 119-177 µs with the process's): 4 of 20 `One_Par` rows
/// negative in each of three runs (down to -40 µs); the `Two_2_Par` rows
/// stayed positive (about 50 µs of other CPU per block, mostly the clones'
/// exits after their last reading, hid the edges). Before rmp #344, with
/// the background thread kept on CPU 20 ms after it left the live
/// workers (a temporary spin), every round counted about 2.8 ms twice
/// (rmp #343, #344 TEST comments).
#[test]
fn blocks_of_a_non_serial_parent_count_their_edges_once() {
    const ROUNDS: usize = 20;
    const BLOCKS: usize = 5;
    let work = support::Scratch::ram("q1-edges");
    let shared = std::sync::Arc::new(flip::Shared::default());
    let text = support::synthetic(2_000, 4_000)
        + &format!(
            "CreateDatabase\nBulkImport\nOpenSession\n\
             {{ \"Rounds\" {{ \"Round\" Hold &\n\
             {{ \"Blocks\" [ \"Two\" Wait(0s) ] : 2 }} : {BLOCKS}\n\
             [ \"One\" Free ] : 1\n\
             Nap }} }} : {ROUNDS}\n\
             CloseSession\nCloseDatabase\n"
        );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &flip::registry(&shared),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    assert_eq!(shared.flipped(), ROUNDS as u64, "every round released Hold");
    let _ = non_negative_remainders(&b, "Two_2_Par", ROUNDS * BLOCKS);
    let _ = non_negative_remainders(&b, "One_Par", ROUNDS);
    let _ = non_negative_remainders(&b, "Round", ROUNDS);
    let _ = tight_remainders(&b, "Two_2_Par", ROUNDS * BLOCKS, false);
    let _ = tight_remainders(&b, "One_Par", ROUNDS, false);
    let _ = tight_remainders(&b, "Round", ROUNDS, true);
}
