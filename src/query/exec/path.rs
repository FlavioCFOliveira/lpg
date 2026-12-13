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
//! * **Memory.** The search state (frames, levels, predecessor lists) is
//!   charged to a [`Workspace`] through `must_grow` and given back when a
//!   search ends: it cannot spill, so a refusal fails the statement with
//!   51N72 or 51N73 (TS-20 Memory: reservations of operators that cannot
//!   spill). The selection's sort spills as any sort does.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::{HashMap, HashSet};

use super::ops::Queue;
use super::{Batch, Cx, Operator, Workspace, value_bytes};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::bound::Selector;
use crate::query::expr::{Expr, Slot, eval, internal, invalid_type, type_name};
use crate::query::plan::RepeatOp;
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

    /// The bytes it holds, for the workspace.
    fn bytes(&self) -> u64 {
        (64 + 8 * self.seq.len() + self.groups.iter().map(value_bytes).sum::<usize>()) as u64
    }
}

/// A path found: its elements from the start in traversal order, the
/// values of each group variable per iteration, and its iterations.
#[derive(Debug, Clone)]
struct Found {
    walk: Vec<u64>,
    groups: Vec<Vec<Value>>,
    hops: usize,
}

/// A frame of the depth-first search: the iterations from a node and the
/// next one to try, and the bytes charged for them.
struct Frame {
    hops: Vec<Hop>,
    next: usize,
    bytes: u64,
}

/// The enumeration of one input row.
struct Walks {
    base: Vec<Value>,
    target: Option<u64>,
    found: Found,
    used: HashSet<u64>,
    stack: Vec<Frame>,
    applied: Vec<Hop>,
}

/// One side of a breadth-first search: the level of each node visited,
/// the iterations that reach it from the level before, the frontier and
/// its level.
struct Side {
    level: HashMap<u64, u32>,
    preds: HashMap<u64, Vec<(u64, Hop)>>,
    frontier: Vec<u64>,
    depth: u32,
}

impl Side {
    fn new(root: u64) -> Side {
        Side {
            level: HashMap::from([(root, 0)]),
            preds: HashMap::new(),
            frontier: vec![root],
            depth: 0,
        }
    }
}

/// The paths from `root` to `v` through the predecessor lists `preds`,
/// in the side's traversal order: every one, or the first.
fn paths_back(
    preds: &HashMap<u64, Vec<(u64, Hop)>>,
    root: u64,
    v: u64,
    groups: usize,
    all: bool,
) -> Vec<Found> {
    let mut out = Vec::new();
    // The nodes from `v` back towards `root`, each with the next of its
    // predecessors to try; `chain[i]` leaves `stack[i]`.
    let mut stack: Vec<(u64, usize)> = vec![(v, 0)];
    let mut chain: Vec<&(u64, Hop)> = Vec::new();
    while let Some(&mut (node, ref mut next)) = stack.last_mut() {
        if node == root {
            let mut f = Found {
                walk: vec![root],
                groups: vec![Vec::new(); groups],
                hops: chain.len(),
            };
            for (_, h) in chain.iter().rev() {
                f.walk.extend_from_slice(&h.seq);
                for (k, g) in h.groups.iter().enumerate() {
                    f.groups[k].push(g.clone());
                }
            }
            out.push(f);
            if !all {
                break;
            }
            stack.pop();
            chain.pop();
            continue;
        }
        let ps = preds.get(&node).map_or(&[][..], Vec::as_slice);
        if *next >= ps.len() || (!all && *next >= 1) {
            stack.pop();
            chain.pop();
            continue;
        }
        let p = &ps[*next];
        *next += 1;
        chain.push(p);
        stack.push((p.0, 0));
    }
    out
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
    fn hops(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        node: u64,
        rev: bool,
    ) -> Result<Vec<Hop>, Error> {
        let spec = &self.spec;
        let mut arg = base.to_vec();
        arg[if rev { spec.exit } else { spec.entry }] = Value::Node(node);
        let body = if rev { &mut self.bwd } else { &mut self.fwd };
        cx.st.args.push(arg);
        body.reset();
        let mut out = Vec::new();
        let r = loop {
            match body.next_batch(cx) {
                Ok(Some(b)) => {
                    for row in b.rows() {
                        match hop_of(spec, row, rev) {
                            Ok(h) => out.push(h),
                            Err(e) => {
                                cx.st.args.pop();
                                return Err(e);
                            }
                        }
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        cx.st.args.pop();
        r.map(|()| out)
    }

    /// Queues the row of path `f` from input row `base`.
    fn emit(&mut self, base: &[Value], f: &Found) {
        let spec = &self.spec;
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
        self.out.push(r);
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
    fn start_walks(
        &mut self,
        cx: &mut Cx<'_>,
        base: Vec<Value>,
        source: u64,
        target: Option<u64>,
    ) -> Result<(), Error> {
        if self.spec.min == 0 && target.is_none_or(|t| t == source) {
            let z = self.zero(source);
            self.emit(&base, &z);
        }
        let mut w = Walks {
            target,
            found: self.zero(source),
            used: HashSet::new(),
            stack: Vec::new(),
            applied: Vec::new(),
            base,
        };
        if self.spec.max != Some(0) {
            let hops = self.hops(cx, &w.base, source, self.reverse())?;
            let bytes = hops.iter().map(Hop::bytes).sum();
            self.ws.must_grow(cx, bytes)?;
            w.stack.push(Frame {
                hops,
                next: 0,
                bytes,
            });
        }
        self.walks = Some(w);
        Ok(())
    }

    /// Continues the enumeration until the queue is full or it ends.
    fn step_walks(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Some(mut w) = self.walks.take() else {
            return Ok(());
        };
        let r = self.run_walks(cx, &mut w);
        if r.is_ok() && !w.stack.is_empty() {
            self.walks = Some(w);
        } else {
            for f in &w.stack {
                self.ws.give_back(f.bytes);
            }
        }
        r
    }

    fn run_walks(&mut self, cx: &mut Cx<'_>, w: &mut Walks) -> Result<(), Error> {
        let rev = self.reverse();
        while !self.out.full() {
            let Some(top) = w.stack.last_mut() else {
                return Ok(());
            };
            if top.next >= top.hops.len() {
                let f = w.stack.pop().expect("a frame");
                self.ws.give_back(f.bytes);
                if let Some(h) = w.applied.pop() {
                    undo(w, &h);
                }
                continue;
            }
            let h = top.hops[top.next].clone();
            top.next += 1;
            cx.st.tick()?;
            if h.edges().any(|e| w.used.contains(&e)) {
                continue;
            }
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
                let f = w.found.clone();
                self.emit(&w.base, &f);
            }
            if self.spec.max.is_none_or(|m| depth < m) {
                let hops = self.hops(cx, &w.base, end, rev)?;
                let bytes = hops.iter().map(Hop::bytes).sum();
                self.ws.must_grow(cx, bytes)?;
                w.stack.push(Frame {
                    hops,
                    next: 0,
                    bytes,
                });
            } else if let Some(h) = w.applied.pop() {
                undo(w, &h);
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Shortest paths.

    /// Advances `side` one level, `rev` against the pattern's direction,
    /// skipping iterations over `exclude`; returns the nodes it reached
    /// first. `charged` counts the bytes charged.
    #[allow(clippy::too_many_arguments)]
    fn expand(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        side: &mut Side,
        rev: bool,
        exclude: &HashSet<u64>,
        all: bool,
        charged: &mut u64,
    ) -> Result<Vec<u64>, Error> {
        let l = side.depth;
        let mut next = Vec::new();
        for u in std::mem::take(&mut side.frontier) {
            for h in self.hops(cx, base, u, rev)? {
                cx.st.tick()?;
                if h.edges().any(|e| exclude.contains(&e)) {
                    continue;
                }
                let first = match side.level.get(&h.to) {
                    None => true,
                    Some(&lv) if lv == l + 1 && all => false,
                    Some(_) => continue,
                };
                let bytes = h.bytes() + 48;
                self.ws.must_grow(cx, bytes)?;
                *charged += bytes;
                if first {
                    side.level.insert(h.to, l + 1);
                    next.push(h.to);
                }
                side.preds.entry(h.to).or_default().push((u, h));
            }
        }
        side.frontier = next.clone();
        side.depth = l + 1;
        Ok(next)
    }

    /// The shortest paths from `source` to `target` (distinct), of at
    /// most `max` iterations, avoiding the edges `exclude`: a
    /// bidirectional search (module documentation).
    #[allow(clippy::too_many_arguments)]
    fn pair(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        (source, target): (u64, u64),
        exclude: &HashSet<u64>,
        max: Option<u64>,
        all: bool,
        charged: &mut u64,
    ) -> Result<Vec<Found>, Error> {
        let rev = self.reverse();
        let groups = self.spec.groups.len();
        let mut fwd = Side::new(source);
        let mut bwd = Side::new(target);
        loop {
            if fwd.frontier.is_empty() || bwd.frontier.is_empty() {
                return Ok(Vec::new());
            }
            if max.is_some_and(|m| u64::from(fwd.depth + bwd.depth) >= m) {
                return Ok(Vec::new());
            }
            let forward = fwd.frontier.len() <= bwd.frontier.len();
            let new = if forward {
                self.expand(cx, base, &mut fwd, rev, exclude, all, charged)?
            } else {
                self.expand(cx, base, &mut bwd, !rev, exclude, all, charged)?
            };
            let other = if forward { &bwd } else { &fwd };
            let meet: Vec<u64> = new
                .into_iter()
                .filter(|v| other.level.contains_key(v))
                .collect();
            if meet.is_empty() {
                continue;
            }
            let mut out = Vec::new();
            for m in meet {
                for f in paths_back(&fwd.preds, source, m, groups, all) {
                    for b in paths_back(&bwd.preds, target, m, groups, all) {
                        // `b` runs from the target to `m`: reversed, it
                        // continues `f` from `m` to the target.
                        let mut walk = f.walk.clone();
                        walk.extend(b.walk.iter().rev().skip(1));
                        let mut gs = f.groups.clone();
                        for (k, g) in b.groups.iter().enumerate() {
                            gs[k].extend(g.iter().rev().cloned());
                        }
                        out.push(Found {
                            walk,
                            groups: gs,
                            hops: f.hops + b.hops,
                        });
                        if !all {
                            return Ok(out);
                        }
                    }
                }
            }
            return Ok(out);
        }
    }

    /// The shortest closed trails at `source` of at least one iteration
    /// (module documentation).
    fn closed(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        all: bool,
        charged: &mut u64,
    ) -> Result<Vec<Found>, Error> {
        let first = self.hops(cx, base, source, self.reverse())?;
        let mut best: Option<usize> = None;
        let mut out: Vec<Found> = Vec::new();
        for h in first {
            cx.st.tick()?;
            let rest = if h.to == source {
                vec![self.zero(source)]
            } else {
                let max = self.spec.max.map(|m| m.saturating_sub(1));
                if max == Some(0) {
                    continue;
                }
                let exclude: HashSet<u64> = h.edges().collect();
                self.pair(cx, base, (h.to, source), &exclude, max, all, charged)?
            };
            let Some(len) = rest.first().map(|r| r.hops + 1) else {
                continue;
            };
            match best {
                Some(b) if len > b => continue,
                Some(b) if len < b => {
                    out.clear();
                    best = Some(len);
                }
                None => best = Some(len),
                _ => {}
            }
            for r in rest {
                let mut walk = vec![source];
                walk.extend_from_slice(&h.seq);
                walk.extend(r.walk.iter().skip(1));
                let mut groups: Vec<Vec<Value>> =
                    h.groups.iter().map(|g| vec![g.clone()]).collect();
                for (k, g) in r.groups.into_iter().enumerate() {
                    groups[k].extend(g);
                }
                out.push(Found {
                    walk,
                    groups,
                    hops: len,
                });
            }
        }
        if !all {
            out.truncate(1);
        }
        Ok(out)
    }

    /// Queues the shortest paths of input row `base` (module
    /// documentation): to `target`, or to every node.
    fn shortest(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        target: Option<u64>,
        all: bool,
    ) -> Result<(), Error> {
        let mut charged = 0;
        let r = self.shortest_paths(cx, base, source, target, all, &mut charged);
        self.ws.give_back(charged);
        r
    }

    fn shortest_paths(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        target: Option<u64>,
        all: bool,
        charged: &mut u64,
    ) -> Result<(), Error> {
        let at_source = |me: &mut Self, cx: &mut Cx<'_>, charged: &mut u64| {
            if me.spec.min == 0 {
                Ok(vec![me.zero(source)])
            } else {
                me.closed(cx, base, source, all, charged)
            }
        };
        match target {
            Some(t) if t == source => {
                for f in at_source(self, cx, charged)? {
                    self.emit(base, &f);
                }
            }
            Some(t) => {
                let empty = HashSet::new();
                let max = self.spec.max;
                for f in self.pair(cx, base, (source, t), &empty, max, all, charged)? {
                    self.emit(base, &f);
                }
            }
            None => {
                for f in at_source(self, cx, charged)? {
                    self.emit(base, &f);
                }
                let rev = self.reverse();
                let empty = HashSet::new();
                let mut side = Side::new(source);
                let mut order = Vec::new();
                while !side.frontier.is_empty()
                    && self.spec.max.is_none_or(|m| u64::from(side.depth) < m)
                {
                    let new = self.expand(cx, base, &mut side, rev, &empty, all, charged)?;
                    order.extend(new);
                }
                let groups = self.spec.groups.len();
                for v in order {
                    for f in paths_back(&side.preds, source, v, groups, all) {
                        self.emit(base, &f);
                    }
                }
            }
        }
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

impl Operator for Repeat {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        while !self.out.full() {
            if self.walks.is_some() {
                self.step_walks(cx)?;
                continue;
            }
            if self.done {
                break;
            }
            let need = self.input.as_ref().is_none_or(|b| self.row >= b.len());
            if need {
                match self.child.next_batch(cx)? {
                    Some(b) => {
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => {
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
        Ok(self.out.take(cx.st.width))
    }

    fn reset(&mut self) {
        self.child.reset();
        self.input = None;
        self.row = 0;
        self.walks = None;
        self.out.clear();
        self.ws.release();
        self.done = false;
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
fn path_count(e: &Expr, cx: &mut Cx<'_>) -> Result<u64, Error> {
    let row = cx.st.argument();
    match eval(e, &row, cx)? {
        Value::Int(n) if n >= 1 => Ok(n.unsigned_abs()),
        Value::Int(n) => Err(Error::new(
            codes::C22G0F,
            format!("data exception: invalid number of paths or groups: {n}"),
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
                    Selector::AllShortest | Selector::AnyShortest => 1,
                };
                self.k = Some(k);
                k
            }
        };
        loop {
            let Some(b) = self.child.next_batch(cx)? else {
                return Ok(None);
            };
            let mut out = Batch::new(b.width());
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
}
