//! File space (rmp #22, unverified point 6 of TS-30): how close the TS-05
//! estimate of a commit's pages is to the pages it takes, and what one
//! extent of the data file costs by its size.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `space.estimate` | one commit that inserts `entries` new entries (8-byte random keys, `value`-byte values) into one tree; the histogram `micro.space_estimate` gets the estimate E of each commit, `micro.space_taken` the pages it took, and the counter `micro.space_overruns` the commits that took more than E | the tree holds every entry written so far |
//! | `space.extent` | one extension of a file by `mib` MiB: `reserve` (`fallocate`) and `sync_data`, the two calls of `Datafile::ensure` | the file has the length reserved |
//!
//! **The estimate** is computed here from the formula of TS-05 for a batch
//! of puts into one tree without stamps: E = 2 × (⌈B / 4 KiB⌉ + 1) + h, with
//! B the bytes of keys and values and h the height of the tree. h is read
//! before each batch, so E is low by one for the commits after a root split
//! inside the batch. The pages taken are the growth of the page count: puts
//! of new keys free no page, so none comes from the free list.

use lpg::bench::engine::{Engine, Put, Tree};
use lpg::bench::tuning::Tuning;
use lpg::storage::StorageFile;
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, expect_eq, fresh_dir, wrong};
use crate::task::TaskError;

/// Memory cap of the estimate's database.
const CAP: u64 = 256 << 20;
/// Histogram: the TS-05 estimate of each commit, in pages.
const ESTIMATE: &str = "micro.space_estimate";
/// Histogram: the pages each commit took.
const TAKEN: &str = "micro.space_taken";
/// Counter: the commits that took more pages than their estimate.
const OVERRUNS: &str = "micro.space_overruns";

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    match name {
        "space.estimate" => Some(EstimateBench::new(p).map(|b| Box::new(b) as Box<dyn Bench>)),
        "space.extent" => Some(ExtentBench::new(p).map(|b| Box::new(b) as Box<dyn Bench>)),
        _ => None,
    }
}

struct EstimateBench {
    entries: u64,
    value: Vec<u8>,
    engine: Option<Engine>,
    tree: Option<Tree>,
    rng: ChaCha8Rng,
    height: u64,
    written: u64,
}

impl EstimateBench {
    fn new(p: &mut Params) -> Result<EstimateBench, String> {
        let entries = p.get("entries", 100u64)?;
        let value = p.get("value", 400usize)?;
        // A value of 2 048 bytes or more goes to overflow pages (TS-05),
        // which the formula above does not count.
        if entries == 0 || value >= 2_048 {
            return Err("needs entries >= 1 and value < 2048".to_owned());
        }
        Ok(EstimateBench {
            entries,
            value: vec![7; value],
            engine: None,
            tree: None,
            rng: ChaCha8Rng::seed_from_u64(22),
            height: 0,
            written: 0,
        })
    }

    fn open(&self) -> Result<(&Engine, Tree), TaskError> {
        self.engine
            .as_ref()
            .zip(self.tree)
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    /// The height and the entries of the tree, from the integrity check,
    /// which must pass.
    fn shape(&self) -> Result<(u64, u64), TaskError> {
        let (e, tree) = self.open()?;
        let r = e.check().or_fail("integrity check")?;
        if !r.problems.is_empty() {
            return Err(wrong(format!("integrity check: {:?}", r.problems)));
        }
        r.trees
            .iter()
            .find(|t| t.id == tree.id())
            .map(|t| (u64::from(t.height), t.entries))
            .ok_or_else(|| wrong("the tree is missing"))
    }
}

impl Bench for EstimateBench {
    fn publish_metrics(&self) {
        super::publish_engine(self.engine.as_ref());
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let e = Engine::create(
            &fresh_dir(cx.env, "db")?,
            cx.env.storage.clone(),
            CAP,
            cx.env.sink.clone(),
            Tuning::no_trigger(),
        )
        .or_fail("create")?;
        self.tree = Some(e.create_trees(1).or_fail("create tree")?[0]);
        self.engine = Some(e);
        self.height = self.shape()?.0;
        let d = self.run(cx, 10)?;
        self.after(cx, 10, d)?;
        Ok(format!("{} entries after 10 commits", self.written))
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let bytes = self.entries * (8 + self.value.len() as u64);
        let estimate = 2 * (bytes.div_ceil(4_096) + 1) + self.height;
        let (mut taken, mut overruns) = (0u64, 0u64);
        for _ in 0..batch {
            let keys: Vec<[u8; 8]> = (0..self.entries)
                .map(|_| self.rng.random::<u64>().to_be_bytes())
                .collect();
            let (e, tree) = self.open()?;
            let puts: Vec<Put<'_>> = keys
                .iter()
                .map(|k| Put {
                    tree,
                    key: k,
                    value: Some(&self.value),
                    stamp: 0,
                })
                .collect();
            let before = e.page_count();
            e.commit(&puts).or_fail("commit")?;
            let took = e.page_count() - before;
            taken += took;
            overruns += u64::from(took > estimate);
            cx.env.sink.histogram(ESTIMATE, estimate);
            cx.env.sink.histogram(TAKEN, took);
            self.written += self.entries;
        }
        cx.env.sink.counter(OVERRUNS, overruns);
        Ok(Done {
            ops: batch,
            result: taken,
        })
    }

    fn after(&mut self, _cx: &Cx<'_>, _batch: u64, _done: Done) -> Result<(), TaskError> {
        let (height, entries) = self.shape()?;
        self.height = height;
        expect_eq("entries of the tree", entries, self.written)
    }
}

struct ExtentBench {
    mib: u64,
    file: Option<Box<dyn StorageFile>>,
}

impl ExtentBench {
    fn new(p: &mut Params) -> Result<ExtentBench, String> {
        let mib = p.get("mib", 64u64)?;
        if mib == 0 {
            return Err("needs mib >= 1".to_owned());
        }
        Ok(ExtentBench { mib, file: None })
    }

    fn file(&self) -> Result<&dyn StorageFile, TaskError> {
        self.file
            .as_deref()
            .ok_or_else(|| TaskError::Fatal("no file".into()))
    }
}

impl Bench for ExtentBench {
    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        self.before(cx, 1)?;
        let d = self.run(cx, 1)?;
        self.after(cx, 1, d)?;
        Ok(format!("one extent of {} MiB reserved", self.mib))
    }

    fn before(&mut self, cx: &Cx<'_>, _batch: u64) -> Result<(), TaskError> {
        // A new file for each batch: the space of the last one is freed.
        self.file = None;
        let path = fresh_dir(cx.env, "extent")?.join("data");
        self.file = Some(cx.env.storage.create(&path).or_fail("create")?);
        Ok(())
    }

    fn run(&mut self, _cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let f = self.file()?;
        let extent = self.mib << 20;
        for i in 0..batch {
            f.reserve(i * extent, extent).or_fail("reserve")?;
            f.sync_data().or_fail("sync_data")?;
        }
        Ok(Done {
            ops: batch,
            result: batch * extent,
        })
    }

    fn after(&mut self, _cx: &Cx<'_>, _batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq(
            "bytes of the file",
            self.file()?.len().or_fail("len")?,
            done.result,
        )
    }
}
