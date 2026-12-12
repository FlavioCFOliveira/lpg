//! The seed chain and the draws of [`TestContext`] (TS-30 Test framework,
//! rmp #98).
//!
//! One seed drives every random choice of a test. The chain follows Carrot
//! Search randomizedtesting (`RandomizedRunner.java:352-374, 1449,
//! 1698-1747`, `SeedUtils.java:32-70`, `MixWithSuiteName.java:22-30` @
//! `73e83d1`, Apache-2.0): a root seed, a test seed mixed with a hash of the
//! test's name, and a seed per iteration. Every seed feeds
//! `ChaCha8Rng::seed_from_u64`, whose output rand_core treats as stable
//! across versions; rand's standard generator is not.
//!
//! [`murmur3`] is the first 64-bit word of MurmurHash3 `x64_128` (Austin
//! Appleby, SMHasher `src/MurmurHash3.cpp`, placed in the public domain by
//! its author), and [`fmix64`] its 64-bit finaliser, the function of
//! randomizedtesting's `MurmurHash3.hash(long)`. Both are fixed functions:
//! a seed printed by one build reproduces on another. `DefaultHasher` is
//! never used, since its algorithm may change.

use std::marker::PhantomData;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use rand::distr::uniform::{SampleRange, SampleUniform};
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;
use rand::{RngExt, SeedableRng};

use super::env::{Flavour, Overrides, RandomEnv};
use super::lifecycle::Life;

/// MurmurHash3's 64-bit finaliser (`fmix64`). `fmix64(0)` is 0.
#[must_use]
pub(crate) const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^= k >> 33;
    k
}

/// The first 64-bit word of MurmurHash3 `x64_128` of `bytes` with seed 0,
/// as SMHasher's `MurmurHash3_x64_128` computes it on a little-endian
/// machine (blocks read as little-endian words).
#[must_use]
pub(crate) fn murmur3(bytes: &[u8]) -> u64 {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let (mut h1, mut h2) = (0u64, 0u64);
    let (blocks, tail) = bytes.as_chunks::<16>();
    for block in blocks {
        let mut k1 = u64::from_le_bytes(block[..8].try_into().expect("8 bytes"));
        let mut k2 = u64::from_le_bytes(block[8..].try_into().expect("8 bytes"));
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1
            .rotate_left(27)
            .wrapping_add(h2)
            .wrapping_mul(5)
            .wrapping_add(0x52dc_e729);
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2
            .rotate_left(31)
            .wrapping_add(h1)
            .wrapping_mul(5)
            .wrapping_add(0x3849_5ab5);
    }
    let (mut k1, mut k2) = (0u64, 0u64);
    for (i, &b) in tail.iter().enumerate() {
        if i < 8 {
            k1 |= u64::from(b) << (8 * i);
        } else {
            k2 |= u64::from(b) << (8 * (i - 8));
        }
    }
    if tail.len() > 8 {
        h2 ^= k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    let len = bytes.len() as u64;
    h1 ^= len;
    h2 ^= len;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1.wrapping_add(h2)
}

/// The test seed of the test named `path` under `root`.
#[must_use]
pub(crate) fn test_seed(root: u64, path: &str) -> u64 {
    root ^ fmix64(murmur3(path.as_bytes()))
}

/// The seed of iteration `i` of a test with seed `test`. Iteration 0 runs
/// on the test seed.
#[must_use]
pub(crate) fn iteration_seed(test: u64, i: u64) -> u64 {
    test ^ fmix64(i)
}

/// The seed of the stream `label` of a run with seed `run`.
#[must_use]
pub(crate) fn stream_seed(run: u64, label: &str) -> u64 {
    run ^ fmix64(murmur3(label.as_bytes()))
}

/// A seed in upper-case hexadecimal without leading zeros
/// (`SeedUtils.formatSeed`).
#[must_use]
pub(crate) fn format_seed(seed: u64) -> String {
    format!("{seed:X}")
}

/// Parses `LPG_TEST_SEED`: `ROOT` or `ROOT:TEST`, each one to sixteen
/// hexadecimal digits in either case.
///
/// # Errors
///
/// A message naming the text, for any other text.
pub(crate) fn parse_seed(text: &str) -> Result<(u64, Option<u64>), String> {
    let bad = || format!("LPG_TEST_SEED is not ROOT or ROOT:TEST in hexadecimal: {text:?}");
    let one = |part: &str| {
        if part.is_empty() || part.len() > 16 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        u64::from_str_radix(part, 16).map_err(|_| bad())
    };
    match text.split_once(':') {
        None => Ok((one(text)?, None)),
        Some((root, test)) => Ok((one(root)?, Some(one(test)?))),
    }
}

/// Whether a dataset group runs (`LPG_TEST_DATASETS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Datasets {
    /// Unset or `0`.
    Off,
    /// `1`: the `quick` tier.
    Quick,
    /// `full`: the `quick` and `full` tiers.
    Full,
}

/// The variables of a run, read once per test (TS-30 Variables).
#[derive(Debug, Clone)]
pub(crate) struct Config {
    /// The root seed.
    pub(crate) root: u64,
    /// `TEST` of `LPG_TEST_SEED=ROOT:TEST`: replaces the derived test seed.
    pub(crate) test_override: Option<u64>,
    /// `LPG_TEST_ITERS`.
    pub(crate) iters: u32,
    /// `LPG_TEST_MULTIPLIER`.
    pub(crate) multiplier: u32,
    /// `LPG_TEST_NIGHTLY`.
    pub(crate) nightly: bool,
    /// `LPG_TEST_MONSTER`.
    pub(crate) monster: bool,
    /// `LPG_TEST_AWAITSFIX`.
    pub(crate) awaitsfix: bool,
    /// `LPG_TEST_DATASETS`.
    pub(crate) datasets: Datasets,
    /// `LPG_TEST_LEAVE_TEMP`.
    pub(crate) leave_temp: bool,
    /// `LPG_TEST_DOUBLECHECK`.
    pub(crate) doublecheck: bool,
    /// The environment pins (`LPG_TEST_STORAGE` and the others).
    pub(crate) overrides: Overrides,
    /// The persistent directories `LPG_LAB_EXT4` and `LPG_LAB_XFS`, those
    /// set, in that order, each with its variable.
    pub(crate) labs: Vec<(&'static str, PathBuf)>,
    /// Whether the process runs one test at a time: under nextest, or
    /// libtest with one test thread. The thread check needs it.
    pub(crate) one_test: bool,
    /// Whether nextest runs the test (`NEXTEST` set): the descriptor check.
    pub(crate) nextest: bool,
    /// The `LPG_TEST_*` variables of the reproduce command, by name.
    pub(crate) shown: Vec<(String, String)>,
}

/// The switches and values shown in the reproduce command when set to
/// other than their default; `LPG_TEST_SEED` is shown on its own and
/// `LPG_TEST_ITERS` is left out, as Lucene leaves out `tests.iters`.
const SHOWN: &[&str] = &[
    "LPG_TEST_MULTIPLIER",
    "LPG_TEST_NIGHTLY",
    "LPG_TEST_MONSTER",
    "LPG_TEST_AWAITSFIX",
    "LPG_TEST_DATASETS",
    "LPG_TEST_VERBOSE",
    "LPG_TEST_LEAVE_TEMP",
    "LPG_TEST_DOUBLECHECK",
    "LPG_TEST_STORAGE",
    "LPG_TEST_CAP",
    "LPG_TEST_TUNING",
    "LPG_TEST_RUNTIME",
    "LPG_TEST_ISOLATION",
    "LPG_TEST_CRANKY",
];

/// The root seed of this process when `LPG_TEST_SEED` is unset: drawn
/// once from the operating system ([`rand::rngs::SysRng`]), as
/// randomizedtesting draws one per run.
fn os_root() -> u64 {
    static ROOT: OnceLock<u64> = OnceLock::new();
    *ROOT.get_or_init(|| {
        rand::TryRng::try_next_u64(&mut rand::rngs::SysRng)
            .expect("the operating system gives a random root seed")
    })
}

impl Config {
    /// The configuration of a run with root `root`, every variable at its
    /// default and no pin: for the framework's own tests.
    #[must_use]
    pub(crate) fn fixed(root: u64) -> Config {
        Config {
            root,
            test_override: None,
            iters: 1,
            multiplier: 1,
            nightly: false,
            monster: false,
            awaitsfix: false,
            datasets: Datasets::Off,
            leave_temp: false,
            doublecheck: false,
            overrides: Overrides::default(),
            labs: Vec::new(),
            one_test: false,
            nextest: false,
            shown: Vec::new(),
        }
    }

    /// The configuration from the process's variables.
    ///
    /// # Errors
    ///
    /// A message naming the variable whose value is invalid.
    pub(crate) fn from_env() -> Result<Config, String> {
        Config::from_vars(|name| std::env::var(name).ok())
    }

    /// The configuration from `var`, which returns a variable's value.
    ///
    /// # Errors
    ///
    /// As [`Config::from_env`].
    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let switch = |name: &str| var(name).as_deref() == Some("1");
        let positive = |name: &str, default: u32| match var(name) {
            None => Ok(default),
            Some(v) => match v.parse::<u32>() {
                Ok(n) if n >= 1 => Ok(n),
                _ => Err(format!("{name} is not a positive integer: {v:?}")),
            },
        };
        let (root, test_override) = match var("LPG_TEST_SEED") {
            Some(text) => parse_seed(&text)?,
            None => (os_root(), None),
        };
        let nightly = switch("LPG_TEST_NIGHTLY");
        let default_multiplier = if nightly { 2 } else { 1 };
        let multiplier = positive("LPG_TEST_MULTIPLIER", default_multiplier)?;
        let datasets = match var("LPG_TEST_DATASETS").as_deref() {
            None | Some("" | "0") => Datasets::Off,
            Some("1") => Datasets::Quick,
            Some("full") => Datasets::Full,
            Some(v) => return Err(format!("LPG_TEST_DATASETS is not 1 or full: {v:?}")),
        };
        let mut shown = Vec::new();
        for &name in SHOWN {
            let Some(value) = var(name) else { continue };
            let default = match name {
                "LPG_TEST_MULTIPLIER" => value == default_multiplier.to_string(),
                "LPG_TEST_DATASETS" => datasets == Datasets::Off,
                "LPG_TEST_NIGHTLY"
                | "LPG_TEST_MONSTER"
                | "LPG_TEST_AWAITSFIX"
                | "LPG_TEST_VERBOSE"
                | "LPG_TEST_LEAVE_TEMP"
                | "LPG_TEST_DOUBLECHECK" => value != "1",
                _ => value.is_empty(),
            };
            if !default {
                shown.push((name.to_owned(), value));
            }
        }
        let args_one_thread = std::env::args()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|w| w[0] == "--test-threads" && w[1] == "1")
            || std::env::args().any(|a| a == "--test-threads=1");
        let nextest = var("NEXTEST").is_some();
        Ok(Config {
            root,
            test_override,
            iters: positive("LPG_TEST_ITERS", 1)?,
            multiplier,
            nightly,
            monster: switch("LPG_TEST_MONSTER"),
            awaitsfix: switch("LPG_TEST_AWAITSFIX"),
            datasets,
            leave_temp: switch("LPG_TEST_LEAVE_TEMP"),
            doublecheck: switch("LPG_TEST_DOUBLECHECK"),
            overrides: Overrides::from_vars(&var)?,
            labs: ["LPG_LAB_EXT4", "LPG_LAB_XFS"]
                .into_iter()
                .filter_map(|n| {
                    var(n)
                        .filter(|v| !v.is_empty())
                        .map(|v| (n, PathBuf::from(v)))
                })
                .collect(),
            one_test: nextest
                || args_one_thread
                || var("RUST_TEST_THREADS").as_deref() == Some("1"),
            nextest,
            shown,
        })
    }

    /// The percentage of `rarely()`: 1, or 5 when nightly.
    #[must_use]
    pub(crate) fn rare_percent(&self) -> u32 {
        if self.nightly { 5 } else { 1 }
    }
}

/// What the draws of a test hash: a tag per kind of draw.
#[derive(Clone, Copy)]
enum Tag {
    NextIn = 1,
    Pick = 2,
    Shuffle = 3,
    Rarely = 4,
    AtLeast = 5,
    Stream = 6,
}

/// The randomness and the resources of one run of one test (TS-30
/// `TestContext`). Each test receives `&mut TestContext`. It is `!Send`,
/// so it cannot be shared across threads: a thread gets its own stream
/// ([`TestContext::stream`], [`TestContext::spawn`]).
pub(crate) struct TestContext {
    /// The libtest test name: the module path without the crate name, then
    /// the function name.
    pub(crate) path: String,
    pub(crate) config: Rc<Config>,
    /// The root seed.
    pub(crate) root: u64,
    /// The seed of the current iteration: the seed printed as `TEST`.
    pub(crate) run_seed: u64,
    rng: ChaCha8Rng,
    digest: u64,
    pinned: bool,
    streams: u64,
    /// The environment, drawn on first use ([`TestContext::env`]).
    pub(crate) env: Option<RandomEnv>,
    /// The tokio flavour an async test pins.
    pub(crate) flavour: Option<Flavour>,
    pub(crate) life: Life,
    _not_send: PhantomData<Rc<()>>,
}

impl TestContext {
    /// The context of the run with seed `run_seed` of the test `path`.
    /// The lifecycle snapshots (threads, descriptors) are taken here.
    #[must_use]
    pub(crate) fn new(
        config: Rc<Config>,
        path: &str,
        run_seed: u64,
        flavour: Option<Flavour>,
    ) -> TestContext {
        let life = Life::start(&config);
        TestContext {
            path: path.to_owned(),
            root: config.root,
            config,
            run_seed,
            rng: ChaCha8Rng::seed_from_u64(run_seed),
            digest: 0,
            pinned: false,
            streams: 0,
            env: None,
            flavour,
            life,
            _not_send: PhantomData,
        }
    }

    /// `ROOT:TEST`, the value of `LPG_TEST_SEED` that reproduces this run.
    #[must_use]
    pub(crate) fn seed_text(&self) -> String {
        format!("{}:{}", format_seed(self.root), format_seed(self.run_seed))
    }

    /// The generator of this run, seeded with its seed.
    pub(crate) fn rng(&mut self) -> &mut ChaCha8Rng {
        &mut self.rng
    }

    /// An independent generator for a thread or a component, seeded from
    /// this run's seed and `label`; the same label gives the same stream.
    pub(crate) fn stream(&mut self, label: &str) -> ChaCha8Rng {
        self.streams += 1;
        self.record(Tag::Stream, murmur3(label.as_bytes()));
        ChaCha8Rng::seed_from_u64(stream_seed(self.run_seed, label))
    }

    /// A value uniform in `range`.
    ///
    /// # Panics
    ///
    /// If `range` is empty.
    pub(crate) fn next_in<T: SampleUniform, R: SampleRange<T>>(&mut self, range: R) -> T {
        let v = self.rng.random_range(range);
        self.record(Tag::NextIn, 0);
        v
    }

    /// Uniform in [*n*·*m*, *n*·*m* + ⌊*n*·*m*/2⌋], *m* =
    /// `LPG_TEST_MULTIPLIER` (Lucene `atLeast`).
    ///
    /// # Panics
    ///
    /// If *n*·*m* overflows.
    pub(crate) fn at_least(&mut self, n: usize) -> usize {
        let min = n
            .checked_mul(self.config.multiplier as usize)
            .expect("at_least overflows");
        let v = self.rng.random_range(min..=min + min / 2);
        self.record(Tag::AtLeast, v as u64);
        v
    }

    /// True with probability 1 %, 5 % when nightly (Lucene `rarely`,
    /// without its multiplier term).
    pub(crate) fn rarely(&mut self) -> bool {
        let p = self.config.rare_percent();
        let v = self.rng.random_range(0..100u32) >= 100 - p;
        self.record(Tag::Rarely, u64::from(v));
        v
    }

    /// The negation of [`TestContext::rarely`].
    pub(crate) fn usually(&mut self) -> bool {
        !self.rarely()
    }

    /// A uniform element of `slice`.
    ///
    /// # Panics
    ///
    /// If `slice` is empty.
    pub(crate) fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        assert!(!slice.is_empty(), "pick from an empty slice");
        let i = self.rng.random_range(0..slice.len());
        self.record(Tag::Pick, i as u64);
        &slice[i]
    }

    /// Shuffles `slice` uniformly.
    pub(crate) fn shuffle<T>(&mut self, slice: &mut [T]) {
        slice.shuffle(&mut self.rng);
        self.record(Tag::Shuffle, slice.len() as u64);
    }

    /// Pins the seed of this run to `seed`, as randomizedtesting's `@Seed`
    /// does: every iteration then runs on `seed`, which the reproduce line
    /// prints.
    ///
    /// # Panics
    ///
    /// If called after a draw, a stream or the environment.
    pub(crate) fn fixed_seed(&mut self, seed: u64) {
        assert!(
            !self.pinned
                && self.rng.get_word_pos() == 0
                && self.digest == 0
                && self.streams == 0
                && self.env.is_none(),
            "fixed_seed must come before any draw"
        );
        self.pinned = true;
        self.run_seed = seed;
        self.rng = ChaCha8Rng::seed_from_u64(seed);
    }

    /// The number of 32-bit words drawn from [`TestContext::rng`] so far,
    /// through the helpers or directly.
    #[must_use]
    pub(crate) fn draws(&self) -> u128 {
        self.rng.get_word_pos()
    }

    /// The draw digest: a hash of every helper draw with the generator's
    /// position after it, of the stream labels, and of the final position.
    /// Two runs on one seed that draw alike have equal digests.
    #[must_use]
    pub(crate) fn digest(&self) -> u64 {
        let pos = self.rng.get_word_pos();
        fmix64(self.digest ^ (pos as u64) ^ ((pos >> 64) as u64).rotate_left(32))
    }

    fn record(&mut self, tag: Tag, value: u64) {
        let pos = self.rng.get_word_pos() as u64;
        self.digest =
            fmix64(self.digest.rotate_left(17) ^ (tag as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ fmix64(value ^ pos.rotate_left(32));
    }
}
