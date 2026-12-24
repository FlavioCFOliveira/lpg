//! WAL, group commit, checkpoint and recovery micro-benchmarks (rmp
//! #122). Port of lpg's laboratory workloads `src/lab/commit.rs` (task
//! #15) and `src/lab/recovery.rs` (task #16), removed by rmp #122: one
//! tree of `keys` entries (default 100 000) with 8-byte keys and 400-byte
//! values in key order (`leaves` × 17 keys for `wal.checkpoint`; the leaves
//! the tree has are counted by the integrity check), a pool that holds
//! every page, periodic checkpoints off; a commit replaces the values of
//! `pages` keys 64 apart, so it changes exactly `pages` leaves.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `wal.append` | append one `LEAF_PUT` record (8-byte key, `value` bytes) to an open group's buffer | every end LSN rises |
//! | `wal.fpi` | append one full-page image to an open group's buffer | every end LSN rises |
//! | `wal.commit` | one commit of `pages` leaves from one thread; `fpi:first`: each leaf's first change after a checkpoint (a full-page image each), `fpi:repeat`: a later change (a leaf record) | storage commits = batch; WAL bytes at least one page per changed leaf (`first`); WAL frames (`log.frames`) at most `pages` per commit (`repeat`): a frame holds 8 KiB, so a full-page image of `pages` leaves needs `pages + 1` frames or more |
//! | `wal.group_commit` | one commit of `pages` leaves; `threads` threads each run `batch` commits (laboratory `commit`) | storage commits = threads × batch; each commit's latency goes to the histogram `micro.commit_call` |
//! | `wal.checkpoint` | one checkpoint after every leaf of a tree of `leaves` leaves was changed (laboratory `checkpoint_cost`) | pages written ≥ leaves |
//! | `wal.checkpoint_trigger` | `commits` one-page commits from `threads` threads up to the commit trigger of `commits` (laboratory `checkpoint_trigger`) | storage commits = `commits`; one checkpoint triggered |
//! | `wal.recovery` | one open that recovers `mib` MiB of WAL written by 100-page commits and left by a crash (drop without close), database files evicted from the OS cache (`os:cold`) or not (laboratory `recovery_cost`) | WAL bytes replayed ≥ `mib` MiB; every key present after the open |

use std::hint::black_box;
use std::time::{Duration, Instant};

use lpg::bench::engine::{Engine, Put, Tree};
use lpg::bench::tuning::Tuning;
use lpg::bench::wal::{Group, PAGE};
use lpg::obs::names::{checkpointing, transaction_log};
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, evict_dir, expect_eq, wrong};
use crate::task::TaskError;

/// Keys between two keys of one commit: more than the entries of a leaf.
const STRIDE: u64 = 64;
/// Bytes of each value.
const VALUE: usize = 400;
/// Keys per commit while the tree is built.
const BUILD_BATCH: u64 = 1_000;
/// Keys per nominal leaf of `wal.checkpoint leaves:N` (the laboratory's
/// figure; the leaves built are counted, `WalBench::leaves`).
const ENTRIES_PER_LEAF: u64 = 17;
/// Keys between two replaced keys when every leaf must change.
const DIRTY_STRIDE: u64 = 8;
/// Histogram of each commit's latency in `wal.group_commit`, ns.
const COMMIT_CALL: &str = "micro.commit_call";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Append,
    Fpi,
    Commit,
    GroupCommit,
    Checkpoint,
    Trigger,
    Recovery,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "wal.append" => Kind::Append,
        "wal.fpi" => Kind::Fpi,
        "wal.commit" => Kind::Commit,
        "wal.group_commit" => Kind::GroupCommit,
        "wal.checkpoint" => Kind::Checkpoint,
        "wal.checkpoint_trigger" => Kind::Trigger,
        "wal.recovery" => Kind::Recovery,
        _ => return None,
    };
    Some(WalBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct WalBench {
    kind: Kind,
    keys: u64,
    pages: u64,
    threads: u64,
    fpi_first: bool,
    value: usize,
    frames: usize,
    commits: u64,
    mib: u64,
    cold: bool,
    cap: u64,
    engine: Option<Engine>,
    tree: Option<Tree>,
    group: Option<Group>,
    image: Vec<u8>,
    rng: ChaCha8Rng,
    commits0: u64,
    bytes0: u64,
    frames0: u64,
    /// Leaf pages of the built tree (`wal.checkpoint`), from the integrity
    /// check after the build.
    leaves: u64,
    events0: u64,
    fill: u8,
}

impl WalBench {
    fn new(kind: Kind, p: &mut Params) -> Result<WalBench, String> {
        let mut b = WalBench {
            kind,
            keys: 100_000,
            pages: 1,
            threads: 1,
            fpi_first: true,
            value: VALUE,
            frames: 64,
            commits: 100_000,
            mib: 16,
            cold: true,
            cap: 256 << 20,
            engine: None,
            tree: None,
            group: None,
            image: Vec::new(),
            rng: ChaCha8Rng::seed_from_u64(0),
            commits0: 0,
            bytes0: 0,
            frames0: 0,
            leaves: 0,
            events0: 0,
            fill: 1,
        };
        match kind {
            Kind::Append => {
                b.value = p.get("value", VALUE)?;
                b.frames = p.get("frames", 64usize)?;
            }
            Kind::Fpi => b.frames = p.get("frames", 64usize)?,
            Kind::Commit => {
                b.pages = p.get("pages", 1u64)?;
                b.fpi_first = p.choice("fpi", &["first", "repeat"], "first")? == "first";
                b.keys = p.get("keys", b.keys)?;
            }
            Kind::GroupCommit => {
                b.pages = p.get("pages", 1u64)?;
                b.threads = p.get("threads", 1u64)?;
                b.keys = p.get("keys", b.keys)?;
            }
            Kind::Checkpoint => {
                let leaves = p.get("leaves", 1_024u64)?;
                b.keys = leaves * ENTRIES_PER_LEAF;
                b.cap = (leaves + leaves / 50) * lpg::bench::pool::PAGE + (64 << 20);
            }
            Kind::Trigger => {
                b.commits = p.get("commits", 100_000u64)?;
                b.threads = p.get("threads", 1u64)?;
            }
            Kind::Recovery => {
                b.mib = p.get("mib", 16u64)?;
                b.cold = p.choice("os", &["cold", "warm"], "cold")? == "cold";
            }
        }
        let span = (b.pages.max(1) - 1) * STRIDE + 1;
        if b.pages == 0 || b.threads == 0 || b.commits == 0 || b.keys < span || b.frames < 4 {
            return Err(
                "needs pages, threads, commits >= 1, frames >= 4 and keys >= the span of a commit"
                    .to_owned(),
            );
        }
        Ok(b)
    }

    fn engine(&self) -> Result<&Engine, TaskError> {
        self.engine
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn tree(&self) -> Result<Tree, TaskError> {
        self.tree
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn tune(&self) -> Tuning {
        if self.kind == Kind::Trigger {
            Tuning {
                checkpoint_interval: Duration::from_secs(24 * 3600),
                checkpoint_commits: self.commits,
                ..Tuning::default()
            }
        } else {
            Tuning::no_trigger()
        }
    }

    /// Creates the tree and fills it in key order, then checkpoints.
    fn populate(e: &Engine, keys: u64) -> Result<Tree, TaskError> {
        let tree = e.create_trees(1).or_fail("create tree")?[0];
        let value = [0u8; VALUE];
        for start in (0..keys).step_by(BUILD_BATCH as usize) {
            let ks: Vec<[u8; 8]> = (start..(start + BUILD_BATCH).min(keys))
                .map(u64::to_be_bytes)
                .collect();
            let puts: Vec<Put<'_>> = ks
                .iter()
                .map(|k| Put {
                    tree,
                    key: k,
                    value: Some(&value),
                    stamp: 0,
                })
                .collect();
            e.commit(&puts).or_fail("build commit")?;
        }
        e.checkpoint().or_fail("checkpoint")?;
        Ok(tree)
    }

    /// Commits one batch replacing `pages` values `STRIDE` apart from
    /// `first`, with `fill`.
    fn commit_at(
        e: &Engine,
        tree: Tree,
        first: u64,
        pages: u64,
        fill: u8,
    ) -> Result<(), TaskError> {
        let ks: Vec<[u8; 8]> = (0..pages)
            .map(|j| (first + j * STRIDE).to_be_bytes())
            .collect();
        let value = [fill; VALUE];
        let puts: Vec<Put<'_>> = ks
            .iter()
            .map(|k| Put {
                tree,
                key: k,
                value: Some(&value),
                stamp: 0,
            })
            .collect();
        e.commit(&puts).or_fail("commit")
    }

    /// A random first key whose commit fits below `keys`.
    fn random_first(rng: &mut ChaCha8Rng, keys: u64, pages: u64) -> u64 {
        let span = (pages - 1) * STRIDE + 1;
        rng.random_range(0..keys - span + 1)
    }

    fn storage_commits(cx: &Cx<'_>) -> u64 {
        cx.env.tally.sum(transaction_log::APPEND_BATCH_SIZE)
    }

    fn open_db(&mut self, cx: &Cx<'_>) -> Result<(), TaskError> {
        let dir = cx.env.dir.join("db");
        std::fs::create_dir_all(&dir).or_fail("create db directory")?;
        let e = Engine::create(
            &dir,
            cx.env.storage.clone(),
            self.cap,
            cx.env.sink.clone(),
            self.tune(),
        )
        .or_fail("create")?;
        self.tree = Some(Self::populate(&e, self.keys)?);
        self.engine = Some(e);
        Ok(())
    }

    /// Every key of the tree, read back.
    fn count_keys(&self) -> Result<u64, TaskError> {
        let mut n = 0u64;
        self.engine()?
            .scan_prefix(self.tree()?, &[], |_, v| {
                n += u64::from(v.len() == VALUE);
                true
            })
            .or_fail("scan")?;
        Ok(n)
    }

    /// The `wal.commit` batch's first keys: one per commit, each leaf
    /// changed once in the batch.
    fn commit_firsts(&self, batch: u64) -> Result<Vec<u64>, TaskError> {
        let per = self.pages * STRIDE;
        if batch * per > self.keys {
            return Err(wrong(format!(
                "batch × pages × {STRIDE} = {} exceeds keys = {}: a leaf would change twice in a batch",
                batch * per,
                self.keys
            )));
        }
        Ok((0..batch).map(|i| i * per).collect())
    }
}

impl Bench for WalBench {
    fn publish_metrics(&self) {
        super::publish_engine(self.engine.as_ref());
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        match self.kind {
            Kind::Append | Kind::Fpi => {
                self.group = Some(Group::new(self.frames));
                self.image = vec![0x5a; PAGE];
                let d = self.run(cx, 10_000)?;
                self.after(cx, 10_000, d)?;
                let g = self.group.as_ref().map_or(0, Group::resets);
                cx.run
                    .log(&format!("micro: 10000 appends filled {g} group buffers"));
                return Ok(format!(
                    "10000 appends with rising end LSNs; frames={} value={}",
                    self.frames, self.value
                ));
            }
            _ => self.open_db(cx)?,
        }
        let n = self.count_keys()?;
        expect_eq("keys of the built tree", n, self.keys)?;
        let check = match self.kind {
            Kind::Commit | Kind::GroupCommit => {
                self.before(cx, 10)?;
                let d = self.run(cx, 10)?;
                self.after(cx, 10, d)?;
                format!("{} keys; 10 commits counted by the WAL", self.keys)
            }
            Kind::Checkpoint => {
                // The leaves the tree has, counted once, untimed: their
                // number depends on lpg's leaf layout, not on a fixed
                // entries-per-leaf figure (17 was the laboratory's; at
                // `b7d8748` the tree of 1 024 × 17 keys has fewer leaves).
                let id = self.tree()?.id();
                let shape = self.engine()?.check().or_fail("integrity check")?;
                if !shape.problems.is_empty() {
                    return Err(wrong(format!(
                        "integrity check of the built tree: {:?}",
                        shape.problems
                    )));
                }
                self.leaves = shape
                    .trees
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| t.leaves)
                    .ok_or_else(|| wrong("the integrity check does not list the built tree"))?;
                self.before(cx, 1)?;
                let d = self.run(cx, 1)?;
                self.after(cx, 1, d)?;
                format!(
                    "{} keys in {} leaves; a checkpoint wrote every dirty leaf",
                    self.keys, self.leaves
                )
            }
            Kind::Trigger => format!("{} keys; trigger at {} commits", self.keys, self.commits),
            Kind::Recovery => {
                self.before(cx, 1)?;
                let d = self.run(cx, 1)?;
                self.after(cx, 1, d)?;
                format!(
                    "{} keys present after recovering {} MiB of WAL",
                    self.keys, self.mib
                )
            }
            Kind::Append | Kind::Fpi => unreachable!("handled above"),
        };
        Ok(check)
    }

    fn before(&mut self, cx: &Cx<'_>, batch: u64) -> Result<(), TaskError> {
        self.fill = self.fill.wrapping_add(1);
        match self.kind {
            Kind::Append | Kind::Fpi => return Ok(()),
            Kind::Commit => {
                let firsts = self.commit_firsts(batch)?;
                let e = self.engine()?;
                e.checkpoint().or_fail("checkpoint")?;
                if !self.fpi_first {
                    // Each leaf's first change after the checkpoint, untimed:
                    // the measured commits change them again.
                    for &f in &firsts {
                        Self::commit_at(e, self.tree()?, f, self.pages, self.fill)?;
                    }
                }
            }
            Kind::GroupCommit => {
                self.engine()?.checkpoint().or_fail("checkpoint")?;
            }
            Kind::Checkpoint => {
                let (e, tree) = (self.engine()?, self.tree()?);
                let value = [self.fill; VALUE];
                let all: Vec<u64> = (0..self.keys).step_by(DIRTY_STRIDE as usize).collect();
                for chunk in all.chunks(1_000) {
                    let ks: Vec<[u8; 8]> = chunk.iter().map(|i| i.to_be_bytes()).collect();
                    let puts: Vec<Put<'_>> = ks
                        .iter()
                        .map(|k| Put {
                            tree,
                            key: k,
                            value: Some(&value),
                            stamp: 0,
                        })
                        .collect();
                    e.commit(&puts).or_fail("commit")?;
                }
            }
            Kind::Trigger => {
                self.events0 = cx.env.tally.sum(checkpointing::EVENTS);
            }
            Kind::Recovery => {
                let (e, tree) = (self.engine()?, self.tree()?);
                let target = e.redo_point().or_fail("redo point")? + (self.mib << 20);
                let mut rng = ChaCha8Rng::seed_from_u64(u64::from(self.fill));
                let mut i = 0u8;
                while e.durable_lsn() < target {
                    let first =
                        Self::random_first(&mut rng, self.keys, 100.min(self.keys / STRIDE).max(1));
                    Self::commit_at(e, tree, first, 100.min(self.keys / STRIDE).max(1), i)?;
                    i = i.wrapping_add(1);
                }
                // A crash: drop without close (TS-02).
                drop(self.engine.take());
                if self.cold {
                    evict_dir(&cx.env.dir.join("db"))?;
                }
            }
        }
        self.commits0 = Self::storage_commits(cx);
        self.bytes0 = cx.env.tally.sum(transaction_log::APPENDED_BYTES);
        self.frames0 = cx.env.tally.sum(transaction_log::FRAMES);
        Ok(())
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        match self.kind {
            Kind::Append | Kind::Fpi => {
                let g = self
                    .group
                    .as_mut()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let (mut rising, mut last, mut resets) = (0u64, 0u64, g.resets());
                let value = vec![0u8; self.value];
                for i in 0..batch {
                    let lsn = if self.kind == Kind::Append {
                        g.append_leaf(i, black_box(&i.to_be_bytes()), black_box(&value))
                    } else {
                        g.append_fpi(i, black_box(&self.image))
                    };
                    // A new group starts its LSNs again.
                    rising += u64::from(lsn > last || g.resets() != resets);
                    resets = g.resets();
                    last = lsn;
                }
                Ok(Done {
                    ops: batch,
                    result: rising,
                })
            }
            Kind::Commit => {
                let firsts = self.commit_firsts(batch)?;
                let (e, tree) = (self.engine()?, self.tree()?);
                let fill = self.fill.wrapping_add(1);
                for f in firsts {
                    Self::commit_at(e, tree, f, self.pages, fill)?;
                }
                Ok(Done {
                    ops: batch,
                    result: batch,
                })
            }
            Kind::GroupCommit | Kind::Trigger => {
                let e = self
                    .engine
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let tree = self
                    .tree
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let (pages, keys) = (self.pages, self.keys);
                let per: Vec<u64> = if self.kind == Kind::Trigger {
                    (0..self.threads)
                        .map(|t| {
                            self.commits / self.threads + u64::from(t < self.commits % self.threads)
                        })
                        .collect()
                } else {
                    vec![batch; usize::try_from(self.threads).unwrap_or(0)]
                };
                let seeds: Vec<u64> = per.iter().map(|_| self.rng.random::<u64>()).collect();
                let sink = &cx.env.sink;
                let timed = self.kind == Kind::GroupCommit;
                let results: Vec<Result<(), TaskError>> = std::thread::scope(|s| {
                    let hs: Vec<_> = per
                        .iter()
                        .zip(&seeds)
                        .enumerate()
                        .map(|(th, (&n, &seed))| {
                            s.spawn(move || {
                                // rmp #308: the thread reports its off-CPU time when it ends.
                                let _life = crate::probes::offcpu::Life::start();
                                let mut rng = ChaCha8Rng::seed_from_u64(seed);
                                for i in 0..n {
                                    let first = Self::random_first(&mut rng, keys, pages);
                                    let t = Instant::now();
                                    Self::commit_at(e, tree, first, pages, (th as u64 + i) as u8)?;
                                    if timed {
                                        let ns = u64::try_from(t.elapsed().as_nanos())
                                            .unwrap_or(u64::MAX);
                                        sink.histogram(COMMIT_CALL, ns);
                                    }
                                }
                                Ok(())
                            })
                        })
                        .collect();
                    hs.into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                Err(TaskError::Fatal("a commit thread panicked".into()))
                            })
                        })
                        .collect()
                });
                for r in results {
                    r?;
                }
                let ops: u64 = per.iter().sum();
                Ok(Done { ops, result: ops })
            }
            Kind::Checkpoint => {
                let st = self.engine()?.checkpoint().or_fail("checkpoint")?;
                Ok(Done {
                    ops: 1,
                    result: st.pages_written,
                })
            }
            Kind::Recovery => {
                let dir = cx.env.dir.join("db");
                let e = Engine::open(
                    &dir,
                    cx.env.storage.clone(),
                    self.cap,
                    cx.env.sink.clone(),
                    self.tune(),
                )
                .or_fail("open")?;
                let bytes = e.recovered().bytes;
                self.engine = Some(e);
                Ok(Done {
                    ops: 1,
                    result: bytes,
                })
            }
        }
    }

    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        let commits = Self::storage_commits(cx) - self.commits0;
        let bytes = cx.env.tally.sum(transaction_log::APPENDED_BYTES) - self.bytes0;
        let frames = cx.env.tally.sum(transaction_log::FRAMES) - self.frames0;
        match self.kind {
            Kind::Append | Kind::Fpi => {
                expect_eq("appends with a rising end LSN", done.result, batch)
            }
            Kind::Commit => {
                expect_eq("storage commits", commits, batch)?;
                let floor = batch * self.pages * PAGE as u64;
                if self.fpi_first && bytes < floor {
                    return Err(wrong(format!(
                        "first changes after a checkpoint appended {bytes} WAL bytes, below one page per leaf ({floor})"
                    )));
                }
                // A commit is written as whole frames of 8 KiB payload
                // (`log.appended_bytes` = frames × 8 224, TS-09 Volume): a
                // lone one-leaf commit is one frame even without a
                // full-page image, so bytes cannot tell the two apart. A
                // full-page image of each of `pages` leaves needs more than
                // `pages` frames' payload, hence `pages + 1` frames or more
                // per commit; leaf records of `pages` leaves fit in fewer.
                let ceiling = batch * (self.pages + 1);
                if !self.fpi_first && frames >= ceiling {
                    return Err(wrong(format!(
                        "repeated changes wrote {frames} WAL frames ({bytes} bytes) for {batch} commits of {} leaves, {} or more frames per commit: full-page images",
                        self.pages,
                        self.pages + 1
                    )));
                }
                Ok(())
            }
            Kind::GroupCommit => expect_eq("storage commits", commits, done.ops),
            Kind::Trigger => {
                expect_eq("storage commits", commits, self.commits)?;
                let deadline = Instant::now() + Duration::from_secs(600);
                while cx.env.tally.sum(checkpointing::EVENTS) == self.events0 {
                    if Instant::now() > deadline {
                        return Err(wrong("no checkpoint was triggered within 600 s"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(())
            }
            Kind::Checkpoint => {
                let leaves = self.leaves;
                if done.result < leaves {
                    return Err(wrong(format!(
                        "a checkpoint after every leaf changed wrote {} pages, fewer than the {leaves} leaves",
                        done.result
                    )));
                }
                Ok(())
            }
            Kind::Recovery => {
                if done.result < self.mib << 20 {
                    return Err(wrong(format!(
                        "recovery replayed {} WAL bytes, below the {} MiB written",
                        done.result, self.mib
                    )));
                }
                expect_eq("keys after recovery", self.count_keys()?, self.keys)
            }
        }
    }

    fn fixed_batch(&self) -> Option<u64> {
        matches!(self.kind, Kind::Checkpoint | Kind::Trigger | Kind::Recovery).then_some(1)
    }
}
