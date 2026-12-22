//! Buffer pool micro-benchmarks (rmp #122). Port of lpg's laboratory
//! workload `src/lab/pool.rs` (task #13, removed by rmp #122): one
//! database of `pages` tagged pages (default 131 072, 1 GiB), each
//! holding its own page number, read through a pool of `share` % of the
//! data. One operation is one fetch: pin, shared latch, a read of the
//! page's first body word, unpin. Every fetch checks that word against
//! the page number.
//!
//! | Benchmark | Operation | Laboratory workload |
//! |---|---|---|
//! | `pool.hit` | fetch in a resident hot set (a quarter of the pool), uniform | `pool`, "hit"; checked: no page fault in the batch |
//! | `pool.miss` | fetch the next page of a cycle over the data (`order:seq`) or of a seeded permutation (`order:random`); `os:warm` (as left), `cached` (whole file read into the OS cache first) or `cold` (evicted first); checked: one page fault per fetch, so a full-size pool fails once every page was read | `pool`, "miss"; `pool_double_cache` (`order:random`, `os:cached` or `cold`) |
//! | `pool.evict` | `pool.miss` with a pool of 10 % by default, so every miss evicts; checked: evictions occur | `pool_fixed` `miss` |
//! | `pool.random` | fetch of a page drawn uniformly or Zipf 0.8 (`dist`) | `pool`, "uniform random", "Zipf 0.8 random" |
//! | `pool.cleaner` | one round of the cleaner after the free list was drained (the cleaner thread off) | (new: TS-08 Cleaner) |
//! | `pool.floor` | `pool.random` on a pool outside an engine with floor `permille`, while another user of the cap holds all it can (`competing:true`) | `pool_floor` |
//! | `pool.threads` | `threads` threads, each `batch` uniform fetches | `pool_threads` |

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use lpg::bench::engine::Engine;
use lpg::bench::pool::{DEFAULT_FLOOR, FloorPool, Held, PAGE, PoolRef, cap_for, fill_tagged};
use lpg::bench::tuning::Tuning;
use lpg::obs::names::cache;
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, evict, expect_eq, wrong};
use crate::feeds::synthetic::Sampler;
use crate::task::TaskError;

const ZIPF_ALPHA: f64 = 0.8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Hit,
    Miss,
    Evict,
    Random,
    Cleaner,
    Floor,
    Threads,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Os {
    Warm,
    Cached,
    Cold,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "pool.hit" => Kind::Hit,
        "pool.miss" => Kind::Miss,
        "pool.evict" => Kind::Evict,
        "pool.random" => Kind::Random,
        "pool.cleaner" => Kind::Cleaner,
        "pool.floor" => Kind::Floor,
        "pool.threads" => Kind::Threads,
        _ => return None,
    };
    Some(PoolBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

enum Owner {
    Engine(Engine),
    /// The pool and the competing user's reservations, held for as long
    /// as the pool runs.
    Floor {
        pool: Box<FloorPool>,
        _held: Vec<Held>,
    },
}

/// The pool of `owner`; a free function, so that the other fields of the
/// benchmark stay free to change while the pool is borrowed.
/// The pages the engine's create allocates before `fill_tagged` writes
/// its tagged pages (found by `prepare`).
static TAG_BASE: AtomicU64 = AtomicU64::new(0);

fn pool_of(owner: Option<&Owner>) -> Result<PoolRef<'_>, TaskError> {
    match owner {
        Some(Owner::Engine(e)) => Ok(e.pool()),
        Some(Owner::Floor { pool, .. }) => Ok(pool.pool()),
        None => Err(TaskError::Fatal("not prepared".into())),
    }
}

struct PoolBench {
    kind: Kind,
    pages: u64,
    share: u64,
    os: Os,
    random_order: bool,
    zipf: bool,
    permille: u64,
    competing: bool,
    threads: u64,
    owner: Option<Owner>,
    /// The fetch order of `pool.miss` and `pool.evict`, cycled.
    order: Vec<u64>,
    at: usize,
    hot: u64,
    rng: ChaCha8Rng,
    sampler: Option<Sampler>,
    faults_before: u64,
    free_after: usize,
}

impl PoolBench {
    fn new(kind: Kind, p: &mut Params) -> Result<PoolBench, String> {
        let pages = p.get("pages", 131_072u64)?;
        let default_share = if kind == Kind::Evict || kind == Kind::Cleaner || kind == Kind::Floor {
            10
        } else {
            100
        };
        let share = p.get("share", default_share)?;
        let (mut os, mut random_order, mut zipf) = (Os::Warm, false, false);
        let (mut permille, mut competing, mut threads) = (DEFAULT_FLOOR, false, 1);
        match kind {
            Kind::Miss | Kind::Evict => {
                os = match p.choice("os", &["warm", "cached", "cold"], "warm")? {
                    "cached" => Os::Cached,
                    "cold" => Os::Cold,
                    _ => Os::Warm,
                };
                random_order = p.choice("order", &["seq", "random"], "seq")? == "random";
            }
            Kind::Random | Kind::Floor => {
                zipf = p.choice("dist", &["uniform", "zipf"], "uniform")? == "zipf";
                if kind == Kind::Floor {
                    permille = p.get("permille", DEFAULT_FLOOR)?;
                    competing = p.get("competing", true)?;
                }
            }
            Kind::Threads => threads = p.get("threads", 4u64)?,
            Kind::Hit | Kind::Cleaner => {}
        }
        if pages < 16 || share == 0 || share > 100 || threads == 0 {
            return Err("needs pages >= 16, share in 1..=100, threads >= 1".to_owned());
        }
        if kind == Kind::Evict && share == 100 {
            return Err(
                "pool.evict needs share below 100: a full-size pool never evicts".to_owned(),
            );
        }
        Ok(PoolBench {
            kind,
            pages,
            share,
            os,
            random_order,
            zipf,
            permille,
            competing,
            threads,
            owner: None,
            order: Vec::new(),
            at: 0,
            hot: 0,
            rng: ChaCha8Rng::seed_from_u64(1),
            sampler: None,
            faults_before: 0,
            free_after: 0,
        })
    }

    fn pool(&self) -> Result<PoolRef<'_>, TaskError> {
        pool_of(self.owner.as_ref())
    }

    fn pool_pages(&self) -> u64 {
        (self.pages * self.share).div_ceil(100)
    }

    fn faults(&self, cx: &Cx<'_>) -> Result<u64, TaskError> {
        self.pool()?.publish_metrics();
        Ok(cx.env.tally.sum(cache::PAGE_FAULTS))
    }

    /// One fetch, checked against the page's tag.
    /// One fetch of logical page `p` (1 ‥ pages − 1): physical page
    /// `p + TAG_BASE`; 1 when it holds its tag.
    fn touch(pool: PoolRef<'_>, p: u64) -> Result<u64, TaskError> {
        let phys = p + TAG_BASE.load(Ordering::Relaxed);
        let tag = pool.touch(phys).or_fail("fetch")?;
        Ok(u64::from(black_box(tag) == phys))
    }

    fn data_file(cx: &Cx<'_>) -> std::path::PathBuf {
        cx.env.dir.join("db").join("data-1")
    }
}

impl Bench for PoolBench {
    fn publish_metrics(&self) {
        if let Ok(p) = self.pool() {
            p.publish_metrics();
        }
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let dir = cx.env.dir.join("db");
        std::fs::create_dir_all(&dir).or_fail("create db directory")?;
        let e = Engine::create(
            &dir,
            cx.env.storage.clone(),
            16 << 20,
            cx.env.sink.clone(),
            Tuning::default(),
        )
        .or_fail("create")?;
        fill_tagged(&e, self.pages).or_fail("write the tagged pages")?;
        // `fill_tagged` allocates its pages after those the engine's create
        // took (its metadata), so the tagged pages start after them: found
        // here, the checks address the tagged pages (rmp #122 FINDING; every
        // check was off by those pages before).
        let mut base = None;
        for p in 1..=4096u64 {
            if e.pool().touch(p).or_fail("fetch")? == p {
                base = Some(p - 1);
                break;
            }
        }
        let base = base.ok_or_else(|| {
            TaskError::Fatal("no tagged page among the first 4096 pages".to_owned())
        })?;
        // The same for every engine this lpg creates: a process-wide value.
        TAG_BASE.store(base, Ordering::Relaxed);
        e.close().or_fail("close")?;
        let cap = cap_for(self.pool_pages()).or_fail("cap")?;
        if self.kind == Kind::Floor {
            let f = FloorPool::open(
                &dir,
                &*cx.env.storage,
                cap,
                self.permille,
                cx.env.sink.clone(),
            )
            .or_fail("open the pool")?;
            // Fill the pool with twice its pages, uniform.
            let mut fill = Sampler::new(self.pages - 1, 0.0, 4);
            for _ in 0..2 * self.pool_pages() {
                Self::touch(f.pool(), fill.node() + 1)?;
            }
            let mut held = Vec::new();
            if self.competing {
                while let Ok(r) = f.pool().reserve(1 << 20) {
                    held.push(r);
                }
                while let Ok(r) = f.pool().reserve(PAGE) {
                    held.push(r);
                }
            }
            self.owner = Some(Owner::Floor {
                pool: Box::new(f),
                _held: held,
            });
        } else {
            let tune = Tuning {
                cleaner: self.kind != Kind::Cleaner,
                ..Tuning::default()
            };
            let e = Engine::open(&dir, cx.env.storage.clone(), cap, cx.env.sink.clone(), tune)
                .or_fail("open")?;
            self.owner = Some(Owner::Engine(e));
        }
        let pool = pool_of(self.owner.as_ref())?;
        let mut ok = 0u64;
        let check = match self.kind {
            Kind::Hit => {
                self.hot = (self.pool_pages() / 4).max(1);
                for p in 1..=self.hot {
                    ok += Self::touch(pool, self.pages - p)?;
                }
                expect_eq("tags of the hot set", ok, self.hot)?;
                format!("{} hot pages resident, tags checked", self.hot)
            }
            Kind::Miss | Kind::Evict => {
                self.order = (1..self.pages).collect();
                if self.random_order {
                    let mut rng = ChaCha8Rng::seed_from_u64(8);
                    for i in (1..self.order.len()).rev() {
                        self.order.swap(i, rng.random_range(0..=i));
                    }
                }
                let before = self.faults(cx)?;
                let ev0 = cx.env.tally.sum(cache::EVICTIONS);
                // Below 100 % the first pass fills the pool; a full-size pool
                // keeps what it reads, so only a short pass is checked.
                let n = if self.share < 100 {
                    (2 * self.pool_pages()).min(self.pages - 1)
                } else {
                    1_000.min(self.pages - 1)
                };
                for &p in &self.order[..usize::try_from(n).unwrap_or(0)] {
                    ok += Self::touch(pool, p)?;
                }
                expect_eq("tags of the first pass", ok, n)?;
                let faults = self.faults(cx)? - before;
                let evictions = cx.env.tally.sum(cache::EVICTIONS) - ev0;
                if self.kind == Kind::Evict && evictions == 0 {
                    return Err(wrong(format!(
                        "{n} misses through a {} % pool evicted nothing",
                        self.share
                    )));
                }
                self.at = usize::try_from(n).unwrap_or(0) % self.order.len();
                {
                    // Revision-dependent figures go to the log, not to the
                    // result check, which must agree across competitors.
                    cx.run.log(&format!(
                        "micro: {n} first fetches: {faults} faults, {evictions} evictions"
                    ));
                    format!("{n} first fetches: tags checked")
                }
            }
            Kind::Random | Kind::Floor | Kind::Threads => {
                self.sampler = Some(Sampler::new(
                    self.pages - 1,
                    if self.zipf { ZIPF_ALPHA } else { 0.0 },
                    if self.zipf { 3 } else { 2 },
                ));
                let mut s = Sampler::new(self.pages - 1, 0.0, 99);
                for _ in 0..1000 {
                    ok += Self::touch(pool, s.node() + 1)?;
                }
                expect_eq("tags of 1000 random fetches", ok, 1000)?;
                "1000 random fetches: tags checked".to_owned()
            }
            Kind::Cleaner => {
                // Fill the pool, so that it cannot grow.
                for p in 1..self.pages.min(2 * self.pool_pages()) {
                    Self::touch(pool, p)?;
                }
                self.before(cx, 1)?;
                let d = self.run(cx, 1)?;
                self.after(cx, 1, d)?;
                {
                    cx.run
                        .log(&format!("micro: a cleaner round freed {} frames", d.result));
                    "a cleaner round freed frames, as many as the free list holds".to_owned()
                }
            }
        };
        cx.run.log(&format!(
            "micro: pool frames {}",
            self.pool()?.buffer_frames()
        ));
        Ok(format!(
            "{check}; pages={} share={}",
            self.pages, self.share
        ))
    }

    fn before(&mut self, cx: &Cx<'_>, _batch: u64) -> Result<(), TaskError> {
        match self.kind {
            Kind::Miss | Kind::Evict => match self.os {
                Os::Warm => {}
                Os::Cold => evict(&Self::data_file(cx))?,
                Os::Cached => {
                    let data = std::fs::read(Self::data_file(cx)).or_fail("read the data file")?;
                    black_box(data.len());
                }
            },
            Kind::Cleaner => {
                // Drain the free list with misses to pages not resident.
                let pool = pool_of(self.owner.as_ref())?;
                let mut guard = 0u64;
                while pool.free_frames() > 0 {
                    let p = 1 + self.at as u64 % (self.pages - 1);
                    self.at += 1;
                    Self::touch(pool, p)?;
                    guard += 1;
                    if guard > 4 * self.pages {
                        return Err(wrong("the free list did not drain"));
                    }
                }
            }
            _ => {}
        }
        self.faults_before = if matches!(self.kind, Kind::Hit | Kind::Miss | Kind::Evict) {
            self.faults(cx)?
        } else {
            0
        };
        Ok(())
    }

    fn run(&mut self, _cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let pool = pool_of(self.owner.as_ref())?;
        let mut ok = 0u64;
        match self.kind {
            Kind::Hit => {
                for _ in 0..batch {
                    let p = self.pages - self.rng.random_range(1..=self.hot);
                    ok += Self::touch(pool, p)?;
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::Miss | Kind::Evict => {
                let n = self.order.len();
                for _ in 0..batch {
                    ok += Self::touch(pool, self.order[self.at])?;
                    self.at = (self.at + 1) % n;
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::Random | Kind::Floor => {
                let s = self
                    .sampler
                    .as_mut()
                    .ok_or_else(|| TaskError::Fatal("no sampler".into()))?;
                for _ in 0..batch {
                    ok += Self::touch(pool, s.node() + 1)?;
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::Cleaner => {
                let freed = pool.clean().or_fail("cleaner round")?;
                self.free_after = pool.free_frames();
                Ok(Done {
                    ops: 1,
                    result: freed as u64,
                })
            }
            Kind::Threads => {
                let picks: Vec<Vec<u64>> = (0..self.threads)
                    .map(|_| {
                        let seed = self.rng.random::<u64>();
                        let mut r = ChaCha8Rng::seed_from_u64(seed);
                        (0..batch).map(|_| r.random_range(1..self.pages)).collect()
                    })
                    .collect();
                let results: Vec<Result<u64, TaskError>> = std::thread::scope(|s| {
                    let hs: Vec<_> = picks
                        .iter()
                        .map(|ps| {
                            s.spawn(move || {
                                // rmp #308: the thread reports its off-CPU time when it ends.
                                let _life = crate::probes::offcpu::Life::start();
                                let mut ok = 0u64;
                                for &p in ps {
                                    ok += Self::touch(pool, p)?;
                                }
                                Ok(ok)
                            })
                        })
                        .collect();
                    hs.into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                Err(TaskError::Fatal("a fetch thread panicked".into()))
                            })
                        })
                        .collect()
                });
                for r in results {
                    ok += r?;
                }
                Ok(Done {
                    ops: batch * self.threads,
                    result: ok,
                })
            }
        }
    }

    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        match self.kind {
            Kind::Cleaner => {
                if done.result == 0 {
                    return Err(wrong("a cleaner round on a full pool freed no frame"));
                }
                expect_eq(
                    "frames freed against the free list",
                    done.result,
                    self.free_after as u64,
                )
            }
            Kind::Hit => {
                expect_eq("tags of the batch", done.result, batch)?;
                let faults = self.faults(cx)? - self.faults_before;
                expect_eq("page faults of fetches in the resident set", faults, 0)
            }
            Kind::Threads => expect_eq("tags of the batch", done.result, batch * self.threads),
            Kind::Miss | Kind::Evict => {
                expect_eq("tags of the batch", done.result, batch)?;
                // Every fetch must be a miss, or the figure is not a miss's.
                let faults = self.faults(cx)? - self.faults_before;
                expect_eq("page faults of the batch (one per fetch)", faults, batch)
            }
            _ => {
                self.pool()?.publish_metrics();
                expect_eq("tags of the batch", done.result, batch)
            }
        }
    }

    fn fixed_batch(&self) -> Option<u64> {
        (self.kind == Kind::Cleaner).then_some(1)
    }
}
