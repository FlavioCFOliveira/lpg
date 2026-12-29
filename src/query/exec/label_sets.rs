//! The nodes of a label as bit sets, for the label tests of a statement (rmp
//! #680; [TS-20] Planner, Label tests).
//!
//! An expansion gives node identifiers, and a filter that tests their labels
//! read the record of each one, a descent of the node tree, only to find the
//! label in it. The label index holds the same answer in 16 bytes per node,
//! next to those of the neighbouring identifiers. [`LabelSets`] reads it, for
//! one label and one block of [`BLOCK`] identifiers at a time, into a set of
//! one bit per identifier, and a test of a node of that block is then a
//! look-up in memory.
//!
//! **Cost.** A block is read only once the records of its nodes have paid for
//! it: after [`PAID`] of them were read, served tests of that label and nothing
//! else, and left the [`ElementCache`]. A record whose properties are read too
//! would be read anyway, so it does not count: a filter on a label and a
//! property of the same node builds a set only for the nodes that the label
//! rejects. As the cache holds at least [`ElementCache::SIZE`] records, a statement
//! that reads fewer counts and builds nothing, unless memory is too short for the
//! cache or the records are too large for it, which count when they are read.
//! In a cache that grew (rmp #682) a record pays after as many others as in one
//! that did not, although it stays.
//!
//! **What stays as it was.** The index has an entry for each label of each
//! node that the snapshot sees, written by the commit that wrote the record, so
//! a set says what the record says. An expression of several labels is
//! answered from the sets when those it needs are there; else from the record.
//! `%`, edges and the types of a closed graph are always tested on the record.
//!
//! **When it does not apply** ([`Cx::label_graph`]). A transaction that
//! records its reads (serializable, except the implicit transaction of a read
//! statement): the read of a block would conflict with changes of nodes that
//! the statement did not test. A transaction that has written to the node tree:
//! the index does not have its changes, and a deleted node is an error. A
//! statement that writes, that has more than one graph, or whose graph has no
//! label index.
//!
//! **Memory.** Counts and sets are charged to a [`Workspace`] of the statement.
//! When it refuses, no more are added; when an operator is refused, all are
//! dropped ([`Cx::drop_elements`]) and must be paid for again. A refusal here
//! never fails the statement.
//!
//! A set of row identifiers read from an index is PostgreSQL's bitmap index
//! scan, which hashes blocks of a bitmap by their number (R-PG @ `9d8a5ab`
//! `src/backend/executor/nodeBitmapIndexscan.c`,
//! `src/backend/nodes/tidbitmap.c`); Roaring bitmaps cut the identifiers into
//! blocks by their high bits as well (roaring-rs @ `34ad1de`
//! `roaring/src/bitmap/container.rs`), and DuckDB cuts them into blocks of
//! 2 048 (R-DUCKDB @ `767d627`
//! `src/include/duckdb/storage/compression/roaring/roaring.hpp`). Studied,
//! nothing copied.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::HashMap;

#[cfg(doc)]
use super::ElementCache;
use super::{Cx, IdHash, Workspace};
use crate::error::Error;
use crate::index::{Entity, SchemaKind, State, element_of_key};
use crate::query::expr::LabelTest;
use crate::storage::btree::Tree;
use crate::storage::graph::Graph;

/// The identifiers of a block: a set of 512 bytes, at most 64 KiB of index
/// keys.
pub(super) const BLOCK: u64 = 4096;

/// The words of a set.
const WORDS: usize = (BLOCK / u64::BITS as u64) as usize;

/// The records of a block read for a label alone before its set is: about as
/// many as cost what a set does, so that a set that is then not used at most
/// doubles that cost. On LDBC SNB SF1, 128 made IC10, which ends soon after,
/// up to 7 % slower than no sets; 256 made IC6 a fifth slower than 128.
pub(super) const PAID: u32 = 192;

/// The bytes of a counter or of a set besides its bits: at most 16/7 buckets
/// of 33 bytes, and half as much for the table they move from.
const COUNTER_BYTES: u64 = 120;

/// The bytes of the bits of a set.
const SET_BYTES: u64 = BLOCK / 8;

/// No label: of a record that was not read for a label test alone. No token has
/// this number.
pub(super) const NO_LABEL: u64 = u64::MAX;

/// What is known of one label in one block.
#[derive(Debug)]
enum Block {
    /// The records read for the label alone.
    Counted(u32),
    /// The nodes that have the label.
    Set(Box<[u64; WORDS]>),
}

/// The set that a test lacks.
#[derive(Debug, Clone, Copy)]
struct Missing {
    /// [`NO_LABEL`] for a test that no set answers.
    label: u64,
    /// Whether the records of the block have paid for it.
    paid: bool,
}

/// The label sets of a statement (module documentation).
#[derive(Debug, Default)]
pub(crate) struct LabelSets {
    /// By label and number of the block.
    blocks: HashMap<(u64, u64), Block, IdHash>,
    /// The tree of the label index, once it was looked for: `None` when the
    /// graph has none.
    index: Option<Option<Tree>>,
    /// Whether memory was refused since the sets were last dropped.
    refused: bool,
    ws: Workspace,
}

impl LabelSets {
    /// Drops everything and gives the memory back; whether it held any.
    pub(super) fn empty(&mut self) -> bool {
        let had = self.ws.reserved() > 0;
        *self = LabelSets {
            index: self.index,
            ..LabelSets::default()
        };
        had
    }

    /// The sets in memory, and the bytes charged (tests).
    #[cfg(test)]
    pub(super) fn held(&self) -> (usize, u64) {
        let sets = |b: &&Block| matches!(b, Block::Set(_));
        (self.blocks.values().filter(sets).count(), self.ws.used())
    }

    /// Whether node `id` has `label`, when its block is in memory.
    fn find(&self, label: u64, id: u64) -> Result<bool, Missing> {
        let paid = match self.blocks.get(&(label, id / BLOCK)) {
            Some(Block::Set(bits)) => {
                let at = id % BLOCK;
                return Ok(bits[(at / 64) as usize] >> (at % 64) & 1 == 1);
            }
            Some(Block::Counted(n)) => !self.refused && *n >= paid(),
            None => false,
        };
        Err(Missing { label, paid })
    }

    /// Reads the set of the block of `id`; `false` when it cannot be had.
    fn read(&mut self, cx: &mut Cx<'_>, g: &Graph, label: u64, id: u64) -> Result<bool, Error> {
        let key = (label, id / BLOCK);
        let first = key.1 * BLOCK;
        let tree = match self.index {
            Some(t) => t,
            None => *self.index.insert(label_index(cx, g)?),
        };
        let Some((tree, end)) = tree.zip(first.checked_add(BLOCK)) else {
            // Without an index nothing is counted either.
            self.empty();
            return Ok(false);
        };
        // A cursor that is refused its leaf fails the transaction.
        if cx.memory_is_short() || !self.ws.try_grow(cx, SET_BYTES)? {
            self.refused = true;
            return Ok(false);
        }
        cx.st.tick()?;
        let mut bits = Box::new([0u64; WORDS]);
        let mut read = 0;
        let bound = |id: u64| [label.to_be_bytes(), id.to_be_bytes()].concat();
        cx.tx
            .scan_range(tree, &bound(first), Some(&bound(end)), |k, _| {
                read += k.len() as u64;
                if let Some(at) = element_of_key(k).and_then(|id| id.checked_sub(first))
                    && let Some(w) = bits.get_mut((at / 64) as usize)
                {
                    *w |= 1 << (at % 64);
                }
                true
            })?;
        cx.walked(read)?;
        self.blocks.insert(key, Block::Set(bits));
        Ok(true)
    }
}

/// The tree of the label index of `g` that the snapshot sees ONLINE.
fn label_index(cx: &mut Cx<'_>, g: &Graph) -> Result<Option<Tree>, Error> {
    let def = cx.tx.schema_defs(g.id)?.into_iter().find(|d| {
        d.kind == SchemaKind::Lookup && d.entity == Entity::Node && d.state == State::Online
    });
    Ok(def.map(|d| cx.tx.tree(d.tree)).transpose()?)
}

/// [`PAID`], or what a test set for its thread.
fn paid() -> u32 {
    #[cfg(test)]
    if let Some((paid, _)) = TUNED.get() {
        return paid;
    }
    PAID
}

#[cfg(test)]
thread_local! {
    /// [`PAID`] and [`ElementCache::SIZE`] for the statements of this thread:
    /// small ones make small graphs use the sets, and `u32::MAX` turns them
    /// off.
    pub(super) static TUNED: std::cell::Cell<Option<(u32, usize)>> =
        const { std::cell::Cell::new(None) };
}

impl Cx<'_> {
    /// Whether node `id` satisfies `test`, as the sets in memory say; else the
    /// label whose set the test lacks, or [`NO_LABEL`] when the sets do not
    /// apply to it.
    ///
    /// # Errors
    ///
    /// Those of reading the index; the status check's.
    pub(super) fn labels_in_sets(
        &mut self,
        id: u64,
        test: &LabelTest,
    ) -> Result<Result<bool, u64>, Error> {
        let Some(g) = self.label_graph() else {
            return Ok(Err(NO_LABEL));
        };
        loop {
            let label = match self.test_in_sets(id, test) {
                Ok(known) => return Ok(Ok(known)),
                Err(m) if m.paid => m.label,
                Err(m) => return Ok(Err(m.label)),
            };
            // Taken out while it reads: a refusal it meets does not empty it.
            let mut sets = std::mem::take(&mut self.st.label_sets);
            let r = sets.read(self, &g, label, id);
            self.st.label_sets = sets;
            if !r? {
                return Ok(Err(label));
            }
        }
    }

    /// [`Cx::labels_in_sets`] with the sets there are.
    fn test_in_sets(&self, id: u64, test: &LabelTest) -> Result<bool, Missing> {
        Ok(match test {
            LabelTest::Label(t) => match t.resolve(self) {
                Some(l) => self.st.label_sets.find(l, id)?,
                None => false,
            },
            LabelTest::And(a, b) => self.test_in_sets(id, a)? && self.test_in_sets(id, b)?,
            LabelTest::Or(a, b) => self.test_in_sets(id, a)? || self.test_in_sets(id, b)?,
            LabelTest::Not(a) => !self.test_in_sets(id, a)?,
            LabelTest::Any => {
                return Err(Missing {
                    label: NO_LABEL,
                    paid: false,
                });
            }
        })
    }

    /// The graph whose label tests the sets answer (module documentation,
    /// "When it does not apply"). A statement that writes has no
    /// [`ElementCache`], so it counts nothing and never has a set.
    fn label_graph(&self) -> Option<Graph> {
        let [Some(g)] = self.st.graphs[..] else {
            return None;
        };
        let same = !self.tx.records_reads() && self.tx.writes.unwritten(g.nodes.id());
        same.then_some(g)
    }

    /// Counts the record of node `id`, read for tests of `label` alone.
    ///
    /// # Errors
    ///
    /// Errors of the pool other than a refusal ([`Workspace::try_grow`]).
    pub(super) fn count_label_read(&mut self, label: u64, id: u64) -> Result<(), Error> {
        let sets = &mut self.st.label_sets;
        if label == NO_LABEL || sets.index == Some(None) {
            return Ok(());
        }
        let key = (label, id / BLOCK);
        match sets.blocks.get_mut(&key) {
            Some(Block::Counted(n)) => *n = n.saturating_add(1),
            Some(Block::Set(_)) => {}
            None if sets.refused => {}
            None => {
                let mut sets = std::mem::take(sets);
                let r = sets.ws.try_grow(self, COUNTER_BYTES);
                if matches!(r, Ok(true)) {
                    sets.blocks.insert(key, Block::Counted(1));
                } else {
                    sets.refused = true;
                }
                self.st.label_sets = sets;
                r?;
            }
        }
        Ok(())
    }
}
