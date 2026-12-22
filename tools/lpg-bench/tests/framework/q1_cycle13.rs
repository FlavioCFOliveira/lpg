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
/// every block discloses its 2 × `clones` + 2 two-clock edges: two per
/// clone window, the go and the release.
pub(crate) fn remainders(b: &Benchmark, name: &str, clones: u64, blocks: usize) -> Vec<i64> {
    let rows = stats_of(b, name);
    assert_eq!(rows.len(), blocks, "{name}");
    let mut out = Vec::with_capacity(blocks);
    let mut negative = Vec::new();
    for r in &rows {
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
        "{name}: block CPU - fwkCPU - window_thread_ns per block, ns: min {} p50 {} max {} over {}",
        s[0],
        s[s.len() / 2],
        s[s.len() - 1],
        s.len()
    );
    assert!(
        negative.is_empty(),
        "{name}: CPU counted twice in {} of {blocks} blocks (run, remainder ns, framework): {negative:?}",
        negative.len()
    );
    for r in &rows {
        let f = r.resources.framework.as_ref().unwrap();
        assert_eq!(f.clock_edges, 2 * clones + 2, "{name}: {f:?}");
        assert!(f.window_thread_ns > 0, "{name}: {f:?}");
    }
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
        let _ = remainders(&b, name, clones, blocks);
    }
}
