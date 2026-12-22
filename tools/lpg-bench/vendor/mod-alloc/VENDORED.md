# mod-alloc 1.1.0, vendored with eight patches

* **Source:** crates.io `mod-alloc` 1.1.0 (Apache-2.0, Copyright James
  Gober; `LICENSE` kept unchanged), repository
  <https://github.com/jamesgober/mod-alloc>, commit
  `65c14f6b447e7da5e2f883243ee0e6d65a9f0fde` (`.cargo_vcs_info.json` of the
  published crate).
* **Copied:** `src/`, `build.rs`, `LICENSE` and `Cargo.toml` (the published,
  normalised manifest without its example and test targets, whose files
  are not copied, and without its `[profile.release]`, which a dependency
  ignores).
* **Patch 1** (`src/lib.rs`, `installed_handle`): the probe allocation is
  wrapped in `std::hint::black_box`. Built with any optimisation level
  (measured at `opt-level` 1, 2, 3 and `s`), LLVM removes the unused
  `alloc` + `dealloc` pair of the probe, the probe sees no hit, and every
  `Profiler` window reports a peak of 0. With the patch, lpg-bench builds
  the crate optimised (`Cargo.toml`, profile overrides) and its peaks are
  measured.
* **Patch 2** (`src/lib.rs`, `set_counting` and `counting`, and one relaxed
  load at the top of each `GlobalAlloc` method's counting): counting can be
  turned off for the whole process. lpg-bench uses it to calibrate the
  counting overhead per allocation (the same work counted and uncounted)
  and for runs that time without counting (`alloc.count=false`). The
  installed allocator must be found (`Profiler::start`) while counting is
  on.
* **Patch 3** (`src/lib.rs`: `Stripe`, `note`, `publish`, `flush`,
  `live_now`, `STRIPES` 64, `PEAK_BATCH_BYTES`, `PEAK_BATCH_BLOCKS`;
  rmp #217): the live bytes and blocks are counted per thread stripe and
  published to the shared totals once a stripe's change reaches 64 KiB or
  64 blocks, and at every read (`snapshot`, a window's start and end).
  Before, every allocation and free wrote the two shared live counters:
  455 ns per pair and thread with 8 threads allocating at once against
  3 ns on one (rmp #217 FINDING 1897). Counts and bytes stay exact; the
  live values are exact at every read; a peak is exact with one
  allocating thread and low by less than one batch per thread allocating
  at once otherwise. The batching is the Linux kernel's per-CPU counter
  (`lib/percpu_counter.c`, `percpu_counter_add_batch`; studied, GPL-2.0,
  nothing copied).
* **Patch 4** (`src/lib.rs`: `set_aside`, `aside`, `ThreadState::aside`,
  `ReentryGuard::aside`, `Stripe::aside_alloc_count` and
  `aside_total_bytes`, `record_alloc_as`, `record_realloc_as`, and the
  fields `aside_alloc_count` and `aside_total_bytes` of `AllocStats`;
  rmp #246): a thread can count its allocation events aside. While it
  does, its allocations and reallocations add to the aside count and
  bytes instead of the main ones; live bytes, live blocks and peaks count
  every block as before, so blocks allocated in one mode and freed in the
  other never make the live counters drift (unlike patch 2, which stops
  all counting). lpg-bench counts its framework work (probes, hooks,
  statistics, spool, task set-up and tear-down) aside, so that a window
  holds only the allocations of the code it measures, and reports the
  framework's allocations inside the window as their own figure. Cost:
  one thread-local read on the path that already reads the thread's
  stripe.
* **Patch 5** (`src/lib.rs`: `PEAK_BATCH_BYTES` 4 KiB, `NO_EVENT`,
  `Stripe::windows`, `publish`, `flush`, `window_stripes`,
  `close_window`, and the field `window_stripes` of `AllocStats`, set by
  `Profiler::stop`; rmp #277): each window reports K, the stripes that
  counted an allocation event (an allocation, a free or a reallocation)
  inside it, and the batch of patch 3 is 4 KiB instead of 64 KiB. A
  stripe records the windows open when it publishes (`Stripe::windows`,
  one bit per window slot, cleared when the window closes); every stripe
  that counted an event since its last publication publishes at the
  window's close (`flush`, which `NO_EVENT` makes see a stripe whose
  change came back to 0), so the stripes marked at the close are those
  that counted an event inside the window. Cost: none on the allocation
  path (the marks are made on the publication path); the first event
  after a publication stores the stripe's highest value once more.
  * **Bound.** Let B be the batch, L the true live bytes (the shared
    total P plus every stripe's unpublished change u), L* its peak in the
    window, and M the window's peak. Every publication raises M to P
    before it plus m, the highest u of the publishing stripe since its
    previous publication. A stripe that counted no event in the window
    holds u = 0 throughout (the window's open flushes every stripe), and
    after each event |u| < B on every stripe. (1) M ≥ L* − (K − 1)·B: the
    first publication after the moment of L* (one comes at the latest at
    the close) is by a counting stripe s with P unchanged since that
    moment and m ≥ its u then, so it misses only the positive u of the
    other K − 1 counting stripes. (2) M < L* + K·B: a raise by s exceeds
    L at the time it reached m only by what other stripes published
    since, which L also gained except for their unpublished u (> −B each,
    0 for the last to publish) and the drop of s's own u since (< 2B).
    So |M − L*| < K·B, and M = L* when K ≤ 1. lpg-bench reports a peak
    above start only when it is at least K·B (`probes::alloc`).
  * **Exception.** The counters are relaxed atomics updated in several
    instructions: a publication by another thread (a reader's flush)
    that falls between a thread's update of its stripe's change and of
    its highest value can drop that value or store it once after it was
    published, which moves one raise by less than one batch. Threads
    that share a stripe (only beyond 64 threads created) race the same
    way. Packing a stripe's change and highest value into one word
    updated by compare-and-swap removes the race, but raised the
    calibrated counting overhead per pair by 30-90 % in a
    microbenchmark (rmp #277 DECISION), so it was not taken.
  * **Why 4 KiB.** With 64 KiB, 340 of 364 leaf runs of the reduced
    commit suite had peaks below the bound (rmp #275 FINDING 2450). A
    stripe publishes only when its net change reaches a batch, so blocks
    allocated and freed around a level never publish: the calibrated
    counting overhead per allocation is unchanged (rmp #277 TEST), and a
    thread that grows by blocks of 4 KiB or more publishes at every
    event (a microbenchmark of 1 000 allocations of 4 KiB per thread:
    about +35 ns per pair on one thread, +110 ns with 4 threads, on a
    pair of about 1.6-2.4 µs).
* **Patch 6** (`src/lib.rs`: `ALL_ASIDE`, `set_aside_all`, `aside_all`,
  and one relaxed load in `ReentryGuard::enter`, after the thread's own
  setting; rmp #291): every thread of the process can count aside at
  once. lpg-bench turns it on while a framework section (a task's
  set-up or tear-down, the release of a sequence's tasks) runs and no
  measured code can run on another thread, and off around every
  measured window, so that the work the framework starts on the
  measured library's own threads (lpg's export after `GraphDigest`'s
  window, a micro benchmark's `prepare`) counts as the framework's and
  never in an enclosing window's measured counts. Patch 4 alone counts
  only the calling thread aside (rmp #290 FINDING 2594). Cost: one
  relaxed load per counted event of a thread not counting aside.
* **Patch 7** (`src/lib.rs`, `system_block`; rmp #309): a block
  allocated from `System` and freed at once, outside every counter, for
  the heap-profiling markers of lpg-bench (`probes::alloc::marker`). A
  marker allocated through the global allocator was counted as a
  framework allocation and its 118 MiB raised every enclosing window's
  live heap peak (rmp #306 FINDING 2736). No change to the allocation
  path.
* **Patch 8** (`src/lib.rs`: `ThreadState::main_count` and `main_bytes`,
  `note_thread`, `thread_counted`, and one thread-local update after each
  main-counted `alloc`, `alloc_zeroed` and `realloc`; rmp #333): each
  thread counts its own main-counted allocation events and bytes. std's
  start-up of a thread allocates before the thread runs any code of
  lpg-bench (`thread_info::set_current_info`, a `BTreeMap` node of 568 B
  when the process-wide map of thread stacks splits); a framework thread
  reads its count at its first instruction, which is exactly that
  start-up's allocations when they were counted as the measured code's,
  and lpg-bench discloses them beside the windows that hold them. Cost:
  one thread-local update per main-counted event (a `const`
  thread-local, no allocation, no destructor).
* **Why vendored:** lpg-bench forbids `unsafe`, so it cannot define its own
  `GlobalAlloc`; no later release of `mod-alloc` exists (crates.io index,
  2026-12-14). Wired through `[patch.crates-io]` in lpg-bench's
  `Cargo.toml` (rmp #122).
