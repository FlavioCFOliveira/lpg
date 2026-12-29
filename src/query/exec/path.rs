// Portions ported from Kuzu (<https://github.com/kuzudb/kuzu>, commit
// `89f0263`): MIT License, Copyright (c) 2022-2025 Kùzu Inc.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be included
// in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! The operators of quantified steps and selective path patterns (rmp
//! #199, #200; [TS-20] Execution).
//!
//! * **Iterations.** A quantified step extends each input row from the
//!   node in its `from` slot. One iteration from a node is a run of the
//!   body's plan (`fwd` from the entry node, `bwd` from the exit node, for
//!   a traversal against the pattern's direction) with the input row, that
//!   node set, as its argument row: each row the plan returns is one
//!   iteration ([`Hop`]): the node it reaches, its elements and the
//!   values of the group variables.
//! * **Enumeration** (no selector, or a selector that needs every trail):
//!   a depth-first search over iterations that never uses an edge twice
//!   (DIFFERENT EDGES, ID086), so every walk is a trail and an unbounded
//!   quantifier terminates: each iteration takes at least one new edge.
//!   A row is returned for every trail of `min..=max` iterations ending
//!   at the target (any node when the step expands, the bound node for
//!   `into`). The search state is kept between calls, so a row's trails
//!   are returned a batch at a time.
//! * **Shortest paths** (a one-edge body under `ANY SHORTEST`, `ALL
//!   SHORTEST` and their equivalents): a breadth-first search over nodes.
//!   With both ends bound it is bidirectional: the side with the smaller
//!   frontier advances one level at a time, and the first level that
//!   reaches nodes the other side has visited gives the shortest length
//!   `d_f + d_b`; every shortest path splits at such a node (the classic
//!   argument: before the meeting the shortest length exceeds `d_f + d_b -
//!   1`). Each side keeps, per node, the iterations that reach it at its
//!   level, so every shortest path can be rebuilt; for `ALL SHORTEST` a node
//!   reached again at the same level adds its iteration (Kuzu's
//!   all-shortest-paths parents, `src/function/gds/asp_paths.cpp`
//!   `ASPPathsEdgeCompute::edgeCompute`, `bfs_graph.cpp` `addParent`,
//!   ported to per-node lists). With one end bound the search runs from it
//!   to every node. A shortest path between two distinct nodes is simple,
//!   so it is a trail. A closed path (both ends the same node, at least one
//!   iteration) is found per first iteration: the shortest path back to the
//!   start without that iteration's edges; the shortest of those over every
//!   first iteration are the shortest closed trails.
//! * **Selection** ([`Select`]): over rows sorted by end nodes and path
//!   length, the rows each partition keeps.
//! * **Memory** (TS-20 Memory; rmp #199, #200). The search state is charged
//!   to the operator's [`Workspace`] and spills through the statement's
//!   spill primitives ([`RowSpool`], [`SpillMap`]) when the workspace
//!   refuses to grow, so a search larger than the memory cap returns the
//!   same rows in the same order:
//!   * the depth-first frames are charged through `try_grow`; at a refusal
//!     the frames in memory, each with the iterations it has not tried, go
//!     to a [`SpillMap`] keyed by their depth, and a frame is read back when
//!     the search returns to it. The current trail (its elements, group
//!     values and edges) is the row being built and cannot spill: it is
//!     charged through `must_grow`;
//!   * each side of a breadth-first search keeps the level of each node it
//!     visited and the iterations that reach it in one [`SpillMap`], keyed
//!     by node and then by arrival; its frontier, the nodes met by both
//!     sides and the rows found are [`RowSpool`]s. The rows found are
//!     returned a batch at a time from their spool. Each primitive's grant
//!     is given back to the workspace when it is dropped.
//!
//!   A refusal of `must_grow` (a spill primitive's minimum, the current
//!   trail, the iterations from the node being expanded) fails the
//!   statement with 51N72 or 51N73. The selection's sort spills as any sort
//!   does; the selection itself holds one partition's counters.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::HashSet;

use super::charge::Charge;
use super::ops::{Queue, corrupt};
use super::{Batch, Cx, Operator, Workspace, WorkspaceBudget, take, value_bytes};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::bound::Selector;
use crate::query::expr::{Env, Expr, Slot, eval, internal, invalid_type, type_name};
use crate::query::plan::RepeatOp;
use crate::storage::spill::{Budget, OP_KIND, RowSpool, SpillMap};
use crate::types::Value;

/// One iteration from a node: the node it reaches, its elements after the
/// start node in traversal order (edges and nodes alternating, ending with
/// `to`) and the values of the group variables.
#[derive(Debug, Clone)]
struct Hop {
    to: u64,
    seq: Vec<u64>,
    groups: Vec<Value>,
}

impl Hop {
    /// Its edges.
    fn edges(&self) -> impl Iterator<Item = u64> + '_ {
        self.seq.iter().step_by(2).copied()
    }

    /// The bytes it holds besides its place in a vector.
    fn heap(&self) -> u64 {
        let values: usize = self.groups.iter().map(value_bytes).sum();
        (8 * self.seq.capacity() + 24 * (self.groups.capacity() - self.groups.len()) + values)
            as u64
    }

    /// The bytes it holds, for the workspace.
    fn bytes(&self) -> u64 {
        (64 + 8 * self.seq.len() + self.groups.iter().map(value_bytes).sum::<usize>()) as u64
    }

    /// The bytes [`PathsBack`] holds for it, with its places in two
    /// vectors, which take up to twice their length.
    fn step_bytes(&self) -> u64 {
        2 * (size_of::<(u64, Hop)>() + size_of::<(u64, u64)>()) as u64 + self.heap()
    }

    /// Moves its values to the end of a spilled record: its elements as a
    /// path value (the codec checks no alternation), then its group values.
    fn put(self, row: &mut Vec<Value>) {
        row.push(Value::Path(self.seq.into()));
        row.extend(self.groups);
    }

    /// The iteration [`Hop::put`] wrote at the start of `vals`, with
    /// `groups` group values.
    fn take(vals: &[Value], groups: usize) -> Result<Hop, Error> {
        let (Some(Value::Path(seq)), Some(gs)) = (vals.first(), vals.get(1..=groups)) else {
            return Err(corrupt());
        };
        let to = *seq.last().ok_or_else(corrupt)?;
        Ok(Hop {
            to,
            seq: seq.to_vec(),
            groups: gs.to_vec(),
        })
    }
}

/// The bytes an applied iteration adds to the current trail: its copy in
/// the applied list, its elements and group values in the path found, and
/// its edges in the used set.
fn trail_bytes(h: &Hop) -> u64 {
    2 * h.bytes() + 16 * h.edges().count() as u64
}

/// A path found: its elements from the start in traversal order, the
/// values of each group variable per iteration, and its iterations.
#[derive(Debug, Clone)]
struct Found {
    walk: Vec<u64>,
    groups: Vec<Vec<Value>>,
    hops: usize,
}

impl Found {
    /// The bytes of its elements and of the slots of its group values.
    fn bytes(&self) -> u64 {
        let slots: usize = self.groups.iter().map(Vec::len).sum();
        (8 * self.walk.len() + size_of::<Value>() * slots) as u64
    }
}

/// A frame of the depth-first search: the iterations from a node and the
/// next one to try, and the bytes charged for them.
struct Frame {
    hops: Vec<Hop>,
    next: usize,
    bytes: u64,
}

/// The iterations from a node, with their charge.
struct Hops {
    list: Vec<Hop>,
    charge: Option<Charge>,
    /// The error of the iteration after the last, met when the last was
    /// tried ([`super::deferred`]).
    error: Option<Error>,
}

/// The error of an iteration of a shortest-path search, with the length of
/// the shortest path that could lead through it: the search fails only if
/// that path could change its answer.
type Hidden = (usize, Error);

/// The enumeration of one input row.
struct Walks {
    base: Vec<Value>,
    target: Option<u64>,
    found: Found,
    used: HashSet<u64>,
    /// The frames in memory, above the `spilled` frames below them.
    stack: Vec<Frame>,
    /// Frames in `frames`, at depths `0..spilled`.
    spilled: u64,
    /// The spilled frames: the iterations each has not tried, by depth.
    frames: Option<SpillMap>,
    /// Bytes granted to `frames`.
    granted: u64,
    applied: Vec<Hop>,
    /// The errors that follow the last iteration of a frame, by its depth,
    /// ascending ([`Hops::error`]).
    errors: Vec<(u64, Error)>,
    /// Bytes charged for the current trail ([`trail_bytes`]).
    trail: u64,
}

impl Walks {
    /// The depth of the top frame, which is in memory.
    fn depth(&self) -> u64 {
        self.spilled + self.stack.len() as u64 - 1
    }

    /// Whether frames remain, in memory or spilled.
    fn live(&self) -> bool {
        !self.stack.is_empty() || self.spilled > 0
    }
}

/// A workspace lent to a spill primitive that adds what it grants to a
/// counter, so that the grant is given back when the primitive is dropped.
pub(super) struct Counted<'g, B> {
    inner: B,
    granted: &'g mut u64,
}

impl<B: Budget> Budget for Counted<'_, B> {
    type Error = B::Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool, B::Error> {
        let ok = self.inner.try_grow(bytes)?;
        if ok {
            *self.granted += bytes;
        }
        Ok(ok)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<(), B::Error> {
        self.inner.must_grow(bytes)?;
        *self.granted += bytes;
        Ok(())
    }

    fn tick(&mut self) -> Result<(), B::Error> {
        self.inner.tick()
    }

    fn walked(&mut self, bytes: u64) -> Result<(), B::Error> {
        self.inner.walked(bytes)
    }
}

/// `ws` lent to a spill primitive whose grant `granted` counts.
pub(super) fn counted<'g, 'w, 'c, 'a>(
    ws: &'w mut Workspace,
    cx: &'c mut Cx<'a>,
    granted: &'g mut u64,
) -> Counted<'g, WorkspaceBudget<'w, 'c, 'a>> {
    Counted {
        inner: ws.budget(cx),
        granted,
    }
}

/// A [`RowSpool`] with the bytes the workspace granted it.
pub(super) struct Sink {
    spool: RowSpool,
    granted: u64,
}

impl Sink {
    pub(super) fn new(cx: &Cx<'_>) -> Sink {
        Sink {
            spool: RowSpool::new(cx.tx.engine().spill_dir(OP_KIND)),
            granted: 0,
        }
    }

    /// Records pushed.
    pub(super) fn len(&self) -> u64 {
        self.spool.len()
    }

    fn push(&mut self, rec: &[u8], ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Sink { spool, granted } = self;
        spool.push(rec, &mut counted(ws, cx, granted))
    }

    /// The next record; the first call ends the pushes.
    pub(super) fn next(
        &mut self,
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<Option<&[u8]>, Error> {
        let Sink { spool, granted } = self;
        spool.next(&mut counted(ws, cx, granted))
    }

    /// Ends the pushes ([`RowSpool::start`]).
    pub(super) fn start(&mut self, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Sink { spool, granted } = self;
        spool.start(&mut counted(ws, cx, granted))
    }

    /// Writes the records in memory to the file and gives their grant back;
    /// how many bytes ([`RowSpool::write_out`]).
    pub(super) fn write_out(&mut self, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<u64, Error> {
        let Sink { spool, granted } = self;
        let freed = spool.write_out(&mut counted(ws, cx, granted))?;
        *granted -= freed;
        ws.give_back(freed);
        Ok(freed)
    }

    fn push_node(&mut self, v: u64, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<(), Error> {
        self.push(&v.to_le_bytes(), ws, cx)
    }

    fn next_node(&mut self, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<Option<u64>, Error> {
        match self.next(ws, cx)? {
            Some(r) => {
                let b: [u8; 8] = r.try_into().map_err(|_| corrupt())?;
                Ok(Some(u64::from_le_bytes(b)))
            }
            None => Ok(None),
        }
    }

    /// Pushes `row` in the row codec, its record charged while it is held.
    pub(super) fn push_row(
        &mut self,
        row: &[Value],
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let mark = cx.mark();
        let mut rec = Vec::new();
        cx.encode(row, &mut rec)?;
        self.push(&rec, ws, cx)?;
        drop(rec);
        cx.forget(mark);
        Ok(())
    }

    /// Moves every record of `self` to the end of `dst`.
    fn drain_into(
        mut self,
        dst: &mut Sink,
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        while let Some(rec) = self.next(ws, cx)? {
            cx.st.tick()?;
            dst.push(rec, ws, cx)?;
        }
        self.close(ws);
        Ok(())
    }

    /// Drops the spool, its file included, and gives its grant back.
    pub(super) fn close(self, ws: &mut Workspace) {
        ws.give_back(self.granted);
    }
}

/// The key of a side's map for node `v`: its level with `n` 0, its `n`-th
/// arriving iteration otherwise, so that a node's iterations follow its
/// level in key order, in the order they arrived.
fn node_key(v: u64, n: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&v.to_be_bytes());
    k[8..].copy_from_slice(&n.to_be_bytes());
    k
}

/// One side of a breadth-first search: from `root`, the level of each
/// node visited and the iterations that reach it from the level before
/// (`map`, [`node_key`]), the frontier and its level.
struct Side {
    root: u64,
    map: SpillMap,
    /// Bytes granted to `map`.
    granted: u64,
    frontier: Sink,
    depth: u32,
    /// Iterations recorded, the last arrival number.
    arrivals: u64,
}

impl Side {
    fn new(root: u64, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<Side, Error> {
        let mut s = Side {
            root,
            map: SpillMap::new(cx.tx.engine().spill_dir(OP_KIND)),
            granted: 0,
            frontier: Sink::new(cx),
            depth: 0,
            arrivals: 0,
        };
        s.set_level(root, 0, ws, cx)?;
        s.frontier.push_node(root, ws, cx)?;
        Ok(s)
    }

    /// The level of `v`, if visited.
    fn level(&self, v: u64) -> Result<Option<u32>, Error> {
        let mut val = Vec::new();
        if !self.map.lookup(&node_key(v, 0), &mut val)? {
            return Ok(None);
        }
        let b: [u8; 4] = val.as_slice().try_into().map_err(|_| corrupt())?;
        Ok(Some(u32::from_le_bytes(b)))
    }

    fn set_level(
        &mut self,
        v: u64,
        level: u32,
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let Side { map, granted, .. } = self;
        map.insert(
            &node_key(v, 0),
            &level.to_le_bytes(),
            &mut counted(ws, cx, granted),
        )
    }

    /// Records that `h` from `u` reaches `h.to`.
    fn arrive(&mut self, u: u64, h: Hop, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<(), Error> {
        let to = h.to;
        let mut row = vec![Value::Node(u)];
        h.put(&mut row);
        let mark = cx.mark();
        let mut rec = Vec::new();
        cx.encode(&row, &mut rec)?;
        self.arrivals += 1;
        let Side {
            map,
            granted,
            arrivals,
            ..
        } = self;
        map.insert(
            &node_key(to, *arrivals),
            &rec,
            &mut counted(ws, cx, granted),
        )?;
        drop(rec);
        cx.forget(mark);
        Ok(())
    }

    /// Drops the side, its files included, and gives its grants back.
    fn close(self, ws: &mut Workspace) {
        ws.give_back(self.granted);
        self.frontier.close(ws);
    }
}

/// The paths from a side's root to `v` through its recorded iterations,
/// in the side's traversal order, one at a time: every one, or the first.
/// A depth-first search over the iterations recorded per node, read from
/// the side's map at each step, so it holds one path.
struct PathsBack {
    root: u64,
    all: bool,
    groups: usize,
    /// The nodes from `v` back towards the root, each with the arrival
    /// number of the last iteration tried (0: none); `chain[i]` leaves
    /// `stack[i]`.
    stack: Vec<(u64, u64)>,
    chain: Vec<(u64, Hop)>,
    done: bool,
}

impl PathsBack {
    fn new(side: &Side, v: u64, all: bool, groups: usize) -> PathsBack {
        PathsBack {
            root: side.root,
            all,
            groups,
            stack: vec![(v, 0)],
            chain: Vec::new(),
            done: false,
        }
    }

    /// The next path, or `None` after the last. The iterations it holds are
    /// charged as built, and so is the path returned, by [`Found::bytes`]:
    /// the caller ends the charge of the path once it dropped it, and that
    /// of the iterations left with the search.
    fn next(&mut self, cx: &mut Cx<'_>, side: &Side) -> Result<Option<Found>, Error> {
        if self.done {
            return Ok(None);
        }
        let (mut k, mut val) = (Vec::new(), Vec::new());
        while let Some(&mut (node, ref mut last)) = self.stack.last_mut() {
            if node == self.root {
                let hops = self.chain.len();
                let len = 1 + self.chain.iter().map(|(_, h)| h.seq.len()).sum::<usize>();
                cx.build((8 * len + size_of::<Value>() * hops * self.groups) as u64)?;
                let mut f = Found {
                    walk: Vec::with_capacity(len),
                    groups: (0..self.groups).map(|_| Vec::with_capacity(hops)).collect(),
                    hops,
                };
                f.walk.push(self.root);
                for (_, h) in self.chain.iter().rev() {
                    f.walk.extend_from_slice(&h.seq);
                    for (i, g) in h.groups.iter().enumerate() {
                        f.groups[i].push(g.clone());
                    }
                }
                if !self.all {
                    self.done = true;
                }
                self.back(cx);
                return Ok(Some(f));
            }
            let found = (self.all || *last == 0)
                && side
                    .map
                    .seek(&node_key(node, *last), false, &mut k, &mut val)?
                && k.len() == 16
                && k[..8] == node.to_be_bytes();
            if !found {
                self.back(cx);
                continue;
            }
            *last = u64::from_be_bytes(k[8..].try_into().map_err(|_| corrupt())?);
            let mark = cx.mark();
            let row = cx.decode_row(&val)?;
            let Some(&Value::Node(pred)) = row.first() else {
                return Err(corrupt());
            };
            let h = Hop::take(&row[1..], self.groups)?;
            drop(row);
            cx.forget(mark);
            cx.build(h.step_bytes())?;
            self.chain.push((pred, h));
            self.stack.push((pred, 0));
        }
        self.done = true;
        Ok(None)
    }

    /// Leaves the last node, and with it the iteration that reached it.
    fn back(&mut self, cx: &mut Cx<'_>) {
        self.stack.pop();
        if let Some((_, h)) = self.chain.pop() {
            cx.uncharge(h.step_bytes());
        }
    }
}

/// The row of path `f` from input row `base`.
fn row_of(spec: &RepeatOp, base: &[Value], f: &Found) -> Vec<Value> {
    let mut r = base.to_vec();
    let mut ids = f.walk.clone();
    let end = *ids.last().expect("a path ends with a node");
    if !spec.forward {
        ids.reverse();
    }
    r[spec.walk] = Value::Path(ids.into());
    if !spec.into {
        r[spec.to] = Value::Node(end);
    }
    for (k, (_, g)) in spec.groups.iter().enumerate() {
        let mut vals = f.groups[k].clone();
        if !spec.forward {
            vals.reverse();
        }
        r[*g] = Value::List(vals.into());
    }
    r
}

/// The operator of a quantified step (module documentation).
pub(super) struct Repeat {
    child: Box<dyn Operator>,
    fwd: Box<dyn Operator>,
    bwd: Box<dyn Operator>,
    spec: RepeatOp,
    input: Option<Batch>,
    row: usize,
    walks: Option<Walks>,
    /// The rows a search found, returned a batch at a time.
    found: Option<Sink>,
    /// The error that follows the rows of `found`.
    failed: Option<Error>,
    out: Queue,
    ws: Workspace,
    done: bool,
}

impl Repeat {
    pub(super) fn new(
        child: Box<dyn Operator>,
        fwd: Box<dyn Operator>,
        bwd: Box<dyn Operator>,
        spec: RepeatOp,
    ) -> Repeat {
        Repeat {
            child,
            fwd,
            bwd,
            spec,
            input: None,
            row: 0,
            walks: None,
            found: None,
            failed: None,
            out: Queue::default(),
            ws: Workspace::default(),
            done: false,
        }
    }

    /// Whether a traversal from `from` runs against the pattern's
    /// direction (through the body's `bwd` plan).
    fn reverse(&self) -> bool {
        !self.spec.forward
    }

    /// The iterations from `node`: one run of the body's plan, `rev`
    /// from its exit node.
    ///
    /// # Errors
    ///
    /// The plan's, unless it is that of a row ([`Hops::error`]).
    fn hops(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        node: u64,
        rev: bool,
    ) -> Result<Hops, Error> {
        let mark = cx.mark();
        let spec = &self.spec;
        let mut arg = base.to_vec();
        arg[if rev { spec.exit } else { spec.entry }] = Value::Node(node);
        let body = if rev { &mut self.bwd } else { &mut self.fwd };
        let at = cx.push_row(arg);
        let mut out = Vec::new();
        let mut error = None;
        let r = loop {
            match cx.pull(&mut **body) {
                Ok(Some(b)) => {
                    let from = out.len();
                    if from + b.len() > out.capacity() {
                        // Both vectors are held while it grows.
                        let (old, new) = (out.capacity(), (2 * from).max(from + b.len()));
                        if let Err(e) = cx.build((size_of::<Hop>() * new) as u64) {
                            break Err(e);
                        }
                        out.reserve_exact(new - from);
                        cx.uncharge((size_of::<Hop>() * old) as u64);
                    }
                    for row in b.rows() {
                        match hop_of(spec, row, rev) {
                            Ok(h) => out.push(h),
                            Err(e) => {
                                cx.pop_row(at);
                                return Err(e);
                            }
                        }
                    }
                    // A node of high degree gives more iterations than the
                    // cap may hold: they are charged as they come (rmp
                    // #427), not when their frame is.
                    let bytes = out[from..].iter().map(Hop::heap).sum();
                    if let Err(e) = cx.build(bytes) {
                        break Err(e);
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) if cx.is_of_row(&e) => {
                    error = Some(e);
                    break Ok(());
                }
                Err(e) => break Err(e),
            }
        };
        cx.pop_row(at);
        // What it holds does not wait for the next node (rmp #656).
        body.reset();
        r?;
        Ok(Hops {
            list: out,
            charge: cx.claim(mark),
            error,
        })
    }

    /// Queues the row of path `f` from input row `base`.
    fn emit(&mut self, cx: &mut Cx<'_>, base: &[Value], f: &Found) -> Result<(), Error> {
        let spec = &self.spec;
        self.out
            .push_built(cx, f.bytes(), || Ok(row_of(spec, base, f)))
    }

    /// Pushes the row of path `f` from input row `base` to `dst`.
    fn spool(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        f: &Found,
        dst: &mut Sink,
    ) -> Result<(), Error> {
        let mark = cx.mark();
        // The row is made from a copy of the path.
        cx.build(2 * f.bytes())?;
        let row = row_of(&self.spec, base, f);
        dst.push_row(&row, &mut self.ws, cx)?;
        cx.forget(mark);
        Ok(())
    }

    /// The path of no iteration at `node`.
    fn zero(&self, node: u64) -> Found {
        Found {
            walk: vec![node],
            groups: vec![Vec::new(); self.spec.groups.len()],
            hops: 0,
        }
    }

    // -----------------------------------------------------------------
    // Enumeration.

    /// Starts the enumeration of input row `base` from `source`.
    #[inline(never)]
    fn start_walks(
        &mut self,
        cx: &mut Cx<'_>,
        base: Vec<Value>,
        source: u64,
        target: Option<u64>,
    ) -> Result<(), Error> {
        if self.spec.min == 0 && target.is_none_or(|t| t == source) {
            let z = self.zero(source);
            self.emit(cx, &base, &z)?;
        }
        // The edges that other parts of the path pattern took (rmp #572).
        let taken = |s: &Slot| match &base[*s] {
            Value::Edge(e) => vec![*e],
            Value::Path(ids) => ids.iter().skip(1).step_by(2).copied().collect(),
            _ => Vec::new(),
        };
        let used: HashSet<u64> = self.spec.apart.iter().flat_map(taken).collect();
        // As the edges of the trail are charged.
        let trail = 16 * used.len() as u64;
        self.ws.must_grow(cx, trail)?;
        let mut w = Walks {
            target,
            found: self.zero(source),
            used,
            stack: Vec::new(),
            spilled: 0,
            frames: None,
            granted: 0,
            applied: Vec::new(),
            errors: Vec::new(),
            trail,
            base,
        };
        if self.spec.max != Some(0) {
            let hops = self.hops(cx, &w.base, source, self.reverse())?;
            if let Err(e) = self.enter(cx, &mut w, hops) {
                self.end_walks(w);
                return Err(e);
            }
        }
        self.walks = Some(w);
        Ok(())
    }

    /// Pushes the frame of the iterations `h`, with the error after them.
    fn enter(&mut self, cx: &mut Cx<'_>, w: &mut Walks, h: Hops) -> Result<(), Error> {
        self.push_frame(cx, w, (h.list, h.charge))?;
        if let Some(e) = h.error {
            w.errors.push((w.depth(), e));
        }
        Ok(())
    }

    /// Pushes the frame of `hops`, whose charge the workspace takes over.
    /// When it refuses its bytes, the frames in memory spill first
    /// ([`Repeat::spill_frames`]); the new frame is the minimum the search
    /// needs.
    fn push_frame(
        &mut self,
        cx: &mut Cx<'_>,
        w: &mut Walks,
        (hops, charge): (Vec<Hop>, Option<Charge>),
    ) -> Result<(), Error> {
        let bytes = hops.iter().map(Hop::bytes).sum();
        if !self.ws.try_grow(cx, bytes)? {
            self.spill_frames(cx, w)?;
            // Not both at once: a frame that fits would be refused.
            drop(charge);
            if !self.ws.try_grow(cx, bytes)? {
                self.ws.must_grow(cx, bytes)?;
            }
        }
        w.stack.push(Frame {
            hops,
            next: 0,
            bytes,
        });
        Ok(())
    }

    /// Moves every frame in memory, bottom first, to the spill map: each
    /// as the iterations it has not tried, keyed by its depth. A depth
    /// written again replaces the older frame (newest value wins).
    fn spill_frames(&mut self, cx: &mut Cx<'_>, w: &mut Walks) -> Result<(), Error> {
        let frames = std::mem::take(&mut w.stack);
        let mark = cx.mark();
        for f in frames {
            // The row takes the iterations over, still charged as the frame,
            // and needs its slots besides.
            let slots = (f.hops.len() - f.next) * (1 + self.spec.groups.len());
            cx.build((size_of::<Value>() * slots) as u64)?;
            let mut row = Vec::with_capacity(slots);
            for h in f.hops.into_iter().skip(f.next) {
                h.put(&mut row);
            }
            // Both are held until the record is written.
            let mut rec = Vec::new();
            cx.encode(&row, &mut rec)?;
            drop(row);
            self.ws.give_back(f.bytes);
            cx.uncharge((size_of::<Value>() * slots) as u64);
            let map = w
                .frames
                .get_or_insert_with(|| SpillMap::new(cx.tx.engine().spill_dir(OP_KIND)));
            map.insert(
                &w.spilled.to_be_bytes(),
                &rec,
                &mut counted(&mut self.ws, cx, &mut w.granted),
            )?;
            w.spilled += 1;
            drop(rec);
            cx.forget(mark);
        }
        // Write the frames out and give their bytes back: the workspace
        // keeps its reservation (`give_back`), so a map left in memory
        // would take the frames' room inside it and the next frame would
        // grow it past the quota, holding every frame in memory as if
        // nothing had spilled.
        if let Some(map) = w.frames.as_mut() {
            let freed = map.release(&mut counted(&mut self.ws, cx, &mut w.granted))?;
            w.granted -= freed;
            self.ws.give_back(freed);
        }
        Ok(())
    }

    /// Reads the deepest spilled frame back as the top frame.
    fn load_frame(&mut self, cx: &mut Cx<'_>, w: &mut Walks) -> Result<(), Error> {
        // The frames that ended left their room in the workspace, which the
        // charges below cannot use.
        self.ws.trim();
        w.spilled -= 1;
        let key = w.spilled.to_be_bytes();
        let map = w
            .frames
            .as_mut()
            .ok_or_else(|| internal("a spilled frame without its map"))?;
        let mut val = Vec::new();
        if !map.lookup(&key, &mut val)? {
            return Err(internal("a spilled frame missing from its map"));
        }
        // A later spill at this depth writes it again before it is read.
        map.remove_mem(&key);
        let mark = cx.mark();
        let encoded = val.len() as u64;
        cx.build(encoded)?;
        let row = cx.decode_row(&val)?;
        drop(val);
        cx.uncharge(encoded);
        // A frame is one long row, which goes to no batch.
        cx.build((size_of::<Value>() * row.len()) as u64)?;
        let per = 1 + self.spec.groups.len();
        if row.len() % per != 0 {
            return Err(corrupt());
        }
        // The iterations copy the row.
        let n = row.len() / per;
        let ids: usize = row
            .iter()
            .step_by(per)
            .map(|v| match v {
                Value::Path(p) => p.len(),
                _ => 0,
            })
            .sum();
        let own = size_of::<Hop>() * n + 8 * ids + size_of::<Value>() * (row.len() - n);
        cx.build(own as u64)?;
        let mut hops = Vec::with_capacity(n);
        for c in row.chunks(per) {
            hops.push(Hop::take(c, per - 1)?);
        }
        drop(row);
        cx.forget(mark);
        cx.build(own as u64)?;
        let charge = cx.claim(mark);
        self.push_frame(cx, w, (hops, charge))
    }

    /// Gives back what the enumeration `w` holds.
    fn end_walks(&mut self, w: Walks) {
        for f in &w.stack {
            self.ws.give_back(f.bytes);
        }
        self.ws.give_back(w.granted);
        self.ws.give_back(w.trail);
    }

    /// Continues the enumeration until the queue is full or it ends.
    #[inline(never)]
    fn step_walks(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Some(mut w) = self.walks.take() else {
            return Ok(());
        };
        let r = self.run_walks(cx, &mut w);
        if r.is_ok() && w.live() {
            self.walks = Some(w);
        } else {
            self.end_walks(w);
        }
        r
    }

    /// Undoes the last applied iteration of `w`, if any.
    fn undo_last(&mut self, w: &mut Walks) {
        if let Some(h) = w.applied.pop() {
            undo(w, &h);
            let b = trail_bytes(&h);
            w.trail -= b;
            self.ws.give_back(b);
        }
    }

    fn run_walks(&mut self, cx: &mut Cx<'_>, w: &mut Walks) -> Result<(), Error> {
        let rev = self.reverse();
        while !self.out.full(cx) {
            let Some(top) = w.stack.last_mut() else {
                if w.spilled == 0 {
                    return Ok(());
                }
                self.load_frame(cx, w)?;
                continue;
            };
            if top.next >= top.hops.len() {
                let depth = w.depth();
                if let Some((_, e)) = w.errors.pop_if(|(d, _)| *d == depth) {
                    return Err(e);
                }
                let f = w.stack.pop().expect("a frame");
                self.ws.give_back(f.bytes);
                self.undo_last(w);
                continue;
            }
            let h = top.hops[top.next].clone();
            top.next += 1;
            cx.st.tick()?;
            if h.edges().any(|e| w.used.contains(&e)) {
                continue;
            }
            let b = trail_bytes(&h);
            self.ws.must_grow(cx, b)?;
            w.trail += b;
            w.found.walk.extend_from_slice(&h.seq);
            w.used.extend(h.edges());
            for (k, g) in h.groups.iter().enumerate() {
                w.found.groups[k].push(g.clone());
            }
            w.found.hops += 1;
            let end = h.to;
            w.applied.push(h);
            let depth = w.applied.len() as u64;
            if depth >= self.spec.min && w.target.is_none_or(|t| t == end) {
                self.emit(cx, &w.base, &w.found)?;
            }
            if self.spec.max.is_none_or(|m| depth < m) {
                let hops = self.hops(cx, &w.base, end, rev)?;
                self.enter(cx, w, hops)?;
            } else {
                self.undo_last(w);
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Shortest paths.

    /// Pushes to `out` the row of every path from `side`'s root to `v`
    /// (every one, or the first).
    fn emit_back(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        side: &Side,
        v: u64,
        all: bool,
        out: &mut Sink,
    ) -> Result<(), Error> {
        let mut paths = PathsBack::new(side, v, all, self.spec.groups.len());
        let mark = cx.mark();
        while let Some(f) = paths.next(cx, side)? {
            cx.st.tick()?;
            self.spool(cx, base, &f, out)?;
            cx.uncharge(f.bytes());
        }
        cx.forget(mark);
        Ok(())
    }

    /// Advances `side` one level, `rev` against the pattern's direction,
    /// skipping iterations over `exclude`. With `meet`, the nodes it
    /// reaches first that the other side has visited go to its spool; with
    /// `emit`, the paths to each frontier node of level 1 or more go to
    /// that spool as the node is expanded (its iterations are complete).
    ///
    /// Returns the first error of an iteration. A search for one node goes on
    /// over the level, which may still reach it; one for every node expands no
    /// further, and the paths to the nodes it has reached go to the spool.
    #[allow(clippy::too_many_arguments)]
    fn expand(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        side: &mut Side,
        rev: bool,
        exclude: &HashSet<u64>,
        all: bool,
        mut meet: Option<(&Side, &mut Sink)>,
        mut emit: Option<&mut Sink>,
    ) -> Result<Option<Error>, Error> {
        let l = side.depth;
        let mut failed = None;
        let mut cur = std::mem::replace(&mut side.frontier, Sink::new(cx));
        let mut next = Sink::new(cx);
        while let Some(u) = cur.next_node(&mut self.ws, cx)? {
            if l >= 1
                && let Some(out) = emit.as_deref_mut()
            {
                self.emit_back(cx, base, side, u, all, out)?;
            }
            let Hops {
                list,
                charge: _charge,
                error,
            } = self.hops(cx, base, u, rev)?;
            for h in list {
                cx.st.tick()?;
                if h.edges().any(|e| exclude.contains(&e)) {
                    continue;
                }
                let first = match side.level(h.to)? {
                    None => true,
                    Some(lv) if lv == l + 1 && all => false,
                    Some(_) => continue,
                };
                if first {
                    side.set_level(h.to, l + 1, &mut self.ws, cx)?;
                    next.push_node(h.to, &mut self.ws, cx)?;
                    if let Some((other, spool)) = meet.as_mut()
                        && other.level(h.to)?.is_some()
                    {
                        spool.push_node(h.to, &mut self.ws, cx)?;
                    }
                }
                side.arrive(u, h, &mut self.ws, cx)?;
            }
            failed = failed.or(error);
            if failed.is_some()
                && let Some(out) = emit.as_deref_mut()
            {
                while let Some(u) = cur.next_node(&mut self.ws, cx)? {
                    self.emit_back(cx, base, side, u, all, out)?;
                }
                break;
            }
        }
        cur.close(&mut self.ws);
        side.frontier = next;
        side.depth = l + 1;
        Ok(failed)
    }

    /// Pushes to `dst` the shortest paths from `source` to `target`
    /// (distinct), of at most `max` iterations, avoiding the edges
    /// `exclude`, each after `prefix` when given: a bidirectional search
    /// (module documentation). Returns their length without `prefix`, or
    /// `None` when there is none, and the error of an iteration that could
    /// lead to a path as short, unless one path is enough and was found.
    #[allow(clippy::too_many_arguments)]
    fn pair(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        (source, target): (u64, u64),
        exclude: &HashSet<u64>,
        max: Option<u64>,
        all: bool,
        prefix: Option<&Found>,
        dst: &mut Sink,
    ) -> Result<(Option<usize>, Option<Hidden>), Error> {
        let rev = self.reverse();
        let mut fwd = Side::new(source, &mut self.ws, cx)?;
        let mut bwd = Side::new(target, &mut self.ws, cx)?;
        let r = self.pair_search(
            cx, base, &mut fwd, &mut bwd, rev, exclude, max, all, prefix, dst,
        );
        fwd.close(&mut self.ws);
        bwd.close(&mut self.ws);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn pair_search(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        fwd: &mut Side,
        bwd: &mut Side,
        rev: bool,
        exclude: &HashSet<u64>,
        max: Option<u64>,
        all: bool,
        prefix: Option<&Found>,
        dst: &mut Sink,
    ) -> Result<(Option<usize>, Option<Hidden>), Error> {
        let groups = self.spec.groups.len();
        loop {
            if fwd.frontier.len() == 0 || bwd.frontier.len() == 0 {
                return Ok((None, None));
            }
            if max.is_some_and(|m| u64::from(fwd.depth + bwd.depth) >= m) {
                return Ok((None, None));
            }
            let forward = fwd.frontier.len() <= bwd.frontier.len();
            let mut meet = Sink::new(cx);
            let failed = if forward {
                self.expand(
                    cx,
                    base,
                    fwd,
                    rev,
                    exclude,
                    all,
                    Some((&*bwd, &mut meet)),
                    None,
                )?
            } else {
                self.expand(
                    cx,
                    base,
                    bwd,
                    !rev,
                    exclude,
                    all,
                    Some((&*fwd, &mut meet)),
                    None,
                )?
            };
            let failed = failed.map(|e| ((fwd.depth + bwd.depth) as usize, e));
            if meet.len() == 0 {
                meet.close(&mut self.ws);
                if failed.is_some() {
                    return Ok((None, failed));
                }
                continue;
            }
            let mut len = None;
            let mark = cx.mark();
            'meet: while let Some(m) = meet.next_node(&mut self.ws, cx)? {
                let mut fs = PathsBack::new(fwd, m, all, groups);
                while let Some(f) = fs.next(cx, fwd)? {
                    let mut bs = PathsBack::new(bwd, m, all, groups);
                    while let Some(b) = bs.next(cx, bwd)? {
                        cx.st.tick()?;
                        // The whole path, in vectors that grow to up to
                        // twice their bytes.
                        let whole = 2 * (prefix.map_or(0, Found::bytes) + f.bytes() + b.bytes());
                        cx.build(whole)?;
                        // `b` runs from the target to `m`: reversed, it
                        // continues `f` from `m` to the target.
                        let mut p = match prefix {
                            Some(p) => {
                                let mut p = p.clone();
                                p.walk.extend(f.walk.iter().skip(1));
                                for (k, g) in f.groups.iter().enumerate() {
                                    p.groups[k].extend(g.iter().cloned());
                                }
                                p.hops += f.hops;
                                p
                            }
                            None => f.clone(),
                        };
                        p.walk.extend(b.walk.iter().rev().skip(1));
                        for (k, g) in b.groups.iter().enumerate() {
                            p.groups[k].extend(g.iter().rev().cloned());
                        }
                        p.hops += b.hops;
                        len = Some(f.hops + b.hops);
                        self.spool(cx, base, &p, dst)?;
                        cx.uncharge(whole + b.bytes());
                        if !all {
                            break 'meet;
                        }
                    }
                    cx.uncharge(f.bytes());
                }
            }
            cx.forget(mark);
            meet.close(&mut self.ws);
            return Ok((len, failed.filter(|_| all)));
        }
    }

    /// Pushes to `dst` the shortest closed trails at `source` of at least
    /// one iteration (module documentation), in the order of their first
    /// iteration.
    ///
    /// # Errors
    ///
    /// That of an iteration that could lead to a trail that belongs to the
    /// answer.
    fn closed(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        all: bool,
        dst: &mut Sink,
    ) -> Result<(), Error> {
        let Hops {
            list: first,
            charge: _charge,
            error,
        } = self.hops(cx, base, source, self.reverse())?;
        let mut best: Option<usize> = None;
        // The error that could hide the shortest trail.
        let mut failed: Option<Hidden> = error.map(|e| (1, e));
        // The rows of the shortest length met so far.
        let mut keep = Sink::new(cx);
        for h in first {
            cx.st.tick()?;
            let prefix = Found {
                walk: std::iter::once(source)
                    .chain(h.seq.iter().copied())
                    .collect(),
                groups: h.groups.iter().map(|g| vec![g.clone()]).collect(),
                hops: 1,
            };
            let mut cand = Sink::new(cx);
            let len = if h.to == source {
                self.spool(cx, base, &prefix, &mut cand)?;
                Some(1)
            } else {
                let max = self.spec.max.map(|m| m.saturating_sub(1));
                // Only a trail as short as the best is of use, or a shorter
                // one when one trail is enough.
                let useful = best.map(|b| (b as u64).saturating_sub(if all { 1 } else { 2 }));
                let max = match (max, useful) {
                    (Some(m), Some(u)) => Some(m.min(u)),
                    (m, u) => m.or(u),
                };
                if max == Some(0) {
                    cand.close(&mut self.ws);
                    continue;
                }
                let exclude: HashSet<u64> = h.edges().collect();
                let (len, hidden) = self.pair(
                    cx,
                    base,
                    (h.to, source),
                    &exclude,
                    max,
                    all,
                    Some(&prefix),
                    &mut cand,
                )?;
                if let Some((l, e)) = hidden
                    && failed.as_ref().is_none_or(|(f, _)| l + 1 < *f)
                {
                    failed = Some((l + 1, e));
                }
                len.map(|l| l + 1)
            };
            let Some(len) = len else {
                cand.close(&mut self.ws);
                continue;
            };
            match best {
                Some(b) if len > b => cand.close(&mut self.ws),
                Some(b) if len == b => {
                    if all {
                        cand.drain_into(&mut keep, &mut self.ws, cx)?;
                    } else {
                        cand.close(&mut self.ws);
                    }
                }
                _ => {
                    best = Some(len);
                    std::mem::replace(&mut keep, cand).close(&mut self.ws);
                }
            }
        }
        if let Some((l, e)) = failed
            && best.is_none_or(|b| l < b || (all && l == b))
        {
            keep.close(&mut self.ws);
            return Err(e);
        }
        keep.drain_into(dst, &mut self.ws, cx)
    }

    /// Pushes to `out` the path of no iteration or the shortest closed
    /// trails at `source`.
    fn at_source(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        all: bool,
        out: &mut Sink,
    ) -> Result<(), Error> {
        if self.spec.min == 0 {
            let z = self.zero(source);
            self.spool(cx, base, &z, out)
        } else {
            self.closed(cx, base, source, all, out)
        }
    }

    /// Finds the shortest paths of input row `base` (module
    /// documentation), to `target` or to every node, into a spool that
    /// [`Repeat::drain_found`] returns a batch at a time, and after them the
    /// error of a path that the answer still needs, if there is one.
    #[inline(never)]
    fn shortest(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        target: Option<u64>,
        all: bool,
    ) -> Result<(), Error> {
        let mut out = Sink::new(cx);
        match target {
            Some(t) if t == source => self.at_source(cx, base, source, all, &mut out)?,
            Some(t) => {
                let empty = HashSet::new();
                let max = self.spec.max;
                let (_, hidden) =
                    self.pair(cx, base, (source, t), &empty, max, all, None, &mut out)?;
                self.failed = hidden.map(|(_, e)| e);
            }
            None => {
                let at_source = match self.at_source(cx, base, source, all, &mut out) {
                    Err(e) if cx.is_of_row(&e) => Some(e),
                    r => r.map(|()| None)?,
                };
                let rev = self.reverse();
                let empty = HashSet::new();
                let mut side = Side::new(source, &mut self.ws, cx)?;
                let r = self.search_all(cx, base, &mut side, rev, &empty, all, &mut out);
                side.close(&mut self.ws);
                let search = r?;
                self.failed = at_source.or(search);
            }
        }
        self.found = Some(out);
        Ok(())
    }

    /// The search from `side`'s root to every node, the paths to each node
    /// pushed to `out` in breadth-first order. An error ends it, with every
    /// path found so far pushed: each is a shortest one, since a longer one is
    /// never found first.
    #[allow(clippy::too_many_arguments)]
    fn search_all(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        side: &mut Side,
        rev: bool,
        exclude: &HashSet<u64>,
        all: bool,
        out: &mut Sink,
    ) -> Result<Option<Error>, Error> {
        let mut failed = None;
        while failed.is_none()
            && side.frontier.len() > 0
            && self.spec.max.is_none_or(|m| u64::from(side.depth) < m)
        {
            failed = self.expand(cx, base, side, rev, exclude, all, None, Some(&mut *out))?;
        }
        // The last level is not expanded: its paths go out here.
        if side.depth >= 1 {
            let mut cur = std::mem::replace(&mut side.frontier, Sink::new(cx));
            while let Some(u) = cur.next_node(&mut self.ws, cx)? {
                self.emit_back(cx, base, side, u, all, out)?;
            }
            cur.close(&mut self.ws);
        }
        Ok(failed)
    }

    /// Queues the rows a search found until the queue is full or they end.
    ///
    /// # Errors
    ///
    /// After the last row, the error the search met.
    #[inline(never)]
    fn drain_found(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Some(mut s) = self.found.take() else {
            return Ok(());
        };
        while !self.out.full(cx) {
            match s.next(&mut self.ws, cx)? {
                Some(rec) => {
                    self.out.push_decoded(cx, rec)?;
                }
                None => {
                    s.close(&mut self.ws);
                    return self.failed.take().map_or(Ok(()), Err);
                }
            }
        }
        self.found = Some(s);
        Ok(())
    }
}

/// Undoes the last iteration `h` of an enumeration.
fn undo(w: &mut Walks, h: &Hop) {
    let keep = w.found.walk.len() - h.seq.len();
    w.found.walk.truncate(keep);
    for e in h.edges() {
        w.used.remove(&e);
    }
    for g in &mut w.found.groups {
        g.pop();
    }
    w.found.hops -= 1;
}

/// The iteration a row of the body's plan describes, `rev` from its exit
/// node.
fn hop_of(spec: &RepeatOp, row: &[Value], rev: bool) -> Result<Hop, Error> {
    let mut ids = Vec::with_capacity(spec.body_walk.len());
    for s in &spec.body_walk {
        match row[*s] {
            Value::Node(id) | Value::Edge(id) => ids.push(id),
            _ => {
                return Err(internal(
                    "an iteration of a quantified step without its elements",
                ));
            }
        }
    }
    if rev {
        ids.reverse();
    }
    let to = *ids.last().ok_or_else(|| internal("an empty iteration"))?;
    Ok(Hop {
        to,
        seq: ids[1..].to_vec(),
        groups: spec.groups.iter().map(|(i, _)| row[*i].clone()).collect(),
    })
}

impl Repeat {
    /// Queues rows until the queue is full or the input ends.
    fn fill(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        while !self.out.full(cx) {
            if self.walks.is_some() {
                self.step_walks(cx)?;
                continue;
            }
            if self.found.is_some() {
                self.drain_found(cx)?;
                continue;
            }
            if self.done {
                break;
            }
            let need = self.input.as_ref().is_none_or(|b| self.row >= b.len());
            if need {
                if self.out.heavy(cx) {
                    break;
                }
                self.out.settle(cx)?;
                match cx.pull(&mut *self.child)? {
                    Some(b) => {
                        self.out.read(&b);
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => {
                        // The operators above may run long after this one
                        // (rmp #656).
                        self.ws.release();
                        self.done = true;
                        break;
                    }
                }
            }
            let base = self
                .input
                .as_ref()
                .expect("an input batch")
                .row(self.row)
                .to_vec();
            self.row += 1;
            let Value::Node(source) = base[self.spec.from] else {
                continue;
            };
            let target = if self.spec.into {
                match base[self.spec.to] {
                    Value::Node(t) => Some(t),
                    _ => continue,
                }
            } else {
                None
            };
            match self.spec.shortest {
                Some(all) => self.shortest(cx, &base, source, target, all)?,
                None => self.start_walks(cx, base, source, target)?,
            }
        }
        Ok(())
    }
}

impl Operator for Repeat {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let r = if self.out.waits() {
            Ok(())
        } else {
            self.fill(cx)
        };
        self.out.finish(cx, self.input.as_ref(), r)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.input = None;
        self.row = 0;
        self.walks = None;
        self.found = None;
        self.failed = None;
        self.out.clear();
        self.ws.release();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.extend([
            take(&mut self.child),
            take(&mut self.fwd),
            take(&mut self.bwd),
        ]);
    }

    fn held(&self) -> u64 {
        self.ws.peak()
    }
}

/// The count of a selector, an `INT64` literal or a parameter.
///
/// # Errors
///
/// 22G0F, "invalid number of paths or groups", below 1; 22G03 for a value
/// that is not an integer.
pub(super) fn path_count(e: &Expr, cx: &mut Cx<'_>) -> Result<u64, Error> {
    let row = cx.st.argument();
    match eval(e, &row, cx)? {
        Value::Int(n) if n >= 1 => Ok(n.unsigned_abs()),
        Value::Int(_) => Err(Error::new(
            codes::C22G0F,
            "data exception: invalid number of paths or groups: it must be at least 1",
        )),
        other => Err(invalid_type(&format!(
            "a number of paths or groups of {}",
            type_name(&other)
        ))),
    }
}

/// The selection of a selective path pattern (module documentation).
pub(super) struct Select {
    child: Box<dyn Operator>,
    selector: Selector,
    ends: (Slot, Slot),
    path: Slot,
    /// The selector's count, evaluated at the first call.
    k: Option<u64>,
    /// The current partition: its end nodes, the rows kept, the lengths
    /// met, the last length and the shortest.
    key: Option<(Value, Value)>,
    taken: u64,
    lengths: u64,
    last: i64,
    shortest: i64,
}

impl Select {
    pub(super) fn new(
        child: Box<dyn Operator>,
        selector: Selector,
        ends: (Slot, Slot),
        path: Slot,
    ) -> Select {
        Select {
            child,
            selector,
            ends,
            path,
            k: None,
            key: None,
            taken: 0,
            lengths: 0,
            last: -1,
            shortest: -1,
        }
    }
}

impl Operator for Select {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let k = match self.k {
            Some(k) => k,
            None => {
                let k = match &self.selector {
                    Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) => {
                        path_count(e, cx)?
                    }
                    Selector::All | Selector::AllShortest | Selector::AnyShortest => 1,
                };
                self.k = Some(k);
                k
            }
        };
        loop {
            let Some(b) = cx.pull(&mut *self.child)? else {
                return Ok(None);
            };
            let mut out = Batch::new(b.width());
            out.inherit(&b);
            for row in b.rows() {
                let key = (row[self.ends.0].clone(), row[self.ends.1].clone());
                let len = match &row[self.path] {
                    Value::Path(p) => (p.len() / 2) as i64,
                    _ => -1,
                };
                if self.key.as_ref() != Some(&key) {
                    self.key = Some(key);
                    self.taken = 0;
                    self.lengths = 0;
                    self.last = -1;
                    self.shortest = len;
                }
                let keep = match self.selector {
                    Selector::Any(_) | Selector::Shortest(_) => self.taken < k,
                    Selector::All => true,
                    Selector::AnyShortest => self.taken < 1,
                    Selector::AllShortest => len == self.shortest,
                    Selector::ShortestGroups(_) => {
                        if len != self.last {
                            self.lengths += 1;
                            self.last = len;
                        }
                        self.lengths <= k
                    }
                };
                if keep {
                    self.taken += 1;
                    out.push(row);
                }
            }
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
    }

    fn reset(&mut self) {
        self.child.reset();
        self.k = None;
        self.key = None;
        self.taken = 0;
        self.lengths = 0;
        self.last = -1;
        self.shortest = -1;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}
