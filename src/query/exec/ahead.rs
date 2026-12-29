//! When an operator finds the leaves of a batch ahead of its reads
//! ([`crate::storage::btree::ahead`], rmp #681).
//!
//! It pays for nodes that lie apart in their tree and costs a sort for
//! nothing when they are neighbours, when their records are in the element
//! cache or when a test before the read ends the row. No plan says which it
//! is; the last batch does. So an operator finds the leaves of a batch when at
//! least one in [`FAR`] rows of the batch before it read another leaf than the
//! read before (`Transaction::far_reads`), as #501 decides whether to keep a
//! leaf. The first batch never does, nor one of fewer than [`FEWEST`] rows: a
//! short read pays one addition.

use super::{Cx, Slot};
use crate::storage::btree::ahead::{EDGES, NODES};
use crate::storage::graph::Graph;
use crate::types::Value;

/// The fewest rows leaves are found for.
const FEWEST: usize = 64;

/// The share of rows, one in this number, that must have read another leaf.
const FAR: u64 = 4;

#[cfg(test)]
std::thread_local! {
    /// Tests only: whether every batch has its leaves found, or none;
    /// `None` leaves it to the batch before.
    pub(super) static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// What the reads of an operator's rows look for.
#[derive(Debug, Clone, Copy)]
pub(super) enum Reads {
    /// The records of nodes.
    Nodes,
    /// The adjacency of nodes in a direction, of a type or of any.
    Edges(u8, Option<u64>),
}

/// The batch an operator reads, and what its last one showed.
#[derive(Debug, Default)]
pub(super) struct Ahead {
    /// The rows of this batch.
    rows: usize,
    /// Its reads that ended in another leaf than the one before.
    far: u64,
    /// The set of the leaves found for it.
    found: Option<usize>,
}

impl Ahead {
    /// Whether to find the leaves of the next batch, of `rows` rows, after the
    /// one this holds.
    fn pays(&self, rows: usize) -> bool {
        rows >= FEWEST && self.rows >= FEWEST && self.far * FAR >= self.rows as u64
    }

    /// Starts a batch of rows whose nodes, in slot `s` of each row, are read
    /// in graph `g`.
    pub(super) fn start(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        reads: Reads,
        rows: &super::Batch,
        s: Slot,
    ) {
        let pays = self.pays(rows.len());
        #[cfg(test)]
        let pays = FORCED.get().unwrap_or(pays);
        self.rows = rows.len();
        self.far = 0;
        self.found = None;
        if !pays {
            return;
        }
        let ids = rows.rows().map(|r| match r[s] {
            Value::Node(id) => Some(id),
            _ => None,
        });
        let (set, any) = match reads {
            Reads::Nodes => (NODES, cx.tx.find_nodes(g, ids)),
            Reads::Edges(dir, ty) => (EDGES, cx.tx.find_edges(g, dir, ty, ids)),
        };
        self.found = any.then_some(set);
    }

    /// The reads that follow are those of row `i`.
    #[inline]
    pub(super) fn at_row(&self, cx: &mut Cx<'_>, i: usize) {
        if let Some(set) = self.found {
            cx.tx.at_row(set, i);
        }
    }

    /// Counts the reads made since [`Transaction::far_reads`] gave `before`.
    ///
    /// [`Transaction::far_reads`]: crate::tx::Transaction::far_reads
    #[inline]
    pub(super) fn count(&mut self, cx: &Cx<'_>, before: u64) {
        self.far += cx.tx.far_reads() - before;
    }
}

/// The batches for which leaves are found, by the rows of the last one, its
/// far reads and the rows of the next one.
#[test]
fn leaves_are_found_after_a_batch_of_far_reads_only() {
    for (last, far, next, pays) in [
        (0, 0, 1024, false),
        (1024, 256, 1024, true),
        (1024, 255, 1024, false),
        (1024, 1024, 64, true),
        (1024, 1024, 63, false),
        (64, 16, 1024, true),
        (63, 63, 1024, false),
    ] {
        let a = Ahead {
            rows: last,
            far,
            found: None,
        };
        assert_eq!(a.pays(next), pays, "{last} rows, {far} far, then {next}");
    }
}
