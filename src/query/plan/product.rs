//! Planning of the path patterns that the join plan cannot match: unions,
//! questioned paths, nested quantifiers, path modes over quantifiers,
//! subpath variables and predicates that read outside an iteration (rmp
//! #570–#573; [TS-20] Planner).
//!
//! * **Program.** The path pattern expression ([`PathExpr`]) is compiled to
//!   a list of instructions ([`Inst`]) that [`crate::query::exec::product`]
//!   runs over the graph: one that takes an edge, and others that bind and
//!   test the current node, choose an operand of a union, count the
//!   iterations of a quantifier and open and close the scope of a path mode.
//! * **Direction.** The search starts at a bound end node, or at the end
//!   node with the lower estimate; from the last node the program is that of
//!   the reversed expression, and the operator turns the paths and lists
//!   around. A selective path pattern whose end nodes are both selective
//!   binds both first, and its search then stops at the end node.
//! * **Conditions** are tested as soon as every slot they read is bound. One
//!   of an iteration, or of a union operand, that reads an element bound
//!   after it is held with the values it read ([`Inst::Hold`]) until that
//!   element is bound ([`Inst::Release`]).
//! * **Conditions of two path patterns** that read each other's variables
//!   ([`crate::query::bound::Later`]): the program runs without them, and the
//!   whole program runs again over each match once those variables are bound
//!   ([`ProductOp::again`]).
//! * **Merging.** Under WALK with REPEATABLE ELEMENTS a selector needs only
//!   its number of paths, or of path lengths, per search state: the state
//!   holds the instruction, the node, the iteration counts and the slots read
//!   later ([`ProductOp::live`]). It is what ends the search of an unbounded
//!   quantifier.
//!
//! The split of the program from the search follows selene-db @ `19b39d1`
//! `crates/selene-gql/src/runtime/product_path/compile.rs` (studied); the
//! semantics of the scopes is that of "Graph Pattern Matching in GQL and
//! SQL/PGQ" (SIGMOD 2022), sections 4 to 6.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::{BTreeMap, BTreeSet};

use super::{Bound, Node, OTHER_SELECTIVITY, Op, Planner, filter};
use crate::error::Error;
use crate::query::ast::PathMode;
use crate::query::bound::{Check, Dirs, PathExpr, Pattern, Product, SearchPattern, Selector};
use crate::query::expr::{Expr, Slot};

/// An instruction of a path program. A slot of an instruction is bound by
/// it, or compared when it already holds an element; `joined`: an earlier
/// part bound it, so a NULL there matches nothing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Inst {
    /// Binds the current node.
    Node { slot: Slot, joined: bool },
    /// Takes an edge from the current node.
    Edge {
        slot: Option<Slot>,
        joined: bool,
        dirs: Dirs,
        ty: Option<u64>,
    },
    /// Goes on only if the condition is TRUE; the slots it reads.
    Test(Expr, Vec<Slot>),
    /// Keeps condition `id` with the values of the slots `keep`.
    Hold {
        id: u32,
        expr: Expr,
        keep: Vec<Slot>,
    },
    /// Keeps the conditions held under `id` under `to`, with the values of
    /// the slots `add` too; `keep`: every slot whose value is then kept.
    Extend {
        id: u32,
        to: u32,
        expr: Expr,
        add: Vec<Slot>,
        keep: Vec<Slot>,
    },
    /// Tests the conditions held under `id`, which read the slots listed.
    Release(u32, Vec<Slot>),
    /// Goes on at each of the instructions.
    Split(Vec<usize>),
    /// Goes on at the instruction.
    Jump(usize),
    /// Records what is at this place of the path, a variable that is bound or
    /// the operand taken of a multiset alternation: its number, then the count
    /// of the edges so far.
    Place(u32),
    /// Starts a quantified path with `lists` group variables.
    Loop { lists: usize },
    /// The head of iterations: goes on with an iteration, whose slots `clear`
    /// become NULL (also when the quantified path ends), or at `exit`, as the
    /// count of iterations allows.
    Next {
        min: u64,
        max: Option<u64>,
        exit: usize,
        clear: Vec<Slot>,
        /// Whether a condition reads one of the lists.
        read: bool,
    },
    /// Ends an iteration: its values join the lists; goes on at `next`.
    Again { next: usize, take: Vec<Slot> },
    /// Ends a quantified path: its lists go to the slots.
    Leave(Vec<Slot>),
    /// Opens the scope of a path mode or of a subpath variable; whether a
    /// condition reads the subpath.
    Open(Option<PathMode>, bool),
    /// Closes the last scope; the slot of its path.
    Close(Option<Slot>),
    /// A match.
    Accept,
}

/// The operator of a path pattern that the path matcher runs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProductOp {
    pub(crate) graph: usize,
    /// The node the search starts from, and the node it ends at.
    pub(crate) from: Slot,
    pub(crate) to: Slot,
    /// Whether `to` is bound before.
    pub(crate) into: bool,
    /// Whether `from` is the first node of the path pattern.
    pub(crate) forward: bool,
    pub(crate) selector: Selector,
    /// The slot of the path.
    pub(crate) path: Slot,
    /// The path modes of the whole path.
    pub(crate) modes: Vec<PathMode>,
    pub(crate) code: Vec<Inst>,
    /// The slots of the pattern that no earlier part bound.
    pub(crate) slots: Vec<Slot>,
    /// The slots two matches differ by, besides the path, the places of the
    /// variables and of the operands of alternations ([`Inst::Place`]), when
    /// the pattern can match one path twice; `None` when every match is returned.
    /// With the path and the places, only the lists of nested quantifiers
    /// still tell two matches apart.
    pub(crate) distinct: Option<Vec<Slot>>,
    /// Per instruction, the slots that the program reads from it on, when
    /// states are merged (module documentation).
    pub(crate) live: Option<Vec<Vec<Slot>>>,
    /// The slot that keeps the places of a match ([`Inst::Place`]) for a check
    /// of it.
    pub(crate) mark: Option<Slot>,
    /// Whether the operator checks the match its input row holds, with all the
    /// conditions of the pattern: it goes along the path found, and keeps the
    /// row if the program gives that match again.
    pub(crate) again: bool,
}

impl ProductOp {
    /// Calls `f` on every expression the operator evaluates.
    pub(crate) fn exprs<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        for i in &self.code {
            if let Inst::Test(e, _) | Inst::Hold { expr: e, .. } | Inst::Extend { expr: e, .. } = i
            {
                f(e);
            }
        }
        if let Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) =
            &self.selector
        {
            f(e);
        }
    }

    /// [`Self::exprs`], to change them.
    pub(super) fn exprs_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        for i in &mut self.code {
            if let Inst::Test(e, _) | Inst::Hold { expr: e, .. } | Inst::Extend { expr: e, .. } = i
            {
                f(e);
            }
        }
        if let Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) =
            &mut self.selector
        {
            f(e);
        }
    }

    /// Calls `f` on every slot besides those of the expressions, in the order
    /// of [`Self::own_slots`].
    pub(super) fn each_slot(&self, f: &mut dyn FnMut(Slot)) {
        [self.from, self.to, self.path]
            .iter()
            .chain(&self.slots)
            .chain(self.distinct.iter().flatten())
            .chain(self.live.iter().flatten().flatten())
            .chain(&self.mark)
            .for_each(|s| f(*s));
        for i in &self.code {
            match i {
                Inst::Node { slot, .. } => f(*slot),
                Inst::Edge { slot, .. } | Inst::Close(slot) => slot.iter().for_each(|s| f(*s)),
                Inst::Test(_, slots)
                | Inst::Hold { keep: slots, .. }
                | Inst::Release(_, slots)
                | Inst::Next { clear: slots, .. }
                | Inst::Again { take: slots, .. }
                | Inst::Leave(slots) => slots.iter().for_each(|s| f(*s)),
                Inst::Extend { add, keep, .. } => add.iter().chain(keep).for_each(|s| f(*s)),
                Inst::Split(_)
                | Inst::Jump(_)
                | Inst::Place(_)
                | Inst::Loop { .. }
                | Inst::Open(..)
                | Inst::Accept => {}
            }
        }
    }

    /// Calls `f` on every slot besides those of the expressions, to change it.
    pub(super) fn own_slots(&mut self, f: &mut dyn FnMut(&mut Slot)) {
        [&mut self.from, &mut self.to, &mut self.path]
            .into_iter()
            .chain(&mut self.slots)
            .chain(self.distinct.iter_mut().flatten())
            .chain(self.live.iter_mut().flatten().flatten())
            .chain(&mut self.mark)
            .for_each(&mut *f);
        for i in &mut self.code {
            match i {
                Inst::Node { slot, .. } => f(slot),
                Inst::Edge { slot, .. } | Inst::Close(slot) => slot.iter_mut().for_each(&mut *f),
                Inst::Test(_, slots)
                | Inst::Hold { keep: slots, .. }
                | Inst::Release(_, slots)
                | Inst::Next { clear: slots, .. }
                | Inst::Again { take: slots, .. }
                | Inst::Leave(slots) => slots.iter_mut().for_each(&mut *f),
                Inst::Extend { add, keep, .. } => add.iter_mut().chain(keep).for_each(&mut *f),
                Inst::Split(_)
                | Inst::Jump(_)
                | Inst::Place(_)
                | Inst::Loop { .. }
                | Inst::Open(..)
                | Inst::Accept => {}
            }
        }
    }
}

/// A condition that waits for the slots `late`.
struct Waiting {
    check: Check,
    late: Vec<Slot>,
    /// Its number and the slots kept with it once it is held.
    held: Option<(u32, Vec<Slot>)>,
}

/// The state of a compilation.
struct Compiler<'a> {
    forward: bool,
    code: Vec<Inst>,
    /// The slots bound before the pattern.
    outer: &'a Bound,
    /// The slots of the pattern, those of iterations included.
    own: BTreeSet<Slot>,
    bound: BTreeSet<Slot>,
    /// The slots a condition reads, and those that become part of one.
    read: BTreeSet<Slot>,
    waiting: Vec<Waiting>,
    held: u32,
    /// The operands of multiset alternations so far.
    operands: u32,
    /// The variable of each named slot, when matches are merged: the slot of
    /// that name outside every quantifier, so that the iterations of all
    /// quantifiers share it. Empty when every match is returned.
    names: BTreeMap<Slot, Slot>,
}

impl Compiler<'_> {
    /// Places the conditions of an element just bound.
    fn checks(&mut self, checks: &[Check]) {
        for c in checks {
            let late: Vec<Slot> = c
                .reads
                .iter()
                .filter(|s| self.own.contains(s) && !self.bound.contains(s))
                .copied()
                .collect();
            if late.is_empty() {
                self.code.push(Inst::Test(c.expr.clone(), c.reads.clone()));
            } else {
                self.waiting.push(Waiting {
                    check: c.clone(),
                    late,
                    held: None,
                });
            }
        }
    }

    /// Records the place of `slot`, when matches are merged and it is named.
    fn place(&mut self, slot: Option<Slot>, edge: bool) {
        if let Some(name) = slot.and_then(|s| self.names.get(&s)) {
            // Apart from the operands.
            let name = u32::try_from(2 * *name + usize::from(edge)).unwrap_or(u32::MAX);
            self.code.push(Inst::Place(name | 1 << 31));
        }
    }

    /// Places the waiting conditions whose slots are now bound.
    fn settle(&mut self) {
        for w in std::mem::take(&mut self.waiting) {
            if !w.late.iter().all(|s| self.bound.contains(s)) {
                self.waiting.push(w);
                continue;
            }
            self.code.push(match w.held {
                Some((id, _)) => Inst::Release(id, w.late),
                None => Inst::Test(w.check.expr, w.check.reads),
            });
        }
    }

    /// Compiles a part whose slots lose their values, or which a match may
    /// not take: the conditions that still wait at its end are held there.
    fn part(&mut self, f: impl FnOnce(&mut Self)) {
        let before = std::mem::take(&mut self.waiting);
        f(self);
        for w in &mut self.waiting {
            // The slots it waited for that this part bound.
            let (add, late): (Vec<Slot>, Vec<Slot>) =
                w.late.iter().partition(|s| self.bound.contains(s));
            if w.held.is_some() && add.is_empty() {
                continue;
            }
            w.late = late;
            let to = self.held;
            self.held += 1;
            let keep: Vec<Slot> = w
                .check
                .reads
                .iter()
                .filter(|s| self.own.contains(s) && !w.late.contains(s))
                .copied()
                .collect();
            let expr = w.check.expr.clone();
            w.held = Some(match w.held.take() {
                None => {
                    self.code.push(Inst::Hold {
                        id: to,
                        expr,
                        keep: keep.clone(),
                    });
                    (to, keep)
                }
                Some((id, mut kept)) => {
                    kept.extend(&add);
                    self.code.push(Inst::Extend {
                        id,
                        to,
                        expr,
                        add,
                        keep: kept.clone(),
                    });
                    (to, kept)
                }
            });
        }
        let inside = std::mem::replace(&mut self.waiting, before);
        self.waiting.extend(inside);
    }

    fn expr(&mut self, e: &PathExpr) {
        match e {
            PathExpr::Node { slot, checks } => {
                if let Some(s) = *slot {
                    let joined = self.outer.contains(&s);
                    self.code.push(Inst::Node { slot: s, joined });
                    self.bound.insert(s);
                    self.place(Some(s), false);
                }
                self.checks(checks);
            }
            PathExpr::Edge {
                slot,
                dirs,
                ty,
                checks,
            } => {
                self.code.push(Inst::Edge {
                    slot: *slot,
                    joined: slot.is_some_and(|s| self.outer.contains(&s)),
                    dirs: if self.forward { *dirs } else { dirs.flipped() },
                    ty: ty.flatten(),
                });
                self.bound.extend(*slot);
                self.place(*slot, true);
                if *ty == Some(None) {
                    // An edge type no edge has.
                    let never = Expr::Lit(crate::types::Value::Bool(false));
                    self.code.push(Inst::Test(never, Vec::new()));
                }
                self.checks(checks);
            }
            PathExpr::Concat(xs) => {
                let n = xs.len();
                for i in 0..n {
                    self.expr(&xs[if self.forward { i } else { n - 1 - i }]);
                }
            }
            PathExpr::Union { multiset, branches } => {
                let split = self.code.len();
                self.code.push(Inst::Split(Vec::new()));
                let before = self.bound.clone();
                let mut after = before.clone();
                let mut starts = Vec::with_capacity(branches.len());
                let mut ends = Vec::with_capacity(branches.len());
                for b in branches {
                    starts.push(self.code.len());
                    self.bound = before.clone();
                    // The number names the operand in the whole pattern, not
                    // only in its alternation. Its place is where it starts,
                    // from whichever end the search comes.
                    let operand = Inst::Place(self.operands);
                    self.operands += u32::from(*multiset);
                    if *multiset && self.forward {
                        self.code.push(operand.clone());
                    }
                    self.part(|c| c.expr(b));
                    if *multiset && !self.forward {
                        self.code.push(operand);
                    }
                    after.append(&mut self.bound);
                    ends.push(self.code.len());
                    self.code.push(Inst::Jump(0));
                }
                let end = self.code.len();
                for at in ends {
                    self.code[at] = Inst::Jump(end);
                }
                self.code[split] = Inst::Split(starts);
                self.bound = after;
            }
            PathExpr::Optional(x) => {
                let split = self.code.len();
                self.code.push(Inst::Split(Vec::new()));
                self.part(|c| c.expr(x));
                let end = self.code.len();
                self.code[split] = Inst::Split(vec![end, split + 1]);
            }
            PathExpr::Quant {
                min,
                max,
                body,
                inner,
                groups,
            } => {
                self.code.push(Inst::Loop {
                    lists: groups.len(),
                });
                let next = self.code.len();
                self.code.push(Inst::Jump(0));
                self.part(|c| c.expr(body));
                self.code.push(Inst::Again {
                    next,
                    take: groups.iter().map(|(s, _)| *s).collect(),
                });
                self.code[next] = Inst::Next {
                    min: *min,
                    max: *max,
                    exit: self.code.len(),
                    clear: inner.clone(),
                    read: groups.iter().any(|(_, g)| self.read.contains(g)),
                };
                self.code
                    .push(Inst::Leave(groups.iter().map(|(_, g)| *g).collect()));
                for s in inner {
                    self.bound.remove(s);
                }
                self.bound.extend(groups.iter().map(|(_, g)| *g));
            }
            PathExpr::Group {
                mode,
                path,
                body,
                checks,
            } => {
                let scope = mode.is_some_and(|m| m != PathMode::Walk) || path.is_some();
                if scope {
                    let read = path.is_some_and(|p| self.read.contains(&p));
                    self.code.push(Inst::Open(*mode, read));
                    // The place of a subpath is its last node, from whichever
                    // end the search comes; its value says where it starts.
                    if !self.forward {
                        self.place(*path, false);
                    }
                }
                self.expr(body);
                if scope {
                    self.code.push(Inst::Close(*path));
                    if self.forward {
                        self.place(*path, false);
                    }
                }
                self.bound.extend(*path);
                self.checks(checks);
            }
        }
        self.settle();
    }
}

/// The variable of each slot of `named` in `e` ([`Compiler::names`]).
fn names(e: &PathExpr, named: &[Slot]) -> BTreeMap<Slot, Slot> {
    let mut outside: BTreeMap<Slot, Slot> = BTreeMap::new();
    e.walk(&mut |x| {
        if let PathExpr::Quant { groups, .. } = x {
            // Parents come first, so the slot outside is known already.
            for (s, g) in groups {
                let top = outside.get(g).copied().unwrap_or(*g);
                outside.insert(*s, top);
            }
        }
    });
    let of = |s: &Slot| (*s, outside.get(s).copied().unwrap_or(*s));
    named.iter().map(of).collect()
}

/// Drops the conditions of `e` that read one of `late`.
fn drop_checks(e: &mut PathExpr, late: &[Slot]) {
    match e {
        PathExpr::Node { checks, .. }
        | PathExpr::Edge { checks, .. }
        | PathExpr::Group { checks, .. } => {
            checks.retain(|c| !c.reads.iter().any(|s| late.contains(s)));
        }
        _ => {}
    }
    match e {
        PathExpr::Node { .. } | PathExpr::Edge { .. } => {}
        PathExpr::Concat(xs) | PathExpr::Union { branches: xs, .. } => {
            xs.iter_mut().for_each(|x| drop_checks(x, late));
        }
        PathExpr::Optional(x)
        | PathExpr::Quant { body: x, .. }
        | PathExpr::Group { body: x, .. } => {
            drop_checks(x, late);
        }
    }
}

/// The slots `e` reads through conditions, and those of iterations whose
/// lists a condition reads.
fn reads(e: &PathExpr) -> BTreeSet<Slot> {
    let mut read = BTreeSet::new();
    e.walk(&mut |x| {
        for c in x.checks() {
            read.extend(c.reads.iter().copied());
        }
    });
    // Parents come first, so a list inside another follows it.
    e.walk(&mut |x| {
        if let PathExpr::Quant { groups, .. } = x {
            for (s, g) in groups {
                if read.contains(g) {
                    read.insert(*s);
                }
            }
        }
    });
    read
}

/// The slots declared by more than one element: each declaration after the
/// first is a join, which reads the slot.
fn repeated(code: &[Inst]) -> BTreeSet<Slot> {
    let (mut once, mut twice) = (BTreeSet::new(), BTreeSet::new());
    for i in code {
        if let Inst::Node { slot, .. }
        | Inst::Edge {
            slot: Some(slot), ..
        } = i
            && !once.insert(*slot)
        {
            twice.insert(*slot);
        }
    }
    twice
}

/// Per instruction, the slots of `own` that the program may read from it on
/// before it sets them: the classic backward analysis of live variables.
fn liveness(code: &[Inst], own: &BTreeSet<Slot>, read: &BTreeSet<Slot>) -> Vec<Vec<Slot>> {
    let joins = repeated(code);
    let mut live: Vec<BTreeSet<Slot>> = vec![BTreeSet::new(); code.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for (at, inst) in code.iter().enumerate().rev() {
            let next: Vec<usize> = match inst {
                Inst::Split(to) => to.clone(),
                Inst::Jump(to) | Inst::Again { next: to, .. } => vec![*to],
                Inst::Next { exit, .. } => vec![at + 1, *exit],
                Inst::Accept => Vec::new(),
                _ => vec![at + 1],
            };
            let mut set: BTreeSet<Slot> = next
                .iter()
                .filter_map(|n| live.get(*n))
                .flatten()
                .copied()
                .collect();
            let mut sets = |s: &Slot| {
                set.remove(s);
            };
            match inst {
                Inst::Node { slot, .. }
                | Inst::Edge {
                    slot: Some(slot), ..
                } if !joins.contains(slot) => sets(slot),
                Inst::Next { clear, .. } => clear.iter().for_each(sets),
                Inst::Leave(to) => to.iter().for_each(sets),
                Inst::Close(Some(to)) => sets(to),
                _ => {}
            }
            let reads: &[Slot] = match inst {
                Inst::Node { slot, .. }
                | Inst::Edge {
                    slot: Some(slot), ..
                } if joins.contains(slot) => std::slice::from_ref(slot),
                Inst::Test(_, r)
                | Inst::Release(_, r)
                | Inst::Hold { keep: r, .. }
                | Inst::Extend { add: r, .. } => r,
                _ => &[],
            };
            set.extend(reads.iter().filter(|s| own.contains(s)));
            if let Inst::Again { take, .. } = inst {
                set.extend(take.iter().filter(|s| read.contains(s)));
            }
            if set != live[at] {
                live[at] = set;
                changed = true;
            }
        }
    }
    live.into_iter().map(|s| s.into_iter().collect()).collect()
}

impl Planner<'_> {
    /// Plans the path pattern `p` of `sp` over `cur` (module documentation),
    /// and the check of its matches for the conditions that wait.
    pub(super) fn product(
        &self,
        cur: Node,
        g: usize,
        sp: &SearchPattern,
        p: &Product,
        bound: &mut Bound,
    ) -> Result<(Node, Option<ProductOp>), Error> {
        let (a, z) = sp.ends;
        let preds = &sp.pattern.predicates;
        let estimate = |s: Slot| self.node_estimate(g, s, preds, bound);
        let fixed = |s: Slot| bound.contains(&s) || self.pinned(g, s, preds, bound);
        let both = sp.selector != Selector::All && fixed(a) && fixed(z);
        let forward =
            both || bound.contains(&a) || !bound.contains(&z) && estimate(a) <= estimate(z);
        let (from, to) = if forward { (a, z) } else { (z, a) };
        // The end nodes bound first, with the predicates that read no other.
        let first: Vec<Slot> = if both { vec![a, z] } else { vec![from] };
        let (now, later): (Vec<Expr>, Vec<Expr>) = preds.iter().cloned().partition(|e| {
            e.slots()
                .iter()
                .all(|s| first.contains(s) || bound.contains(s))
        });
        let ends = Pattern {
            nodes: sp
                .pattern
                .nodes
                .iter()
                .filter(|n| first.contains(&n.slot))
                .cloned()
                .collect(),
            edges: Vec::new(),
            predicates: now,
            paths: Vec::new(),
            searches: Vec::new(),
            post: Vec::new(),
        };
        let cur = self.pattern(cur, g, &ends, bound)?;
        let into = bound.contains(&to);
        let mut own = BTreeSet::new();
        p.expr.walk(&mut |e| match e {
            PathExpr::Node { slot, .. } | PathExpr::Edge { slot, .. } => own.extend(*slot),
            PathExpr::Group { path, .. } => own.extend(*path),
            PathExpr::Quant { groups, .. } => own.extend(groups.iter().map(|(_, g)| *g)),
            _ => {}
        });
        own.retain(|s| !bound.contains(s));
        let program = |e: &PathExpr| {
            let mut c = Compiler {
                forward,
                code: Vec::new(),
                outer: bound,
                own: own.clone(),
                bound: BTreeSet::new(),
                read: reads(e),
                waiting: Vec::new(),
                held: 0,
                operands: 0,
                names: if p.merges {
                    names(e, &p.named)
                } else {
                    BTreeMap::new()
                },
            };
            c.expr(e);
            debug_assert!(c.waiting.is_empty(), "every slot of the pattern is bound");
            c.code.push(Inst::Accept);
            (c.code, c.read)
        };
        let (code, read) = match &p.later {
            None => program(&p.expr),
            Some(l) => {
                let mut e = p.expr.clone();
                drop_checks(&mut e, &l.reads);
                program(&e)
            }
        };
        let whole = p.later.as_ref().map(|_| program(&p.expr).0);
        // Every selector but ALL, over walks.
        let live = (sp.selector != Selector::All && p.modes.is_empty())
            .then(|| liveness(&code, &own, &read));
        // The rows per start node: as for an edge of unknown type, at most
        // one path to each node. A heuristic: the statistics hold no path
        // counts.
        let nodes = self.est.all_nodes(g).max(1.0);
        let degree = self.degree(g, None, Dirs::ANY).max(1.0);
        let est = cur.est
            * if into {
                (degree / nodes).min(1.0)
            } else {
                degree.min(nodes)
            };
        let op = ProductOp {
            graph: g,
            from,
            to,
            into,
            forward,
            selector: sp.selector.clone(),
            path: sp.path,
            modes: p.modes.clone(),
            code,
            slots: own.into_iter().collect(),
            distinct: p.merges.then(|| p.named.clone()),
            live,
            mark: p.later.as_ref().map(|l| l.mark),
            again: false,
        };
        // What tells the matches of one path apart, also those that are not
        // merged.
        let check = whole.map(|code| ProductOp {
            into: true,
            code,
            distinct: Some(p.named.clone()),
            again: true,
            ..op.clone()
        });
        let mut cur = Node::new(Op::Product(Box::new(op)), vec![cur], est).bounded()?;
        bound.extend(p.expr.slots());
        bound.extend(p.later.as_ref().map(|l| l.mark));
        bound.extend([a, z, sp.path]);
        let est = later.iter().fold(cur.est, |est, _| est * OTHER_SELECTIVITY);
        cur = filter(cur, later);
        cur.est = est;
        Ok((cur.bounded()?, check))
    }
}
