//! Batch Q (rmp #341): no CPU of a parallel block is counted twice, in two
//! framework sections or in a section and a task window's own thread.

use lpg_bench::Benchmark;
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

    /// The builtin registry with `Hold` and `Flip` over `shared`.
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
/// 1 edge per block (rmp #342 TEST comments). The block rows themselves
/// are not checked: their parent is not serial, so their window's start
/// edge is read with two clocks and its CPU, before the window's
/// `getrusage`, is in the block's spawning section (rmp #342 FINDING).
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
    let blocks = stats_of(&b, "One_Par");
    assert_eq!(blocks.len(), ROUNDS);
    for r in &blocks {
        let f = r.resources.framework.as_ref().unwrap();
        assert_eq!(f.clock_edges, 3, "One_Par: {f:?}");
    }
}
