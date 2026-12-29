//! The adjacency of the nodes whose edges a statement checks again and
//! again (rmp #535; [TS-20] Planner, `ExpandInto`).
//!
//! An `Expand(Into)` checks which edges join two bound nodes. Each check is
//! one descent of the adjacency tree per direction, and more without an edge
//! type, although the pairs of a statement often share few nodes: the last
//! edge of a cycle returns to the node the pattern started from, and a join
//! of two sets of nodes checks every pair of them. [`Adjacency`] counts the
//! checks of each node, at both ends of the pair, and keeps in memory the
//! entries of a node that repeats. A check of a pair with such a node is a
//! binary search, whatever the direction, type and other node.
//!
//! **Cost.** A node is not read before its checks have paid for it. After
//! check `n` of a node, `n` a power of two from [`FIRST`], at most `n` of its
//! entries are read, so that a node of degree `d` is in memory after at most
//! `max(FIRST, 2 d)` counted checks, and a node checked a few times is never read.
//! Below [`IN_PLACE`] checks the entries are read only if they are in one
//! leaf, which costs one descent; later they are read through a cursor, which
//! copies whole leaves, and the next reading goes on where the last stopped.
//!
//! **What stays as it was.** The entries of a pair are returned in the order
//! of the check in the tree: outgoing, incoming, undirected, each by type and
//! edge. A serializable transaction records for each pair the intervals that
//! the check would read, not the whole adjacency, so that it conflicts with
//! the same writes. The intervals of an untyped check are those of a skip scan
//! ([`Transaction::read_into_any_type`]): they depend on the pair and on the
//! first entry of each type of its first node, so these entries are kept too,
//! per node and direction ([`Firsts`]), and are read once: one entry per type.
//!
//! **When it does not apply.** A statement that writes, once the transaction
//! has written to the adjacency tree; a pair joined by more than [`BATCH`]
//! edges. Each of them reads the tree. A node with edges of more than
//! [`BATCH`] types in one direction has its first entries read for every
//! untyped check that records its read.
//!
//! **Counting.** The counts are in a table of fixed size ([`SLOTS`]), one
//! counter per hash, so that counting costs one cache line and no insertion.
//! Nodes that share a counter wear each other's count down ([`Slot`]): of
//! nodes that repeat equally often in turn, those that share one may never be
//! kept, and each of their checks reads the tree. While few checks are
//! answered from memory, most are not counted ([`Pace`]): a node that repeats
//! is then found after up to 17 times as many checks. A shared or a passed
//! check changes what is read, never the result.
//!
//! **Memory.** Counts and entries are charged to a [`Workspace`] of the
//! statement. When it refuses, they are dropped and collected again; when an
//! operator is refused, they are dropped too ([`Cx::drop_elements`]). A
//! refusal here never fails the statement.
//!
//! PostgreSQL's Memoize keeps the rows of repeated parameters the same way,
//! within a memory limit, and goes on without the cache for what does not fit
//! (R-PG @ `9d8a5ab` `src/backend/executor/nodeMemoize.c`); Kuzu checks edges
//! between bound nodes against adjacency lists sorted by neighbour in a hash
//! table by node (R-KUZU @ `89f0263`
//! `src/processor/operator/intersect/intersect.cpp`). Studied, nothing copied.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::HashMap;
use std::hash::BuildHasher;

use super::{BATCH, Cx, IdHash, Workspace};
use crate::error::Error;
use crate::query::bound::Dirs;
use crate::storage::graph::{Adj, Graph, IN, OUT, UND};
use crate::tx::Transaction;

/// The checks of a node before its adjacency is read.
const FIRST: u32 = 16;

/// The checks of a node before its adjacency is read through a cursor.
const IN_PLACE: u32 = 256;

/// The counters of a statement at first and at most: 8 KiB, and 256 KiB, half
/// of the second-level cache of a current processor core, which the descents
/// need too.
const SLOTS: std::ops::RangeInclusive<usize> = 1 << 10..=1 << 15;

/// The checks of a window ([`Pace`]).
const WINDOW: u32 = 4096;

/// The windows that pass without counting at most, after one that did not pay.
const MOST_PASSED: u32 = 16;

/// A window paid when at least one in this many of its checks was answered from
/// memory. Counting a check costs about a tenth of the descent that an answer
/// saves (measured on a typed check in one direction, the cheapest one).
const PAYS: u32 = 16;

/// The bytes of a list besides its edges: at most 16/7 buckets of 105 bytes,
/// half as much for the table they move from, and the key to resume from.
const LIST_BYTES: u64 = 400;

/// The bytes of an edge of a list.
const EDGE_BYTES: u64 = 16;

/// The bytes of the first entries of a node besides themselves: at most 16/7
/// buckets of 49 bytes, half as much for the table they move from.
const FIRSTS_BYTES: u64 = 176;

/// The entries of one node, in some directions, of one type or any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    /// The adjacency tree.
    tree: u64,
    node: u64,
    /// The type; `u64::MAX`, which no token has, for any.
    ty: u64,
    /// The directions of the check.
    dirs: u8,
    /// Whether the node is the target of the check.
    target: bool,
}

/// The entries of a node, read as far as `resume` and `left` say.
#[derive(Debug)]
struct List {
    /// The neighbour and the edge of each entry; once `whole`, by neighbour,
    /// and in the order of a check for each neighbour.
    edges: Vec<(u64, u64)>,
    /// The directions of the check still to read, and the one being read.
    left: Dirs,
    dir: u8,
    resume: Option<Vec<u8>>,
    whole: bool,
    /// The bytes charged for it.
    bytes: u64,
}

/// The first entry of each type of nodes, by tree, node and direction, which
/// tell what an untyped check reads of its first node.
#[derive(Debug, Default)]
struct Firsts {
    of: HashMap<(u64, u64, u8), Box<[Adj]>, IdHash>,
    /// The bytes charged for them.
    bytes: u64,
}

/// A counter of checks. Nodes whose hashes choose the same counter share it:
/// a check of another node takes one from the count, and takes the counter
/// over at 0, so that a node which repeats more than the others keeps it.
#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    count: u32,
    /// Of the hash of the node counted.
    tag: u16,
    /// The count at which its entries are read next is 2 to this power; 0
    /// before the first check.
    next: u8,
}

/// When the checks are counted: in windows of [`WINDOW`], and after a window
/// that did not pay, not during the next 1, 2, 4, … [`MOST_PASSED`] windows.
/// The counts stay meanwhile, so nodes that begin to repeat are still found.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Pace {
    /// The checks counted in this window, and those answered from memory.
    seen: u32,
    pub(super) answered: u32,
    /// The checks still to pass, and the windows passed the last time.
    pass: u32,
    passed: u32,
}

impl Pace {
    /// Whether the next check is counted.
    pub(super) fn counts(&mut self) -> bool {
        if self.pass > 0 {
            self.pass -= 1;
            return false;
        }
        if self.seen == WINDOW {
            self.passed = if self.answered >= WINDOW / PAYS {
                0
            } else {
                (2 * self.passed).clamp(1, MOST_PASSED)
            };
            self.pass = self.passed * WINDOW;
            (self.seen, self.answered) = (0, 0);
            return self.counts();
        }
        self.seen += 1;
        true
    }
}

/// What [`Adjacency::known`] says of a check.
enum Known {
    /// The edges are in `out`.
    Yes,
    /// The caller must check in the tree.
    No,
    /// So it must, unless the entries of one of these nodes are read now, at
    /// most as many as the count beside it.
    Paid([Option<(Key, u32)>; 2]),
}

/// A check: the edges between two nodes, seen from the first.
#[derive(Debug, Clone, Copy)]
pub(super) struct EdgeCheck {
    pub(super) from: u64,
    pub(super) to: u64,
    pub(super) dirs: Dirs,
    pub(super) ty: Option<u64>,
}

/// The adjacency a statement keeps (module documentation).
#[derive(Debug, Default)]
pub(crate) struct Adjacency {
    /// Whether the statement only reads, so that the entries of a tree the
    /// transaction has written do not change while it runs.
    reads: bool,
    /// The counters; none before the first check.
    slots: Vec<Slot>,
    /// The counters taken over by another node since the table was made; with
    /// no table, the checks to let pass before asking for memory again.
    lost: usize,
    pace: Pace,
    lists: HashMap<Key, List, IdHash>,
    firsts: Firsts,
    ws: Workspace,
}

impl Adjacency {
    /// An empty one, for a statement that only `reads` or that writes.
    pub(crate) fn new(reads: bool) -> Adjacency {
        Adjacency {
            reads,
            ..Adjacency::default()
        }
    }

    /// Drops everything and gives the memory back; whether it held any.
    pub(super) fn empty(&mut self) -> bool {
        let had = self.ws.reserved() > 0;
        *self = Adjacency {
            pace: self.pace,
            ..Adjacency::new(self.reads)
        };
        had
    }

    /// The nodes in memory, and the bytes reserved (tests).
    #[cfg(test)]
    pub(super) fn held(&self) -> (usize, u64) {
        let whole = self.lists.values().filter(|l| l.whole).count();
        (whole, self.ws.reserved())
    }

    /// The nodes and directions whose first entries are kept, and their bytes
    /// (tests).
    #[cfg(test)]
    pub(super) fn firsts(&self) -> (usize, u64) {
        (self.firsts.of.len(), self.firsts.bytes)
    }

    /// Whether first entries of `node` are kept (tests).
    #[cfg(test)]
    pub(super) fn keeps_firsts_of(&self, node: u64) -> bool {
        self.firsts.of.keys().any(|k| k.1 == node)
    }

    /// Counts a check of the node of `key`; the most entries to read of it when
    /// its checks have paid for reading them.
    fn count(&mut self, key: &Key) -> Option<u32> {
        let h = IdHash::default().hash_one(key);
        let shift = 64 - self.slots.len().checked_ilog2()?;
        let s = &mut self.slots[(h >> shift) as usize];
        let tag = h as u16;
        if s.tag != tag || s.next == 0 {
            if s.count > 1 {
                s.count -= 1;
                return None;
            }
            self.lost += usize::from(s.next != 0);
            let next = FIRST.ilog2() as u8;
            *s = Slot {
                count: 1,
                tag,
                next,
            };
            return None;
        }
        s.count = s.count.saturating_add(1);
        if s.count >> s.next == 0 {
            return None;
        }
        s.next = (s.next + 1).min(31);
        Some(s.count)
    }

    /// Makes the table of counters, or a larger one when the nodes are too
    /// many for it; the counts start again.
    fn grow(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let had = self.slots.len();
        if had == 0 && self.lost > 0 {
            self.lost -= 1;
            return Ok(());
        }
        let n = (8 * had).clamp(*SLOTS.start(), *SLOTS.end());
        self.lost = 0;
        if n > had {
            if self
                .ws
                .try_grow(cx, ((n - had) * size_of::<Slot>()) as u64)?
            {
                self.slots = vec![Slot::default(); n];
            } else if had == 0 {
                self.lost = *SLOTS.start();
            }
        }
        Ok(())
    }

    /// Reads the entries of the node of `key` until they are whole or `most`
    /// of them are read. `dirs`: the directions of the check, in whose order
    /// they are kept.
    fn read(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        key: Key,
        dirs: Dirs,
        ty: Option<u64>,
        most: u32,
    ) -> Result<(), Error> {
        // A written tree has no reading in place.
        let in_place = most < IN_PLACE && cx.tx.writes.unwritten(g.adj.id());
        if !in_place && cx.memory_is_short() {
            // A cursor that is refused its leaf fails the transaction.
            return Ok(());
        }
        let most = most as usize;
        // Room for `most` edges, and for the smaller buffer they move from or
        // are sorted with.
        let bytes = LIST_BYTES + 3 * EDGE_BYTES / 2 * most as u64;
        let had = self.lists.get(&key).map_or(0, |l| l.bytes);
        if !self.ws.try_grow(cx, bytes.saturating_sub(had))? {
            self.empty();
            if !self.ws.try_grow(cx, bytes)? {
                return Ok(());
            }
        }
        let mut l = self.lists.remove(&key).unwrap_or_else(|| List {
            edges: Vec::new(),
            left: dirs,
            dir: OUT,
            resume: None,
            whole: false,
            bytes: 0,
        });
        l.bytes = bytes.max(l.bytes);
        l.edges.reserve_exact(most.saturating_sub(l.edges.len()));
        // The intervals recorded are those of the pairs (`Adjacency::pair`).
        let reads = std::mem::take(&mut cx.tx.reads);
        let r = l.fill(cx, g, key, (dirs, ty), most, in_place);
        cx.tx.reads = reads;
        if r.is_err() || in_place && !l.whole {
            self.ws.give_back(l.bytes);
            return r;
        }
        if l.whole {
            // Stable: the order of the check among the edges of a neighbour.
            l.edges.sort_by_key(|e| e.0);
            l.edges.shrink_to_fit();
            let bytes = LIST_BYTES + EDGE_BYTES * l.edges.capacity() as u64;
            self.ws.give_back(l.bytes - bytes);
            l.bytes = bytes;
        }
        self.lists.insert(key, l);
        Ok(())
    }

    /// Counts the check `p` in the adjacency tree `tree`, unless its edges are
    /// in memory: then they are in `out`, in the order of a check in the tree.
    fn known(&mut self, tx: &Transaction, tree: u64, p: EdgeCheck, out: &mut Vec<Adj>) -> Known {
        if !self.reads && !tx.writes.unwritten(tree) {
            // What was read before the write is no longer the adjacency.
            if self.ws.reserved() > 0 {
                self.empty();
            }
            return Known::No;
        }
        let sides = p.sides(tree);
        match self.find(p, &sides, out) {
            Some(true) => return Known::Yes,
            Some(false) => return Known::No,
            None => {}
        }
        let paid = sides.map(|s| s.and_then(|(key, _)| Some((key, self.count(&key)?))));
        let short = self.slots.is_empty()
            || self.lost > 2 * self.slots.len() && self.slots.len() < *SLOTS.end();
        if short || paid.iter().any(Option::is_some) {
            return Known::Paid(paid);
        }
        Known::No
    }

    /// Reads the nodes that `paid` for it, one of which may know the edges of
    /// `p`: then they are in `out`; else `false`.
    fn load(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        p: EdgeCheck,
        paid: [Option<(Key, u32)>; 2],
        out: &mut Vec<Adj>,
    ) -> Result<bool, Error> {
        for (key, most) in paid.into_iter().flatten() {
            self.read(cx, g, key, p.dirs, p.ty, most)?;
            if let Some(known) = self.find(p, &p.sides(g.adj.id()), out) {
                return Ok(known);
            }
        }
        if self.slots.is_empty() || self.lost > 2 * self.slots.len() {
            self.grow(cx)?;
        }
        Ok(false)
    }

    /// Keeps the first entries `of` the types of a node; when there is no
    /// memory for them, in the place of those kept so far.
    fn keep_firsts(
        &mut self,
        cx: &mut Cx<'_>,
        key: (u64, u64, u8),
        of: Vec<Adj>,
    ) -> Result<(), Error> {
        let bytes = FIRSTS_BYTES + (of.len() * size_of::<Adj>()) as u64;
        if !self.ws.try_grow(cx, bytes)? {
            self.ws.give_back(std::mem::take(&mut self.firsts).bytes);
            if !self.ws.try_grow(cx, bytes)? {
                return Ok(());
            }
        }
        self.firsts.bytes += bytes;
        self.firsts.of.insert(key, of.into_boxed_slice());
        Ok(())
    }

    /// Adds the edges of `p` to `out` from the first of `sides`, each a node
    /// and the other one, that is in memory: `None` when none is, `false` when
    /// the edges are more than a chunk.
    fn find(
        &self,
        p: EdgeCheck,
        sides: &[Option<(Key, u64)>; 2],
        out: &mut Vec<Adj>,
    ) -> Option<bool> {
        if self.lists.is_empty() {
            return None;
        }
        let (l, nbr) = sides
            .iter()
            .flatten()
            .find_map(|(key, nbr)| Some((self.lists.get(key).filter(|l| l.whole)?, *nbr)))?;
        let start = l.edges.partition_point(|e| e.0 < nbr);
        let edges = &l.edges[start..];
        let n = edges.iter().take_while(|e| e.0 == nbr).count();
        if n > BATCH {
            return Some(false);
        }
        out.extend(edges[..n].iter().map(|&(_, edge)| Adj {
            node: p.from,
            // Not the direction it was read in: no entry kept was met before.
            dir: OUT,
            ty: p.ty.unwrap_or(0),
            nbr: p.to,
            edge,
        }));
        Some(true)
    }
}

impl List {
    /// Reads on, in the order of a check in the directions and of the type
    /// `of`, until the list is whole or holds `most` edges.
    fn fill(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        key: Key,
        of: (Dirs, Option<u64>),
        most: usize,
        in_place: bool,
    ) -> Result<(), Error> {
        let mut chunk: Vec<Adj> = Vec::new();
        loop {
            let room = most.saturating_sub(self.edges.len()).min(BATCH);
            if self.resume.is_none() {
                if self.left == Dirs::NONE {
                    self.whole = true;
                    return Ok(());
                }
                if room > 0 {
                    self.dir = self.left.take().unwrap_or(OUT);
                }
            }
            if room == 0 {
                return Ok(());
            }
            // Seen from the target, the same edges have the other direction.
            let dir = match self.dir {
                OUT if key.target => IN,
                IN if key.target => OUT,
                d => d,
            };
            cx.st.tick()?;
            cx.walked(EDGE_BYTES * room as u64)?;
            chunk.clear();
            if in_place {
                if !cx
                    .tx
                    .expand_in_place(g, key.node, dir, of.1, room + 1, &mut chunk)?
                {
                    return Ok(());
                }
            } else {
                let from = self.resume.take();
                self.resume = cx.tx.expand_chunk(
                    g,
                    key.node,
                    dir,
                    of.1,
                    from.as_deref(),
                    room,
                    &mut chunk,
                )?;
            }
            // The second entry of a self-loop, which only its node checks.
            chunk.retain(|a| key.target || !of.0.met(a));
            self.edges.extend(chunk.iter().map(|a| (a.nbr, a.edge)));
        }
    }
}

impl EdgeCheck {
    /// Its nodes, each with the other one.
    fn sides(&self, tree: u64) -> [Option<(Key, u64)>; 2] {
        let dirs = [OUT, IN, UND]
            .into_iter()
            .filter(|d| self.dirs.has(*d))
            .fold(0, |bits, d| bits | 1 << d);
        let key = |node, target| Key {
            tree,
            node,
            ty: self.ty.unwrap_or(u64::MAX),
            dirs,
            target,
        };
        // A self-loop is checked from its node: `Dirs::met`.
        let to = (key(self.to, true), self.from);
        [
            Some((key(self.from, false), self.to)),
            (self.from != self.to).then_some(to),
        ]
    }
}

impl Cx<'_> {
    /// The edges of `p` in graph `graph` of the statement, in `out`, when one
    /// of its nodes is in memory ([`Adjacency`]); `false` when the caller must
    /// read the tree.
    ///
    /// # Errors
    ///
    /// Those of reading the adjacency; the status check's.
    pub(super) fn known_edges(
        &mut self,
        graph: usize,
        p: EdgeCheck,
        out: &mut Vec<Adj>,
    ) -> Result<bool, Error> {
        if !self.st.adjacency.pace.counts() {
            return Ok(false);
        }
        let g = self.st.graph(graph)?;
        let known = match self.st.adjacency.known(self.tx, g.adj.id(), p, out) {
            Known::Yes => true,
            Known::No => return Ok(false),
            Known::Paid(paid) => {
                // Taken out while it reads: a refusal it meets does not empty
                // it.
                let mut a = std::mem::take(&mut self.st.adjacency);
                let r = a.load(self, &g, p, paid, out);
                self.st.adjacency = a;
                r?
            }
        };
        self.st.adjacency.pace.answered += u32::from(known);
        if known && self.tx.records_reads() {
            let mut dirs = p.dirs;
            while let Some(dir) = dirs.take() {
                match p.ty {
                    Some(ty) => self.tx.read_into(&g, p.from, dir, ty, p.to)?,
                    None => self.read_any_type(&g, p, dir)?,
                }
            }
        }
        Ok(known)
    }

    /// Records the read of the untyped check `p` in direction `dir`, from the
    /// first entries of its first node, which are read and kept if they are
    /// not.
    fn read_any_type(&mut self, g: &Graph, p: EdgeCheck, dir: u8) -> Result<(), Error> {
        let key = (g.adj.id(), p.from, dir);
        if let Some(firsts) = self.st.adjacency.firsts.of.get(&key) {
            self.tx
                .read_into_any_type(g, p.from, dir, p.to, Some(firsts), |_| {})?;
            return Ok(());
        }
        let mut firsts = Vec::new();
        let mut n = 0;
        self.tx
            .read_into_any_type(g, p.from, dir, p.to, None, |a| {
                n += 1;
                if n <= BATCH {
                    firsts.push(a);
                }
            })?;
        if n <= BATCH {
            let mut a = std::mem::take(&mut self.st.adjacency);
            let r = a.keep_firsts(self, key, firsts);
            self.st.adjacency = a;
            r?;
        }
        Ok(())
    }
}
