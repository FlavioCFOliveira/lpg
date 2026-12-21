//! rmp #261 (cheaper probe calibration) and rmp #277 (tighter heap peak
//! resolution): the calibration's allocations and live-counter balance,
//! and the peak's resolution from the allocator stripes that counted an
//! event in the window.

use std::sync::Barrier;

use lpg_bench::probes::Probes;
use lpg_bench::probes::alloc::{self, PEAK_BELOW_RESOLUTION, PEAK_RESOLUTION_BYTES};
use lpg_bench::probes::calibrate::{Calibration, PROBE_ROUNDS, ROUNDS};

fn probes() -> Probes {
    Probes::new(
        Err("off in this test".to_owned()),
        Err("off in this test".to_owned()),
        None,
        false,
    )
}

/// rmp #277: a thread that is alive but neither allocates nor frees in a
/// window does not widen its resolution, so a small rise on one thread is
/// measured exactly instead of `n/a` (before: 64 KiB x the threads alive).
#[test]
fn an_idle_thread_does_not_widen_the_resolution() {
    // The idle thread is running before the window opens and waits on a
    // barrier (which does not allocate) until it closes.
    let steps = Barrier::new(2);
    let d = std::thread::scope(|sc| {
        sc.spawn(|| {
            steps.wait();
            steps.wait();
        });
        // Warm the probes so that the window holds only the block below.
        drop(alloc::end(alloc::start()));
        steps.wait();
        let s = alloc::start();
        let v: Vec<u8> = Vec::with_capacity(std::hint::black_box(6_000));
        std::hint::black_box(&v);
        drop(v);
        let d = alloc::end(s).unwrap();
        steps.wait();
        d
    });
    assert_eq!(d.peak_stripes, 1, "{d:?}");
    assert_eq!(d.peak_resolution_bytes(), 0, "{d:?}");
    assert_eq!(d.peak_above_start_measured(), Ok(6_000), "{d:?}");
}

/// rmp #277: two threads allocate inside the window, one after the other
/// (barriers, which do not allocate): the window counts two stripes, its
/// resolution is 2 x 4 KiB, and its peak above start is within that of
/// the true 150 000 B; a rise below the resolution is `n/a`.
#[test]
fn the_peak_is_within_one_batch_per_counting_stripe() {
    const BIG: usize = 100_000;
    const SMALL: usize = 1_000;
    const N: usize = 50;
    let steps = Barrier::new(3);
    std::thread::scope(|sc| {
        // A holds one big block while B allocates and frees small ones.
        sc.spawn(|| {
            steps.wait();
            steps.wait();
            let big: Vec<u8> = Vec::with_capacity(std::hint::black_box(BIG));
            steps.wait();
            steps.wait();
            drop(big);
            steps.wait();
        });
        sc.spawn(|| {
            let mut keep: Vec<Vec<u8>> = Vec::with_capacity(N);
            steps.wait();
            steps.wait();
            steps.wait();
            for _ in 0..N {
                keep.push(Vec::with_capacity(std::hint::black_box(SMALL)));
            }
            keep.clear();
            steps.wait();
            steps.wait();
            drop(keep);
        });
        drop(alloc::end(alloc::start()));
        // Both threads are running (and their start-up allocations done)
        // before the window opens.
        steps.wait();
        let s = alloc::start();
        for _ in 0..4 {
            steps.wait();
        }
        let d = alloc::end(s).unwrap();
        assert_eq!(d.peak_stripes, 2, "{d:?}");
        assert_eq!(d.peak_resolution_bytes(), 2 * PEAK_RESOLUTION_BYTES);
        let truth = (BIG + N * SMALL) as u64;
        let p = d.peak_above_start_measured().unwrap();
        assert!(
            p.abs_diff(truth) < d.peak_resolution_bytes(),
            "{p} against {truth}: {d:?}"
        );
    });
    // Below the resolution of two stripes: unavailable, never a value.
    let mut small = alloc::AllocDelta {
        start_bytes: 1 << 20,
        peak_bytes: (1 << 20) + 6_000,
        peak_available: true,
        ..alloc::AllocDelta::default()
    };
    small.set_resolution(Some(2));
    assert_eq!(
        small.peak_above_start_measured().err().as_deref(),
        Some(PEAK_BELOW_RESOLUTION)
    );
}

/// rmp #261: the uncounted overhead batches leave the live counters where
/// they were (every block allocated while counting is off is freed before
/// it is switched back), with one thread and with threads started once.
#[test]
fn uncounted_pair_batches_keep_the_live_counters() {
    let before = lpg_bench::ALLOCATOR.snapshot();
    let one = alloc::pair_ns(1, 200, 3, false);
    let four = alloc::pair_ns(4, 200, 3, false);
    let after = lpg_bench::ALLOCATOR.snapshot();
    assert!(one > 0.0 && four > 0.0, "{one} {four}");
    assert_eq!(after.current_bytes, before.current_bytes);
    assert_eq!(after.live_count, before.live_count);
    assert!(alloc::counting());
}

/// rmp #261: the calibration allocates at most about 160 000 times (its
/// overhead pairs and probe rounds) with up to 16 threads, where it
/// allocated about 2 million times before; the counted part is checked
/// here (the uncounted pairs do not reach the counters), against a bound
/// that the old counts exceed at any thread count.
#[test]
fn the_calibration_allocates_little() {
    let p = probes();
    let before = lpg_bench::ALLOCATOR.snapshot();
    let c = Calibration::measure(&p);
    let after = lpg_bench::ALLOCATOR.snapshot();
    let counted = (after.alloc_count + after.aside_alloc_count)
        - (before.alloc_count + before.aside_alloc_count);
    let threads = c.alloc_overhead.as_ref().map_or(1, |o| o.threads);
    // Counted: 21 x 500 one-thread pairs, 5 x 850 x threads pairs, the
    // 1001 rounds of one allocation, and the probes' own allocations of
    // 101 empty intervals; 1000 per empty interval is a wide margin.
    let bound = 21 * 500 + 5 * 850 * threads + ROUNDS as u64 + 1_000 * PROBE_ROUNDS as u64;
    assert!(counted <= bound, "{counted} > {bound} ({threads} threads)");
    // The old counts: 101 x 1000 counted pairs alone exceed it.
    assert!(bound < 101 * 1000 + 11 * 5000 * threads);
    let j = c.json();
    assert_eq!(j["rounds"], ROUNDS);
    assert_eq!(j["probe_rounds"], PROBE_ROUNDS);
    assert!(
        c.text()
            .contains(&format!("of {PROBE_ROUNDS} for the /proc reads"))
    );
}
