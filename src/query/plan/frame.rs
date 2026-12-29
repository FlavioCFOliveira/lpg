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
    match slots {
        0 => (Vec::new(), 0),
        1..=IN_WORD => choose::<u64>(root, subs, slots),
        _ if slots <= MAX_SLOTS => choose::<Wide>(root, subs, slots),
        _ => ((0..slots).collect(), slots),
    }
}

/// [`columns`], with the sets of slots kept as `S`.
fn choose<S: Set>(root: &Node, subs: &[Node], slots: usize) -> (Vec<Slot>, usize) {
    let mut flow = Flow {
        subs,
        clashes: vec![S::new(slots); slots],
        read: vec![None; subs.len()],
        args: S::new(slots),
        tables: Vec::new(),
        slots,
    };
    let none = flow.none();
    flow.node(root, none);
    flow.assign()
}

/// The slots that a set of one word holds.
const IN_WORD: usize = u64::BITS as usize;

/// A set of slots.
///
/// PERF (rmp #685): the analysis makes several sets per operator and per
/// expression. Those of a plan of up to [`IN_WORD`] slots are one word, which
/// takes no allocation and a few instructions to copy, join or drop; a plan
/// with more slots takes [`Wide`].
trait Set: Clone {
    /// The empty set, for slots below `slots`.
    fn new(slots: usize) -> Self;
    fn add(&mut self, s: Slot);
    fn add_all(&mut self, o: &Self);
    fn remove_all(&mut self, o: &Self);
    /// Whether `o` holds every slot of the set.
    fn within(&self, o: &Self) -> bool;
    /// Calls `f` on each slot, ascending.
    fn each(&self, f: impl FnMut(Slot));
    /// Whether the sets hold a slot in common.
    fn meets(&self, o: &Self) -> bool;
}

impl Set for u64 {
    fn new(_: usize) -> u64 {
        0
    }

    fn add(&mut self, s: Slot) {
        *self |= 1 << s;
    }

    fn add_all(&mut self, o: &u64) {
        *self |= o;
    }

    fn remove_all(&mut self, o: &u64) {
        *self &= !o;
    }

    fn within(&self, o: &u64) -> bool {
        self & !o == 0
    }

    fn each(&self, mut f: impl FnMut(Slot)) {
        let mut left = *self;
        while left != 0 {
            f(left.trailing_zeros() as usize);
            left &= left - 1;
        }
    }

    fn meets(&self, o: &u64) -> bool {
        self & o != 0
    }
}

/// A set of any number of slots, in words of [`IN_WORD`] each.
#[derive(Debug, Clone)]
struct Wide(Vec<u64>);

impl Set for Wide {
    fn new(slots: usize) -> Wide {
        Wide(vec![0; slots.div_ceil(IN_WORD)])
    }

    fn add(&mut self, s: Slot) {
        self.0[s / IN_WORD].add(s % IN_WORD);
    }

    fn add_all(&mut self, o: &Wide) {
        self.0.iter_mut().zip(&o.0).for_each(|(a, b)| a.add_all(b));
    }

    fn remove_all(&mut self, o: &Wide) {
        self.0
            .iter_mut()
            .zip(&o.0)
            .for_each(|(a, b)| a.remove_all(b));
    }

    fn within(&self, o: &Wide) -> bool {
        self.0.iter().zip(&o.0).all(|(a, b)| a.within(b))
    }

    fn each(&self, mut f: impl FnMut(Slot)) {
        for (i, w) in self.0.iter().enumerate() {
            w.each(|s| f(IN_WORD * i + s));
        }
    }

    fn meets(&self, o: &Wide) -> bool {
        self.0.iter().zip(&o.0).any(|(a, b)| a.meets(b))
    }
}

struct Flow<'a, S> {
    subs: &'a [Node],
    /// Per slot, those that it clashes with, from one side or from both.
    clashes: Vec<S>,
    /// Per subplan, the slots of its rows that are read, and those that it
    /// reads of its argument row.
    read: Vec<Option<(S, S)>>,
    /// The slots of the argument row that the body being followed reads.
    args: S,
    /// Per table, the slots of its rows that are read.
    tables: Vec<S>,
    slots: usize,
}

impl<S: Set> Flow<'_, S> {
    fn none(&self) -> S {
        S::new(self.slots)
    }

    fn set(&self, slots: impl IntoIterator<Item = Slot>) -> S {
        let mut out = self.none();
        slots.into_iter().for_each(|s| out.add(s));
        out
    }

    /// Each of `slots` clashes with each other slot of `with`.
    fn clash(&mut self, slots: &S, with: &S) {
        slots.each(|s| self.clashes[s].add_all(with));
    }

    /// The slots of its argument row that the body `n` reads, when `out` of
    /// its rows are read.
    fn body(&mut self, n: &Node, out: S) -> S {
        let none = self.none();
        let outer = std::mem::replace(&mut self.args, none);
        self.node(n, out);
        std::mem::replace(&mut self.args, outer)
    }

    /// Follows `out`, the slots read of the rows of `n`, to the leaves.
    fn node(&mut self, mut n: &Node, mut out: S) {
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

    /// The slots that the expressions `each` gives read of the row they are
    /// evaluated on, with those of the argument rows of their subqueries, and
    /// the slots that they set in copies of it. These clash with all that is
    /// read, since any of it may be read beside them.
    fn exprs<'e>(&mut self, each: impl FnOnce(&mut dyn FnMut(&'e Expr))) -> (S, S) {
        let (mut read, mut own) = (self.none(), self.none());
        each(&mut |e| {
            let (mut here, mut lets) = (self.none(), self.none());
            // Followed after the walk, which may be deep in the expression.
            let mut subs = Vec::new();
            e.walk(&mut |x| match x {
                Expr::Slot(s) => here.add(*s),
                Expr::Exists(i) => subs.push((*i, self.none())),
                Expr::ValueQuery(i, column) => subs.push((*i, self.set([*column]))),
                Expr::TableQuery(i, columns) => {
                    subs.push((*i, self.set(columns.iter().map(|(_, s)| *s))));
                }
                Expr::Let(defs, _) | Expr::Each(defs, ..) => {
                    defs.iter().for_each(|(s, _)| lets.add(*s));
                }
                _ => {}
            });
            for (i, out) in subs {
                here.add_all(&self.sub(i, out));
            }
            here.remove_all(&lets);
            read.add_all(&here);
            own.add_all(&lets);
        });
        self.clash(&own, &read);
        self.clash(&own, &own);
        (read, own)
    }

    /// The slots that subplan `i` reads of its argument row, when `out` of
    /// its rows are read.
    fn sub(&mut self, i: usize, mut out: S) -> S {
        let Some(n) = self.subs.get(i) else {
            return self.none();
        };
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
    fn transfer(&mut self, n: &Node, mut out: S) -> S {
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
                let (read, _) = self.exprs(|f| super::op_exprs(&n.op, f));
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
                let (read, lets) = self.exprs(|f| super::op_exprs(&n.op, f));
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
                let (read, lets) = self.exprs(|f| {
                    post.iter().map(|(_, e)| e).chain(having).for_each(f);
                });
                out.add_all(&read);
                let mut all = out.clone();
                all.add_all(&sets);
                all.add_all(&lets);
                self.clash(&all, &all);
                out.remove_all(&sets);
                let (read, _) = self.exprs(|f| {
                    let inputs = keys.iter().map(|(_, e)| e);
                    inputs.chain(aggs.iter().map(|(.., e)| e)).for_each(f);
                });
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
    fn own(&self, op: &Op) -> (S, S) {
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
                p.each_slot(&mut |s| reads.add(s));
                reads.remove_all(&sets);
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
    fn assign(&self) -> (Vec<Slot>, usize) {
        // Per column, its slots, and those that they clash with: a clash may
        // be known from one side only.
        let mut taken: Vec<(S, S)> = Vec::new();
        let mut out = Vec::with_capacity(self.slots);
        for (s, clashes) in self.clashes.iter().enumerate() {
            let one = self.set([s]);
            let free = |(slots, against): &(S, S)| !slots.meets(clashes) && !against.meets(&one);
            let column = taken.iter().position(free).unwrap_or(taken.len());
            match taken.get_mut(column) {
                Some((slots, against)) => {
                    slots.add(s);
                    against.add_all(clashes);
                }
                None => taken.push((one, clashes.clone())),
            }
            out.push(column);
        }
        (out, taken.len())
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

/// Checks what the plan `p` of a statement does not show in its rows: sets of
/// one word and of many choose the same columns, and both visitors of the
/// slots of a [`Op::Product`] see the same ones. The number of those operators.
#[cfg(test)]
pub(crate) fn check(p: &super::Plan) -> usize {
    fn products(n: &Node) -> usize {
        let mut here = 0;
        if let Op::Product(p) = &n.op {
            let (mut read, mut changed) = (Vec::new(), Vec::new());
            p.each_slot(&mut |s| read.push(s));
            p.clone().own_slots(&mut |s| changed.push(*s));
            assert_eq!(read, changed, "{p:?}");
            here = 1;
        }
        here + n.children.iter().map(products).sum::<usize>()
    }
    let slots = p.names.len();
    let wide = choose::<Wide>(&p.root, &p.subs, slots);
    assert_eq!((&p.columns, p.width), (&wide.0, wide.1));
    products(&p.root) + p.subs.iter().map(products).sum::<usize>()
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

    /// A set of kind `S` answers as an ordered set does, for `slots` slots.
    fn answers_as_an_ordered_set<S: Set>(slots: usize) {
        use std::collections::BTreeSet;
        let make = |step: usize| {
            let model: BTreeSet<Slot> = (0..slots).step_by(step).chain([slots - 1]).collect();
            let mut set = S::new(slots);
            model.iter().for_each(|s| set.add(*s));
            (set, model)
        };
        let listed = |set: &S| {
            let mut out = Vec::new();
            set.each(|s| out.push(s));
            out
        };
        for (x, y) in [(1, 3), (3, 1), (2, 5), (63, 64), (64, 63), (7, 7)] {
            let ((a, ma), (b, mb)) = (make(x), make(y));
            assert!(listed(&a).iter().eq(&ma), "{slots} slots, step {x}");
            assert_eq!(a.within(&b), ma.is_subset(&mb));
            assert_eq!(a.meets(&b), !ma.is_disjoint(&mb));
            let mut last = S::new(slots);
            last.add(slots - 1);
            assert!(a.meets(&last) && !S::new(slots).meets(&a));
            let mut all = a.clone();
            all.add_all(&b);
            assert!(listed(&all).iter().eq(ma.union(&mb)));
            let mut less = a.clone();
            less.remove_all(&b);
            assert!(listed(&less).iter().eq(ma.difference(&mb)));
        }
    }

    /// Both kinds of sets do, on both sides of every word.
    #[test]
    fn a_set_holds_the_slots_of_a_word_and_of_many() {
        for slots in [1, 2, IN_WORD - 1, IN_WORD] {
            answers_as_an_ordered_set::<u64>(slots);
        }
        for slots in [1, IN_WORD, IN_WORD + 1, IN_WORD + 65, 2 * IN_WORD, 300] {
            answers_as_an_ordered_set::<Wide>(slots);
        }
    }

    /// A subplan that two operators evaluate, each for another column of the
    /// row that it passes on, reads both of them.
    #[test]
    fn a_subplan_evaluated_for_two_columns_reads_both() {
        let of = |s| Op::Filter(vec![Expr::ValueQuery(0, s)]);
        let sets = [0, 1].into_iter().fold(node(Op::Argument, vec![]), |n, s| {
            node(Op::Project(vec![one(s)]), vec![n])
        });
        let root = node(of(1), vec![node(of(0), vec![sets])]);
        let (c, _) = columns(&root, &[node(Op::Argument, vec![])], 2);
        assert_ne!(c[0], c[1]);
    }

    /// Slots alive together have a column each, also those past the ones that
    /// one word holds.
    #[test]
    fn slots_alive_together_past_those_of_a_word_share_nothing() {
        for n in [IN_WORD, IN_WORD + 1, IN_WORD + 70] {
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
    }

    /// More slots than are followed keep a column each.
    #[test]
    fn too_many_slots_keep_their_columns() {
        let root = node(Op::Argument, vec![]);
        let n = MAX_SLOTS + 1;
        assert_eq!(columns(&root, &[], n), ((0..n).collect(), n));
    }
}
