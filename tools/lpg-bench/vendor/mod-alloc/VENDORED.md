# mod-alloc 1.1.0, vendored with two patches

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
* **Why vendored:** lpg-bench forbids `unsafe`, so it cannot define its own
  `GlobalAlloc`; no later release of `mod-alloc` exists (crates.io index,
  2026-12-14). Wired through `[patch.crates-io]` in lpg-bench's
  `Cargo.toml` (rmp #122).
