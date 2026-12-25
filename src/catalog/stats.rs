//! Statistics (TS-17 Statistics): node counts per label, edge counts per
//! `(label, edge type, direction)` with the label on one side, per graph,
//! and entry counts, distinct-key counts and update counters per ONLINE
//! index ([`crate::index`]).
//!
//! - **In memory**, changed by the committer when it applies a commit
//!   (TS-16 step 6; [`super::Effects`]), under the commit latch. A label
//!   added to or removed from a node changes that label's edge counts by
//!   every adjacency entry of the node that the commit neither creates nor
//!   deletes, read from the node's degree entries when it is dense, else
//!   from its adjacency prefix of fewer than
//!   [`crate::storage::graph::degree::DEGREE_THRESHOLD`] entries; edges the commit
//!   creates or deletes count with the node's labels after or before it
//!   ([`crate::storage::graph::stats_delta`]).
//! - **Logged** by each commit that changes them: its delta, the graphs
//!   and indexes it drops and its commit timestamp, as `STATS_DELTA`
//!   records of its batch ([`records`]; TS-09 Records), undone with it.
//! - **Saved** by each checkpoint before its step 1 ([`save`]): one
//!   internal batch, built under the commit latch, writes the counts that
//!   changed since the last save to the statistics tree, with S, the last
//!   commit timestamp applied, and a `STATS_DELTA` marker that carries S;
//!   the checkpoint waits until its group is durable, so its images lie
//!   below the redo point (TS-11). The tree is unstamped (TS-06).
//! - **Recovered** at open with no recount: recovery collects the
//!   `STATS_DELTA` records from the redo point to the WAL end ([`Replay`]);
//!   a marker discards what it collected before it, since those commits
//!   are at or below its S. Open loads the tree ([`load`]) and adds what
//!   remains ([`Replay::apply`]), every commit above S exactly once: the
//!   redo principle of ARIES (C. Mohan et al., ACM TODS 17(1), 1992), in
//!   which a logged change is redone iff the state's recorded log position
//!   is below it, with S as the statistics tree's position.
//! - **Distinct keys** are not maintained by commits: each commit adds its
//!   index entry changes to the index's update counter, and the background
//!   job ([`crate::index::refresh_distinct`]) recounts the distinct keys of
//!   an index at a snapshot once the counter exceeds 50 plus a tenth of
//!   its entries, PostgreSQL's autovacuum rule for ANALYZE. They are exact
//!   at the job's snapshot, not at every commit.
//!
//! **Statistics tree** (tree [`super::STATS_TREE`]). Key `N`, graph,
//! label → count; key `E`, graph, label, edge type, direction → count;
//! key `I`, graph, index, distinct flag (1 byte) → count of the index's
//! entries (flag 0) or distinct keys (flag 1); key `U`, graph, index →
//! the index's update counter; key `T` → the last commit timestamp the
//! counts include. Integers in keys are 8 bytes big-endian (the direction
//! 1 byte), counts and the timestamp 8 bytes little-endian.
//!
//! **`STATS_DELTA` items** ([`records`]): a statistic's key as in the tree
//! followed by its change (`i64`, little-endian); `G` and a graph, a
//! dropped graph; `X` and an index, a dropped index. Integers in keys are
//! big-endian.

use std::collections::{BTreeMap, BTreeSet};

use super::STATS_TREE;
use crate::storage::btree::{Write, WriteState};
use crate::storage::engine::Core;
use crate::storage::error::{Error, Result};
use crate::storage::wal::record::{Encoded, STATS_ITEMS_MAX};

#[cfg(test)]
mod tests;

const NODES: u8 = b'N';
const EDGES: u8 = b'E';
const INDEX: u8 = b'I';
const UPDATES: u8 = b'U';
const DROP_GRAPH: u8 = b'G';
const DROP_INDEX: u8 = b'X';
const TS_KEY: &[u8] = b"T";

/// The update counter of an index exceeds this plus a tenth of its entries
/// before the background job recounts its distinct keys: PostgreSQL's
/// `autovacuum_analyze_threshold` (50) and
/// `autovacuum_analyze_scale_factor` (0.1), whose autovacuum analyzes a
/// table once its changes since the last ANALYZE exceed `50 + 0.1 ×
/// reltuples` (R-PG @ `71e406c` `src/backend/postmaster/autovacuum.c:3274,
/// 3303, 3331`; `src/backend/utils/misc/postgresql.conf.sample:742, 747`).
pub(crate) const DISTINCT_BASE_THRESHOLD: u64 = 50;

/// Whether an index of `entries` entries with update counter `updates` is
/// due for a distinct-key recount ([`DISTINCT_BASE_THRESHOLD`]).
pub(crate) fn distinct_due(updates: u64, entries: u64) -> bool {
    updates > DISTINCT_BASE_THRESHOLD + entries / 10
}

/// One statistic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StatKey {
    /// The nodes of `graph` with `label`.
    Nodes {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The label token.
        label: u64,
    },
    /// The edges of `graph` of type `ty` whose endpoint on side `dir`
    /// (0: the source, OUT; 1: the target, IN) has `label`; with side 2
    /// (UND), the endpoints with `label` of undirected edges, so an edge
    /// between two of them counts twice.
    Edges {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The label token.
        label: u64,
        /// The edge-type token.
        ty: u64,
        /// The side of the labelled endpoint.
        dir: u8,
    },
    /// The entries of index `index` of `graph`, or, with `distinct`, its
    /// distinct keys (TS-17; [`crate::index::prefix_of`]) at its last
    /// recount ([`crate::index::refresh_distinct`]).
    Index {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The index's catalog object identifier.
        index: u64,
        /// Distinct keys rather than entries.
        distinct: bool,
    },
    /// The entries index `index` of `graph` gained or lost since its last
    /// distinct-key recount: the job's trigger.
    Updates {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The index's catalog object identifier.
        index: u64,
    },
}

impl StatKey {
    /// The graph the statistic counts in.
    pub(crate) fn graph(&self) -> u64 {
        match *self {
            StatKey::Nodes { graph, .. }
            | StatKey::Edges { graph, .. }
            | StatKey::Index { graph, .. }
            | StatKey::Updates { graph, .. } => graph,
        }
    }

    /// Whether every commit keeps the statistic exact: node, edge and
    /// index-entry counts. Distinct keys and update counters follow the
    /// background job.
    pub(crate) fn is_exact(&self) -> bool {
        matches!(
            self,
            StatKey::Nodes { .. }
                | StatKey::Edges { .. }
                | StatKey::Index {
                    distinct: false,
                    ..
                }
        )
    }

    /// The index the statistic counts, if any.
    fn index(&self) -> Option<u64> {
        match *self {
            StatKey::Index { index, .. } | StatKey::Updates { index, .. } => Some(index),
            _ => None,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut k = Vec::with_capacity(26);
        match *self {
            StatKey::Nodes { graph, label } => {
                k.push(NODES);
                k.extend_from_slice(&graph.to_be_bytes());
                k.extend_from_slice(&label.to_be_bytes());
            }
            StatKey::Edges {
                graph,
                label,
                ty,
                dir,
            } => {
                k.push(EDGES);
                k.extend_from_slice(&graph.to_be_bytes());
                k.extend_from_slice(&label.to_be_bytes());
                k.extend_from_slice(&ty.to_be_bytes());
                k.push(dir);
            }
            StatKey::Index {
                graph,
                index,
                distinct,
            } => {
                k.push(INDEX);
                k.extend_from_slice(&graph.to_be_bytes());
                k.extend_from_slice(&index.to_be_bytes());
                k.push(u8::from(distinct));
            }
            StatKey::Updates { graph, index } => {
                k.push(UPDATES);
                k.extend_from_slice(&graph.to_be_bytes());
                k.extend_from_slice(&index.to_be_bytes());
            }
        }
        k
    }

    /// The length of an encoded key that starts with `tag`.
    fn encoded_len(tag: u8) -> Option<usize> {
        match tag {
            NODES | UPDATES => Some(17),
            EDGES => Some(26),
            INDEX => Some(18),
            _ => None,
        }
    }

    fn decode(k: &[u8]) -> Option<StatKey> {
        let be = |at: usize| Some(u64::from_be_bytes(k.get(at..at + 8)?.try_into().ok()?));
        match (k.first(), k.len()) {
            (Some(&NODES), 17) => Some(StatKey::Nodes {
                graph: be(1)?,
                label: be(9)?,
            }),
            (Some(&EDGES), 26) => Some(StatKey::Edges {
                graph: be(1)?,
                label: be(9)?,
                ty: be(17)?,
                dir: k[25],
            }),
            (Some(&INDEX), 18) if k[17] <= 1 => Some(StatKey::Index {
                graph: be(1)?,
                index: be(9)?,
                distinct: k[17] == 1,
            }),
            (Some(&UPDATES), 17) => Some(StatKey::Updates {
                graph: be(1)?,
                index: be(9)?,
            }),
            _ => None,
        }
    }
}

/// Changes of statistics, by key.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Delta(BTreeMap<StatKey, i64>);

impl Delta {
    /// Adds `d` to statistic `k`.
    pub(crate) fn add(&mut self, k: StatKey, d: i64) {
        let e = self.0.entry(k).or_insert(0);
        *e += d;
        if *e == 0 {
            self.0.remove(&k);
        }
    }

    /// Adds every change of `other`.
    pub(crate) fn merge(&mut self, other: &Delta) {
        for (k, d) in &other.0 {
            self.add(*k, *d);
        }
    }

    /// The statistics it changes: at most this many entries are added to
    /// [`Stats`] when it is applied.
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// The `STATS_DELTA` item bodies of a commit (TS-09 Records): its changes
/// `d`, then the graphs `graphs` and indexes `indexes` it drops, in that
/// order, which is the order [`super::Effects::publish`] applies them in.
/// Each body holds at most [`STATS_ITEMS_MAX`] bytes, so that its record
/// is at most a record's longest length; a delta of many statistics takes
/// several records, each with the commit timestamp. Empty when the commit
/// changes no statistic.
pub(crate) fn records(d: &Delta, graphs: &[u64], indexes: &[u64]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut cur = Vec::new();
    let mut push = |item: &[u8], cur: &mut Vec<u8>| {
        if cur.len() + item.len() > STATS_ITEMS_MAX {
            out.push(std::mem::take(cur));
        }
        cur.extend_from_slice(item);
    };
    let mut item = Vec::with_capacity(34);
    for (k, v) in &d.0 {
        item.clear();
        item.extend_from_slice(&k.encode());
        item.extend_from_slice(&v.to_le_bytes());
        push(&item, &mut cur);
    }
    for (tag, ids) in [(DROP_GRAPH, graphs), (DROP_INDEX, indexes)] {
        for id in ids {
            item.clear();
            item.push(tag);
            item.extend_from_slice(&id.to_be_bytes());
            push(&item, &mut cur);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// What recovery collects from the `STATS_DELTA` records between the redo
/// point and the WAL end (TS-13 step 6): the changes of the commits after
/// the last save marker among them, summed, and the graphs and indexes
/// they drop. Its size is that of the statistics, one entry per statistic
/// changed, whatever the number of commits.
///
/// The sum is exact: identifiers are never reused (TS-07), so no change of
/// a dropped graph or index follows its drop, and adding every change
/// before removing the dropped ones gives the counts that applying them
/// commit by commit gives.
#[derive(Debug, Default)]
pub(crate) struct Replay {
    delta: Delta,
    graphs: BTreeSet<u64>,
    indexes: BTreeSet<u64>,
    /// The S of the last save marker read.
    saved: Option<u64>,
    /// The lowest commit timestamp collected since that marker.
    min_ts: Option<u64>,
    /// Records of commits collected since that marker.
    records: u64,
}

impl Replay {
    /// Adds one `STATS_DELTA` record: a save marker (`saved`) at S `ts`
    /// discards what was collected, since every commit logged before it is
    /// at or below S; a commit's record at `ts` adds its items.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for malformed items, a marker with items, or a
    /// commit at or below the marker before it.
    pub(crate) fn add(&mut self, saved: bool, ts: u64, items: &[u8]) -> Result<()> {
        let bad = |what: &str| Error::Corruption(format!("STATS_DELTA at {ts}: {what}"));
        if saved {
            if !items.is_empty() {
                return Err(bad("a save marker with items"));
            }
            *self = Replay {
                saved: Some(ts),
                ..Replay::default()
            };
            return Ok(());
        }
        if self.saved.is_some_and(|s| ts <= s) {
            return Err(bad("a commit at or below the save before it"));
        }
        if self.min_ts.is_none() {
            self.min_ts = Some(ts);
        }
        self.records += 1;
        let mut at = 0;
        while at < items.len() {
            let tag = items[at];
            if tag == DROP_GRAPH || tag == DROP_INDEX {
                let id = items
                    .get(at + 1..at + 9)
                    .ok_or_else(|| bad("a truncated drop"))?;
                let id = u64::from_be_bytes(id.try_into().expect("8 bytes"));
                if tag == DROP_GRAPH {
                    self.graphs.insert(id);
                } else {
                    self.indexes.insert(id);
                }
                at += 9;
                continue;
            }
            let n = StatKey::encoded_len(tag).ok_or_else(|| bad("an unknown item"))?;
            let (Some(k), Some(v)) = (items.get(at..at + n), items.get(at + n..at + n + 8)) else {
                return Err(bad("a truncated item"));
            };
            let k = StatKey::decode(k).ok_or_else(|| bad("a malformed key"))?;
            self.delta
                .add(k, i64::from_le_bytes(v.try_into().expect("8 bytes")));
            at += n + 8;
        }
        Ok(())
    }

    /// Records of commits collected after the last marker.
    pub(crate) fn records(&self) -> u64 {
        self.records
    }

    /// Adds what was collected to `st`, loaded from the statistics tree,
    /// whose S must be the last marker's and below every commit collected.
    /// Without a marker, S must be `checkpoint`, the commit timestamp of
    /// `CONTROL`: a checkpoint saves the statistics at its redo point and
    /// writes the same timestamp there. A data file of another moment or
    /// of another database holds another S (rmp #476).
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] when the tree's S contradicts the records or
    /// `CONTROL`.
    pub(crate) fn apply(self, st: &mut Stats, checkpoint: u64) -> Result<()> {
        if self.saved.is_none() && st.saved_ts != checkpoint {
            return Err(Error::Corruption(format!(
                "the data file holds the state of commit {}, CONTROL that of commit {checkpoint}: \
                 they are of different moments or databases",
                st.saved_ts
            )));
        }
        if self.saved.is_some_and(|s| s != st.saved_ts)
            || self.min_ts.is_some_and(|m| m <= st.saved_ts)
        {
            return Err(Error::Corruption(format!(
                "the statistics tree holds S {}, the WAL's statistics records a save at {:?} \
                 and a lowest commit {:?}",
                st.saved_ts, self.saved, self.min_ts
            )));
        }
        st.apply(&self.delta);
        for g in &self.graphs {
            st.remove_graph(*g);
        }
        for i in &self.indexes {
            st.remove_index(*i);
        }
        Ok(())
    }
}

/// Bytes charged for one entry of the statistics map, in [`Stats`]'s
/// counts or in its saved copy (TS-08 Caches, design D13): a `StatKey` and
/// its count (40 bytes) in a `BTreeMap` leaf of 11 slots, at its lowest
/// fill of 5 entries after removals, with the inner nodes above it.
/// `catalog::tests` measures the heap of maps built and thinned this way
/// against this charge.
pub(crate) const STAT_ENTRY: u64 = 128;

/// The statistics of an open database.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    /// The counts of the commits applied, without zeros.
    counts: BTreeMap<StatKey, u64>,
    /// What the statistics tree holds.
    saved: BTreeMap<StatKey, u64>,
    /// The commit timestamp the statistics tree holds.
    saved_ts: u64,
}

impl Stats {
    /// Every non-zero statistic.
    pub(crate) fn counts(&self) -> &BTreeMap<StatKey, u64> {
        &self.counts
    }

    /// Every non-zero statistic that each commit keeps exact
    /// ([`StatKey::is_exact`]): what an exact recount gives
    /// ([`crate::storage::graph::recount`]).
    pub(crate) fn exact(&self) -> BTreeMap<StatKey, u64> {
        self.counts
            .iter()
            .filter(|(k, _)| k.is_exact())
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    /// Entries held, in the counts and in the saved copy; each is charged
    /// [`STAT_ENTRY`].
    pub(crate) fn entries(&self) -> usize {
        self.counts.len() + self.saved.len()
    }

    /// The count of statistic `k`.
    pub(crate) fn get(&self, k: &StatKey) -> u64 {
        self.counts.get(k).copied().unwrap_or(0)
    }

    /// Records a distinct-key recount of index `index` of `graph`:
    /// `distinct` keys, after `seen` updates, the counter's value when the
    /// recount began. Updates counted since stay counted; those committed
    /// before the recount's snapshot became visible and not yet counted
    /// are forgotten, as PostgreSQL's ANALYZE forgets the changes made
    /// while it ran when it resets its counter (R-PG @ `71e406c`
    /// `src/backend/utils/activity/pgstat_relation.c:398-405`).
    pub(crate) fn set_distinct(&mut self, graph: u64, index: u64, distinct: u64, seen: u64) {
        let k = StatKey::Index {
            graph,
            index,
            distinct: true,
        };
        match distinct {
            0 => self.counts.remove(&k),
            n => self.counts.insert(k, n),
        };
        let u = StatKey::Updates { graph, index };
        match self.get(&u).saturating_sub(seen) {
            0 => self.counts.remove(&u),
            n => self.counts.insert(u, n),
        };
    }

    /// The commit timestamp the statistics tree holds (tests).
    #[cfg(test)]
    pub(crate) fn saved_ts(&self) -> u64 {
        self.saved_ts
    }

    /// Applies the changes of a commit. It runs under the commit latch and
    /// never panics: a count that would go below zero is wrong, so it is
    /// clamped to zero, and the integrity check reports the drift by
    /// comparing the statistics with a recount
    /// ([`crate::storage::engine::Engine::check_graphs`]; Neo4j's
    /// consistency checker reports an inconsistent count the same way,
    /// R-NEO `community/record-storage-engine/.../consistency/checker/CountsState.java:217-229`).
    pub(crate) fn apply(&mut self, d: &Delta) {
        for (k, v) in &d.0 {
            let old = self.counts.get(k).copied().unwrap_or(0);
            match old.checked_add_signed(*v).unwrap_or(0) {
                0 => {
                    self.counts.remove(k);
                }
                n => {
                    self.counts.insert(*k, n);
                }
            }
        }
    }

    /// Removes every statistic of `graph`, which a commit dropped.
    pub(crate) fn remove_graph(&mut self, graph: u64) {
        self.counts.retain(|k, _| k.graph() != graph);
    }

    /// Removes the statistics of index `index`, which a commit dropped.
    pub(crate) fn remove_index(&mut self, index: u64) {
        self.counts.retain(|k, _| k.index() != Some(index));
    }

    /// Replaces the counts (tests that damage them).
    #[cfg(test)]
    pub(crate) fn replace(&mut self, counts: BTreeMap<StatKey, u64>) {
        self.counts = counts;
    }

    /// Records that the statistics tree now holds the counts, at commit
    /// timestamp `ts`.
    pub(crate) fn mark_saved(&mut self, ts: u64) {
        // The old copy goes before the new one is built, so the two never
        // coexist beyond the charge ([`save`]).
        self.saved.clear();
        self.saved.extend(self.counts.iter().map(|(k, v)| (*k, *v)));
        self.saved_ts = ts;
    }

    /// The changes a save at commit timestamp `ts` writes: the counts that
    /// differ from the tree's, the removed ones as deletes, and the
    /// timestamp. Empty when nothing differs.
    pub(crate) fn changes(&self, ts: u64) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        for (k, v) in &self.counts {
            if self.saved.get(k) != Some(v) {
                out.push((k.encode(), Some(v.to_le_bytes().to_vec())));
            }
        }
        for k in self.saved.keys() {
            if !self.counts.contains_key(k) {
                out.push((k.encode(), None));
            }
        }
        if !out.is_empty() || ts != self.saved_ts {
            out.push((TS_KEY.to_vec(), Some(ts.to_le_bytes().to_vec())));
        }
        out.sort();
        out
    }
}

/// The bytes charged for a change of the statistics map from `before` to
/// `after` entries ([`STAT_ENTRY`] each).
pub(crate) fn entries_delta(before: usize, after: usize) -> i64 {
    (after as i64 - before as i64) * STAT_ENTRY as i64
}

/// Loads the statistics tree (TS-13 step 7).
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed entry or a missing tree; storage
/// errors.
pub(crate) fn load(core: &Core) -> Result<Stats> {
    let store = core.store();
    let tree = store.tree(STATS_TREE)?.ok_or_else(|| {
        core.health
            .fail(Error::Corruption("the statistics tree is missing".into()))
    })?;
    let mut st = Stats::default();
    let mut bad = false;
    store.scan_prefix(tree, b"", |k, v| {
        let value = <[u8; 8]>::try_from(v).ok().map(u64::from_le_bytes);
        match (k == TS_KEY, StatKey::decode(k), value) {
            (true, _, Some(ts)) => st.saved_ts = ts,
            (false, Some(key), Some(n)) if n > 0 => {
                st.saved.insert(key, n);
            }
            _ => bad = true,
        }
        true
    })?;
    if bad {
        return Err(core
            .health
            .fail(Error::Corruption("malformed statistics entry".into())));
    }
    st.counts = st.saved.clone();
    Ok(st)
}

/// Makes the reserve of unused pages cover a statistics save (TS-11 step
/// 1), before the commit latch is taken: a few splits and trunks. The
/// reserve is not a bound (TS-05); an overrun extends the file under the
/// latch.
///
/// # Errors
///
/// ENOSPC, with nothing changed.
pub(crate) fn reserve(core: &Core) -> Result<()> {
    let n = core.catalog.stats().counts.len() as u64;
    core.data.ensure(4 + n / 128)
}

/// Saves the statistics (TS-11 step 1) under the commit latch `st`: the
/// changes since the last save, with S, the last commit timestamp applied,
/// and a `STATS_DELTA` save marker at S ([`Replay`]), as one internal batch
/// that joins the open WAL group without a timestamp (TS-09 Members). `before` runs once there is something to save, before
/// any page changes; an error it returns ends the save. Returns whether a
/// batch joined.
///
/// # Errors
///
/// Errors of `before`; ENOSPC or [`Error::MemoryLimit`], undone, with the
/// database usable; any other error, undone, with the database unusable.
pub(crate) fn save(
    core: &Core,
    st: &mut WriteState,
    before: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    core.health.check()?;
    let store = core.store();
    let tree = store.tree(STATS_TREE)?.ok_or_else(|| {
        core.health
            .fail(Error::Corruption("the statistics tree is missing".into()))
    })?;
    let ts = st.log_ref().counters.commit_ts;
    let mut stats = core.catalog.stats();
    let changes = stats.changes(ts);
    if changes.is_empty() {
        return Ok(false);
    }
    before()?;
    // The saved copy becomes as large as the counts: its growth is charged
    // before any page changes (TS-08 Caches).
    let before_entries = stats.entries();
    let growth = stats.counts.len().saturating_sub(stats.saved.len()) as u64 * STAT_ENTRY;
    let grant = (growth > 0)
        .then(|| core.pool.reserve(growth))
        .transpose()?;
    let batch: Vec<Write<'_>> = changes
        .iter()
        .map(|(k, v)| Write {
            tree,
            key: k,
            value: v.as_deref(),
            stamp: 0,
        })
        .collect();
    let marker = [Encoded::stats_delta(true, ts, &[])];
    store.apply_batch_installing(st, Some(&core.wal), &batch, &[], &[], &marker)?;
    stats.mark_saved(ts);
    core.catalog
        .charge
        .settle(grant, entries_delta(before_entries, stats.entries()));
    drop(stats);
    let log = st.log();
    log.group.join_batch();
    let seq = log.group.seq();
    core.wal.note_member(seq);
    Ok(true)
}
