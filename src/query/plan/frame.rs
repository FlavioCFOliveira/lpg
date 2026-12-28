//! The columns of the rows of a plan (rmp #673; [TS-20] "Frame").
//!
//! A bound statement has one slot per variable and per computed value, and
//! the operators copy whole rows. Most slots are read by a few operators
//! only, so slots that never hold a value at the same time share a column:
//! a row has as many columns as the most slots that are alive together, or
//! a few more.
//!
//! * **Live slots.** From the root of a plan down, the slots that the
//!   operators above read are followed to the operator that sets them
//!   ([`Flow::transfer`]). A slot that an operator reads and none sets, which
//!   is NULL, or that the outer row holds, is alive from the argument row on.
//! * **Clashes.** A slot that an operator sets clashes with every slot alive
//!   after it, those that it sets among them. One that nothing reads is still
//!   set, so it clashes too.
//! * **Columns.** Each slot, in the order of their numbers, takes the first
//!   column that no slot it clashes with has.
//!
//! The plan keeps the numbers of its slots, which EXPLAIN and the
//! authorisation read; the operators are built with the columns
//! ([`Op::map_slots`]).
//!
//! This is the register allocation of Chaitin et al., "Register allocation
//! via coloring" (Computer Languages 6, 1981), without spilling, since a row
//! may have any number of columns. DuckDB's column lifetime analysis (@
//! `767d6279` `src/optimizer/column_lifetime_analyzer.cpp`, MIT) follows the
//! columns read from the root of the plan down in the same way, and leaves the
//! others out of the operators' output; SQLite's code generator takes
//! registers from a pool and gives them back (@ `27b37bc` `src/expr.c`
//! `sqlite3GetTempReg`, public domain). All studied, nothing copied.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use super::{Node, Op};
use crate::query::bound::{RemoveItem, SetItem};
use crate::query::expr::{Expr, Slot};

/// The most slots whose columns are chosen: the clashes take a bit per pair.
/// Each slot of a statement with more has its own column.
const MAX_SLOTS: usize = 2048;

/// The column of each slot, and the number of columns.
pub(super) fn columns(root: &Node, subs: &[Node], slots: usize) -> (Vec<Slot>, usize) {
    if slots == 0 || slots > MAX_SLOTS {
        return ((0..slots).collect(), slots);
    }
    let mut flow = Flow {
        subs,
        clashes: vec![Set::new(slots); slots],
        read: vec![None; subs.len()],
        args: Set::new(slots),
        tables: Vec::new(),
        slots,
    };
    let none = flow.none();
    flow.node(root, none);
    flow.assign()
}

/// The slots that a [`Set`] holds in place.
const IN_PLACE: usize = 128;

/// A set of slots.
///
/// PERF (rmp #685): the analysis makes several sets per operator and per
/// expression. The first [`IN_PLACE`] slots are bits of the set itself, so
/// the sets of a plan with no more slots allocate nothing.
#[derive(Debug, Clone, PartialEq)]
struct Set {
    first: [u64; IN_PLACE / 64],
    /// The bits of the other slots.
    rest: Vec<u64>,
}

impl Set {
    fn new(slots: usize) -> Set {
        Set {
            first: [0; IN_PLACE / 64],
            rest: vec![0; slots.saturating_sub(IN_PLACE).div_ceil(64)],
        }
    }

    fn words(&self) -> impl Iterator<Item = u64> + '_ {
        self.first.iter().chain(&self.rest).copied()
    }

    /// Changes each word with that of `o`, a set of as many slots.
    fn merge(&mut self, o: &Set, f: impl Fn(u64, u64) -> u64) {
        for (a, b) in self.first.iter_mut().zip(&o.first) {
            *a = f(*a, *b);
        }
        for (a, b) in self.rest.iter_mut().zip(&o.rest) {
            *a = f(*a, *b);
        }
    }

    fn add(&mut self, s: Slot) {
        match self.first.get_mut(s / 64) {
            Some(w) => *w |= 1 << (s % 64),
            None => self.rest[(s - IN_PLACE) / 64] |= 1 << (s % 64),
        }
    }

    fn has(&self, s: Slot) -> bool {
        let w = match self.first.get(s / 64) {
            Some(w) => *w,
            None => self.rest[(s - IN_PLACE) / 64],
        };
        w & (1 << (s % 64)) != 0
    }

    fn add_all(&mut self, o: &Set) {
        self.merge(o, |a, b| a | b);
    }

    fn remove_all(&mut self, o: &Set) {
        self.merge(o, |a, b| a & !b);
    }

    fn within(&self, o: &Set) -> bool {
        self.words().zip(o.words()).all(|(a, b)| a & !b == 0)
    }

    fn iter(&self) -> impl Iterator<Item = Slot> + '_ {
        self.words().enumerate().flat_map(|(i, w)| {
            std::iter::successors((w != 0).then_some(w), |w| {
                let w = w & (w - 1);
                (w != 0).then_some(w)
            })
            .map(move |w| 64 * i + w.trailing_zeros() as usize)
        })
    }
}

struct Flow<'a> {
    subs: &'a [Node],
    /// Per slot, those that it clashes with, from one side or from both.
    clashes: Vec<Set>,
    /// Per subplan, the slots of its rows that are read, and those that it
    /// reads of its argument row.
    read: Vec<Option<(Set, Set)>>,
    /// The slots of the argument row that the body being followed reads.
    args: Set,
    /// Per table, the slots of its rows that are read.
    tables: Vec<Set>,
    slots: usize,
}

impl Flow<'_> {
    fn none(&self) -> Set {
        Set::new(self.slots)
    }

    fn set(&self, slots: impl IntoIterator<Item = Slot>) -> Set {
        let mut out = self.none();
        slots.into_iter().for_each(|s| out.add(s));
        out
    }

    /// Each of `slots` clashes with each other slot of `with`.
    fn clash(&mut self, slots: &Set, with: &Set) {
        for s in slots.iter() {
            self.clashes[s].add_all(with);
        }
    }

    /// The slots of its argument row that the body `n` reads, when `out` of
    /// its rows are read.
    fn body(&mut self, n: &Node, out: Set) -> Set {
        let none = self.none();
        let outer = std::mem::replace(&mut self.args, none);
        self.node(n, out);
        std::mem::replace(&mut self.args, outer)
    }

    /// Follows `out`, the slots read of the rows of `n`, to the leaves.
    fn node(&mut self, mut n: &Node, mut out: Set) {
        // Without recursion along the first inputs: a plan may have
        // thousands of levels.
        loop {
            match &n.op {
                Op::Combine {
                    operands,
                    columns,
                    table,
                    ..
                } => {
                    let columns = self.set(columns.iter().copied());
                    let mut kept = out;
                    // The columns are set in the operand's row, one after the
                    // other.
                    self.clash(&columns, &kept);
                    self.clash(&columns, &columns);
                    kept.remove_all(&columns);
                    for (c, slots) in n.children.iter().zip(operands) {
                        let mut read = self.set(slots.iter().copied());
                        self.clash(&columns, &read);
                        read.add_all(&kept);
                        self.node(c, read);
                    }
                    let (Some(t), Some(input)) = (table, n.children.last()) else {
                        return;
                    };
                    n = input;
                    out = match self.tables.get(*t) {
                        Some(read) => read.clone(),
                        None => self.none(),
                    };
                }
                Op::Table(t) => {
                    if self.tables.len() <= *t {
                        let none = self.none();
                        self.tables.resize(*t + 1, none);
                    }
                    self.tables[*t].add_all(&out);
                    return;
                }
                _ => {
                    out = self.transfer(n, out);
                    let Some(input) = n.children.first() else {
                        self.args.add_all(&out);
                        return;
                    };
                    n = input;
                }
            }
        }
    }

    /// The slots that `es` read of the row they are evaluated on, with those
    /// of the argument rows of their subqueries, and the slots that they set
    /// in copies of it. These clash with all that is read, since any of it
    /// may be read beside them.
    fn exprs<'e>(&mut self, es: impl IntoIterator<Item = &'e Expr>) -> (Set, Set) {
        let (mut read, mut own) = (self.none(), self.none());
        for e in es {
            let mut here = self.none();
            let mut subs = Vec::new();
            e.walk(&mut |x| match x {
                Expr::Slot(s) => here.add(*s),
                Expr::Exists(i) => subs.push((*i, Vec::new())),
                Expr::ValueQuery(i, column) => subs.push((*i, vec![*column])),
                Expr::TableQuery(i, columns) => {
                    subs.push((*i, columns.iter().map(|(_, s)| *s).collect()));
                }
                _ => {}
            });
            for (i, columns) in subs {
                here.add_all(&self.sub(i, &columns));
            }
            let lets = self.set(e.lets());
            here.remove_all(&lets);
            read.add_all(&here);
            own.add_all(&lets);
        }
        self.clash(&own, &read);
        self.clash(&own, &own);
        (read, own)
    }

    /// The slots that subplan `i` reads of its argument row, when `columns`
    /// of its rows are read.
    fn sub(&mut self, i: usize, columns: &[Slot]) -> Set {
        let Some(n) = self.subs.get(i) else {
            return self.none();
        };
        let mut out = self.set(columns.iter().copied());
        // Several operators may evaluate one, as both plans of the body of a
        // quantified step do.
        if let Some((known, read)) = &self.read[i] {
            if out.within(known) {
                return read.clone();
            }
            out.add_all(known);
        }
        let read = self.body(n, out.clone());
        self.read[i] = Some((out, read.clone()));
        read
    }

    /// The slots read of the rows of the first input of `n`, or of the
    /// argument row for a leaf, when `out` of the rows of `n` are read. Every
    /// other input is followed here.
    #[inline(never)]
    fn transfer(&mut self, n: &Node, mut out: Set) -> Set {
        match &n.op {
            Op::Argument | Op::Eager | Op::Catalog(_) | Op::Table(_) | Op::Combine { .. } => out,
            Op::AllNodesScan { .. }
            | Op::LabelScan { .. }
            | Op::IndexSeek { .. }
            | Op::Project(_)
            | Op::Unwind { .. }
            | Op::ProcedureCall { .. }
            | Op::Expand { .. }
            | Op::Filter(_)
            | Op::Define(_)
            | Op::Select { .. }
            | Op::Distinct(_)
            | Op::Sort(_)
            | Op::Top { .. }
            | Op::Limit { .. }
            | Op::Produce(_) => {
                // They set their slots in a copy of the row that their
                // expressions read, which may thus end in the same columns.
                let (sets, reads) = self.own(&n.op);
                let (read, _) = self.exprs(super::op_exprs_of(&n.op));
                self.clash(&sets, &out);
                out.remove_all(&sets);
                out.add_all(&reads);
                out.add_all(&read);
                out
            }
            Op::Insert { .. }
            | Op::Set { .. }
            | Op::Remove { .. }
            | Op::Delete { .. }
            | Op::Product(_) => {
                // They set and read one row in turn: no two of its slots
                // share a column.
                let (sets, reads) = self.own(&n.op);
                let (read, lets) = self.exprs(super::op_exprs_of(&n.op));
                out.add_all(&reads);
                out.add_all(&read);
                let mut all = out.clone();
                all.add_all(&sets);
                all.add_all(&lets);
                self.clash(&all, &all);
                out.remove_all(&sets);
                // A slot of both kinds is also read before it is set.
                out.add_all(&reads);
                if matches!(n.op, Op::Insert { .. }) {
                    out.add_all(&read);
                }
                out
            }
            Op::Aggregate {
                keys,
                aggs,
                post,
                having,
            } => {
                // A group's row is the argument row with the keys, the
                // aggregates and then the items over them.
                let sets = keys.iter().chain(post).map(|(s, _)| *s);
                let sets = self.set(sets.chain(aggs.iter().map(|(s, ..)| *s)));
                let (read, lets) = self.exprs(post.iter().map(|(_, e)| e).chain(having));
                out.add_all(&read);
                let mut all = out.clone();
                all.add_all(&sets);
                all.add_all(&lets);
                self.clash(&all, &all);
                out.remove_all(&sets);
                let inputs = keys.iter().map(|(_, e)| e);
                let (read, _) = self.exprs(inputs.chain(aggs.iter().map(|(.., e)| e)));
                out.add_all(&read);
                out
            }
            Op::Apply { optional, nulls } => {
                let Some(right) = n.children.get(1) else {
                    return out;
                };
                let mut read = self.body(right, out.clone());
                if *optional {
                    // A row without a match: the left one, with `nulls`.
                    let nulls = self.set(nulls.iter().copied());
                    self.clash(&nulls, &out);
                    out.remove_all(&nulls);
                    read.add_all(&out);
                }
                read
            }
            Op::Repeat(r) => {
                let outer = r.groups.iter().map(|(_, outer)| *outer);
                let sets = self.set(outer.chain([r.walk]).chain((!r.into).then_some(r.to)));
                self.clash(&sets, &out);
                out.remove_all(&sets);
                out.add_all(&self.set([r.from]));
                out.add_all(&self.set(r.into.then_some(r.to)));
                out.add_all(&self.set(r.apart.iter().copied()));
                let inner = r.groups.iter().map(|(inner, _)| *inner);
                let hop = self.set(inner.chain(r.body_walk.iter().copied()));
                for (body, start) in n.children.iter().skip(1).zip([r.entry, r.exit]) {
                    let mut read = self.body(body, hop.clone());
                    // Its argument row is the input row with its first node.
                    let start = self.set([start]);
                    self.clash(&start, &read);
                    read.remove_all(&start);
                    out.add_all(&read);
                }
                out
            }
        }
    }

    /// The slots that `op` sets and those that it reads, besides those of its
    /// expressions.
    fn own(&self, op: &Op) -> (Set, Set) {
        let (mut sets, mut reads) = (self.none(), self.none());
        match op {
            Op::AllNodesScan { slot, .. }
            | Op::LabelScan { slot, .. }
            | Op::IndexSeek { slot, .. } => sets.add(*slot),
            Op::Project(items) => items.iter().for_each(|(s, _)| sets.add(*s)),
            Op::Unwind { slot, position, .. } => {
                sets.add(*slot);
                position.iter().for_each(|(s, _)| sets.add(*s));
            }
            Op::ProcedureCall { yields, .. } => yields.iter().for_each(|(_, s)| sets.add(*s)),
            Op::Expand {
                from,
                edge,
                to,
                into,
                bound_edge,
                ..
            } => {
                reads.add(*from);
                if *into { &mut reads } else { &mut sets }.add(*to);
                if *bound_edge { &mut reads } else { &mut sets }.add(*edge);
            }
            Op::Select { ends, path, .. } => {
                [ends.0, ends.1, *path]
                    .into_iter()
                    .for_each(|s| reads.add(s));
            }
            Op::Distinct(slots) => slots.iter().for_each(|s| reads.add(*s)),
            Op::Produce(columns) => columns.iter().for_each(|(_, s)| reads.add(*s)),
            Op::Insert { pattern, .. } => {
                for n in &pattern.nodes {
                    if n.existing { &mut reads } else { &mut sets }.add(n.slot);
                }
                pattern.edges.iter().for_each(|e| sets.add(e.slot));
            }
            Op::Set { items, .. } => items.iter().for_each(|i| match i {
                SetItem::Prop(s, ..) | SetItem::All(s, _) | SetItem::Label(s, _) => reads.add(*s),
            }),
            Op::Remove { items, .. } => items.iter().for_each(|i| match i {
                RemoveItem::Prop(s, _) | RemoveItem::Label(s, _) => reads.add(*s),
            }),
            Op::Product(p) => {
                // Those it sets are NULL while it has not bound them.
                if !p.again {
                    p.slots.iter().for_each(|s| sets.add(*s));
                    sets.add(p.path);
                    p.mark.iter().for_each(|s| sets.add(*s));
                    if !p.into {
                        sets.add(p.to);
                    }
                }
                (**p).clone().own_slots(&mut |s| {
                    if !sets.has(*s) {
                        reads.add(*s);
                    }
                });
            }
            Op::Argument
            | Op::Define(_)
            | Op::Repeat(_)
            | Op::Filter(_)
            | Op::Apply { .. }
            | Op::Aggregate { .. }
            | Op::Sort(_)
            | Op::Top { .. }
            | Op::Eager
            | Op::Table(_)
            | Op::Combine { .. }
            | Op::Limit { .. }
            | Op::Delete { .. }
            | Op::Catalog(_) => {}
        }
        (sets, reads)
    }

    /// The column of each slot, and their number.
    fn assign(mut self) -> (Vec<Slot>, usize) {
        for s in 0..self.slots {
            let others = self.clashes[s].clone();
            for o in others.iter().filter(|o| *o != s) {
                self.clashes[o].add(s);
            }
        }
        let (mut out, mut width) = (Vec::with_capacity(self.slots), 1);
        for (s, clashes) in self.clashes.iter().enumerate() {
            let mut taken = self.none();
            for o in clashes.iter().take_while(|o| *o < s) {
                taken.add(out[o]);
            }
            let column = (0..self.slots).find(|c| !taken.has(*c)).unwrap_or(s);
            width = width.max(column + 1);
            out.push(column);
        }
        (out, width)
    }
}

impl Op {
    /// Replaces each slot of the rows of the operator, and of those of the
    /// subqueries it evaluates, by `f` of it. The names of the definitions of
    /// a procedure body, which no row holds, stay.
    pub(crate) fn map_slots(&mut self, f: &mut dyn FnMut(Slot) -> Slot) {
        self.own_slots(&mut |s| *s = f(*s));
        super::op_exprs_mut(self, &mut |e| e.map_slots(f));
    }

    /// Calls `f` on every slot of the operator besides those of its
    /// expressions.
    fn own_slots(&mut self, f: &mut dyn FnMut(&mut Slot)) {
        match self {
            Op::AllNodesScan { slot, .. }
            | Op::LabelScan { slot, .. }
            | Op::IndexSeek { slot, .. } => f(slot),
            Op::Expand { from, edge, to, .. } => [from, edge, to].into_iter().for_each(f),
            Op::Repeat(r) => {
                [
                    &mut r.from,
                    &mut r.to,
                    &mut r.walk,
                    &mut r.entry,
                    &mut r.exit,
                ]
                .into_iter()
                .chain(&mut r.body_walk)
                .chain(r.groups.iter_mut().flat_map(|(a, b)| [a, b]))
                .chain(&mut r.apart)
                .for_each(f);
            }
            Op::Product(p) => p.own_slots(f),
            Op::Select { ends, path, .. } => {
                [&mut ends.0, &mut ends.1, path].into_iter().for_each(f);
            }
            Op::Apply { nulls: slots, .. } | Op::Distinct(slots) => slots.iter_mut().for_each(f),
            Op::Project(items) => items.iter_mut().for_each(|(s, _)| f(s)),
            Op::Aggregate {
                keys, aggs, post, ..
            } => {
                keys.iter_mut().chain(post).for_each(|(s, _)| f(s));
                aggs.iter_mut().for_each(|(s, ..)| f(s));
            }
            Op::Unwind { slot, position, .. } => {
                f(slot);
                position.iter_mut().for_each(|(s, _)| f(s));
            }
            Op::Combine {
                operands, columns, ..
            } => operands.iter_mut().flatten().chain(columns).for_each(f),
            Op::Insert { pattern, .. } => {
                pattern.nodes.iter_mut().for_each(|n| f(&mut n.slot));
                pattern.edges.iter_mut().for_each(|e| f(&mut e.slot));
            }
            Op::Set { items, .. } => items.iter_mut().for_each(|i| match i {
                SetItem::Prop(s, ..) | SetItem::All(s, _) | SetItem::Label(s, _) => f(s),
            }),
            Op::Remove { items, .. } => items.iter_mut().for_each(|i| match i {
                RemoveItem::Prop(s, _) | RemoveItem::Label(s, _) => f(s),
            }),
            Op::ProcedureCall { yields, .. } => yields.iter_mut().for_each(|(_, s)| f(s)),
            Op::Produce(columns) => columns.iter_mut().for_each(|(_, s)| f(s)),
            Op::Argument
            | Op::Define(_)
            | Op::Filter(_)
            | Op::Sort(_)
            | Op::Top { .. }
            | Op::Eager
            | Op::Table(_)
            | Op::Limit { .. }
            | Op::Delete { .. }
            | Op::Catalog(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::bound::Combination;
    use crate::types::Value;

    fn node(op: Op, children: Vec<Node>) -> Node {
        Node::new(op, children, 1.0)
    }

    fn one(s: Slot) -> (Slot, Expr) {
        (s, Expr::Lit(Value::Int(1)))
    }

    /// The columns of a composite query are copied one after the other in the
    /// operand's row: none takes the place of a slot still to be copied.
    #[test]
    fn a_copied_column_leaves_the_slots_still_to_be_copied() {
        let operand = || {
            node(
                Op::Project(vec![one(0), one(1)]),
                vec![node(Op::Argument, vec![])],
            )
        };
        let names = || (0, Vec::new());
        let combined = Op::Combine {
            op: Combination::Union(true),
            operands: vec![vec![1, 0], vec![1, 0]],
            names: vec![names(), names()],
            columns: vec![2, 3],
            table: None,
        };
        let out = Op::Produce(vec![("u".into(), 2), ("v".into(), 3)]);
        let root = node(out, vec![node(combined, vec![operand(), operand()])]);
        let (c, _) = columns(&root, &[], 4);
        assert_ne!(c[0], c[1]);
        assert_ne!(c[2], c[3]);
        assert_ne!(c[2], c[0], "slot 0 is copied after slot 2 is set");
    }

    /// A row without a match has the NULLs of an `OPTIONAL` in columns that
    /// nothing after it reads, also when no operator sets their slots.
    #[test]
    fn the_nulls_of_a_row_without_a_match_replace_nothing() {
        let leaf = || node(Op::Argument, vec![]);
        let left = node(Op::Project(vec![one(0)]), vec![leaf()]);
        let apply = Op::Apply {
            optional: true,
            nulls: vec![1],
        };
        let root = node(
            Op::Produce(vec![("v".into(), 0)]),
            vec![node(apply, vec![left, leaf()])],
        );
        let (c, _) = columns(&root, &[], 2);
        assert_ne!(c[0], c[1]);
    }

    /// The first node of an iteration, from either end, is put in the row of
    /// the quantified step, beside what the iteration reads of it before it
    /// sets anything.
    #[test]
    fn the_first_node_of_an_iteration_replaces_nothing() {
        let leaf = || node(Op::Argument, vec![]);
        let [v, from, entry, exit, edge, to, walk] = [0, 1, 2, 3, 4, 5, 6];
        let body = |from, to| {
            let expand = Op::Expand {
                graph: 0,
                from,
                edge,
                to,
                dirs: crate::query::bound::Dirs::NONE,
                ty: None,
                into: false,
                bound_edge: false,
            };
            let test = node(Op::Filter(vec![Expr::Slot(v)]), vec![leaf()]);
            node(expand, vec![test])
        };
        let repeat = Op::Repeat(Box::new(crate::query::plan::path::RepeatOp {
            graph: 0,
            from,
            to,
            into: false,
            forward: true,
            walk,
            min: 1,
            max: None,
            entry,
            exit,
            body_walk: vec![entry, edge, exit],
            groups: Vec::new(),
            shortest: None,
            apart: Vec::new(),
        }));
        let input = node(Op::Project(vec![one(v), one(from)]), vec![leaf()]);
        let root = node(
            Op::Produce(vec![("b".into(), to)]),
            vec![node(
                repeat,
                vec![input, body(entry, exit), body(exit, entry)],
            )],
        );
        let (c, _) = columns(&root, &[], 7);
        assert_ne!(c[v], c[entry]);
        assert_ne!(c[v], c[exit]);
    }

    /// A slot takes the column of one that nothing reads any more, also of one
    /// that the operator that sets it reads for the last time.
    #[test]
    fn a_dead_slot_gives_its_column() {
        let chain = (1..50).fold(
            node(Op::Project(vec![one(0)]), vec![node(Op::Argument, vec![])]),
            |n, s| node(Op::Project(vec![(s, Expr::Slot(s - 1))]), vec![n]),
        );
        let root = node(Op::Produce(vec![("x".into(), 49)]), vec![chain]);
        assert_eq!(columns(&root, &[], 50), (vec![0; 50], 1));
    }

    /// A set answers as an ordered set does, for slots held in place and for
    /// the others, on both sides of every word.
    #[test]
    fn a_set_holds_the_slots_in_place_and_the_others() {
        use std::collections::BTreeSet;
        for slots in [1, 64, 65, IN_PLACE, IN_PLACE + 1, IN_PLACE + 65, 300] {
            let make = |step: usize| {
                let model: BTreeSet<Slot> = (0..slots).step_by(step).chain([slots - 1]).collect();
                let mut set = Set::new(slots);
                model.iter().for_each(|s| set.add(*s));
                (set, model)
            };
            for (x, y) in [(1, 3), (3, 1), (2, 5), (63, 64), (64, 63), (7, 7)] {
                let ((a, ma), (b, mb)) = (make(x), make(y));
                assert!(a.iter().eq(ma.iter().copied()), "{slots} slots, step {x}");
                assert!((0..slots).all(|s| a.has(s) == ma.contains(&s)));
                assert_eq!(a.within(&b), ma.is_subset(&mb));
                let mut all = a.clone();
                all.add_all(&b);
                assert!(all.iter().eq(ma.union(&mb).copied()));
                let mut less = a.clone();
                less.remove_all(&b);
                assert!(less.iter().eq(ma.difference(&mb).copied()));
            }
        }
    }

    /// Slots alive together have a column each, also those past the ones that
    /// a set holds in place.
    #[test]
    fn slots_alive_together_past_those_in_place_share_nothing() {
        let n = IN_PLACE + 70;
        let set = node(
            Op::Project((0..n).map(one).collect()),
            vec![node(Op::Argument, vec![])],
        );
        let root = node(
            Op::Produce((0..n).map(|s| ("x".into(), s)).collect()),
            vec![set],
        );
        assert_eq!(columns(&root, &[], n), ((0..n).collect(), n));
    }

    /// More slots than are followed keep a column each.
    #[test]
    fn too_many_slots_keep_their_columns() {
        let root = node(Op::Argument, vec![]);
        let n = MAX_SLOTS + 1;
        assert_eq!(columns(&root, &[], n), ((0..n).collect(), n));
    }
}
