//! The memory accountant (TS-08, FR-LIM-003).
//!
//! One accountant per database holds an atomic byte budget equal to the
//! memory cap. Every user that TS-08 lists reserves from it before it
//! allocates; in Sprint 1 these are buffer-pool frames, the page copies of
//! a commit's apply step (TS-16) and sort buffers.
//! Memory TS-08 places outside the cap (WAL page images, the free-page set,
//! the 1 MiB copy buffer) never reserves.
//!
//! The accountant only counts. Making room when a reservation fails is the
//! buffer pool's job ([`super::pool::Pool::reserve`]), since only the pool
//! holds memory it can give back.
//!
//! Every change of the reserved total is published to the database's
//! metrics sink as the gauge [`ACCOUNTED_BYTES`], as the store-size gauges
//! are published on each change ([`super::datafile`]). One thread at a time
//! calls the sink; a change made meanwhile is published by that thread, so
//! no thread waits for another's call ([`MemoryAccountant::publish`], rmp
//! #409). Before task #15 the
//! gauge was set only when the pool was created, so it read 6 875 136
//! while the accountant held 49 956 864 bytes (laboratory report, #15
//! "Open point 6").

use crate::sync::Arc;
#[cfg(test)]
use crate::sync::PoisonError;
use crate::sync::atomic::{AtomicU64, Ordering};
use std::fmt;

use crate::obs::MetricsSink;
use crate::obs::names::cache::ACCOUNTED_BYTES;

/// The byte budget of one database.
pub(crate) struct MemoryAccountant {
    cap: u64,
    used: AtomicU64,
    /// Highest value `used` ever reached, for tests and the laboratory.
    peak: AtomicU64,
    /// Bytes held by [`Reservation`] guards (tests: the reservations of one
    /// algorithm run, which the buffer pool's frame charges, made and
    /// released by evictions, do not offset; rmp #132).
    #[cfg(test)]
    guarded: AtomicU64,
    /// Highest value of `guarded` since [`MemoryAccountant::reset_guarded_peak`].
    #[cfg(test)]
    guarded_peak: AtomicU64,
    /// The cranky accountant (tests, rmp #102): a refusal rate and its
    /// generator ([`MemoryAccountant::set_cranky`]). `std` types, not the
    /// `crate::sync` facade: a test-only switch that the `loom` models of
    /// this module never set, so it must add no state to explore.
    #[cfg(test)]
    cranky: std::sync::Mutex<Option<(f64, rand::rngs::ChaCha8Rng)>>,
    /// Whether [`MemoryAccountant::cranky`] holds a rate, read without its
    /// lock on every reservation.
    #[cfg(test)]
    cranky_on: std::sync::atomic::AtomicBool,
    /// Receives [`ACCOUNTED_BYTES`] after every change, if set.
    sink: Option<Arc<dyn MetricsSink>>,
    /// Changes not known to be published: 0 when no thread calls the sink.
    /// The change that raises it from 0 makes its thread the publisher,
    /// until it can set it back to 0 ([`MemoryAccountant::publish`]).
    unpublished: AtomicU64,
}

/// Lets the next change publish if the sink panics; forgotten otherwise.
struct Publishing<'a>(&'a AtomicU64);

impl Drop for Publishing<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

impl fmt::Debug for MemoryAccountant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryAccountant")
            .field("cap", &self.cap)
            .field("used", &self.used)
            .field("peak", &self.peak)
            .finish_non_exhaustive()
    }
}

impl MemoryAccountant {
    /// An accountant with budget `cap` bytes that publishes nothing.
    pub(crate) fn new(cap: u64) -> Arc<MemoryAccountant> {
        Arc::new(MemoryAccountant {
            cap,
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            #[cfg(test)]
            guarded: AtomicU64::new(0),
            #[cfg(test)]
            guarded_peak: AtomicU64::new(0),
            #[cfg(test)]
            cranky: std::sync::Mutex::new(None),
            #[cfg(test)]
            cranky_on: std::sync::atomic::AtomicBool::new(false),
            sink: None,
            unpublished: AtomicU64::new(0),
        })
    }

    /// An accountant with budget `cap` bytes that publishes the reserved
    /// total to `sink` after every change (FR-OBS-001, cache category).
    pub(crate) fn with_sink(cap: u64, sink: Arc<dyn MetricsSink>) -> Arc<MemoryAccountant> {
        let a = Arc::new(MemoryAccountant {
            cap,
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            #[cfg(test)]
            guarded: AtomicU64::new(0),
            #[cfg(test)]
            guarded_peak: AtomicU64::new(0),
            #[cfg(test)]
            cranky: std::sync::Mutex::new(None),
            #[cfg(test)]
            cranky_on: std::sync::atomic::AtomicBool::new(false),
            sink: Some(sink),
            unpublished: AtomicU64::new(0),
        });
        a.publish();
        a
    }

    /// Sends the reserved total to the sink, after a change of it. If
    /// another thread is in the sink, that thread sends the total once more
    /// instead and this call returns at once: totals in between may be left
    /// out, the last never is, and the calls never overlap.
    ///
    /// The publisher calls the sink again only for a change made during its
    /// last call, so it leaves once a call passes without one.
    fn publish(&self) {
        let Some(sink) = &self.sink else {
            return;
        };
        // One atomic decides, so its modification order does: an increment
        // finds 0 and publishes, or comes before the exchange that would set
        // 0, which then fails. Release and Acquire order the change of
        // `used` before the load that publishes it, and one publisher's
        // calls before the next one's.
        if self.unpublished.fetch_add(1, Ordering::AcqRel) != 0 {
            return;
        }
        let on_panic = Publishing(&self.unpublished);
        let mut seen = 1;
        loop {
            sink.gauge(ACCOUNTED_BYTES, self.used.load(Ordering::Relaxed));
            match self
                .unpublished
                .compare_exchange(seen, 0, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(now) => seen = now,
            }
        }
        std::mem::forget(on_panic);
    }

    /// The memory cap in bytes.
    pub(crate) fn cap(&self) -> u64 {
        self.cap
    }

    /// Bytes reserved now.
    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// Highest number of bytes ever reserved at once.
    pub(crate) fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    /// Restarts [`MemoryAccountant::peak`] at the bytes reserved now (tests:
    /// the peak of one algorithm run, rmp #95).
    #[cfg(test)]
    pub(crate) fn reset_peak(&self) {
        self.peak.store(self.used(), Ordering::Relaxed);
    }

    /// Bytes held by reservation guards now (tests).
    #[cfg(test)]
    pub(crate) fn guarded(&self) -> u64 {
        self.guarded.load(Ordering::Relaxed)
    }

    /// The most bytes reservation guards held at once since
    /// [`MemoryAccountant::reset_guarded_peak`] (tests).
    #[cfg(test)]
    pub(crate) fn guarded_peak(&self) -> u64 {
        self.guarded_peak.load(Ordering::Relaxed)
    }

    /// Restarts [`MemoryAccountant::guarded_peak`] at the bytes guards hold
    /// now (tests: the reservations of one algorithm run, rmp #132).
    #[cfg(test)]
    pub(crate) fn reset_guarded_peak(&self) {
        self.guarded_peak.store(self.guarded(), Ordering::Relaxed);
    }

    /// Makes the accountant cranky (tests, rmp #102; TS-30 Asserting and
    /// cranky wrappers): with `Some((rate, rng))`, each reservation of the
    /// buffer pool ([`super::pool::Pool::reserve`],
    /// [`super::pool::Pool::reserve_page_copy`]) is refused with probability
    /// `rate`, drawn from `rng`, and fails as a full cap does, with
    /// [`super::error::Error::MemoryLimit`] (GQLSTATUS 51N72). `None` turns
    /// it off. Lucene's cranky codecs throw random `IOException`s from
    /// inside the codec the same way (`codecs/cranky/` @ `3d903e3`).
    ///
    /// # Panics
    ///
    /// If `rate` is not in [0, 1].
    #[cfg(test)]
    pub(crate) fn set_cranky(&self, cranky: Option<(f64, rand::rngs::ChaCha8Rng)>) {
        if let Some((rate, _)) = &cranky {
            assert!(
                (0.0..=1.0).contains(rate),
                "cranky rate {rate} is not in [0, 1]"
            );
        }
        let mut c = self.cranky.lock().unwrap_or_else(PoisonError::into_inner);
        self.cranky_on
            .store(cranky.is_some(), std::sync::atomic::Ordering::Relaxed);
        *c = cranky;
    }

    /// Whether the cranky accountant refuses a reservation of `bytes`
    /// (tests; [`MemoryAccountant::set_cranky`]). Zero bytes always fit.
    #[cfg(test)]
    pub(crate) fn cranky_refuses(&self, bytes: u64) -> bool {
        // Relaxed suffices: the switch orders no other memory; the rate and
        // generator are read under their lock.
        if bytes == 0 || !self.cranky_on.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let mut c = self.cranky.lock().unwrap_or_else(PoisonError::into_inner);
        c.as_mut()
            .is_some_and(|(rate, rng)| rand::RngExt::random_bool(rng, *rate))
    }

    /// Counts `bytes` more held by guards (tests).
    #[cfg(test)]
    fn guard(&self, bytes: u64) {
        // Relaxed suffices: a test figure, ordering no other memory.
        let now = self.guarded.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.guarded_peak.fetch_max(now, Ordering::Relaxed);
    }

    /// Counts `bytes` fewer held by guards (tests).
    #[cfg(test)]
    fn unguard(&self, bytes: u64) {
        self.guarded.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Adds `bytes` to the reserved total if the total stays within the
    /// cap. Returns whether it did. The caller must [`release`] the same
    /// amount later.
    ///
    /// [`release`]: MemoryAccountant::release
    #[must_use]
    pub(crate) fn try_charge(&self, bytes: u64) -> bool {
        // The compare-and-swap checks the cap on every reservation, so no
        // interleaving of reservations can exceed it. Relaxed suffices: the
        // counter orders no other memory.
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(total) = used.checked_add(bytes).filter(|&t| t <= self.cap) else {
                return false;
            };
            match self
                .used
                .compare_exchange_weak(used, total, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    self.peak.fetch_max(total, Ordering::Relaxed);
                    self.publish();
                    return true;
                }
                Err(now) => used = now,
            }
        }
    }

    /// Returns `bytes` charged earlier.
    pub(crate) fn release(&self, bytes: u64) {
        let before = self.used.fetch_sub(bytes, Ordering::Relaxed);
        debug_assert!(before >= bytes, "released more than was charged");
        self.publish();
    }

    /// Reserves `bytes` as a guard that releases them when dropped, or
    /// returns `None` if they do not fit.
    #[must_use]
    pub(crate) fn try_reserve(self: &Arc<Self>, bytes: u64) -> Option<Reservation> {
        self.try_charge(bytes).then(|| {
            #[cfg(test)]
            self.guard(bytes);
            Reservation {
                accountant: Arc::clone(self),
                bytes,
            }
        })
    }
}

/// Tests only: while set, [`handed_off`] runs its closure outside the
/// thread allocation counter (`allocation-counter`). Set by the RAM-bound
/// test (rmp #88, `suites::ram_bound`).
#[cfg(test)]
pub(crate) static UNCOUNTED_HANDOFFS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Tests only: while above zero, [`handed_off`] also runs its closure
/// outside the thread allocation counter: the number of algorithm runs
/// whose heap is being measured (`algo::mem_check`, rmp #132). A cache
/// slot's buffer is never a run's memory: the pool's floor and its own
/// charges cover it, and an eviction that a run's reservation causes frees
/// one.
#[cfg(test)]
pub(crate) static UNCOUNTED_RUNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Runs `f`, which allocates or frees memory that one thread allocates and
/// another may free: a cache slot's buffer, a committed write-key set. The
/// allocation counter counts only the calling thread's allocations and
/// frees (`allocation_counter::measure`), so such memory would stay
/// counted on the allocating thread after another thread freed it, and the
/// measured peak would grow with the work done instead of with the memory
/// held. In the RAM-bound test ([`UNCOUNTED_HANDOFFS`]) it is therefore not
/// counted at either end; the accountant bounds it (the cache by the cap,
/// the committed write-key sets by Qw and their summaries), and `VmHWM`
/// still sees it. Elsewhere `f` simply runs.
pub(crate) fn handed_off<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(test)]
    if UNCOUNTED_HANDOFFS.load(std::sync::atomic::Ordering::Relaxed)
        || UNCOUNTED_RUNS.load(std::sync::atomic::Ordering::Relaxed) > 0
    {
        let mut out = None;
        allocation_counter::opt_out(|| out = Some(f()));
        return out.expect("the closure ran");
    }
    f()
}

/// Bytes reserved from a [`MemoryAccountant`]; released on drop.
#[derive(Debug)]
#[must_use = "dropping a reservation releases it at once"]
pub(crate) struct Reservation {
    accountant: Arc<MemoryAccountant>,
    bytes: u64,
}

impl Reservation {
    /// Bytes held.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Moves `bytes` of this reservation, or all of it if it holds less,
    /// into a new reservation, which releases them when dropped.
    pub(crate) fn split(&mut self, bytes: u64) -> Reservation {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        Reservation {
            accountant: Arc::clone(&self.accountant),
            bytes,
        }
    }

    /// Releases `bytes` of this reservation now, or all of it if it holds
    /// less.
    pub(crate) fn shrink(&mut self, bytes: u64) {
        drop(self.split(bytes));
    }

    /// Adds `bytes` from the same accountant to this reservation, or
    /// returns `false`, holding what it held, if they do not fit the cap.
    #[must_use]
    pub(crate) fn try_extend(&mut self, bytes: u64) -> bool {
        let ok = self.accountant.try_charge(bytes);
        if ok {
            #[cfg(test)]
            self.accountant.guard(bytes);
            self.bytes += bytes;
        }
        ok
    }

    /// Ends the guard without releasing its bytes: they stay charged to
    /// the accountant, and whoever takes them over gives them back with
    /// [`MemoryAccountant::release`] (a pool frame grown from a credit,
    /// rmp #135). Returns the bytes.
    pub(crate) fn into_charge(mut self) -> u64 {
        let bytes = std::mem::take(&mut self.bytes);
        #[cfg(test)]
        self.accountant.unguard(bytes);
        bytes
    }

    /// Takes over the bytes of `other`, a reservation from the same
    /// accountant, so that one guard releases both.
    pub(crate) fn absorb(&mut self, mut other: Reservation) {
        debug_assert!(Arc::ptr_eq(&self.accountant, &other.accountant));
        self.bytes += other.bytes;
        other.bytes = 0;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        #[cfg(test)]
        self.accountant.unguard(self.bytes);
        self.accountant.release(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rmp #102: the cranky accountant refuses with its rate, from its
    /// generator: never at 0, always at 1, the same reservations for the
    /// same seed; zero bytes always fit; `None` turns it off.
    #[test]
    fn the_cranky_accountant_refuses_at_its_rate_from_its_seed() {
        use rand::SeedableRng;
        let a = MemoryAccountant::new(1 << 20);
        let rng = |s| rand::rngs::ChaCha8Rng::seed_from_u64(s);
        assert!(!(0..100).any(|_| a.cranky_refuses(1)));
        a.set_cranky(Some((0.0, rng(1))));
        assert!(!(0..100).any(|_| a.cranky_refuses(1)));
        a.set_cranky(Some((1.0, rng(1))));
        assert!((0..100).all(|_| a.cranky_refuses(1)));
        assert!(!a.cranky_refuses(0));
        let pattern = |seed| {
            a.set_cranky(Some((0.05, rng(seed))));
            (0..2000).map(|_| a.cranky_refuses(8)).collect::<Vec<_>>()
        };
        let one = pattern(7);
        assert_eq!(one, pattern(7));
        assert_ne!(one, pattern(8));
        let refused = one.iter().filter(|&&r| r).count();
        assert!(
            (60..=140).contains(&refused),
            "{refused} of 2000 refused at 0.05"
        );
        a.set_cranky(None);
        assert!(!(0..100).any(|_| a.cranky_refuses(1)));
        assert_eq!(a.used(), 0);
    }

    /// rmp #102: a refusal of the cranky accountant fails the pool's
    /// reservations with the memory-cap error (51N72) and charges nothing.
    #[test]
    fn a_cranky_refusal_fails_the_pool_reservation_with_the_memory_limit() {
        use rand::SeedableRng;
        let (_d, e) = crate::tx::tests::db();
        let core = e.core();
        let before = core.accountant.used();
        core.accountant
            .set_cranky(Some((1.0, rand::rngs::ChaCha8Rng::seed_from_u64(0))));
        let r = core.pool.reserve(4096);
        assert!(matches!(
            r,
            Err(crate::storage::error::Error::MemoryLimit { requested: 4096 })
        ));
        assert!(matches!(
            core.pool.reserve_page_copy(),
            Err(crate::storage::error::Error::MemoryLimit { .. })
        ));
        assert_eq!(core.accountant.used(), before);
        core.accountant.set_cranky(None);
        drop(core.pool.reserve(4096).unwrap());
    }

    /// Two threads charge 6 bytes each against a 10-byte cap, under every
    /// interleaving `loom` explores (TS-30 smoke model): at most one charge
    /// succeeds at a time, the total never exceeds the cap, and every byte
    /// is returned.
    #[cfg(loom)]
    #[test]
    fn loom_concurrent_charges_never_exceed_the_cap() {
        loom::model(|| {
            let a = MemoryAccountant::new(10);
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    let a = Arc::clone(&a);
                    loom::thread::spawn(move || {
                        if a.try_charge(6) {
                            assert!(a.used() <= a.cap(), "used {}", a.used());
                            a.release(6);
                        }
                    })
                })
                .collect();
            for t in threads {
                t.join().unwrap();
            }
            assert!(a.peak() <= a.cap(), "peak {}", a.peak());
            assert_eq!(a.used(), 0);
        });
    }

    /// The same property under 1 000 random `shuttle` schedules of three
    /// threads that charge and release repeatedly.
    #[cfg(all(shuttle, not(loom)))]
    #[test]
    fn shuttle_concurrent_charges_never_exceed_the_cap() {
        crate::test_support::concurrent::check_random(
            || {
                let a = MemoryAccountant::new(10);
                let threads: Vec<_> = (0..3u64)
                    .map(|t| {
                        let a = Arc::clone(&a);
                        shuttle::thread::spawn(move || {
                            for i in 0..4u64 {
                                let bytes = 3 + (t + i) % 5;
                                if a.try_charge(bytes) {
                                    assert!(a.used() <= a.cap(), "used {}", a.used());
                                    a.release(bytes);
                                }
                            }
                        })
                    })
                    .collect();
                for t in threads {
                    t.join().unwrap();
                }
                assert!(a.peak() <= a.cap(), "peak {}", a.peak());
                assert_eq!(a.used(), 0);
            },
            1000,
        );
    }

    #[test]
    fn reservations_stop_at_the_cap_and_release_on_drop() {
        let a = MemoryAccountant::new(100);
        let r1 = a.try_reserve(60).unwrap();
        assert!(a.try_reserve(41).is_none());
        let r2 = a.try_reserve(40).unwrap();
        assert_eq!((a.used(), a.peak()), (100, 100));
        assert!(!a.try_charge(1));
        drop(r1);
        assert_eq!(a.used(), 40);
        assert_eq!(r2.bytes(), 40);
        drop(r2);
        assert_eq!(a.used(), 0);
        assert!(!a.try_charge(u64::MAX));
    }

    /// The gauge follows every change and ends at the final total (task
    /// #15: it was set only when the pool was created).
    #[test]
    fn the_gauge_follows_every_change() {
        let sink = Arc::new(crate::obs::recording::RecordingSink::default());
        let a = MemoryAccountant::with_sink(100, sink.clone());
        assert_eq!(sink.snapshot().gauge(ACCOUNTED_BYTES), Some(0));
        let r = a.try_reserve(60).unwrap();
        assert_eq!(sink.snapshot().gauge(ACCOUNTED_BYTES), Some(60));
        assert!(a.try_reserve(41).is_none());
        assert_eq!(sink.snapshot().gauge(ACCOUNTED_BYTES), Some(60));
        drop(r);
        assert_eq!(sink.snapshot().gauge(ACCOUNTED_BYTES), Some(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..1000 {
                        drop(a.try_reserve(3));
                    }
                });
            }
            let _held = a.try_reserve(10).unwrap();
        });
        let _held = a.try_reserve(7).unwrap();
        assert_eq!(sink.snapshot().gauge(ACCOUNTED_BYTES), Some(7));
    }

    /// rmp #409: while one thread's call of the sink blocks, a release on
    /// another thread returns, and the total it leaves is sent once the
    /// call ends. Independent of load: a release that waits for the call
    /// never returns, and the test fails after `WAIT_BOUND`.
    #[test]
    fn a_blocked_sink_holds_up_only_the_thread_that_calls_it() {
        use std::sync::atomic::{AtomicBool, AtomicU64};
        #[derive(Default)]
        struct Blocking {
            block: AtomicBool,
            entered: AtomicBool,
            go: AtomicBool,
            last: AtomicU64,
        }
        impl MetricsSink for Blocking {
            fn counter(&self, _: &'static str, _: u64) {}
            fn gauge(&self, _: &'static str, value: u64) {
                if self.block.swap(false, Ordering::SeqCst) {
                    self.entered.store(true, Ordering::SeqCst);
                    while !self.go.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                self.last.store(value, Ordering::SeqCst);
            }
            fn histogram(&self, _: &'static str, _: u64) {}
        }
        let sink = Arc::new(Blocking::default());
        let a = MemoryAccountant::with_sink(100, sink.clone());
        let r = a.try_reserve(60).unwrap();
        sink.block.store(true, Ordering::SeqCst);
        let returned = std::thread::scope(|s| {
            let kept = s.spawn(|| a.try_reserve(10).unwrap());
            while !sink.entered.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            let (tx, rx) = crate::sync::mpsc::channel();
            s.spawn(move || {
                drop(r);
                tx.send(()).unwrap();
            });
            let returned = rx.recv_timeout(crate::test_support::WAIT_BOUND);
            let blocked = sink.last.load(Ordering::SeqCst);
            // Lets the threads end whatever the result.
            sink.go.store(true, Ordering::SeqCst);
            returned.expect("the release waits for the blocked call");
            assert_eq!(blocked, 60, "the call has not returned");
            kept.join().unwrap()
        });
        assert_eq!(a.used(), 10);
        assert_eq!(sink.last.load(Ordering::SeqCst), 10);
        drop(returned);
        assert_eq!(sink.last.load(Ordering::SeqCst), 0);
    }

    /// `loom` model of two threads that change the total (rmp #409): in
    /// every interleaving the calls of the sink never overlap and the last
    /// one sends the final total.
    #[cfg(loom)]
    #[test]
    fn loom_the_last_total_is_always_published() {
        use std::sync::atomic::{AtomicBool, AtomicU64};
        #[derive(Default)]
        struct Last {
            inside: AtomicBool,
            value: AtomicU64,
        }
        impl MetricsSink for Last {
            fn counter(&self, _: &'static str, _: u64) {}
            fn gauge(&self, _: &'static str, value: u64) {
                let sc = std::sync::atomic::Ordering::SeqCst;
                assert!(!self.inside.swap(true, sc), "two calls overlap");
                loom::thread::yield_now();
                self.value.store(value, sc);
                self.inside.store(false, sc);
            }
            fn histogram(&self, _: &'static str, _: u64) {}
        }
        loom::model(|| {
            let sink = Arc::new(Last::default());
            let a = MemoryAccountant::with_sink(100, sink.clone());
            let t = {
                let a = Arc::clone(&a);
                loom::thread::spawn(move || assert!(a.try_charge(1)))
            };
            assert!(a.try_charge(6));
            a.release(4);
            t.join().unwrap();
            assert_eq!(a.used(), 3);
            assert_eq!(sink.value.load(std::sync::atomic::Ordering::SeqCst), 3);
        });
    }

    /// 16 threads reserve and release concurrently; every successful
    /// reservation sees the total within the cap, and the peak never
    /// exceeds it.
    #[test]
    fn concurrent_reservations_never_exceed_the_cap() {
        const CAP: u64 = 1 << 20;
        const CHUNK: u64 = 64 << 10;
        let a = MemoryAccountant::new(CAP);
        let all = crate::sync::Barrier::new(16);
        std::thread::scope(|s| {
            for t in 0..16u64 {
                let (a, all) = (&a, &all);
                s.spawn(move || {
                    let mut held = Vec::new();
                    for i in 0..20_000u64 {
                        let bytes = 1 + (i * 7919 + t * 104_729) % 65_536;
                        if let Some(r) = a.try_reserve(bytes) {
                            assert!(a.used() <= CAP);
                            held.push(r);
                        }
                        if held.len() > 4 || i % 3 == 0 {
                            held.pop();
                        }
                    }
                    held.clear();
                    // Fill: every thread races to the cap and holds what it
                    // got. Nothing is released, so once a reservation is
                    // refused the free bytes are below one chunk for good.
                    all.wait();
                    while let Some(r) = a.try_reserve(CHUNK) {
                        assert!(a.used() <= CAP);
                        held.push(r);
                    }
                    all.wait();
                    assert!(a.used() > CAP - CHUNK, "used {}", a.used());
                    all.wait();
                });
            }
        });
        assert!(a.peak() <= CAP && a.peak() > CAP / 2, "peak {}", a.peak());
        assert_eq!(a.used(), 0);
    }
}
