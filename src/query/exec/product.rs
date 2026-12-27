//! The path matcher (rmp #570–#573; [TS-20] Execution): runs the program of
//! a path pattern ([`crate::query::plan::product`]) from a bound node, once
//! per input row.
//!
//! * **State** ([`Run`]): the walk, the row with the slots bound so far, the
//!   open iterations with their lists, the open scopes, the operands of
//!   multiset alternations taken and the conditions held. Every change is
//!   logged, so going back to a choice point undoes the changes after it.
//! * **Every path** (no selector): a depth-first search. A choice point
//!   keeps its place in the adjacency of its node; when the workspace is
//!   full, the entries read ahead by the points below the last one are
//!   dropped and read again when the search returns to them.
//! * **Selectors**: a breadth-first search by the number of edges. A state
//!   that waits for its next edge is a record of a spool per length
//!   ([`Sink`]), which spills. Matches come in order of length, so each is
//!   kept or dropped when it is found, by the paths or lengths its end node
//!   already has; with both end nodes bound the search ends once the
//!   selector is satisfied. Over walks, a state that `k` states equal in all
//!   that the program reads later came before (for a selector of `k` paths;
//!   of `k` lengths for one of groups) is dropped: each match through it has
//!   `k` matches of at most its length through them. So is one that `k`
//!   states came before which hold only some of its conditions and are no
//!   further in their bounded quantifiers ([`Reach`]): they go on in every way
//!   that it can.
//! * **Path modes** are checked at each edge for every open scope: TRAIL
//!   refuses an edge of the scope, ACYCLIC a node of it, SIMPLE a node of it
//!   but the first, after which it allows no edge.
//! * **A match again** ([`ProductOp::again`]): the search goes along the path
//!   of the input row and nowhere else, until the program gives the match that
//!   the row holds.
//! * **Matches found twice** (a union, a questioned path or nested
//!   quantifiers): the path, the variables and the operands of multiset
//!   alternations of each match returned are kept in a [`SpillMap`].
//! * **Memory**: the map and the spools of one search each grow until a
//!   growth is refused. When what the search cannot go on without is refused,
//!   it writes all of them out, gives the memory back and asks once more
//!   ([`Store::retry`]); it does so too before it reads the graph with little
//!   memory left ([`Store::leave_room`]).
//!
//! The checks of the path modes and the split between the two searches
//! follow selene-db @ `19b39d1`
//! `crates/selene-gql/src/runtime/product_path/{state,search}.rs` (MIT OR
//! Apache-2.0); adapted: modes per scope instead of one per path, a log
//! instead of a copy of the state per step, and spilling.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};

use super::charge::Charge;
use super::ops::{Queue, corrupt};
use super::path::{Sink, counted, path_count};
use super::{
    BATCH, Batch, CHUNK, Cx, MIN_WORKSPACE, Operator, Workspace, is_refusal, take, value_bytes,
};
use crate::error::Error;
use crate::query::ast::PathMode;
use crate::query::bound::{Dirs, Selector};
use crate::query::expr::{Expr, Slot, condition, eval, internal};
use crate::query::plan::{Inst, ProductOp};
use crate::storage::graph::{Adj, OUT};
use crate::storage::spill::{OP_KIND, SpillMap};
use crate::sync::Arc;
use crate::types::Value;

/// The adjacency entries a choice point reads first; each later read takes
/// four times as many, up to [`BATCH`].
const FIRST_CHUNK: usize = 32;

/// The longest key a [`Table`] holds as it is.
const INLINE_KEY: usize = 512;

/// A place in the adjacency of a node.
struct Cursor {
    node: u64,
    dirs: Dirs,
    ty: Option<u64>,
    /// The directions still to read, and the one being read.
    left: Dirs,
    dir: u8,
    /// The entries read, the next one, the key the read began at and the
    /// one the next read begins at.
    adj: Vec<Adj>,
    pos: usize,
    from: Option<Vec<u8>>,
    resume: Option<Vec<u8>>,
    limit: usize,
    /// Whether `adj` was dropped before its end.
    dropped: bool,
    /// The bytes charged for `adj`.
    bytes: u64,
}

/// A choice point: what is left to try.
enum Choice {
    /// Instructions to go on at.
    At(Vec<usize>),
    /// Another iteration, of the head at this instruction.
    Iterate(usize),
    /// The edges of the instruction.
    Edges(usize, Box<Cursor>),
}

struct Frame {
    /// The length of the log at the choice.
    mark: usize,
    choice: Choice,
}

/// An open quantified path.
#[derive(Clone)]
struct Iterations {
    /// Its head ([`Inst::Next`]).
    head: usize,
    count: u64,
    lists: Vec<Vec<Value>>,
}

/// An open scope: its path mode, its first node and whether a condition
/// reads its path.
#[derive(Clone, Copy)]
struct Scope {
    mode: Option<PathMode>,
    start: usize,
    read: bool,
}

/// A change to undo.
enum Undo {
    Slot(Slot, Value),
    /// An edge taken: the last places its edge and its end node had.
    Step(Option<usize>, Option<usize>),
    /// A quantified path begun, an iteration ended (the lists that took a
    /// value), a quantified path ended.
    Loop,
    Again(Box<[bool]>),
    Leave(Iterations),
    Open,
    Close(Scope),
    Place,
    Hold,
    Release(Vec<(u32, Vec<Value>)>),
}

/// The state of a search (module documentation).
struct Run {
    pc: usize,
    /// Whether the run goes on at `pc`, or first goes back to a choice.
    go: bool,
    row: Vec<Value>,
    nodes: Vec<u64>,
    edges: Vec<u64>,
    /// The last place of each node and each edge in the walk, when a path
    /// mode asks for it.
    node_at: HashMap<u64, usize>,
    edge_at: HashMap<u64, usize>,
    loops: Vec<Iterations>,
    scopes: Vec<Scope>,
    /// The operands of alternations taken and the places of the variables, in
    /// the order of the walk.
    tags: Vec<u32>,
    held: Vec<(u32, Vec<Value>)>,
    /// The changes, each with the bytes charged for it.
    log: Vec<(Undo, u64)>,
    frames: Vec<Frame>,
}

impl Run {
    fn new(row: Vec<Value>, start: u64) -> Run {
        Run {
            pc: 0,
            go: true,
            row,
            nodes: vec![start],
            edges: Vec::new(),
            node_at: HashMap::from([(start, 0)]),
            edge_at: HashMap::new(),
            loops: Vec::new(),
            scopes: Vec::new(),
            tags: Vec::new(),
            held: Vec::new(),
            log: Vec::new(),
            frames: Vec::new(),
        }
    }

    /// The current node.
    fn node(&self) -> u64 {
        *self.nodes.last().expect("a walk has a node")
    }

    /// The elements of the walk from node `start` on, in pattern order.
    fn ids(&self, start: usize, forward: bool) -> Vec<u64> {
        let mut out = Vec::with_capacity(2 * (self.nodes.len() - start) - 1);
        for (i, n) in self.nodes.iter().enumerate().skip(start) {
            if i > start {
                out.push(self.edges[i - 1]);
            }
            out.push(*n);
        }
        if !forward {
            out.reverse();
        }
        out
    }

    /// Whether `mode`, open since node `start`, lets the walk take `a`.
    fn legal(&self, mode: PathMode, start: usize, a: &Adj) -> bool {
        let since = |at: Option<&usize>, from: usize| at.is_some_and(|i| *i >= from);
        match mode {
            PathMode::Walk => true,
            PathMode::Trail => !since(self.edge_at.get(&a.edge), start),
            PathMode::Acyclic => !since(self.node_at.get(&a.nbr), start),
            PathMode::Simple => {
                let closed = self.nodes.len() - 1 > start && self.nodes[start] == self.node();
                !closed && !since(self.node_at.get(&a.nbr), start + 1)
            }
        }
    }
}

/// How many matches an end node, or arrivals a state, may have.
#[derive(Clone, Copy)]
enum Quota {
    Paths(u64),
    Lengths(u64),
}

/// A map from keys of any length to short values, which spills.
struct Table {
    map: SpillMap,
    granted: u64,
}

/// The kinds of the keys of a [`Table`]: a match returned, the matches of an
/// end node, a state met, the arrivals at a state, the states that others need
/// not follow ([`Reach`]).
const MATCH: u8 = 0;
const END: u8 = 1;
const STATE: u8 = 2;
const ARRIVALS: u8 = 3;
const REACHED: u8 = 4;

/// The most states a [`REACHED`] entry lists, and the most bytes.
const MAX_REACHES: usize = 64;
const MAX_REACH_BYTES: usize = 16 << 10;

/// The part of a state that can be no worse than that of another state equal
/// in the rest, which then goes on in no way that the first cannot; with the
/// arrivals at the state.
struct Reach {
    /// Per open bounded quantifier, its iterations: once the minimum is
    /// reached, fewer leave more to come.
    counts: Vec<u64>,
    /// The conditions held, each encoded with its values, in order: fewer are
    /// easier to meet.
    held: Vec<Vec<u8>>,
    /// The lengths counted: of each arrival for a quota of paths, else each
    /// one once.
    lengths: Vec<u64>,
}

impl Reach {
    /// Whether every match through `other` has one of its length through
    /// `self` for each arrival here that is no longer.
    fn covers(&self, other: &Reach) -> bool {
        let mut rest = other.held.iter();
        self.counts.iter().zip(&other.counts).all(|(a, b)| a <= b)
            && self.held.iter().all(|h| rest.any(|x| x == h))
    }

    /// Whether the states `before` make an arrival of `len` edges at `self`
    /// needless.
    fn needless(&self, before: &[Reach], quota: Quota, len: u64) -> bool {
        let mut before = before.iter().filter(|r| r.covers(self));
        match quota {
            // Of one state: two can hold one match, under different conditions.
            Quota::Paths(k) => before.any(|r| r.lengths.len() as u64 >= k),
            Quota::Lengths(k) => {
                let mut all: Vec<u64> = before.flat_map(|r| r.lengths.iter().copied()).collect();
                all.retain(|l| *l < len);
                all.sort_unstable();
                all.dedup();
                all.len() as u64 >= k
            }
        }
    }

    fn bytes(&self) -> usize {
        let held: usize = (self.held.iter()).map(|h| size_of_val(h) + h.len()).sum();
        size_of::<Reach>() + 8 * (self.counts.len() + self.lengths.len()) + held
    }

    /// What tells the state from others.
    fn write_state(&self, out: &mut Vec<u8>) {
        write_words(&self.counts, out);
        out.extend_from_slice(&(self.held.len() as u64).to_le_bytes());
        for h in &self.held {
            out.extend_from_slice(&(h.len() as u64).to_le_bytes());
            out.extend_from_slice(h);
        }
    }

    /// The states that `b` holds, each as [`Reach::write_state`] writes it and
    /// its lengths.
    fn read_all(mut b: &[u8]) -> Result<Vec<Reach>, Error> {
        fn word(b: &mut &[u8]) -> Result<u64, Error> {
            let (w, rest) = b.split_first_chunk().ok_or_else(corrupt)?;
            *b = rest;
            Ok(u64::from_le_bytes(*w))
        }
        fn words(b: &mut &[u8]) -> Result<Vec<u64>, Error> {
            (0..word(b)?).map(|_| word(b)).collect()
        }
        let mut out = Vec::new();
        while !b.is_empty() {
            let counts = words(&mut b)?;
            let mut held = Vec::new();
            for _ in 0..word(&mut b)? {
                let size = usize::try_from(word(&mut b)?).map_err(|_| corrupt())?;
                let (h, rest) = b.split_at_checked(size).ok_or_else(corrupt)?;
                held.push(h.to_vec());
                b = rest;
            }
            let lengths = words(&mut b)?;
            out.push(Reach {
                counts,
                held,
                lengths,
            });
        }
        Ok(out)
    }
}

/// `words` with their number.
fn write_words(words: &[u64], out: &mut Vec<u8>) {
    out.extend_from_slice(&(words.len() as u64).to_le_bytes());
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

impl Table {
    fn new(cx: &Cx<'_>) -> Table {
        Table {
            map: SpillMap::new(cx.tx.engine().spill_dir(OP_KIND)),
            granted: 0,
        }
    }

    /// The key under which `key` of `kind` is kept, and its value if it is
    /// there. A long key is kept by its hash and a number, with the key
    /// itself in the value, so that two keys of one hash stay apart.
    fn find(&self, kind: u8, key: &[u8]) -> Result<(Vec<u8>, Option<Vec<u8>>), Error> {
        let mut value = Vec::new();
        let short = key.len() <= INLINE_KEY;
        let mut at = vec![kind, u8::from(short)];
        if short {
            at.extend_from_slice(key);
            let found = self.map.lookup(&at, &mut value)?;
            return Ok((at, found.then_some(value)));
        }
        let mut h = DefaultHasher::new();
        h.write(key);
        at.extend_from_slice(&h.finish().to_be_bytes());
        let base = at.len();
        let mut n = 0u32;
        loop {
            at.truncate(base);
            at.extend_from_slice(&n.to_be_bytes());
            if !self.map.lookup(&at, &mut value)? {
                return Ok((at, None));
            }
            if value.get(..key.len()) == Some(key) {
                value.drain(..key.len());
                return Ok((at, Some(value)));
            }
            n += 1;
        }
    }

    /// Sets the value of `key`, found at `at`.
    fn put(
        &mut self,
        at: &[u8],
        key: &[u8],
        value: &[u8],
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let Table { map, granted } = self;
        let mut b = counted(ws, cx, granted);
        if key.len() <= INLINE_KEY {
            map.insert(at, value, &mut b)
        } else {
            map.insert(at, &[key, value].concat(), &mut b)
        }
    }

    /// Adds `key`; whether it was not there.
    fn add(
        &mut self,
        kind: u8,
        key: &[u8],
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<bool, Error> {
        let (at, found) = self.find(kind, key)?;
        if found.is_some() {
            return Ok(false);
        }
        self.put(&at, key, &[], ws, cx)?;
        Ok(true)
    }

    /// Counts a path of `len` edges at `key`, paths coming in order of
    /// length: whether `quota` keeps it, and whether it can keep another.
    fn admit(
        &mut self,
        kind: u8,
        key: &[u8],
        quota: Quota,
        len: u64,
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(bool, bool), Error> {
        let (at, found) = self.find(kind, key)?;
        // The paths, or the lengths, counted, and the last length.
        let (count, last) = match found {
            None => (0, None),
            Some(v) => {
                let word = |r: std::ops::Range<usize>| -> Result<u64, Error> {
                    let b: [u8; 8] = v
                        .get(r)
                        .and_then(|b| b.try_into().ok())
                        .ok_or_else(corrupt)?;
                    Ok(u64::from_le_bytes(b))
                };
                (word(0..8)?, Some(word(8..16)?))
            }
        };
        let (keep, more, now) = match quota {
            Quota::Paths(k) => (count < k, count + 1 < k, count + 1),
            Quota::Lengths(_) if last == Some(len) => return Ok((true, true)),
            Quota::Lengths(k) => (count < k, count < k, count + 1),
        };
        if keep {
            let v = [now.to_le_bytes(), len.to_le_bytes()].concat();
            self.put(&at, key, &v, ws, cx)?;
        }
        Ok((keep, more))
    }

    /// The states listed under `key`.
    fn reaches(&self, key: &[u8]) -> Result<Vec<Reach>, Error> {
        let (_, found) = self.find(REACHED, key)?;
        found.map_or(Ok(Vec::new()), |b| Reach::read_all(&b))
    }

    /// Adds an arrival of `len` edges at `new` to `all`, the states listed
    /// under `key`, if it fits.
    fn reach(
        &mut self,
        key: &[u8],
        mut all: Vec<Reach>,
        mut new: Reach,
        (quota, len): (Quota, u64),
        ws: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let same = |r: &Reach| r.counts == new.counts && r.held == new.held;
        if let Some(at) = all.iter().position(same) {
            new = all.swap_remove(at);
        }
        let (Quota::Paths(k) | Quota::Lengths(k)) = quota;
        if matches!(quota, Quota::Lengths(_)) && new.lengths.contains(&len) {
            return Ok(());
        }
        new.lengths.push(len);
        if new.lengths.len() as u64 >= k {
            // Every arrival to come is at least as long.
            all.retain(|r| !new.covers(r));
        }
        all.push(new);
        let mut value = Vec::new();
        for r in &all {
            r.write_state(&mut value);
            write_words(&r.lengths, &mut value);
        }
        if all.len() <= MAX_REACHES && value.len() <= MAX_REACH_BYTES {
            let (at, _) = self.find(REACHED, key)?;
            self.put(&at, key, &value, ws, cx)?;
        }
        Ok(())
    }

    /// Writes the entries in memory out and gives their grant back; how many
    /// bytes.
    fn write_out(&mut self, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<u64, Error> {
        let Table { map, granted } = self;
        let freed = map.release_spare(&mut counted(ws, cx, granted))?;
        *granted -= freed;
        ws.give_back(freed);
        Ok(freed)
    }

    fn close(self, ws: &mut Workspace) {
        ws.give_back(self.granted);
    }
}

/// The states of a breadth-first search that wait for an edge: those of the
/// current length and those one edge longer.
struct Levels {
    now: Sink,
    next: Sink,
    /// The charge of the state being run.
    state: Option<Charge>,
}

/// The memory of the operator and what the search of the current input row
/// keeps in it that can be written out.
#[derive(Default)]
struct Store {
    ws: Workspace,
    levels: Option<Levels>,
    table: Option<Table>,
}

impl Store {
    /// Writes out what the search keeps in memory and gives the memory back;
    /// whether there was any.
    fn write_out(&mut self, cx: &mut Cx<'_>) -> Result<bool, Error> {
        let had = self.ws.reserved();
        if let Some(l) = &mut self.levels {
            l.next.write_out(&mut self.ws, cx)?;
            l.now.write_out(&mut self.ws, cx)?;
        }
        if let Some(t) = &mut self.table {
            t.write_out(&mut self.ws, cx)?;
        }
        self.ws.trim();
        Ok(self.ws.reserved() < had)
    }

    /// Writes out what the search keeps in memory when less than [`ROOM`] may
    /// be left for a read of the transaction. Its refusal aborts the
    /// transaction, so that the search cannot ask again as in
    /// [`Store::retry`].
    fn leave_room(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        if self.ws.reserved() > MIN_WORKSPACE
            && (cx.tx.check_memory(ROOM).is_err() || !cx.tx.engine().pool().could_fit(ROOM))
        {
            self.write_out(cx)?;
        }
        Ok(())
    }

    /// Writes out what the search keeps in memory when the operators above
    /// may not find `bytes` for the rows of a batch and a read. The pool is
    /// asked for them, which evicts pages: only that tells whether it can.
    fn leave_batch(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<(), Error> {
        let room = ROOM + bytes;
        if self.ws.reserved() > MIN_WORKSPACE
            && (cx.tx.check_memory(room).is_err() || cx.tx.engine().pool().reserve(room).is_err())
        {
            self.write_out(cx)?;
        }
        Ok(())
    }

    /// Runs `f`, which changes nothing when memory is refused, and once more
    /// after such a refusal if the search could give memory back.
    fn retry<T>(
        &mut self,
        cx: &mut Cx<'_>,
        mut f: impl FnMut(&mut Store, &mut Cx<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mark = cx.mark();
        match f(self, cx) {
            Err(e) if is_refusal(&e) && cx.tx.is_active() => {
                cx.forget(mark);
                if !self.write_out(cx)? {
                    return Err(e);
                }
                f(self, cx)
            }
            r => r,
        }
    }

    /// Grants `bytes` that the search cannot go on without.
    fn must_grow(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<(), Error> {
        self.retry(cx, |s, cx| s.ws.must_grow(cx, bytes))
    }

    /// As [`Cx::build`].
    fn build(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<(), Error> {
        self.retry(cx, |_, cx| cx.build(bytes))
    }

    /// The bytes of `row` in the row codec, their charge ended.
    fn encoded(&mut self, cx: &mut Cx<'_>, row: &[Value]) -> Result<Vec<u8>, Error> {
        self.retry(cx, |_, cx| {
            let mark = cx.mark();
            let mut out = Vec::new();
            cx.encode_key(row, &mut out)?;
            cx.forget(mark);
            Ok(out)
        })
    }

    /// As [`Table::add`].
    fn add(&mut self, cx: &mut Cx<'_>, kind: u8, key: &[u8]) -> Result<bool, Error> {
        self.retry(cx, |s, cx| {
            let t = s.table.as_mut().ok_or_else(|| internal(NO_TABLE))?;
            t.add(kind, key, &mut s.ws, cx)
        })
    }

    /// As [`Table::admit`].
    fn admit(
        &mut self,
        cx: &mut Cx<'_>,
        kind: u8,
        key: &[u8],
        quota: Quota,
        len: u64,
    ) -> Result<(bool, bool), Error> {
        self.retry(cx, |s, cx| {
            let t = s.table.as_mut().ok_or_else(|| internal(NO_TABLE))?;
            t.admit(kind, key, quota, len, &mut s.ws, cx)
        })
    }

    /// As [`Table::reach`]. Without room the arrival is not listed, and only
    /// states equal to its own are dropped for it.
    fn reach(
        &mut self,
        cx: &mut Cx<'_>,
        key: &[u8],
        all: Vec<Reach>,
        new: Reach,
        at: (Quota, u64),
    ) -> Result<(), Error> {
        let (mut all, mut new) = (Some(all), Some(new));
        self.retry(cx, |s, cx| {
            let t = s.table.as_mut().ok_or_else(|| internal(NO_TABLE))?;
            match (all.take(), new.take()) {
                (Some(all), Some(new)) => t.reach(key, all, new, at, &mut s.ws, cx),
                _ => Ok(()),
            }
        })
    }

    /// Ends the search of an input row: its files and its grants.
    fn close(&mut self) {
        if let Some(l) = self.levels.take() {
            l.now.close(&mut self.ws);
            l.next.close(&mut self.ws);
        }
        if let Some(t) = self.table.take() {
            t.close(&mut self.ws);
        }
    }
}

/// The memory that a search leaves for the reads of its transaction: those of
/// a read set whose intervals were merged, and more than once.
const ROOM: u64 = CHUNK;

const NO_TABLE: &str = "a path search without its table";

/// The search of one input row.
struct Active {
    run: Run,
    base: Vec<Value>,
    target: Option<u64>,
    quota: Option<Quota>,
}

/// Where a run stopped.
enum Stop {
    /// A match.
    Accept,
    /// Before the edge of the instruction, in a breadth-first search.
    Edge,
    /// No choice is left.
    Dead,
}

/// The operator of a path pattern (module documentation).
pub(super) struct Match {
    child: Box<dyn Operator>,
    spec: Arc<ProductOp>,
    /// Whether a path mode asks for the places of nodes, and of edges.
    by_node: bool,
    by_edge: bool,
    quota: Option<Option<Quota>>,
    input: Option<Batch>,
    row: usize,
    active: Option<Box<Active>>,
    out: Queue,
    store: Store,
    /// The match to give again, with its bytes.
    goal: Option<(Goal, u64)>,
    done: bool,
}

/// A match that the input row holds: its edges in the order of the search,
/// each with the directions it can be crossed in, its places, and the row.
struct Goal {
    steps: Vec<(Adj, Dirs)>,
    tags: Vec<u64>,
    row: Vec<Value>,
}

/// Whether condition `e` is TRUE for `row`.
fn holds(e: &Expr, row: &[Value], cx: &mut Cx<'_>) -> Result<bool, Error> {
    let mark = cx.mark();
    let r = eval(e, row, cx).and_then(|v| condition(&v));
    cx.forget(mark);
    r
}

/// The integer `n` of a state record.
fn int(n: impl TryInto<i64>) -> Value {
    Value::Int(n.try_into().unwrap_or(i64::MAX))
}

impl Match {
    pub(super) fn new(child: Box<dyn Operator>, spec: ProductOp) -> Match {
        let modes: Vec<PathMode> = spec
            .modes
            .iter()
            .copied()
            .chain(spec.code.iter().filter_map(|i| match i {
                Inst::Open(m, _) => *m,
                _ => None,
            }))
            .collect();
        Match {
            child,
            by_node: modes
                .iter()
                .any(|m| matches!(m, PathMode::Simple | PathMode::Acyclic)),
            by_edge: modes.contains(&PathMode::Trail),
            spec: Arc::new(spec),
            quota: None,
            input: None,
            row: 0,
            active: None,
            out: Queue::default(),
            store: Store::default(),
            goal: None,
            done: false,
        }
    }

    /// Logs a change, charging it with `extra` bytes.
    fn log(&mut self, cx: &mut Cx<'_>, run: &mut Run, u: Undo, extra: u64) -> Result<(), Error> {
        let bytes = 2 * size_of::<(Undo, u64)>() as u64 + extra;
        // The change is made: it must be in the log whether or not the
        // memory allows it.
        run.log.push((u, bytes));
        self.store.must_grow(cx, bytes)
    }

    /// Sets a slot; `bytes`: those of a value built for it.
    fn set(
        &mut self,
        cx: &mut Cx<'_>,
        run: &mut Run,
        slot: Slot,
        v: Value,
        bytes: u64,
    ) -> Result<(), Error> {
        let old = std::mem::replace(&mut run.row[slot], v);
        self.log(cx, run, Undo::Slot(slot, old), bytes)
    }

    /// Undoes the changes after the first `mark`.
    fn undo(&mut self, run: &mut Run, mark: usize) {
        while run.log.len() > mark {
            let Some((u, bytes)) = run.log.pop() else {
                return;
            };
            self.store.ws.give_back(bytes);
            match u {
                Undo::Slot(s, v) => run.row[s] = v,
                Undo::Step(edge, node) => {
                    if let (Some(e), Some(n)) = (run.edges.pop(), run.nodes.pop()) {
                        if self.by_edge {
                            restore(&mut run.edge_at, e, edge);
                        }
                        if self.by_node {
                            restore(&mut run.node_at, n, node);
                        }
                    }
                }
                Undo::Loop => {
                    run.loops.pop();
                }
                Undo::Again(took) => {
                    if let Some(l) = run.loops.last_mut() {
                        l.count -= 1;
                        for (x, took) in l.lists.iter_mut().zip(took) {
                            if took {
                                x.pop();
                            }
                        }
                    }
                }
                Undo::Leave(l) => run.loops.push(l),
                Undo::Open => {
                    run.scopes.pop();
                }
                Undo::Close(s) => run.scopes.push(s),
                Undo::Place => {
                    run.tags.pop();
                }
                Undo::Hold => {
                    run.held.pop();
                }
                Undo::Release(h) => run.held = h,
            }
        }
    }

    /// Adds a choice point.
    fn choose(&mut self, cx: &mut Cx<'_>, run: &mut Run, choice: Choice) -> Result<(), Error> {
        self.store.must_grow(cx, frame_bytes(&choice))?;
        run.frames.push(Frame {
            mark: run.log.len(),
            choice,
        });
        Ok(())
    }

    /// The next edge of `c`, whose frame is above `below`.
    fn next_edge(
        &mut self,
        cx: &mut Cx<'_>,
        below: &mut [Frame],
        c: &mut Cursor,
    ) -> Result<Option<Adj>, Error> {
        loop {
            if !c.dropped {
                if let Some(a) = c.adj.get(c.pos) {
                    c.pos += 1;
                    if c.dirs.met(a) {
                        continue;
                    }
                    return Ok(Some(*a));
                }
                if let Some(k) = c.resume.take() {
                    c.from = Some(k);
                    c.limit = (4 * c.limit).min(BATCH);
                } else if let Some(d) = c.left.take() {
                    c.dir = d;
                    c.from = None;
                    c.limit = FIRST_CHUNK;
                } else {
                    return Ok(None);
                }
                c.pos = 0;
            }
            c.dropped = false;
            let g = cx.st.graph(self.spec.graph)?;
            self.store.leave_room(cx)?;
            c.adj.clear();
            c.resume = cx.tx.expand_chunk(
                &g,
                c.node,
                c.dir,
                c.ty,
                c.from.as_deref(),
                c.limit,
                &mut c.adj,
            )?;
            let bytes = (size_of::<Adj>() * c.adj.capacity()) as u64;
            if bytes > c.bytes {
                let more = bytes - c.bytes;
                if !self.store.ws.try_grow(cx, more)? {
                    // The entries read ahead below make room.
                    for f in below.iter_mut() {
                        if let Choice::Edges(_, c) = &mut f.choice
                            && c.bytes > 0
                        {
                            c.dropped = c.pos < c.adj.len();
                            c.adj = Vec::new();
                            if !c.dropped {
                                c.pos = 0;
                            }
                            self.store.ws.give_back(c.bytes);
                            c.bytes = 0;
                        }
                    }
                    self.store.must_grow(cx, more)?;
                }
                c.bytes = bytes;
            }
        }
    }

    /// Goes back to the last choice point with something left to try, and
    /// tries it; `false` when there is none.
    fn back(&mut self, cx: &mut Cx<'_>, run: &mut Run) -> Result<bool, Error> {
        while let Some(mut f) = run.frames.pop() {
            cx.st.tick()?;
            self.undo(run, f.mark);
            let bytes = frame_bytes(&f.choice);
            match &mut f.choice {
                Choice::At(pcs) => {
                    let Some(pc) = pcs.pop() else {
                        self.store.ws.give_back(bytes);
                        continue;
                    };
                    run.pc = pc;
                    if pcs.is_empty() {
                        self.store.ws.give_back(bytes);
                    } else {
                        run.frames.push(f);
                    }
                    return Ok(true);
                }
                Choice::Iterate(head) => {
                    let head = *head;
                    self.store.ws.give_back(bytes);
                    self.iterate(cx, run, head)?;
                    return Ok(true);
                }
                Choice::Edges(pc, c) => {
                    let pc = *pc;
                    let spec = self.spec.clone();
                    let Some(Inst::Edge { slot, joined, .. }) = spec.code.get(pc) else {
                        return Err(internal("a path program without an edge"));
                    };
                    while let Some(a) = self.next_edge(cx, &mut run.frames, c)? {
                        cx.st.tick()?;
                        if !self.fits(run, *slot, *joined, &a) {
                            continue;
                        }
                        run.frames.push(f);
                        self.cross(cx, run, *slot, &a)?;
                        run.pc = pc + 1;
                        return Ok(true);
                    }
                    self.store.ws.give_back(bytes + c.bytes);
                }
            }
        }
        Ok(false)
    }

    /// Whether the walk may take the edge `a` for the variable `slot`.
    fn fits(&self, run: &Run, slot: Option<Slot>, joined: bool, a: &Adj) -> bool {
        if let Some(s) = slot
            && (joined || !run.row[s].is_null())
            && run.row[s] != Value::Edge(a.edge)
        {
            return false;
        }
        let outer = self.spec.modes.iter().map(|m| (*m, 0));
        let open = run
            .scopes
            .iter()
            .filter_map(|s| s.mode.map(|m| (m, s.start)));
        outer.chain(open).all(|(m, start)| run.legal(m, start, a))
    }

    /// Takes the edge `a` for the variable `slot`.
    fn cross(
        &mut self,
        cx: &mut Cx<'_>,
        run: &mut Run,
        slot: Option<Slot>,
        a: &Adj,
    ) -> Result<(), Error> {
        run.edges.push(a.edge);
        run.nodes.push(a.nbr);
        let mut bytes = 32;
        let mut last = (None, None);
        if self.by_edge {
            last.0 = run.edge_at.insert(a.edge, run.edges.len() - 1);
            bytes += 48;
        }
        if self.by_node {
            last.1 = run.node_at.insert(a.nbr, run.nodes.len() - 1);
            bytes += 48;
        }
        self.log(cx, run, Undo::Step(last.0, last.1), bytes)?;
        if let Some(s) = slot
            && run.row[s].is_null()
        {
            self.set(cx, run, s, Value::Edge(a.edge), 0)?;
        }
        Ok(())
    }

    /// Starts an iteration of the quantified path whose head is `head`.
    fn iterate(&mut self, cx: &mut Cx<'_>, run: &mut Run, head: usize) -> Result<(), Error> {
        self.clear(cx, run, head)?;
        run.pc = head + 1;
        Ok(())
    }

    /// Makes the slots of the iterations of the head `head` NULL.
    fn clear(&mut self, cx: &mut Cx<'_>, run: &mut Run, head: usize) -> Result<(), Error> {
        let spec = self.spec.clone();
        if let Some(Inst::Next { clear, .. }) = spec.code.get(head) {
            for s in clear {
                if !run.row[*s].is_null() {
                    self.set(cx, run, *s, Value::Null, 0)?;
                }
            }
        }
        Ok(())
    }

    /// Runs until a match, the next edge of a breadth-first search, or the
    /// end of the choices.
    fn step(&mut self, cx: &mut Cx<'_>, run: &mut Run, deep: bool) -> Result<Stop, Error> {
        let spec = self.spec.clone();
        if !run.go && !self.back(cx, run)? {
            return Ok(Stop::Dead);
        }
        run.go = true;
        loop {
            cx.st.tick()?;
            let at = run.pc;
            let inst = spec
                .code
                .get(at)
                .ok_or_else(|| internal("a path program without an end"))?;
            run.pc = at + 1;
            let ok = match inst {
                Inst::Node { slot, joined } => {
                    let node = Value::Node(run.node());
                    if !joined && run.row[*slot].is_null() {
                        self.set(cx, run, *slot, node, 0)?;
                        true
                    } else {
                        run.row[*slot] == node
                    }
                }
                Inst::Edge {
                    slot,
                    joined,
                    dirs,
                    ty,
                } if spec.again => {
                    let step = self.goal.as_ref().and_then(|(g, _)| {
                        let (a, ways) = g.steps.get(run.edges.len())?;
                        let meets = dirs.meets(*ways) && ty.is_none_or(|t| t == a.ty);
                        meets.then_some(*a)
                    });
                    match step {
                        Some(a) if self.fits(run, *slot, *joined, &a) => {
                            self.cross(cx, run, *slot, &a)?;
                            true
                        }
                        _ => false,
                    }
                }
                Inst::Edge { dirs, ty, .. } => {
                    if !deep {
                        run.pc = at;
                        run.go = false;
                        return Ok(Stop::Edge);
                    }
                    let c = Cursor::new(run.node(), *dirs, *ty);
                    self.choose(cx, run, Choice::Edges(at, Box::new(c)))?;
                    false
                }
                Inst::Test(e, _) => self.store.retry(cx, |_, cx| holds(e, &run.row, cx))?,
                Inst::Hold { id, keep, .. } => {
                    let vals: Vec<Value> = keep.iter().map(|s| run.row[*s].clone()).collect();
                    let bytes = (size_of::<Value>() * vals.len() + 32) as u64;
                    run.held.push((*id, vals));
                    self.log(cx, run, Undo::Hold, bytes)?;
                    true
                }
                Inst::Extend { id, to, add, .. } => {
                    let mut bytes = 0;
                    let held = run.held.clone();
                    for (i, vals) in run.held.iter_mut().filter(|(i, _)| i == id) {
                        *i = *to;
                        vals.extend(add.iter().map(|s| run.row[*s].clone()));
                    }
                    for (_, v) in &held {
                        bytes += (32 + size_of::<Value>() * (v.len() + add.len())) as u64;
                    }
                    self.log(cx, run, Undo::Release(held), bytes)?;
                    true
                }
                Inst::Release(id, _) => self.release(cx, run, *id)?,
                Inst::Split(to) => {
                    if let Some((first, rest)) = to.split_first() {
                        run.pc = *first;
                        if !rest.is_empty() {
                            let rest = rest.iter().rev().copied().collect();
                            self.choose(cx, run, Choice::At(rest))?;
                        }
                    }
                    true
                }
                Inst::Jump(to) => {
                    run.pc = *to;
                    true
                }
                Inst::Place(name) => {
                    let at = u32::try_from(run.edges.len()).map_err(|_| corrupt())?;
                    for t in [*name, at] {
                        run.tags.push(t);
                        self.log(cx, run, Undo::Place, 8)?;
                    }
                    true
                }
                Inst::Loop { lists } => {
                    run.loops.push(Iterations {
                        head: at + 1,
                        count: 0,
                        lists: vec![Vec::new(); *lists],
                    });
                    let bytes = (size_of::<Iterations>() + 24 * lists) as u64;
                    self.log(cx, run, Undo::Loop, bytes)?;
                    true
                }
                Inst::Next { min, max, exit, .. } => {
                    let n = run.loops.last().map_or(0, |l| l.count);
                    let more = max.is_none_or(|m| n < m);
                    if n >= *min {
                        if more {
                            self.choose(cx, run, Choice::Iterate(at))?;
                        }
                        run.pc = *exit;
                    } else {
                        self.iterate(cx, run, at)?;
                    }
                    true
                }
                Inst::Again { next, take } => {
                    let bytes = (2 * size_of::<Value>() * take.len()) as u64;
                    let mut took = Vec::with_capacity(take.len());
                    if let Some(l) = run.loops.last_mut() {
                        l.count += 1;
                        for (x, s) in l.lists.iter_mut().zip(take) {
                            // A group holds the elements bound: an iteration
                            // that did not bind the variable adds none.
                            let v = &run.row[*s];
                            took.push(!v.is_null());
                            if !v.is_null() {
                                x.push(v.clone());
                            }
                        }
                    }
                    self.log(cx, run, Undo::Again(took.into()), bytes)?;
                    run.pc = *next;
                    true
                }
                Inst::Leave(to) => {
                    if let Some(l) = run.loops.pop() {
                        for (s, x) in to.iter().zip(&l.lists) {
                            let mut x = x.clone();
                            if !spec.forward {
                                x.reverse();
                            }
                            let bytes = (size_of::<Value>() * x.len()) as u64;
                            self.set(cx, run, *s, Value::List(x.into()), bytes)?;
                        }
                        // The values of the last iteration are in the
                        // lists; two matches do not differ by them.
                        self.clear(cx, run, l.head)?;
                        self.log(cx, run, Undo::Leave(l), 0)?;
                    }
                    true
                }
                Inst::Open(mode, read) => {
                    run.scopes.push(Scope {
                        mode: *mode,
                        start: run.nodes.len() - 1,
                        read: *read,
                    });
                    self.log(cx, run, Undo::Open, size_of::<Scope>() as u64)?;
                    true
                }
                Inst::Close(path) => {
                    if let Some(s) = run.scopes.pop() {
                        self.log(cx, run, Undo::Close(s), 0)?;
                        if let Some(p) = path {
                            let ids = run.ids(s.start, spec.forward);
                            let bytes = 8 * ids.len() as u64;
                            self.set(cx, run, *p, Value::Path(ids.into()), bytes)?;
                        }
                    }
                    true
                }
                Inst::Accept => {
                    run.go = false;
                    return Ok(Stop::Accept);
                }
            };
            if !ok && !self.back(cx, run)? {
                run.go = false;
                return Ok(Stop::Dead);
            }
        }
    }

    /// Tests the conditions held under `id`, each with the values it was
    /// held with.
    fn release(&mut self, cx: &mut Cx<'_>, run: &mut Run, id: u32) -> Result<bool, Error> {
        if !run.held.iter().any(|(i, _)| *i == id) {
            return Ok(true);
        }
        let spec = self.spec.clone();
        let Some((expr, keep)) = spec.code.iter().find_map(|i| match i {
            Inst::Hold { id: i, expr, keep }
            | Inst::Extend {
                to: i, expr, keep, ..
            } if *i == id => Some((expr, keep)),
            _ => None,
        }) else {
            return Err(internal("a path condition without its place"));
        };
        let mut row = run.row.clone();
        for (_, vals) in run.held.iter().filter(|(i, _)| *i == id) {
            cx.st.tick()?;
            for (s, v) in keep.iter().zip(vals) {
                row[*s] = v.clone();
            }
            if !self.store.retry(cx, |_, cx| holds(expr, &row, cx))? {
                return Ok(false);
            }
        }
        let rest: Vec<(u32, Vec<Value>)> =
            run.held.iter().filter(|(i, _)| *i != id).cloned().collect();
        let bytes = run
            .held
            .iter()
            .map(|(_, v)| 32 + size_of::<Value>() * v.len())
            .sum::<usize>() as u64;
        let all = std::mem::replace(&mut run.held, rest);
        self.log(cx, run, Undo::Release(all), bytes)?;
        Ok(true)
    }

    // -----------------------------------------------------------------
    // Breadth-first search.

    /// The record of a state that waits for an edge ([`Match::load`] reads
    /// it).
    fn record(&self, run: &Run) -> Vec<Value> {
        let mut r = vec![int(run.pc), Value::Path(run.ids(0, true).into())];
        r.push(Value::Path(
            run.tags.iter().map(|t| u64::from(*t)).collect(),
        ));
        r.push(int(run.scopes.len()));
        for s in &run.scopes {
            let mode = match s.mode {
                None => 0,
                Some(PathMode::Walk) => 1,
                Some(PathMode::Trail) => 2,
                Some(PathMode::Simple) => 3,
                Some(PathMode::Acyclic) => 4,
            };
            r.extend([int(mode), int(s.start), Value::Bool(s.read)]);
        }
        r.extend(self.spec.slots.iter().map(|s| run.row[*s].clone()));
        r.push(int(run.loops.len()));
        for l in &run.loops {
            r.extend([int(l.head), int(l.count), int(l.lists.len())]);
            r.extend(l.lists.iter().map(|x| Value::List(x.clone().into())));
        }
        r.push(int(run.held.len()));
        for (id, vals) in &run.held {
            r.extend([int(*id), int(vals.len())]);
            r.extend(vals.iter().cloned());
        }
        r
    }

    /// The state of the record `r` for input row `base`, without the choice
    /// of the edge it waits for.
    fn load(&self, base: &[Value], r: Vec<Value>) -> Result<Run, Error> {
        let mut vals = r.into_iter();
        let mut next = || vals.next().ok_or_else(corrupt);
        let number = |v: Value| match v {
            Value::Int(n) => usize::try_from(n).map_err(|_| corrupt()),
            _ => Err(corrupt()),
        };
        let pc = number(next()?)?;
        let (Value::Path(walk), Value::Path(tags)) = (next()?, next()?) else {
            return Err(corrupt());
        };
        let mut run = Run::new(base.to_vec(), *walk.first().ok_or_else(corrupt)?);
        for (i, step) in walk[1..].as_chunks::<2>().0.iter().enumerate() {
            run.edges.push(step[0]);
            run.nodes.push(step[1]);
            if self.by_edge {
                run.edge_at.insert(step[0], i);
            }
            if self.by_node {
                run.node_at.insert(step[1], i + 1);
            }
        }
        run.tags = tags
            .iter()
            .map(|t| u32::try_from(*t).map_err(|_| corrupt()))
            .collect::<Result<_, _>>()?;
        for _ in 0..number(next()?)? {
            let mode = match number(next()?)? {
                0 => None,
                1 => Some(PathMode::Walk),
                2 => Some(PathMode::Trail),
                3 => Some(PathMode::Simple),
                4 => Some(PathMode::Acyclic),
                _ => return Err(corrupt()),
            };
            run.scopes.push(Scope {
                mode,
                start: number(next()?)?,
                read: next()? == Value::Bool(true),
            });
        }
        for s in &self.spec.slots {
            run.row[*s] = next()?;
        }
        for _ in 0..number(next()?)? {
            let head = number(next()?)?;
            let count = number(next()?)? as u64;
            let mut lists = Vec::new();
            for _ in 0..number(next()?)? {
                match next()? {
                    Value::List(x) => lists.push(x.to_vec()),
                    _ => return Err(corrupt()),
                }
            }
            run.loops.push(Iterations { head, count, lists });
        }
        for _ in 0..number(next()?)? {
            let id = u32::try_from(number(next()?)?).map_err(|_| corrupt())?;
            let n = number(next()?)?;
            let held = (0..n).map(|_| next()).collect::<Result<_, _>>()?;
            run.held.push((id, held));
        }
        run.pc = pc;
        run.go = false;
        Ok(run)
    }

    /// The state of `run` without the choice (module documentation), in two
    /// parts: two states with equal keys match the same continuations, but for
    /// their [`Reach`], and with an equal one the same.
    fn state_key(
        &mut self,
        cx: &mut Cx<'_>,
        run: &Run,
        live: &[Slot],
    ) -> Result<(Vec<Value>, Reach), Error> {
        let mut r = vec![int(run.pc), Value::Node(run.node())];
        r.extend(live.iter().map(|s| run.row[*s].clone()));
        let mut counts = Vec::new();
        for l in &run.loops {
            if let Some(Inst::Next { min, max, read, .. }) = self.spec.code.get(l.head) {
                r.push(int(l.count.min(*min)));
                if max.is_some() {
                    counts.push(l.count);
                }
                if *read {
                    r.extend(l.lists.iter().map(|x| Value::List(x.clone().into())));
                }
            }
        }
        for s in &run.scopes {
            if s.read || s.mode.is_some_and(|m| m != PathMode::Walk) {
                r.push(Value::Path(run.ids(s.start, true).into()));
            }
        }
        // The held conditions are a set.
        let mut held = Vec::with_capacity(run.held.len());
        for (id, vals) in &run.held {
            let mut one = vec![int(*id)];
            one.extend(vals.iter().cloned());
            held.push(self.store.encoded(cx, &one)?);
        }
        held.sort_unstable();
        held.dedup();
        let lengths = Vec::new();
        Ok((
            r,
            Reach {
                counts,
                held,
                lengths,
            },
        ))
    }

    /// Keeps the state of `a`, which waits for an edge, for the next length,
    /// unless enough equal states came before it.
    fn wait(&mut self, cx: &mut Cx<'_>, a: &mut Active) -> Result<(), Error> {
        let spec = self.spec.clone();
        let mark = cx.mark();
        self.store.build(cx, 16 * a.run.nodes.len() as u64)?;
        if let (Some(live), Some(quota)) = (&spec.live, a.quota) {
            let live = live.get(a.run.pc).map_or(&[][..], Vec::as_slice);
            let (mut key, reach) = self.state_key(cx, &a.run, live)?;
            let base = self.store.encoded(cx, &key)?;
            let len = a.run.edges.len() as u64;
            let apart = !(reach.counts.is_empty() && reach.held.is_empty());
            let mut before = Vec::new();
            if apart {
                let table = self.store.table.as_ref();
                before = table.ok_or_else(|| internal(NO_TABLE))?.reaches(&base)?;
                let bytes: usize = before.iter().map(Reach::bytes).sum();
                self.store.build(cx, bytes as u64)?;
                if reach.needless(&before, quota, len) {
                    cx.forget(mark);
                    return Ok(());
                }
            }
            let mut short = base.clone();
            reach.write_state(&mut short);
            if let Some(named) = &spec.distinct {
                // The same match again is no other arrival.
                key.push(Value::Path(a.run.ids(0, true).into()));
                key.push(Value::Path(
                    a.run.tags.iter().map(|t| u64::from(*t)).collect(),
                ));
                key.extend(named.iter().map(|s| a.run.row[*s].clone()));
                for l in &a.run.loops {
                    key.extend(l.lists.iter().map(|x| Value::List(x.clone().into())));
                }
                key.extend(a.run.scopes.iter().map(|s| int(s.start)));
                let mut long = self.store.encoded(cx, &key)?;
                reach.write_state(&mut long);
                if !self.store.add(cx, STATE, &long)? {
                    cx.forget(mark);
                    return Ok(());
                }
            }
            let (keep, _) = self.store.admit(cx, ARRIVALS, &short, quota, len)?;
            if !keep {
                cx.forget(mark);
                return Ok(());
            }
            if apart {
                self.store.reach(cx, &base, before, reach, (quota, len))?;
            }
        }
        let rec = self.record(&a.run);
        self.store.retry(cx, |s, cx| match &mut s.levels {
            Some(l) => l.next.push_row(&rec, &mut s.ws, cx),
            None => Ok(()),
        })?;
        cx.forget(mark);
        Ok(())
    }

    /// Takes the next state that waits for an edge into `a`; `false` when
    /// there is none.
    fn next_state(&mut self, cx: &mut Cx<'_>, a: &mut Active) -> Result<bool, Error> {
        self.undo(&mut a.run, 0);
        if let Some(l) = &mut self.store.levels {
            l.state = None;
        }
        loop {
            let Store { ws, levels, .. } = &mut self.store;
            let Some(l) = levels else {
                return Ok(false);
            };
            let mark = cx.mark();
            if let Some(rec) = l.now.next(ws, cx)? {
                let row = match cx.decode_row(rec) {
                    Err(e) if is_refusal(&e) => {
                        // The record leaves the buffer that is written out.
                        let rec = rec.to_vec();
                        cx.forget(mark);
                        if !self.store.write_out(cx)? {
                            return Err(e);
                        }
                        cx.build(rec.len() as u64)?;
                        cx.decode_row(&rec)?
                    }
                    r => r?,
                };
                // The record's values, then their copies in the state.
                let copies = row.iter().map(value_bytes).sum::<usize>() as u64;
                self.store.build(cx, copies)?;
                a.run = self.load(&a.base, row)?;
                let state = cx.claim(mark);
                if let Some(l) = &mut self.store.levels {
                    l.state = state;
                }
                let Some(Inst::Edge { dirs, ty, .. }) = self.spec.code.get(a.run.pc) else {
                    return Err(corrupt());
                };
                let c = Cursor::new(a.run.node(), *dirs, *ty);
                let at = a.run.pc;
                self.choose(cx, &mut a.run, Choice::Edges(at, Box::new(c)))?;
                return Ok(true);
            }
            if l.next.len() == 0 {
                return Ok(false);
            }
            let next = std::mem::replace(&mut l.next, Sink::new(cx));
            std::mem::replace(&mut l.now, next).close(ws);
            self.store.retry(cx, |s, cx| match &mut s.levels {
                Some(l) => l.now.start(&mut s.ws, cx),
                None => Ok(()),
            })?;
        }
    }

    // -----------------------------------------------------------------
    // Matches.

    /// Queues the match of `a`, if it ends at the target, was not returned
    /// before and the selector keeps it; `false` when the search is over.
    fn accept(&mut self, cx: &mut Cx<'_>, a: &mut Active) -> Result<bool, Error> {
        let spec = self.spec.clone();
        let end = a.run.node();
        if a.target.is_some_and(|t| t != end) {
            return Ok(true);
        }
        if let Some((goal, _)) = &self.goal {
            let named = spec.distinct.as_deref().unwrap_or_default();
            let same = a.run.edges.len() == goal.steps.len()
                && (a.run.tags.iter().map(|t| u64::from(*t))).eq(goal.tags.iter().copied())
                && named.iter().all(|s| a.run.row[*s] == goal.row[*s]);
            if same {
                // Its values are those of the input row.
                self.out.push(goal.row.clone());
            }
            return Ok(!same);
        }
        let mark = cx.mark();
        self.store.build(cx, 8 * (2 * a.run.nodes.len()) as u64)?;
        let ids = a.run.ids(0, spec.forward);
        if let Some(named) = &spec.distinct {
            let mut key = vec![
                Value::Path(ids.clone().into()),
                Value::Path(a.run.tags.iter().map(|t| u64::from(*t)).collect()),
            ];
            key.extend(named.iter().map(|s| a.run.row[*s].clone()));
            let key = self.store.encoded(cx, &key)?;
            if !self.store.add(cx, MATCH, &key)? {
                cx.forget(mark);
                return Ok(true);
            }
        }
        let mut more = true;
        if let Some(quota) = a.quota {
            let len = a.run.edges.len() as u64;
            let (keep, left) = self.store.admit(cx, END, &end.to_be_bytes(), quota, len)?;
            more = left || a.target.is_none();
            if !keep {
                cx.forget(mark);
                return Ok(more);
            }
        }
        cx.forget(mark);
        let mut bytes = 8 * ids.len() as u64;
        let places = spec.mark.map(|m| {
            bytes += 8 * a.run.tags.len() as u64;
            (m, a.run.tags.iter().map(|t| u64::from(*t)).collect())
        });
        for s in &spec.slots {
            if let v @ (Value::List(_) | Value::Path(_)) = &a.run.row[*s] {
                bytes += value_bytes(v) as u64;
            }
        }
        self.store.build(cx, bytes)?;
        let mut row = a.run.row.clone();
        row[spec.to] = Value::Node(end);
        row[spec.path] = Value::Path(ids.into());
        if let Some((m, places)) = places {
            row[m] = Value::Path(places);
        }
        self.out.push_charged(bytes, row);
        Ok(more)
    }

    /// The match that the input row `row` holds, and the bytes charged for it.
    fn read_goal(&mut self, cx: &mut Cx<'_>, row: &[Value]) -> Result<(Goal, u64), Error> {
        let mark = self.spec.mark.and_then(|m| row.get(m));
        let (Some(Value::Path(ids)), Some(Value::Path(tags))) = (row.get(self.spec.path), mark)
        else {
            return Err(internal("a path match without its path"));
        };
        let mut ids = ids.to_vec();
        if !self.spec.forward {
            ids.reverse();
        }
        let bytes = ((size_of::<(Adj, Dirs)>() + 16) * (ids.len() / 2)
            + 8 * tags.len()
            + size_of_val(row)) as u64;
        self.store.must_grow(cx, bytes)?;
        let mut steps = Vec::with_capacity(ids.len() / 2);
        for at in (1..ids.len()).step_by(2) {
            let (node, edge) = (ids[at - 1], ids[at]);
            let nbr = *ids.get(at + 1).ok_or_else(corrupt)?;
            cx.st.tick()?;
            self.store.leave_room(cx)?;
            let g = cx.st.graph(self.spec.graph)?;
            let r = cx.tx.edge(&g, edge)?.ok_or_else(corrupt)?;
            let mut ways = Dirs::NONE;
            if !r.directed {
                ways = Dirs::UNDIRECTED;
            } else {
                if (r.src, r.dst) == (node, nbr) {
                    ways = ways.or(Dirs::RIGHT);
                }
                if (r.dst, r.src) == (node, nbr) {
                    ways = ways.or(Dirs::LEFT);
                }
            }
            let step = Adj {
                node,
                dir: OUT,
                ty: r.ty,
                nbr,
                edge,
            };
            steps.push((step, ways));
        }
        let tags = tags.to_vec();
        let row = row.to_vec();
        Ok((Goal { steps, tags, row }, bytes))
    }

    /// Starts the search of input row `base`.
    fn start(
        &mut self,
        cx: &mut Cx<'_>,
        base: &[Value],
        source: u64,
        target: Option<u64>,
    ) -> Result<Active, Error> {
        let quota = match self.quota {
            Some(q) => q,
            None => {
                let q = match &self.spec.selector {
                    Selector::All => None,
                    Selector::AnyShortest => Some(Quota::Paths(1)),
                    Selector::AllShortest => Some(Quota::Lengths(1)),
                    Selector::Any(k) | Selector::Shortest(k) => {
                        Some(Quota::Paths(path_count(k, cx)?))
                    }
                    Selector::ShortestGroups(k) => Some(Quota::Lengths(path_count(k, cx)?)),
                };
                self.quota = Some(q);
                q
            }
        };
        if self.spec.again {
            self.goal = Some(self.read_goal(cx, base)?);
        }
        let mut base = base.to_vec();
        for s in &self.spec.slots {
            base[*s] = Value::Null;
        }
        self.store.levels = quota.map(|_| Levels {
            now: Sink::new(cx),
            next: Sink::new(cx),
            state: None,
        });
        self.store.table = Some(Table::new(cx));
        Ok(Active {
            run: Run::new(base.clone(), source),
            base,
            target,
            quota,
        })
    }

    /// Runs the search until the queue is full; `false` when it is over.
    #[inline(never)]
    fn search(&mut self, cx: &mut Cx<'_>, a: &mut Active) -> Result<bool, Error> {
        while !self.out.full(cx) {
            match self.step(cx, &mut a.run, self.store.levels.is_none())? {
                Stop::Accept => {
                    if !self.accept(cx, a)? {
                        return Ok(false);
                    }
                }
                Stop::Edge => self.wait(cx, a)?,
                Stop::Dead => {
                    if !self.next_state(cx, a)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Gives back what the search of a row holds.
    fn end(&mut self, mut a: Box<Active>) {
        self.undo(&mut a.run, 0);
        for f in &a.run.frames {
            if let Choice::Edges(_, c) = &f.choice {
                self.store.ws.give_back(c.bytes);
            }
            self.store.ws.give_back(frame_bytes(&f.choice));
        }
        if let Some((_, bytes)) = self.goal.take() {
            self.store.ws.give_back(bytes);
        }
        self.store.close();
    }

    /// Queues rows until the queue is full or the input ends.
    fn fill(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        while !self.out.full(cx) {
            if let Some(mut a) = self.active.take() {
                if self.search(cx, &mut a)? {
                    self.active = Some(a);
                } else {
                    self.end(a);
                }
                continue;
            }
            if self.done {
                break;
            }
            if self.input.as_ref().is_none_or(|b| self.row >= b.len()) {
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
                        self.store.ws.release();
                        self.done = true;
                        break;
                    }
                }
            }
            let Some(input) = self.input.take() else {
                break;
            };
            let base = input.row(self.row);
            self.row += 1;
            // A NULL end node matches nothing.
            let target = match (&base[self.spec.to], self.spec.into) {
                (_, false) => Some(None),
                (Value::Node(t), true) => Some(Some(*t)),
                (_, true) => None,
            };
            let started = match (&base[self.spec.from], target) {
                (Value::Node(source), Some(target)) => {
                    self.start(cx, base, *source, target).map(Some)
                }
                _ => Ok(None),
            };
            self.input = Some(input);
            self.active = started?.map(Box::new);
        }
        Ok(())
    }
}

impl Cursor {
    fn new(node: u64, dirs: Dirs, ty: Option<u64>) -> Cursor {
        Cursor {
            node,
            dirs,
            ty,
            left: dirs,
            dir: OUT,
            adj: Vec::new(),
            pos: 0,
            from: None,
            resume: None,
            limit: FIRST_CHUNK,
            dropped: false,
            bytes: 0,
        }
    }
}

/// The bytes charged for a choice point, its adjacency entries aside.
fn frame_bytes(c: &Choice) -> u64 {
    let own = match c {
        Choice::Edges(..) => size_of::<Cursor>(),
        // The capacity stays while its instructions are tried.
        Choice::At(pcs) => size_of::<usize>() * pcs.capacity(),
        Choice::Iterate(_) => 0,
    };
    (2 * size_of::<Frame>() + own) as u64
}

/// Sets `key` back to the place it had, or takes it out.
fn restore(map: &mut HashMap<u64, usize>, key: u64, old: Option<usize>) {
    match old {
        Some(at) => {
            map.insert(key, at);
        }
        None => {
            map.remove(&key);
        }
    }
}

impl Operator for Match {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let r = if self.out.waits() {
            Ok(())
        } else {
            // The operators above charge these rows, and those that they make
            // of them.
            self.fill(cx)
                .and_then(|()| self.store.leave_batch(cx, 2 * self.out.bytes()))
        };
        self.out.finish(cx, self.input.as_ref(), r)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.quota = None;
        self.input = None;
        self.row = 0;
        self.active = None;
        self.goal = None;
        self.out.clear();
        self.store.levels = None;
        self.store.table = None;
        self.store.ws.release();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.store.ws.peak()
    }
}
