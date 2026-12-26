//! B+tree micro-benchmarks (rmp #122): build, insert, seek, prefix scan,
//! and the leaf's search, decoding and encoding. Port of lpg's laboratory
//! workload `src/lab/btree.rs` (task #14, removed by rmp #122): M-LAYOUT's
//! graph (`nodes` nodes, `edges` edges, Zipf α = 0.8 or uniform
//! endpoints), each edge an OUT entry at its start and an IN entry at its
//! end, 29-byte adjacency keys with empty values, inserted in generation
//! order one edge per batch, without the WAL, with the whole tree in the
//! pool; then reopened with a pool of `share` % of the data pages, the OS
//! cache warm or evicted before each batch (`os:cold`).
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `btree.build` | insert one edge (2 keys) into the growing tree | every key of the batch is found afterwards |
//! | `btree.insert` | insert one new key (`apply` of one write) into the built tree | every key of the batch is found afterwards |
//! | `btree.seek` | `get` of an existing key | every key is found |
//! | `btree.scan` | prefix scan of the `(node, direction, type)` prefix of an existing key | entries per scan equal the generator's count for that prefix |
//! | `btree.adjacency` | the entries of a node and an edge type in every direction, as an expansion `-[:T]-` reads them: the prefixes `(node, OUT, type)`, `(node, IN, type)` and `(node, UND, type)` | entries equal the generator's count for the three |
//! | `btree.leaf_search` | `leaf_get` of a key in a resident leaf image | every key is found |
//! | `btree.leaf_decode` | decode every entry of a leaf image (key reconstruction); one record per entry | entries equal the leaf's count |
//! | `btree.leaf_encode` | decode a leaf image and encode it again as a whole leaf | the new leaf has the same entries and keys |
//!
//! `btree.adjacency` takes `mix:directed` (the graph above),
//! `mix:undirected` (every edge has the direction UND at both ends) or
//! `mix:mixed` (every second edge), of the same endpoints (rmp #599).
//!
//! Lookups and scans cycle through a fixed list of picks (seed 7), so that
//! every batch's expected result is known from `prepare`.

use std::collections::HashMap;
use std::hint::black_box;

use lpg::bench::btree::{LeafCodec, leaf_count, leaf_decode, leaf_get};
use lpg::bench::engine::{Engine, Put, Tree};
use lpg::bench::pool::cap_for;
use lpg::bench::tuning::Tuning;

use super::{Bench, Cx, Done, OrFail, Params, adj_key, evict, expect_eq, fnv, wrong};
use crate::feeds::synthetic::Sampler;
use crate::task::TaskError;

/// M-LAYOUT's Zipf exponent.
const ZIPF_ALPHA: f64 = 0.8;
/// Edge types, as in M-LAYOUT.
const TYPES: u32 = 4;
/// Seed of the generator, as the laboratory's.
const SEED: u64 = 14;
/// The direction of the entries of an undirected edge in the adjacency
/// tree of lpg (`storage/graph.rs`, `UND`), after OUT 0 and IN 1.
const UND: u8 = 2;
/// Every `SAMPLE`-th edge's keys are kept for lookups.
const SAMPLE: u64 = 10;
/// Picks of the lookup cycle.
const PICKS: u64 = 200_000;
/// Leaves of the leaf benchmarks.
const LEAVES: u64 = 2_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Build,
    Insert,
    Seek,
    Scan,
    Adjacency,
    LeafSearch,
    LeafDecode,
    LeafEncode,
}

/// Which edges are undirected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mix {
    Directed,
    Undirected,
    Mixed,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "btree.build" => Kind::Build,
        "btree.insert" => Kind::Insert,
        "btree.seek" => Kind::Seek,
        "btree.scan" => Kind::Scan,
        "btree.adjacency" => Kind::Adjacency,
        "btree.leaf_search" => Kind::LeafSearch,
        "btree.leaf_decode" => Kind::LeafDecode,
        "btree.leaf_encode" => Kind::LeafEncode,
        _ => return None,
    };
    Some(BtreeBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct BtreeBench {
    kind: Kind,
    mix: Mix,
    nodes: u64,
    edges: u64,
    zipf: bool,
    share: u64,
    cold: bool,
    build_cap: u64,
    engine: Option<Engine>,
    tree: Option<Tree>,
    /// The keys kept for lookups.
    keys: Vec<[u8; 29]>,
    /// The lookup cycle: indices into `keys`.
    picks: Vec<u32>,
    /// Expected entries per scan of each pick.
    scan_counts: Vec<u32>,
    /// Next position in the cycle.
    at: usize,
    /// Leaf images and a key of each.
    leaves: Vec<(Vec<u8>, [u8; 29])>,
    leaf_entries: Vec<usize>,
    codec: LeafCodec,
    buf: Vec<u8>,
    /// The edge generator of `btree.build` and `btree.insert`.
    edge_gen: Option<Sampler>,
    next_edge: u64,
    /// Keys written by the last batch.
    written: Vec<[u8; 29]>,
}

impl BtreeBench {
    fn new(kind: Kind, p: &mut Params) -> Result<BtreeBench, String> {
        let nodes = p.get("nodes", 1_000_000u64)?;
        let edges = p.get("edges", 10_000_000u64)?;
        let zipf = p.choice("dist", &["zipf", "uniform"], "zipf")? == "zipf";
        let (share, cold) = if kind == Kind::Build {
            (100, false)
        } else {
            (
                p.get("share", 100u64)?,
                p.choice("os", &["warm", "cold"], "warm")? == "cold",
            )
        };
        let mix = if kind == Kind::Adjacency {
            match p.choice("mix", &["directed", "undirected", "mixed"], "directed")? {
                "undirected" => Mix::Undirected,
                "mixed" => Mix::Mixed,
                _ => Mix::Directed,
            }
        } else {
            Mix::Directed
        };
        let build_cap = p.get("build_cap_mib", 3072u64)? << 20;
        if nodes < 2 || edges == 0 || share == 0 || share > 100 {
            return Err("needs nodes >= 2, edges >= 1 and share in 1..=100".to_owned());
        }
        Ok(BtreeBench {
            kind,
            mix,
            nodes,
            edges,
            zipf,
            share,
            cold,
            build_cap,
            engine: None,
            tree: None,
            keys: Vec::new(),
            picks: Vec::new(),
            scan_counts: Vec::new(),
            at: 0,
            leaves: Vec::new(),
            leaf_entries: Vec::new(),
            codec: LeafCodec::default(),
            buf: Vec::new(),
            edge_gen: None,
            next_edge: 0,
            written: Vec::new(),
        })
    }

    fn sampler(&self) -> Sampler {
        Sampler::new(self.nodes, if self.zipf { ZIPF_ALPHA } else { 0.0 }, SEED)
    }

    /// The two entries of edge `e` drawn from `s`.
    fn edge_keys(s: &mut Sampler, e: u64) -> [[u8; 29]; 2] {
        let (a, b, ty) = s.edge(TYPES);
        [adj_key(a, 0, ty, b, e), adj_key(b, 1, ty, a, e)]
    }

    /// The entries of edge `e` drawn from `s`: OUT and IN, or UND at each
    /// endpoint, which is one entry for a self-loop.
    fn entries(&self, s: &mut Sampler, e: u64) -> ([[u8; 29]; 2], usize) {
        let directed = match self.mix {
            Mix::Directed => true,
            Mix::Undirected => false,
            Mix::Mixed => e.is_multiple_of(2),
        };
        if directed {
            return (Self::edge_keys(s, e), 2);
        }
        let (a, b, ty) = s.edge(TYPES);
        let keys = [adj_key(a, UND, ty, b, e), adj_key(b, UND, ty, a, e)];
        (keys, if a == b { 1 } else { 2 })
    }

    /// The scan that key `k` stands for: its prefix `(node, direction,
    /// type)`, of `btree.adjacency` with direction 0 for all three.
    fn scan_of(&self, k: &[u8; 29]) -> [u8; 13] {
        let mut p = [0u8; 13];
        p.copy_from_slice(&k[..13]);
        if self.kind == Kind::Adjacency {
            p[8] = 0;
        }
        p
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

    /// Builds the database of the whole graph in `dir`, closes it, and
    /// keeps the lookup keys.
    fn build_all(&mut self, cx: &Cx<'_>, dir: &std::path::Path) -> Result<Tree, TaskError> {
        let e = Engine::create(
            dir,
            cx.env.storage.clone(),
            self.build_cap,
            cx.env.sink.clone(),
            Tuning::default(),
        )
        .or_fail("create")?;
        let tree = e.create_tree_unlogged().or_fail("create tree")?;
        let mut s = self.sampler();
        let mut keep = Vec::with_capacity(usize::try_from(2 * self.edges / SAMPLE).unwrap_or(0));
        let mut stored = 0;
        for edge in 0..self.edges {
            let (ks, n) = self.entries(&mut s, edge);
            let puts = [
                Put {
                    tree,
                    key: &ks[0],
                    value: Some(&[]),
                    stamp: 0,
                },
                Put {
                    tree,
                    key: &ks[1],
                    value: Some(&[]),
                    stamp: 0,
                },
            ];
            e.apply_unlogged(&puts[..n]).or_fail("insert")?;
            stored += n as u64;
            if edge % SAMPLE == 0 {
                keep.extend(&ks[..n]);
            }
        }
        e.write_dirty().or_fail("write dirty pages")?;
        e.sync_data().or_fail("sync")?;
        let r = e.check().or_fail("integrity check")?;
        if !r.problems.is_empty() {
            return Err(wrong(format!("integrity check: {:?}", r.problems)));
        }
        let entries = r
            .trees
            .iter()
            .find(|t| t.id == tree.id())
            .map(|t| t.entries);
        // Keys repeat only for a repeated (node, type, neighbour, edge),
        // which distinct edge ids exclude.
        expect_eq("entries of the built tree", entries, Some(stored))?;
        e.close().or_fail("close")?;
        self.keys = keep;
        Ok(tree)
    }

    /// The pool page buffers for `share` % of the data pages.
    fn share_cap(&self, cx: &Cx<'_>, dir: &std::path::Path) -> Result<u64, TaskError> {
        let e = Engine::open(
            dir,
            cx.env.storage.clone(),
            64 << 20,
            cx.env.sink.clone(),
            Tuning::default(),
        )
        .or_fail("open")?;
        let pages = e.page_count();
        e.close().or_fail("close")?;
        cap_for((pages * self.share).div_ceil(100)).or_fail("cap")
    }

    fn data_file(cx: &Cx<'_>) -> std::path::PathBuf {
        cx.env.dir.join("db").join("data-1")
    }

    /// Fills the pool as the laboratory did: a full scan, then the gets of
    /// a uniform pick sequence.
    fn warm(&mut self) -> Result<(), TaskError> {
        let (e, tree) = (self.engine()?, self.tree()?);
        e.scan_prefix(tree, &[], |_, _| true).or_fail("scan")?;
        let mut out = Vec::new();
        for i in super::picks(PICKS, self.keys.len(), 7) {
            e.get(tree, &self.keys[i as usize], &mut out)
                .or_fail("get")?;
        }
        Ok(())
    }

    /// The expected entries of a scan of each pick's prefix, counted over
    /// the generator's edges.
    fn scan_oracle(&self) -> Vec<u32> {
        let mut want: HashMap<[u8; 13], u32> = HashMap::new();
        for &i in &self.picks {
            want.insert(self.scan_of(&self.keys[i as usize]), 0);
        }
        let mut s = self.sampler();
        for edge in 0..self.edges {
            let (ks, n) = self.entries(&mut s, edge);
            for k in &ks[..n] {
                if let Some(c) = want.get_mut(&self.scan_of(k)) {
                    *c += 1;
                }
            }
        }
        self.picks
            .iter()
            .map(|&i| want[&self.scan_of(&self.keys[i as usize])])
            .collect()
    }

    /// The prefixes that the scan of key `k` reads.
    fn prefixes(&self, k: &[u8; 29]) -> ([[u8; 13]; 3], usize) {
        let mut all = [self.scan_of(k); 3];
        if self.kind != Kind::Adjacency {
            return (all, 1);
        }
        (all[1][8], all[2][8]) = (1, UND);
        (all, 3)
    }

    fn take_leaves(&mut self) -> Result<(), TaskError> {
        let (e, tree) = (self.engine()?, self.tree()?);
        let mut leaves = Vec::new();
        for i in super::picks(LEAVES, self.keys.len(), 5) {
            let k = self.keys[i as usize];
            leaves.push((e.leaf_image(tree, &k).or_fail("leaf image")?, k));
        }
        let mut counts = Vec::with_capacity(leaves.len());
        for (img, k) in &leaves {
            let n = leaf_count(img).ok_or_else(|| wrong("a malformed leaf image"))?;
            let mut buf = Vec::new();
            expect_eq("key in its leaf", leaf_get(img, k, &mut buf), Some(true))?;
            counts.push(n);
        }
        self.leaves = leaves;
        self.leaf_entries = counts;
        Ok(())
    }

    /// The next `n` positions of a cycle of `len`.
    fn cycle(&mut self, n: u64, len: usize) -> std::ops::Range<usize> {
        let start = self.at;
        self.at = (self.at + usize::try_from(n).unwrap_or(usize::MAX)) % len.max(1);
        start..start + usize::try_from(n).unwrap_or(0)
    }
}

impl Bench for BtreeBench {
    fn publish_metrics(&self) {
        super::publish_engine(self.engine.as_ref());
    }

    /// rmp #269: the leaf benchmarks read leaf images held in memory
    /// (their engine stays idle); the cycle's position is the only state a
    /// batch moves, and `prepare` leaves it at 0. The others write, or
    /// read through a pool that may evict.
    fn reusable(&self) -> bool {
        matches!(
            self.kind,
            Kind::LeafSearch | Kind::LeafDecode | Kind::LeafEncode
        )
    }

    fn rewind(&mut self) {
        self.at = 0;
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let dir = cx.env.dir.join("db");
        std::fs::create_dir_all(&dir).or_fail("create db directory")?;
        if self.kind == Kind::Build {
            let e = Engine::create(
                &dir,
                cx.env.storage.clone(),
                self.build_cap,
                cx.env.sink.clone(),
                Tuning::default(),
            )
            .or_fail("create")?;
            self.tree = Some(e.create_tree_unlogged().or_fail("create tree")?);
            self.engine = Some(e);
            self.edge_gen = Some(self.sampler());
            // The check: the first 1 000 edges, then every key read back.
            let d = self.run(cx, 1_000)?;
            self.after(cx, 1_000, d)?;
            return Ok(format!(
                "2000 keys of the first 1000 edges found, digest {:016x}",
                d.result
            ));
        }
        let tree = self.build_all(cx, &dir)?;
        let cap = self.share_cap(cx, &dir)?;
        let e = Engine::open(
            &dir,
            cx.env.storage.clone(),
            cap,
            cx.env.sink.clone(),
            Tuning::default(),
        )
        .or_fail("open")?;
        let tree = e
            .tree(tree.id())
            .or_fail("tree")?
            .ok_or_else(|| wrong("the built tree is missing"))?;
        self.engine = Some(e);
        self.tree = Some(tree);
        self.warm()?;
        self.picks = super::picks(PICKS, self.keys.len(), 11);
        let check = match self.kind {
            Kind::Build => unreachable!("handled above"),
            Kind::Insert => {
                // New edges beyond the built ones, from a generator moved
                // past the build's draws (the laboratory's `new_keys`).
                let mut s = self.sampler();
                for _ in 0..self.edges {
                    Self::edge_keys(&mut s, 0);
                }
                self.edge_gen = Some(s);
                self.next_edge = self.edges;
                let d = self.run(cx, 100)?;
                self.after(cx, 100, d)?;
                format!("100 new keys found after insert, digest {:016x}", d.result)
            }
            Kind::Seek => {
                let mut out = Vec::new();
                let (e, tree) = (self.engine()?, self.tree()?);
                let mut hits = 0u64;
                for &i in &self.picks {
                    hits += u64::from(
                        e.get(tree, &self.keys[i as usize], &mut out)
                            .or_fail("get")?,
                    );
                }
                expect_eq("stored keys found", hits, PICKS)?;
                format!("{PICKS} of {PICKS} sampled keys found")
            }
            Kind::Scan | Kind::Adjacency => {
                self.scan_counts = self.scan_oracle();
                let (e, tree) = (self.engine()?, self.tree()?);
                let mut total = 0u64;
                for (j, &i) in self.picks.iter().enumerate() {
                    let mut n = 0u32;
                    let (prefixes, all) = self.prefixes(&self.keys[i as usize]);
                    for p in &prefixes[..all] {
                        e.scan_prefix(tree, p, |_, _| {
                            n += 1;
                            true
                        })
                        .or_fail("scan")?;
                    }
                    expect_eq("entries of a prefix scan", n, self.scan_counts[j])?;
                    total += u64::from(n);
                }
                let what = match (self.kind, self.mix) {
                    (Kind::Scan, _) => "",
                    (_, Mix::Directed) => " in 3 directions, directed edges",
                    (_, Mix::Undirected) => " in 3 directions, undirected edges",
                    (_, Mix::Mixed) => " in 3 directions, mixed edges",
                };
                format!("{PICKS} prefix scans{what}, {total} entries, as the generator counts")
            }
            Kind::LeafSearch | Kind::LeafDecode | Kind::LeafEncode => {
                self.take_leaves()?;
                let mut digest = Vec::new();
                for (img, _) in &self.leaves {
                    let (mut buf, mut orig, mut again) = (Vec::new(), Vec::new(), Vec::new());
                    let n = leaf_decode(img, &mut buf, |k| orig.extend_from_slice(k))
                        .ok_or_else(|| wrong("a malformed leaf image"))?;
                    let m = self
                        .codec
                        .reencode(img)
                        .ok_or_else(|| wrong("a leaf that does not fit again"))?;
                    let k = leaf_decode(self.codec.output(), &mut buf, |k| {
                        again.extend_from_slice(k)
                    })
                    .ok_or_else(|| wrong("a malformed re-encoded leaf"))?;
                    expect_eq("entries decoded, re-encoded, decoded again", (m, k), (n, n))?;
                    expect_eq("keys of the re-encoded leaf", fnv(&again), fnv(&orig))?;
                    digest.extend_from_slice(&orig);
                }
                let entries: usize = self.leaf_entries.iter().sum();
                cx.run.log(&format!(
                    "micro: {entries} entries in the leaves, keys digest {:016x}",
                    fnv(&digest)
                ));
                format!(
                    "{} leaves: each holds its key and re-encodes identically",
                    self.leaves.len()
                )
            }
        };
        Ok(format!(
            "{check}; nodes={} edges={} dist={} share={}",
            self.nodes,
            self.edges,
            if self.zipf { "zipf" } else { "uniform" },
            self.share
        ))
    }

    fn before(&mut self, cx: &Cx<'_>, _batch: u64) -> Result<(), TaskError> {
        if self.cold {
            evict(&Self::data_file(cx))?;
        }
        Ok(())
    }

    fn run(&mut self, _cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        match self.kind {
            Kind::Build | Kind::Insert => {
                let tree = self.tree()?;
                let mut s = self
                    .edge_gen
                    .take()
                    .ok_or_else(|| TaskError::Fatal("no generator".into()))?;
                self.written.clear();
                let mut digest = 0u64;
                let e = self
                    .engine
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                for _ in 0..batch {
                    let ks = Self::edge_keys(&mut s, self.next_edge);
                    self.next_edge += 1;
                    if self.kind == Kind::Build {
                        // One edge per batch: its two entries.
                        let puts = [
                            Put {
                                tree,
                                key: &ks[0],
                                value: Some(&[]),
                                stamp: 0,
                            },
                            Put {
                                tree,
                                key: &ks[1],
                                value: Some(&[]),
                                stamp: 0,
                            },
                        ];
                        e.apply_unlogged(black_box(&puts)).or_fail("insert")?;
                        self.written.extend(ks);
                        digest ^= fnv(&ks[0]) ^ fnv(&ks[1]).rotate_left(1);
                    } else {
                        let puts = [Put {
                            tree,
                            key: &ks[0],
                            value: Some(&[]),
                            stamp: 0,
                        }];
                        e.apply_unlogged(black_box(&puts)).or_fail("insert")?;
                        self.written.push(ks[0]);
                        digest ^= fnv(&ks[0]);
                    }
                }
                self.edge_gen = Some(s);
                Ok(Done {
                    ops: batch,
                    result: digest,
                })
            }
            Kind::Seek => {
                let r = self.cycle(batch, self.picks.len());
                let e = self
                    .engine
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let tree = self.tree()?;
                let mut hits = 0u64;
                let n = self.picks.len();
                for j in r {
                    let k = &self.keys[self.picks[j % n] as usize];
                    hits += u64::from(e.get(tree, black_box(k), &mut self.buf).or_fail("get")?);
                }
                Ok(Done {
                    ops: batch,
                    result: hits,
                })
            }
            Kind::Scan => {
                let r = self.cycle(batch, self.picks.len());
                let (e, tree) = (self.engine()?, self.tree()?);
                let mut found = 0u64;
                let n = self.picks.len();
                for j in r {
                    let k = &self.keys[self.picks[j % n] as usize];
                    e.scan_prefix(tree, &k[..13], |k, _| {
                        black_box(k);
                        found += 1;
                        true
                    })
                    .or_fail("scan")?;
                }
                Ok(Done {
                    ops: batch,
                    result: found,
                })
            }
            Kind::Adjacency => {
                let r = self.cycle(batch, self.picks.len());
                let (e, tree) = (self.engine()?, self.tree()?);
                let mut found = 0u64;
                let n = self.picks.len();
                for j in r {
                    let k = &self.keys[self.picks[j % n] as usize];
                    let (prefixes, all) = self.prefixes(k);
                    for p in &prefixes[..all] {
                        e.scan_prefix(tree, p, |k, _| {
                            black_box(k);
                            found += 1;
                            true
                        })
                        .or_fail("scan")?;
                    }
                }
                Ok(Done {
                    ops: batch,
                    result: found,
                })
            }
            Kind::LeafSearch => {
                let r = self.cycle(batch, self.leaves.len());
                let n = self.leaves.len();
                let mut hits = 0u64;
                for j in r {
                    let (img, k) = &self.leaves[j % n];
                    hits += u64::from(leaf_get(black_box(img), k, &mut self.buf) == Some(true));
                }
                Ok(Done {
                    ops: batch,
                    result: hits,
                })
            }
            Kind::LeafDecode => {
                let r = self.cycle(batch, self.leaves.len());
                let n = self.leaves.len();
                let mut entries = 0u64;
                for j in r {
                    let (img, _) = &self.leaves[j % n];
                    let m = leaf_decode(black_box(img), &mut self.buf, |k| {
                        black_box(k);
                    })
                    .ok_or_else(|| wrong("a malformed leaf image"))?;
                    entries += m as u64;
                }
                Ok(Done {
                    ops: entries,
                    result: entries,
                })
            }
            Kind::LeafEncode => {
                let r = self.cycle(batch, self.leaves.len());
                let n = self.leaves.len();
                let mut entries = 0u64;
                for j in r {
                    let (img, _) = &self.leaves[j % n];
                    let m = self
                        .codec
                        .reencode(black_box(img))
                        .ok_or_else(|| wrong("a leaf that does not fit again"))?;
                    black_box(self.codec.output());
                    entries += m as u64;
                }
                Ok(Done {
                    ops: batch,
                    result: entries,
                })
            }
        }
    }

    fn after(&mut self, _cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        let b = usize::try_from(batch).unwrap_or(usize::MAX);
        match self.kind {
            Kind::Build | Kind::Insert => {
                let (e, tree) = (self.engine()?, self.tree()?);
                let mut out = Vec::new();
                for k in &self.written {
                    if !e.get(tree, k, &mut out).or_fail("get")? {
                        return Err(wrong("a key inserted by the batch is not found"));
                    }
                }
                Ok(())
            }
            Kind::Seek => expect_eq("stored keys found", done.result, batch),
            Kind::LeafSearch => expect_eq("keys found in their leaves", done.result, batch),
            Kind::Scan | Kind::Adjacency => {
                // The batch ended at `self.at`; it started `batch` before.
                let n = self.scan_counts.len();
                let start = (self.at + n - b % n) % n;
                let want: u64 = (0..b)
                    .map(|j| u64::from(self.scan_counts[(start + j) % n]))
                    .sum();
                expect_eq("entries of the batch's prefix scans", done.result, want)
            }
            Kind::LeafDecode | Kind::LeafEncode => {
                let n = self.leaf_entries.len();
                let start = (self.at + n - b % n) % n;
                let want: u64 = (0..b)
                    .map(|j| self.leaf_entries[(start + j) % n] as u64)
                    .sum();
                expect_eq("entries of the batch's leaves", done.result, want)
            }
        }
    }
}
