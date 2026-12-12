//! The seeded random environment and the factories of engines and
//! databases (TS-30 Test framework, Environment; rmp #100).
//!
//! As Lucene draws a codec, a similarity, a directory and a writer
//! configuration for each test (`SetupAndRestoreStaticEnv.before`,
//! `LuceneTestCase.newIndexWriterConfig` and `newDirectory` @ `3d903e3`,
//! Apache-2.0), [`RandomEnv`] draws the storage stack, the memory cap,
//! [`Tuning`], the spill quota override, the tokio runtime, the default
//! isolation, the algorithm `concurrency` and the dataset harness's *K*
//! ingestion sessions, usually a common value and rarely an extreme one. Overrides pin a choice (`tests.codec`,
//! `tests.directory`); [`RandomEnv::suppress`] excludes values
//! (`@SuppressCodecs`, `@SuppressFsync`). Each choice is drawn from its own
//! stream, so pinning or suppressing one leaves the others unchanged.
//!
//! The storage stack is always topped by a [`FaultStorage`] without faults,
//! as Lucene's `newDirectory()` always returns a `MockDirectoryWrapper`, so
//! that every framework database can be crashed (sprint 9 DECISION 130).
//! Below it, each mock wrapper ([`super::storage`]) is added usually and
//! left out rarely, as Lucene's `TemporaryFilesSupplier` adds its mock file
//! systems 9 times in 10 (`util/TemporaryFilesSupplier.java:168-187`); the
//! [`AssertingOperator`](crate::query::exec::asserting) wrapper is on
//! usually, and the cranky memory accountant
//! ([`crate::storage::memory::MemoryAccountant::set_cranky`]) rarely (rmp
//! #101, #102).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::random::{TestContext, fmix64, murmur3};
use super::storage::Wrapper;
use crate::api::{Database, Options};
use crate::obs::MetricsSink;
use crate::storage::engine::{CHECKPOINT_WAL_BYTES, Engine, Tuning};
use crate::storage::fault::FaultStorage;
use crate::storage::page::PAGE_BYTES;
use crate::storage::{FsStorage, Storage};
use crate::sync::{Arc, PoisonError};
use crate::tx::Isolation;

/// The base of the storage stack, below the [`FaultStorage`] top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Base {
    /// [`FsStorage`]: the file system with its device flush.
    Fs,
    /// [`super::NoFlush`]: the file system without the flush.
    NoFlush,
}

impl Base {
    fn name(self) -> &'static str {
        match self {
            Base::Fs => "FsStorage",
            Base::NoFlush => "NoFlush",
        }
    }
}

/// A tokio runtime flavour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavour {
    /// `current_thread`.
    CurrentThread,
    /// `multi_thread`.
    MultiThread,
}

/// The tokio runtime of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeChoice {
    /// A `current_thread` runtime.
    CurrentThread,
    /// A `multi_thread` runtime with this many workers.
    MultiThread(usize),
}

impl RuntimeChoice {
    /// Its flavour.
    #[must_use]
    pub(crate) fn flavour(self) -> Flavour {
        match self {
            RuntimeChoice::CurrentThread => Flavour::CurrentThread,
            RuntimeChoice::MultiThread(_) => Flavour::MultiThread,
        }
    }

    /// A runtime of this choice, with its timer.
    ///
    /// # Panics
    ///
    /// If the runtime cannot be built.
    #[must_use]
    pub(crate) fn build(self) -> tokio::runtime::Runtime {
        match self {
            RuntimeChoice::CurrentThread => tokio::runtime::Builder::new_current_thread(),
            RuntimeChoice::MultiThread(n) => {
                let mut b = tokio::runtime::Builder::new_multi_thread();
                b.worker_threads(n);
                b
            }
        }
        .enable_time()
        .build()
        .expect("build a tokio runtime")
    }
}

impl fmt::Display for RuntimeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeChoice::CurrentThread => f.write_str("current_thread"),
            RuntimeChoice::MultiThread(n) => write!(f, "multi_thread:{n}"),
        }
    }
}

/// The checkpoint and garbage-collection triggers of [`Tuning`] that the
/// environment draws; the cleaner stays on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EnvTuning {
    pub(crate) checkpoint_commits: u64,
    pub(crate) checkpoint_wal_bytes: u64,
    pub(crate) checkpoint_interval: Duration,
    pub(crate) gc_interval: Duration,
}

impl EnvTuning {
    /// The engine's [`Tuning`].
    #[must_use]
    pub(crate) fn tuning(self) -> Tuning {
        Tuning {
            checkpoint_interval: self.checkpoint_interval,
            checkpoint_commits: self.checkpoint_commits,
            checkpoint_wal_bytes: self.checkpoint_wal_bytes,
            gc_interval: self.gc_interval,
            ..Tuning::default()
        }
    }

    fn parse(text: &str) -> Result<EnvTuning, String> {
        let bad = || {
            format!("LPG_TEST_TUNING is not commits=N,wal_bytes=N,interval_ms=N,gc_ms=N: {text:?}")
        };
        let mut v = [None; 4];
        for part in text.split(',') {
            let (k, n) = part.split_once('=').ok_or_else(bad)?;
            let n: u64 = n.parse().map_err(|_| bad())?;
            let i = ["commits", "wal_bytes", "interval_ms", "gc_ms"]
                .iter()
                .position(|&name| name == k)
                .ok_or_else(bad)?;
            v[i] = Some(n);
        }
        let [Some(c), Some(w), Some(i), Some(g)] = v else {
            return Err(bad());
        };
        Ok(EnvTuning {
            checkpoint_commits: c,
            checkpoint_wal_bytes: w,
            checkpoint_interval: Duration::from_millis(i),
            gc_interval: Duration::from_millis(g),
        })
    }
}

impl fmt::Display for EnvTuning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "commits={},wal_bytes={},interval_ms={},gc_ms={}",
            self.checkpoint_commits,
            self.checkpoint_wal_bytes,
            self.checkpoint_interval.as_millis(),
            self.gc_interval.as_millis()
        )
    }
}

/// A pinned storage stack (`LPG_TEST_STORAGE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoragePin {
    /// The base.
    pub(crate) base: Base,
    /// The wrappers, when the pin names a whole stack; `None` when it
    /// names only the base, so that the wrappers are drawn.
    pub(crate) wrappers: Option<Vec<Wrapper>>,
}

impl StoragePin {
    /// Parses `FsStorage`, `NoFlush`, or a stack as `NOTE: env` prints it:
    /// `[FaultStorage>]` the wrappers in stack order, each at most once,
    /// separated by `>`, then `>` and the base. `VerboseStorage` may
    /// appear before the base and is ignored: `LPG_TEST_VERBOSE` decides
    /// it.
    fn parse(text: &str) -> Result<StoragePin, String> {
        let bad = || {
            format!(
                "LPG_TEST_STORAGE is not FsStorage, NoFlush or a stack such as \
                 FaultStorage>AssertingStorage>ExtrasStorage>HandleTrackingStorage>NoFlush: {text:?}"
            )
        };
        let mut parts: Vec<&str> = text.split('>').collect();
        let base = match parts.pop() {
            Some("FsStorage") => Base::Fs,
            Some("NoFlush") => Base::NoFlush,
            _ => return Err(bad()),
        };
        if parts.is_empty() {
            return Ok(StoragePin {
                base,
                wrappers: None,
            });
        }
        if parts.first() == Some(&"FaultStorage") {
            parts.remove(0);
        }
        if parts.last() == Some(&"VerboseStorage") {
            parts.pop();
        }
        let mut wrappers = Vec::new();
        for p in parts {
            let w = Wrapper::from_name(p).ok_or_else(bad)?;
            if wrappers.last().is_some_and(|&last| last >= w) {
                return Err(bad());
            }
            wrappers.push(w);
        }
        Ok(StoragePin {
            base,
            wrappers: Some(wrappers),
        })
    }
}

/// The pins of the environment (TS-30 Variables).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Overrides {
    /// `LPG_TEST_STORAGE`: `FsStorage`, `NoFlush` or a whole stack.
    pub(crate) storage: Option<StoragePin>,
    /// `LPG_TEST_CAP`: bytes.
    pub(crate) cap: Option<u64>,
    /// `LPG_TEST_TUNING`: `commits=N,wal_bytes=N,interval_ms=N,gc_ms=N`.
    pub(crate) tuning: Option<EnvTuning>,
    /// `LPG_TEST_RUNTIME`: `current_thread`, `multi_thread` or
    /// `multi_thread:N`.
    pub(crate) runtime: Option<(Flavour, Option<usize>)>,
    /// `LPG_TEST_ISOLATION`: `Serializable` or `Snapshot`.
    pub(crate) isolation: Option<Isolation>,
    /// `LPG_TEST_CRANKY`: the cranky accountant's refusal rate, 0 for off.
    pub(crate) cranky: Option<f64>,
    /// `LPG_TEST_VERBOSE=1`: [`super::storage::VerboseStorage`] in the
    /// stack.
    pub(crate) verbose: bool,
}

impl Overrides {
    /// The pins from `var`, which returns a variable's value.
    ///
    /// # Errors
    ///
    /// A message naming the variable whose value is invalid.
    pub(crate) fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Overrides, String> {
        let storage = match var("LPG_TEST_STORAGE").as_deref() {
            None | Some("") => None,
            Some(v) => Some(StoragePin::parse(v)?),
        };
        let cap = match var("LPG_TEST_CAP").as_deref() {
            None | Some("") => None,
            Some(v) => Some(
                v.parse::<u64>()
                    .map_err(|_| format!("LPG_TEST_CAP is not a number of bytes: {v:?}"))?,
            ),
        };
        let tuning = match var("LPG_TEST_TUNING").as_deref() {
            None | Some("") => None,
            Some(v) => Some(EnvTuning::parse(v)?),
        };
        let runtime = match var("LPG_TEST_RUNTIME").as_deref() {
            None | Some("") => None,
            Some("current_thread") => Some((Flavour::CurrentThread, None)),
            Some("multi_thread") => Some((Flavour::MultiThread, None)),
            Some(v) => match v.strip_prefix("multi_thread:").map(str::parse::<usize>) {
                Some(Ok(n)) if n >= 1 => Some((Flavour::MultiThread, Some(n))),
                _ => {
                    return Err(format!(
                        "LPG_TEST_RUNTIME is not current_thread or multi_thread[:N]: {v:?}"
                    ));
                }
            },
        };
        let isolation = match var("LPG_TEST_ISOLATION").as_deref() {
            None | Some("") => None,
            Some("Serializable") => Some(Isolation::Serializable),
            Some("Snapshot") => Some(Isolation::Snapshot),
            Some(v) => {
                return Err(format!(
                    "LPG_TEST_ISOLATION is not Serializable or Snapshot: {v:?}"
                ));
            }
        };
        let cranky = match var("LPG_TEST_CRANKY").as_deref() {
            None | Some("") => None,
            Some(v) => match v.parse::<f64>() {
                Ok(r) if (0.0..=1.0).contains(&r) => Some(r),
                _ => {
                    return Err(format!(
                        "LPG_TEST_CRANKY is not a refusal rate in [0, 1]: {v:?}"
                    ));
                }
            },
        };
        Ok(Overrides {
            storage,
            cap,
            tuning,
            runtime,
            isolation,
            cranky,
            verbose: var("LPG_TEST_VERBOSE").as_deref() == Some("1"),
        })
    }
}

/// A value a test excludes from its environment ([`RandomEnv::suppress`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Suppress {
    /// A storage base.
    Base(Base),
    /// A runtime flavour.
    Flavour(Flavour),
    /// An isolation level.
    Isolation(Isolation),
    /// The spill quota override: the engine's own quota is used.
    SpillQuota,
    /// The extreme memory caps, [`MIN_CAP`] and [`LARGE_CAP`].
    ExtremeCap,
    /// Every memory cap below this many bytes: a test whose workload needs
    /// at least that much (the `full` dataset tier, rmp #109 DECISION 1262)
    /// draws from the caps at or above it, or from the smallest power of
    /// two at or above it when none is.
    CapBelow(u64),
    /// The extreme `Tuning` values.
    ExtremeTuning,
    /// A storage wrapper ([`Wrapper`]).
    Wrapper(Wrapper),
    /// The [`AssertingOperator`](crate::query::exec::asserting) wrapper.
    AssertingOperator,
    /// The cranky memory accountant.
    Cranky,
}

/// The memory caps drawn usually.
pub(crate) const CAPS: [u64; 5] = [4 << 20, 8 << 20, 16 << 20, 32 << 20, 64 << 20];

/// The large memory cap drawn rarely: 1 GiB.
pub(crate) const LARGE_CAP: u64 = 1 << 30;

/// The smallest memory cap the engine accepts for a minimal workload:
/// 58 pages (464 KiB), the smallest multiple of the page size with which a
/// database is created, commits one node, closes, reopens and reads it
/// back under every environment. Measured on 2026-12-11 with
/// `commit_close_reopen` of the framework's self-tests: bisection over
/// the page multiples gave 57 or 58 pages; at 57 pages 162 of 1 500 runs
/// failed with 51N72 (memory cap reached), the ten failures listed all
/// under the extreme `Tuning` (1 ms collections, 10 ms checkpoints); at
/// 58 pages 0 of 4 500 runs failed (1 500 alone, then 3 000
/// in two processes run beside two others). The buffer pool's own sizing
/// accepts 3 pages ([`Engine::create`] checks it first), but creating a
/// database then fails. A test whose workload needs more opts out with
/// [`Suppress::ExtremeCap`].
pub(crate) const MIN_CAP: u64 = 58 * PAGE_BYTES;

/// The `Tuning` values drawn usually, the first being the default of each.
const COMMITS: [u64; 3] = [100_000, 1_000, 100];
const WAL_BYTES: [u64; 3] = [CHECKPOINT_WAL_BYTES, 4 << 20, 1 << 20];
const INTERVAL_MS: [u64; 2] = [15 * 60 * 1000, 1000];
const GC_MS: [u64; 2] = [30_000, 100];
/// The extreme `Tuning` values, each drawn rarely: a checkpoint at every
/// commit, at every page of WAL, every 10 ms; a collection every 1 ms.
const RARE_COMMITS: u64 = 1;
const RARE_WAL_BYTES: u64 = PAGE_BYTES;
const RARE_INTERVAL_MS: u64 = 10;
const RARE_GC_MS: u64 = 1;
/// The spill quota override drawn rarely: 0, which spills at every
/// chance (the minimum quota of the spill tests).
const RARE_SPILL_QUOTA: u64 = 0;
/// Workers of a `multi_thread` runtime: usually 2 or 4, rarely 1 or 8.
const WORKERS: [usize; 2] = [2, 4];
const RARE_WORKERS: [usize; 2] = [1, 8];
/// Algorithm `concurrency`: usually 1, 2 or 4 (the default), rarely 16.
const CONCURRENCY: [usize; 3] = [1, 2, 4];
const RARE_CONCURRENCY: usize = 16;
/// Writers of the concurrent harness: usually 2, 3 or 4, rarely 8.
const WRITERS: [usize; 3] = [2, 3, 4];
const RARE_WRITERS: usize = 8;
/// Readers of the concurrent harness: usually 1 or 2, rarely 4.
const READERS: [usize; 2] = [1, 2];
const RARE_READERS: usize = 4;
/// The largest number of concurrent ingestion sessions of the dataset
/// harness's parallel path (TS-30 Datasets): *K* is drawn uniformly in
/// `1..=MAX_INGEST_SESSIONS`.
pub(crate) const MAX_INGEST_SESSIONS: usize = 8;
/// The refusal rate of the cranky accountant when `RandomEnv` turns it on:
/// 1 in 100, the rate of Lucene's cranky codecs (`random.nextInt(100) ==
/// 0`, `codecs/cranky/CrankyPostingsFormat.java:43`).
pub(crate) const CRANKY_RATE: f64 = 0.01;

/// The environment of one test run (TS-30 Environment).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RandomEnv {
    /// The base of the storage stack.
    pub(crate) base: Base,
    /// The storage wrappers below the [`FaultStorage`] top, in stack order.
    pub(crate) wrappers: Vec<Wrapper>,
    /// Whether [`super::storage::VerboseStorage`] is in the stack
    /// (`LPG_TEST_VERBOSE=1`).
    pub(crate) verbose: bool,
    /// Whether each operator is wrapped in an `AssertingOperator`.
    pub(crate) asserting_ops: bool,
    /// The cranky accountant's refusal rate, `None` when it is off.
    pub(crate) cranky: Option<f64>,
    /// The memory cap.
    pub(crate) cap: u64,
    /// The checkpoint and garbage-collection triggers.
    pub(crate) tuning: EnvTuning,
    /// The spill quota override; `None` keeps the engine's quota.
    pub(crate) spill_quota: Option<u64>,
    /// The runtime of [`TestContext::runtime`] and of an async test.
    pub(crate) runtime: RuntimeChoice,
    /// The default isolation of the test's transactions.
    pub(crate) isolation: Isolation,
    /// The algorithm `concurrency`.
    pub(crate) concurrency: usize,
    /// The writer threads *W* of the concurrent harness (rmp #106).
    pub(crate) writers: usize,
    /// The reader threads *R* of the concurrent harness (rmp #106).
    pub(crate) readers: usize,
    /// *K*, the concurrent sessions of the dataset harness's parallel
    /// ingestion (TS-30 Datasets).
    pub(crate) ingest_sessions: usize,
    seed: u64,
    rare_percent: u32,
    overrides: Overrides,
    suppressed: Vec<Suppress>,
    frozen: bool,
}

/// One choice's generator: `seed` mixed with the choice's name.
fn choice_rng(seed: u64, name: &str) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(seed ^ fmix64(murmur3(name.as_bytes())))
}

fn rarely(rng: &mut ChaCha8Rng, percent: u32) -> bool {
    rng.random_range(0..100u32) >= 100 - percent
}

fn pick<T: Copy>(rng: &mut ChaCha8Rng, values: &[T]) -> T {
    values[rng.random_range(0..values.len())]
}

impl RandomEnv {
    /// The environment drawn from `seed` (the seed of `ctx.stream("env")`),
    /// with `rarely` true `rare_percent` times in 100, the pins
    /// `overrides`, and the runtime flavour `flavour` of an async test.
    #[must_use]
    pub(crate) fn draw(
        seed: u64,
        rare_percent: u32,
        overrides: &Overrides,
        flavour: Option<Flavour>,
    ) -> RandomEnv {
        let mut overrides = overrides.clone();
        if let Some(f) = flavour {
            let workers = overrides.runtime.and_then(|(_, n)| n);
            overrides.runtime = Some((f, workers));
        }
        let mut env = RandomEnv {
            base: Base::Fs,
            wrappers: Vec::new(),
            verbose: overrides.verbose,
            asserting_ops: true,
            cranky: None,
            cap: 0,
            tuning: EnvTuning {
                checkpoint_commits: 0,
                checkpoint_wal_bytes: 0,
                checkpoint_interval: Duration::ZERO,
                gc_interval: Duration::ZERO,
            },
            spill_quota: None,
            runtime: RuntimeChoice::CurrentThread,
            isolation: Isolation::Serializable,
            concurrency: 0,
            writers: 0,
            readers: 0,
            ingest_sessions: 1,
            seed,
            rare_percent,
            overrides,
            suppressed: Vec::new(),
            frozen: false,
        };
        env.redraw();
        env
    }

    fn is(&self, s: Suppress) -> bool {
        self.suppressed.contains(&s)
    }

    /// The largest [`Suppress::CapBelow`] bound; 0 without one.
    fn cap_floor(&self) -> u64 {
        self.suppressed
            .iter()
            .filter_map(|s| match s {
                Suppress::CapBelow(f) => Some(*f),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// Draws every choice from its own stream, honouring the pins and the
    /// suppressed values.
    fn redraw(&mut self) {
        let (seed, p) = (self.seed, self.rare_percent);
        let o = self.overrides.clone();

        let bases: Vec<Base> = [Base::Fs, Base::NoFlush]
            .into_iter()
            .filter(|&b| !self.is(Suppress::Base(b)))
            .collect();
        self.base = o.storage.as_ref().map_or_else(
            || pick(&mut choice_rng(seed, "storage"), &bases),
            |p| p.base,
        );
        self.wrappers = match o.storage.as_ref().and_then(|p| p.wrappers.clone()) {
            Some(pinned) => pinned,
            None => Wrapper::ALL
                .into_iter()
                .filter(|&w| {
                    let rare = rarely(&mut choice_rng(seed, w.name()), p);
                    !rare && !self.is(Suppress::Wrapper(w))
                })
                .collect(),
        };
        let rare = rarely(&mut choice_rng(seed, "asserting_ops"), p);
        self.asserting_ops = !rare && !self.is(Suppress::AssertingOperator);
        let rare = rarely(&mut choice_rng(seed, "cranky"), p);
        self.cranky = match o.cranky {
            Some(r) => (r > 0.0).then_some(r),
            None => (rare && !self.is(Suppress::Cranky)).then_some(CRANKY_RATE),
        };

        self.cap = o.cap.unwrap_or_else(|| {
            let mut r = choice_rng(seed, "cap");
            let (rare_min, rare_large) = (rarely(&mut r, p), rarely(&mut r, p));
            let floor = self.cap_floor();
            let usual: Vec<u64> = CAPS.into_iter().filter(|&c| c >= floor).collect();
            let caps = if usual.is_empty() {
                floor.next_power_of_two()
            } else {
                pick(&mut r, &usual)
            };
            if self.is(Suppress::ExtremeCap) {
                caps
            } else if rare_min && MIN_CAP >= floor {
                MIN_CAP
            } else if rare_large && LARGE_CAP >= floor {
                LARGE_CAP
            } else {
                caps
            }
        });

        self.tuning = o.tuning.unwrap_or_else(|| {
            let mut r = choice_rng(seed, "tuning");
            let extreme = !self.is(Suppress::ExtremeTuning);
            let mut one = |usual: &[u64], rare: u64| {
                let is_rare = rarely(&mut r, p);
                let v = pick(&mut r, usual);
                if extreme && is_rare { rare } else { v }
            };
            EnvTuning {
                checkpoint_commits: one(&COMMITS, RARE_COMMITS),
                checkpoint_wal_bytes: one(&WAL_BYTES, RARE_WAL_BYTES),
                checkpoint_interval: Duration::from_millis(one(&INTERVAL_MS, RARE_INTERVAL_MS)),
                gc_interval: Duration::from_millis(one(&GC_MS, RARE_GC_MS)),
            }
        });

        let mut r = choice_rng(seed, "spill_quota");
        let rare = rarely(&mut r, p);
        self.spill_quota = (rare && !self.is(Suppress::SpillQuota)).then_some(RARE_SPILL_QUOTA);

        let mut r = choice_rng(seed, "runtime");
        let flavours: Vec<Flavour> = [Flavour::CurrentThread, Flavour::MultiThread]
            .into_iter()
            .filter(|&f| !self.is(Suppress::Flavour(f)))
            .collect();
        let drawn_flavour = pick(&mut r, &flavours);
        let (rare_few, rare_many) = (rarely(&mut r, p), rarely(&mut r, p));
        let workers = if rare_few {
            RARE_WORKERS[0]
        } else if rare_many {
            RARE_WORKERS[1]
        } else {
            pick(&mut r, &WORKERS)
        };
        let (flavour, pinned_workers) = o.runtime.unwrap_or((drawn_flavour, None));
        self.runtime = match flavour {
            Flavour::CurrentThread => RuntimeChoice::CurrentThread,
            Flavour::MultiThread => RuntimeChoice::MultiThread(pinned_workers.unwrap_or(workers)),
        };

        let isolations: Vec<Isolation> = [Isolation::Serializable, Isolation::Snapshot]
            .into_iter()
            .filter(|&i| !self.is(Suppress::Isolation(i)))
            .collect();
        self.isolation = o
            .isolation
            .unwrap_or_else(|| pick(&mut choice_rng(seed, "isolation"), &isolations));

        let mut r = choice_rng(seed, "concurrency");
        let rare = rarely(&mut r, p);
        let c = pick(&mut r, &CONCURRENCY);
        self.concurrency = if rare { RARE_CONCURRENCY } else { c };

        let mut r = choice_rng(seed, "writers");
        let rare = rarely(&mut r, p);
        let w = pick(&mut r, &WRITERS);
        self.writers = if rare { RARE_WRITERS } else { w };
        let mut r = choice_rng(seed, "readers");
        let rare = rarely(&mut r, p);
        let n = pick(&mut r, &READERS);
        self.readers = if rare { RARE_READERS } else { n };
        self.ingest_sessions =
            choice_rng(seed, "ingest_sessions").random_range(1..=MAX_INGEST_SESSIONS);
    }

    /// Excludes `value` from this environment, as Lucene's
    /// `@SuppressCodecs`; the choice is drawn again without it. When an
    /// override pins the excluded value, the test is skipped
    /// (`SKIPPED suppressed <value>`), as Lucene skips a test whose pinned
    /// codec it suppresses.
    ///
    /// # Panics
    ///
    /// After a factory has used the environment, or if every value of a
    /// choice would be excluded.
    pub(crate) fn suppress(&mut self, value: Suppress) -> &mut RandomEnv {
        assert!(
            !self.frozen,
            "suppress must come before the first factory call"
        );
        let o = &self.overrides;
        let pinned = match value {
            Suppress::Base(b) => o.storage.as_ref().is_some_and(|p| p.base == b),
            Suppress::Wrapper(w) => o
                .storage
                .as_ref()
                .and_then(|p| p.wrappers.as_ref())
                .is_some_and(|ws| ws.contains(&w)),
            Suppress::AssertingOperator => false,
            Suppress::Cranky => o.cranky.is_some_and(|r| r > 0.0),
            Suppress::Flavour(f) => o.runtime.is_some_and(|(pf, _)| pf == f),
            Suppress::Isolation(i) => o.isolation == Some(i),
            Suppress::SpillQuota => false,
            Suppress::ExtremeCap => o.cap.is_some_and(|c| c == MIN_CAP || c == LARGE_CAP),
            Suppress::CapBelow(f) => o.cap.is_some_and(|c| c < f),
            Suppress::ExtremeTuning => false,
        };
        if pinned {
            super::lifecycle::skip(&format!("suppressed {value:?}"));
        }
        if !self.suppressed.contains(&value) {
            self.suppressed.push(value);
        }
        for (kind, all) in [
            (
                "storage base",
                [Suppress::Base(Base::Fs), Suppress::Base(Base::NoFlush)],
            ),
            (
                "runtime flavour",
                [
                    Suppress::Flavour(Flavour::CurrentThread),
                    Suppress::Flavour(Flavour::MultiThread),
                ],
            ),
            (
                "isolation",
                [
                    Suppress::Isolation(Isolation::Serializable),
                    Suppress::Isolation(Isolation::Snapshot),
                ],
            ),
        ] {
            assert!(
                !all.iter().all(|s| self.suppressed.contains(s)),
                "every {kind} is suppressed"
            );
        }
        self.redraw();
        self
    }

    /// The storage stack, top first, as `NOTE: env` prints it and
    /// `LPG_TEST_STORAGE` takes it.
    #[must_use]
    pub(crate) fn stack(&self) -> String {
        let mut s = "FaultStorage".to_owned();
        for w in &self.wrappers {
            s.push('>');
            s.push_str(w.name());
        }
        if self.verbose {
            s.push_str(">VerboseStorage");
        }
        s.push('>');
        s.push_str(self.base.name());
        s
    }
}

impl fmt::Display for RandomEnv {
    /// Every choice, as `NOTE: env` prints it; each value is in the syntax
    /// of its override.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "storage={} cap={} tuning={} spill_quota={} runtime={} isolation={:?} concurrency={} \
             ingest_sessions={} asserting_ops={} scan_checks=on cranky={} writers={} readers={}",
            self.stack(),
            self.cap,
            self.tuning,
            self.spill_quota
                .map_or_else(|| "engine".to_owned(), |q| q.to_string()),
            self.runtime,
            self.isolation,
            self.concurrency,
            self.ingest_sessions,
            if self.asserting_ops { "on" } else { "off" },
            self.cranky
                .map_or_else(|| "off".to_owned(), |r| r.to_string()),
            self.writers,
            self.readers
        )?;
        if !self.suppressed.is_empty() {
            write!(f, " suppressed={:?}", self.suppressed)?;
        }
        Ok(())
    }
}

/// The metrics sink of framework engines: it discards everything.
pub(crate) struct NullSink;

impl MetricsSink for NullSink {
    fn counter(&self, _: &'static str, _: u64) {}
    fn gauge(&self, _: &'static str, _: u64) {}
    fn histogram(&self, _: &'static str, _: u64) {}
}

impl TestContext {
    /// This run's environment, drawn on first use from
    /// `ctx.stream("env")`.
    pub(crate) fn env(&mut self) -> &mut RandomEnv {
        if self.env.is_none() {
            let seed = super::random::stream_seed(self.run_seed, "env");
            let env = RandomEnv::draw(
                seed,
                self.config.rare_percent(),
                &self.config.overrides,
                self.flavour,
            );
            self.env = Some(env);
        }
        self.env.as_mut().expect("drawn above")
    }

    /// A storage of the environment: its base and wrappers
    /// ([`super::storage::stack`]) topped by a [`FaultStorage`] without
    /// faults, whose random errors draw from `ctx.stream("fault-<n>")` for
    /// the run's *n*-th storage.
    pub(crate) fn new_storage(&mut self) -> Arc<FaultStorage> {
        let stack = self.wrapped_base();
        self.life.next_storage += 1;
        let rng = self.stream(&format!("fault-{}", self.life.next_storage));
        Arc::new(FaultStorage::with_rng(stack, rng))
    }

    /// The environment's base under its wrappers, without the
    /// [`FaultStorage`] top.
    fn wrapped_base(&mut self) -> Box<dyn Storage> {
        let env = self.env();
        env.frozen = true;
        let (base_kind, wrappers, verbose) = (env.base, env.wrappers.clone(), env.verbose);
        let base: Box<dyn Storage> = match base_kind {
            Base::Fs => Box::new(FsStorage),
            Base::NoFlush => Box::new(super::NoFlush),
        };
        super::storage::stack(
            base,
            &wrappers,
            verbose,
            &self.life.violations,
            &self.life.handles,
        )
    }

    /// Creates and opens a database of the environment, owner
    /// [`super::OWNER`], in a new location under
    /// [`TestContext::persistent_dir`] when `persistent`, else under
    /// [`TestContext::temp_dir`], on the environment's base and wrappers
    /// **without the [`FaultStorage`] top**: the storage of the dataset
    /// suites (rmp #109 DECISION 1211). `FaultStorage` keeps every unsynced
    /// write, every removed file and a log entry per call until the test
    /// ends, so its memory grows with the I/O of the run; Lucene's largest
    /// `@Monster` tests likewise use a plain directory under the mock file
    /// systems (Lucene @ `3d903e3`, `index/Test2BPoints.java:43`). The
    /// database cannot be crashed; its check on close reopens it and runs
    /// the integrity check ([`TestContext::check_on_close`]). Prints the
    /// stack as `NOTE: dataset storage`.
    ///
    /// # Panics
    ///
    /// If the create fails.
    pub(crate) async fn new_unfaulted_database_in(&mut self, persistent: bool) -> Database {
        let location = self.new_location(persistent);
        let storage: Arc<dyn Storage> = Arc::from(self.wrapped_base());
        self.life
            .plain_storages
            .insert(location.clone(), storage.clone());
        let env = self.env().clone();
        let stack = env.stack();
        let stack = stack.strip_prefix("FaultStorage>").unwrap_or(&stack);
        eprintln!("NOTE: dataset storage {stack} at {}", location.display());
        let (loc, tuning, cap) = (location.clone(), env.tuning.tuning(), env.cap);
        let e = crate::api::blocking(move || {
            Engine::create_tuned(&loc, storage, cap, super::OWNER, Arc::new(NullSink), tuning)
        })
        .await
        .expect("the blocking pool runs the create")
        .unwrap_or_else(|e| panic!("create a database with env {env}: {e}"));
        self.register_database(e)
    }

    /// A new database location under [`TestContext::temp_dir`], or under
    /// [`TestContext::persistent_dir`] when `persistent`.
    fn new_location(&mut self, persistent: bool) -> PathBuf {
        self.life.next_db += 1;
        let n = self.life.next_db;
        let parent = if persistent {
            self.persistent_dir()
        } else {
            self.temp_dir()
        };
        let dir = parent.join(format!("db-{n}"));
        std::fs::create_dir(&dir).unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
        dir
    }

    /// The storage registered for `location`, or a new one.
    fn storage_for(&mut self, location: &Path) -> Arc<FaultStorage> {
        if let Some(s) = self.life.storages.get(location) {
            return s.clone();
        }
        let s = self.new_storage();
        self.life.storages.insert(location.to_path_buf(), s.clone());
        s
    }

    /// Registers `engine` for the end-of-test checks and applies the spill
    /// quota override.
    fn register(&mut self, engine: &Engine) {
        let core = engine.core_arc();
        let (asserting_ops, cranky) = (self.env().asserting_ops, self.env().cranky);
        core.asserting_ops
            .store(asserting_ops, crate::sync::atomic::Ordering::Relaxed);
        // Armed once the engine is open: a refusal during the create or
        // the open would fail the factory, not a statement of the test.
        let cranky = cranky.map(|rate| (rate, self.stream("cranky")));
        core.accountant.set_cranky(cranky);
        if let Some(q) = self.env().spill_quota {
            *core
                .spill_quota_override
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(q);
        }
        self.life.engines.push(super::lifecycle::EngineEntry {
            location: core.location.clone(),
            core: Arc::downgrade(&core),
            accountant: core.accountant.clone(),
        });
    }

    /// Creates and opens an engine of the environment in a new location
    /// under [`TestContext::temp_dir`], owner [`super::OWNER`].
    ///
    /// # Panics
    ///
    /// If the create fails.
    pub(crate) fn new_engine(&mut self) -> Engine {
        let location = self.new_location(false);
        let storage = self.storage_for(&location);
        let env = self.env().clone();
        let e = Engine::create_tuned(
            &location,
            storage,
            env.cap,
            super::OWNER,
            Arc::new(NullSink),
            env.tuning.tuning(),
        )
        .unwrap_or_else(|e| panic!("create an engine with env {env}: {e}"));
        self.register(&e);
        e
    }

    /// Opens the engine at `location` with the environment, through the
    /// storage of its earlier opens.
    ///
    /// # Panics
    ///
    /// If the open fails.
    pub(crate) fn open_engine(&mut self, location: &Path) -> Engine {
        let storage = self.storage_for(location);
        let env = self.env().clone();
        let e = Engine::open_tuned(
            location,
            storage,
            env.cap,
            Arc::new(NullSink),
            env.tuning.tuning(),
        )
        .unwrap_or_else(|e| {
            panic!(
                "open the engine at {} with env {env}: {e}",
                location.display()
            )
        });
        self.register(&e);
        e
    }

    fn register_database(&mut self, engine: Engine) -> Database {
        self.register_database_with(engine, None)
    }

    /// Registers `engine` and wraps it with `options`, by default an
    /// [`super::algo::AllowAll`] authoriser.
    fn register_database_with(&mut self, engine: Engine, options: Option<Options>) -> Database {
        self.register(&engine);
        let location = engine.core().location.clone();
        let options = options.unwrap_or_else(|| Options::new(Arc::new(super::algo::AllowAll)));
        let db = Database::wrap(engine, options);
        let weak = Arc::downgrade(&db.inner);
        self.life.databases.push((
            location,
            Box::new(move || weak.upgrade().is_some_and(|i| i.engine_handle().is_ok())),
        ));
        db
    }

    /// Creates and opens a database of the environment in a new location
    /// under [`TestContext::temp_dir`], owner [`super::OWNER`].
    ///
    /// # Panics
    ///
    /// If the create fails.
    pub(crate) async fn new_database(&mut self) -> Database {
        self.new_database_in(false).await
    }

    /// [`TestContext::new_database`] in a new location under
    /// [`TestContext::persistent_dir`] when `persistent` (a test that needs
    /// a real `fsync`, or the `full` and `monster` dataset tiers, TS-30
    /// Datasets); without a lab variable the test prints
    /// `SKIPPED persistent-storage` and ends.
    ///
    /// # Panics
    ///
    /// If the create fails.
    pub(crate) async fn new_database_in(&mut self, persistent: bool) -> Database {
        self.create_database(persistent, None).await
    }

    /// [`TestContext::new_database`] with the application's `options`:
    /// its authoriser instead of [`super::algo::AllowAll`], and its metrics
    /// sink, if any, instead of [`NullSink`] (rmp #112, the `auth` and
    /// `obs` tests of the coverage matrix).
    ///
    /// # Panics
    ///
    /// If the create fails.
    pub(crate) async fn new_database_with(&mut self, options: Options) -> Database {
        self.create_database(false, Some(options)).await
    }

    async fn create_database(&mut self, persistent: bool, options: Option<Options>) -> Database {
        let location = self.new_location(persistent);
        let storage = self.storage_for(&location);
        let env = self.env().clone();
        let (loc, tuning, cap) = (location.clone(), env.tuning.tuning(), env.cap);
        let sink: Arc<dyn MetricsSink> = options
            .as_ref()
            .and_then(|o| o.metrics.clone())
            .unwrap_or_else(|| Arc::new(NullSink));
        let e = crate::api::blocking(move || {
            Engine::create_tuned(&loc, storage, cap, super::OWNER, sink, tuning)
        })
        .await
        .expect("the blocking pool runs the create")
        .unwrap_or_else(|e| panic!("create a database with env {env}: {e}"));
        self.register_database_with(e, options)
    }

    /// Opens the database at `location` with the environment, through the
    /// storage of its earlier opens.
    ///
    /// # Panics
    ///
    /// If the open fails.
    pub(crate) async fn open_database(&mut self, location: &Path) -> Database {
        let storage = self.storage_for(location);
        let env = self.env().clone();
        let (loc, tuning, cap) = (location.to_path_buf(), env.tuning.tuning(), env.cap);
        let e = crate::api::blocking(move || {
            Engine::open_tuned(&loc, storage, cap, Arc::new(NullSink), tuning)
        })
        .await
        .expect("the blocking pool runs the open")
        .unwrap_or_else(|e| {
            panic!(
                "open the database at {} with env {env}: {e}",
                location.display()
            )
        });
        self.register_database(e)
    }

    /// Restores the backup at `artefact` into a new location under
    /// [`TestContext::temp_dir`] and opens it, through a storage of the
    /// environment, as a framework engine (rmp #106).
    ///
    /// # Panics
    ///
    /// If the restore fails.
    pub(crate) fn restore_engine(&mut self, artefact: &Path) -> Engine {
        let location = self.new_location(false);
        let storage = self.storage_for(&location);
        let env = self.env().clone();
        let e =
            crate::ops::restore::restore(artefact, &location, storage, env.cap, Arc::new(NullSink))
                .unwrap_or_else(|e| {
                    panic!(
                        "restore {} into {} with env {env}: {e}",
                        artefact.display(),
                        location.display()
                    )
                });
        self.register(&e);
        e
    }

    /// Restores the backup at `artefact` into a new location under
    /// [`TestContext::temp_dir`] and opens it, through a storage of the
    /// environment, as a framework database (rmp #105).
    ///
    /// # Panics
    ///
    /// If the restore fails.
    pub(crate) async fn restore_database(&mut self, artefact: &Path) -> Database {
        let location = self.new_location(false);
        let storage = self.storage_for(&location);
        let env = self.env().clone();
        let (a, loc, cap) = (artefact.to_path_buf(), location.clone(), env.cap);
        let e = crate::api::blocking(move || {
            crate::ops::restore::restore(&a, &loc, storage, cap, Arc::new(NullSink))
        })
        .await
        .expect("the blocking pool runs the restore")
        .unwrap_or_else(|e| {
            panic!(
                "restore {} into {} with env {env}: {e}",
                artefact.display(),
                location.display()
            )
        });
        self.register_database(e)
    }

    /// A tokio runtime of the environment's flavour and worker count.
    pub(crate) fn runtime(&mut self) -> tokio::runtime::Runtime {
        self.env().runtime.build()
    }
}
