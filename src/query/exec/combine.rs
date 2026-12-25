//! The operators of composite queries (GQ02 to GQ07, rmp #552), and the
//! buffers of rows that are read whole before others run.
//
// The set operators follow zu @ a821319 crates/zu-query/src/exec.rs
// (Apache-2.0): count the rows of the right operand by key, then pass those
// of the left. Adapted: the counts live in the operator's workspace, and it
// goes over to the sorted mode of `Distinct` when they do not fit.

use std::collections::HashMap;

use super::deferred::Deferred;
use super::ops::{
    corrupt, emit_sorted, end_row, entered_sorted_mode, finish_sort, forced, group_key,
    half_sorter, keep_key, split_off,
};
use super::{Batch, Cx, Operator, Workspace, take};
use crate::error::Error;
use crate::query::bound::Combination;
use crate::query::expr::Slot;
use crate::storage::sort::{Sorted, Sorter};
use crate::storage::spill::{OP_KIND, RowSpool};
use crate::types::Value;

/// Rows kept in the order they came, in memory or in a spill file.
pub(crate) struct Table {
    rows: RowSpool,
    ws: Workspace,
}

impl Table {
    fn new(cx: &Cx<'_>) -> Table {
        Table {
            rows: RowSpool::new(cx.tx.engine().spill_dir(OP_KIND)),
            ws: Workspace::default(),
        }
    }

    /// Reads `input` to its end.
    #[inline(never)]
    fn fill(&mut self, cx: &mut Cx<'_>, input: &mut dyn Operator) -> Result<(), Error> {
        let mut buf = Vec::new();
        while let Some(b) = cx.pull(input)? {
            let mark = cx.mark();
            for row in b.rows() {
                cx.st.tick()?;
                buf.clear();
                cx.encode(row, &mut buf)?;
                self.rows.push(&buf, &mut self.ws.budget(cx))?;
                end_row(cx, mark, [&mut buf]);
            }
        }
        Ok(())
    }

    /// The next rows.
    fn next(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let mark = cx.mark();
        let mut b = Batch::new(cx.st.width);
        while !cx.full(b.len(), mark) {
            let Some(rec) = self.rows.next(&mut self.ws.budget(cx))? else {
                break;
            };
            let row = cx.decode_row(rec)?;
            if row.len() != cx.st.width {
                return Err(corrupt());
            }
            b.push_owned(row);
            cx.st.tick()?;
        }
        Ok((!b.is_empty()).then_some(b))
    }
}

/// [`crate::query::plan::Op::Eager`].
struct Eager {
    child: Box<dyn Operator>,
    table: Option<Table>,
    done: bool,
    peak: u64,
}

pub(super) fn eager(child: Box<dyn Operator>) -> Box<dyn Operator> {
    Box::new(Eager {
        child,
        table: None,
        done: false,
        peak: 0,
    })
}

impl Operator for Eager {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if self.done {
            return Ok(None);
        }
        if self.table.is_none() {
            let mut t = Table::new(cx);
            t.fill(cx, &mut *self.child)?;
            self.table = Some(t);
        }
        let Some(t) = &mut self.table else {
            return Ok(None);
        };
        let r = t.next(cx)?;
        self.peak = self.peak.max(t.ws.peak());
        if r.is_none() {
            self.table = None;
            self.done = true;
        }
        Ok(r)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.table = None;
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.peak
    }
}

/// [`crate::query::plan::Op::Table`]. The operands of a composite query run
/// one after the other, so each reads the table from its start and none needs
/// a place of its own in it.
struct ReadTable {
    table: usize,
    started: bool,
}

pub(super) fn table(table: usize) -> Box<dyn Operator> {
    Box::new(ReadTable {
        table,
        started: false,
    })
}

impl Operator for ReadTable {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let mut t = cx
            .st
            .tables
            .get_mut(self.table)
            .and_then(Option::take)
            .expect("the composite query above fills the table first");
        if !self.started {
            self.started = true;
            t.rows.rewind();
        }
        let r = t.next(cx);
        cx.st.tables[self.table] = Some(t);
        r
    }

    fn reset(&mut self) {
        self.started = false;
    }

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

/// What a [`Combine`] does next. Operator `i` is the one before operand `i`;
/// there is none before operand 0.
enum Phase {
    Start,
    /// Counts the rows of operand `.0` if its operator does, then goes to the
    /// one before.
    Count(usize),
    /// Operand `.0` is next; past the last one, the end.
    Enter(usize),
    /// Passes the rows of operand `.0`.
    Read(usize),
    /// Returns the rows of the sorted mode, in the order they were read, then
    /// enters operand `.1`.
    Emit(Box<(Sorted, Workspace)>, usize),
    Done,
}

/// The sorters of the sorted mode; B stays empty until A ends.
struct Spill {
    a: Sorter,
    wa: Workspace,
    b: Sorter,
    wb: Workspace,
}

/// Tag of a count of sorter A; it sorts before the rows of the key.
const COUNT: u8 = 0;
/// Tag of a row in sorter A.
const ROW: u8 = 1;
/// The bytes after the key in a record of sorter A: a tag and two numbers.
const TAIL: usize = 13;

/// Appends the tail of the count that operator `at` has for the key `k`;
/// `seq` tells its parts from each other.
fn count_tail(k: &mut Vec<u8>, at: usize, seq: u64) {
    k.push(COUNT);
    k.extend_from_slice(&(at as u32).to_be_bytes());
    k.extend_from_slice(&seq.to_be_bytes());
}

/// Appends the tail of row `seq` of the key `k`, which operator `at` meets
/// next.
fn row_tail(k: &mut Vec<u8>, at: usize, seq: u64) {
    k.push(ROW);
    k.extend_from_slice(&seq.to_be_bytes());
    k.extend_from_slice(&(at as u32).to_be_bytes());
}

/// Reads a big-endian `u32` at `at`.
fn be32(b: &[u8], at: usize) -> Result<usize, Error> {
    let n = b.get(at..at + 4).and_then(|n| n.try_into().ok());
    Ok(u32::from_be_bytes(n.ok_or_else(corrupt)?) as usize)
}

/// Whether `op` keeps a row when it has the count `count` for its key, and the
/// count after it: of equal rows of the right operand left to match, or for a
/// `UNION DISTINCT`, whether it kept such a row.
fn keeps(op: Combination, count: u64) -> (bool, u64) {
    match op {
        // A row kept once must not be kept again.
        Combination::Except(false) | Combination::Union => (count == 0, 1),
        Combination::Except(true) => (count == 0, count.saturating_sub(1)),
        Combination::Intersect(false) => (count > 0, 0),
        Combination::Intersect(true) => (count > 0, count.saturating_sub(1)),
        Combination::Otherwise => (true, count),
    }
}

/// [`crate::query::plan::Op::Combine`]: a chain of operators that associate to
/// the left, run by one operator without recursion, whatever its length.
///
/// The rows of the operands pass in order through the operators after them.
/// `EXCEPT` and `INTERSECT` first count the rows of their right operand by the
/// key encoding of the columns, as `DISTINCT` compares them, then let pass
/// each row that [`keeps`] keeps; `UNION DISTINCT` counts what it let pass.
/// `UNION ALL` and `OTHERWISE` let every row pass, and the operand of an
/// `OTHERWISE` is read if none did.
///
/// What the operators do with a row depends on the rows of its key alone, so
/// one map, keyed `K ‖ BE32(operator)`, holds all the counts. When the
/// workspace refuses to grow, the operator goes over to a sorted mode, as
/// [`super::ops`]' `Distinct`: every count goes to sorter A, keyed `K ‖ COUNT
/// ‖ BE32(operator) ‖ BE64(n)`, as does every later row to count, with count
/// 1; a later row (number `n`) goes there keyed `K ‖ ROW ‖ BE64(n) ‖
/// BE32(operator it meets next)`. Once no operator that counts is left, the
/// rows of each key pass in order, and those kept go to sorter B keyed
/// `BE64(n)`, which returns them in input order. An `OTHERWISE` before that
/// needs to know whether a row arrives, so the rows pass up to it, into a new
/// sorter A.
struct Combine {
    /// Per operand, the operator before it; that of the first is not used.
    ops: Vec<(Combination, bool)>,
    /// Per operand, whether a row has passed the `OTHERWISE` before it.
    any: Vec<bool>,
    /// The first operator after the last one that counts.
    free: usize,
    operands: Vec<(Box<dyn Operator>, Vec<Slot>)>,
    columns: Vec<Slot>,
    /// The operands' input, and the table it fills.
    input: Option<(usize, Box<dyn Operator>)>,
    phase: Phase,
    counts: HashMap<Vec<u8>, u64>,
    ws: Workspace,
    spill: Option<Box<Spill>>,
    /// Rows read.
    seq: u64,
    /// The error of an operand, after the rows that wait in a sorter.
    after: Deferred,
    peak: u64,
}

pub(super) fn combine(
    ops: &[(Combination, bool)],
    operands: Vec<(Box<dyn Operator>, Vec<Slot>)>,
    columns: Vec<Slot>,
    input: Option<(usize, Box<dyn Operator>)>,
) -> Box<dyn Operator> {
    let ops: Vec<_> = std::iter::once((Combination::Union, false))
        .chain(ops.iter().copied())
        .collect();
    let mut c = Combine {
        any: vec![false; ops.len()],
        free: 0,
        ops,
        operands,
        columns,
        input,
        phase: Phase::Start,
        counts: HashMap::new(),
        ws: Workspace::default(),
        spill: None,
        seq: 0,
        after: Deferred::default(),
        peak: 0,
    };
    c.free = (0..c.ops.len())
        .rev()
        .find(|i| c.filter(*i).is_some())
        .map_or(0, |i| i + 1);
    Box::new(c)
}

impl Combine {
    /// Operator `i`, if it can stop a row.
    fn filter(&self, i: usize) -> Option<Combination> {
        let (op, distinct) = self.ops[i];
        (distinct || self.counted(i)).then_some(op)
    }

    /// Whether the rows of operand `i` are counted, before any row passes.
    fn counted(&self, i: usize) -> bool {
        matches!(
            self.ops[i].0,
            Combination::Except(_) | Combination::Intersect(_)
        )
    }

    /// Copies the columns of the rows of operand `i` into those of the result.
    fn rename(&self, b: &mut Batch, i: usize) {
        for r in 0..b.rows {
            let row = &mut b.data[r * b.width..(r + 1) * b.width];
            for (to, from) in self.columns.iter().zip(&self.operands[i].1) {
                row[*to] = row[*from].clone();
            }
        }
    }

    /// The key of `row`, with room for a tail.
    fn key(&self, cx: &mut Cx<'_>, row: &[Value]) -> Result<Vec<u8>, Error> {
        let vals: Vec<_> = self.columns.iter().map(|s| row[*s].clone()).collect();
        group_key(&vals, TAIL as u64, cx)
    }

    /// Fills the table of the operands' input.
    fn start(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        if let Some((t, input)) = &mut self.input {
            if cx.st.tables.len() <= *t {
                cx.st.tables.resize_with(*t + 1, || None);
            }
            // The table of an earlier run gives its memory back first.
            cx.st.tables[*t] = None;
            let mut table = Table::new(cx);
            table.fill(cx, &mut **input)?;
            self.peak = self.peak.max(table.ws.peak());
            cx.st.tables[*t] = Some(table);
        }
        Ok(())
    }

    /// Ends the operator: nothing reads the table any more.
    fn end(&mut self, cx: &mut Cx<'_>) {
        self.phase = Phase::Done;
        self.counts = HashMap::new();
        self.ws.release();
        if let Some((t, _)) = &self.input {
            cx.st.tables[*t] = None;
        }
    }

    /// Changes to the sorted mode. The reservation of the counts is given
    /// back first, as `Distinct` does.
    fn switch(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        self.peak = self.peak.max(self.ws.reserved());
        self.ws.release();
        let (mut a, mut wa) = half_sorter(cx);
        let (b, mut wb) = half_sorter(cx);
        wa.must_grow(cx, 0)?;
        wb.must_grow(cx, 0)?;
        for (mut k, n) in std::mem::take(&mut self.counts) {
            cx.st.tick()?;
            let at = be32(&k, k.len().checked_sub(4).ok_or_else(corrupt)?)?;
            k.truncate(k.len() - 4);
            count_tail(&mut k, at, 0);
            a.push_in(&k, &n.to_le_bytes(), &mut wa.budget(cx))?;
        }
        self.spill = Some(Box::new(Spill { a, wa, b, wb }));
        entered_sorted_mode();
        Ok(())
    }

    /// Sets the count of operator `at` for the key `k`, whose operator it
    /// writes after the key's `len` bytes, to what `f` makes of it. Returns
    /// what `f` says, or `None`, with nothing changed, after a change to the
    /// sorted mode for want of memory.
    fn update(
        &mut self,
        cx: &mut Cx<'_>,
        (k, len): (&mut Vec<u8>, usize),
        at: usize,
        f: impl FnOnce(u64) -> (bool, u64),
    ) -> Result<Option<bool>, Error> {
        k.truncate(len);
        k.extend_from_slice(&(at as u32).to_be_bytes());
        if let Some(c) = self.counts.get_mut(&k[..]) {
            let (kept, now) = f(*c);
            *c = now;
            return Ok(Some(kept));
        }
        let (kept, now) = f(0);
        if now > 0 {
            if !self.ws.try_grow(cx, k.len() as u64 + 56)? {
                k.truncate(len);
                self.switch(cx)?;
                return Ok(None);
            }
            self.counts.insert(k.clone(), now);
        }
        k.truncate(len);
        Ok(Some(kept))
    }

    /// Counts the rows of `b`, a batch of operand `i`.
    #[inline(never)]
    fn count(&mut self, cx: &mut Cx<'_>, b: &Batch, i: usize) -> Result<(), Error> {
        let mark = cx.mark();
        for row in b.rows() {
            cx.forget(mark);
            cx.st.tick()?;
            self.seq += 1;
            let mut k = self.key(cx, row)?;
            let len = k.len();
            if self.spill.is_none() && forced(self.seq) {
                self.switch(cx)?;
            }
            if self.spill.is_none()
                && self
                    .update(cx, (&mut k, len), i, |n| (true, n + 1))?
                    .is_some()
            {
                continue;
            }
            if let Some(s) = &mut self.spill {
                count_tail(&mut k, i, self.seq);
                s.a.push_in(&k, &1u64.to_le_bytes(), &mut s.wa.budget(cx))?;
            }
        }
        cx.forget(mark);
        self.note_peak();
        Ok(())
    }

    /// Passes the rows of `b` through the operators from `from` on, and leaves
    /// in it those to return now.
    #[inline(never)]
    fn pass(&mut self, cx: &mut Cx<'_>, b: &mut Batch, from: usize) -> Result<(), Error> {
        if self.spill.is_none() && from >= self.free {
            if !b.is_empty() {
                self.any[from..].fill(true);
            }
            return Ok(());
        }
        let mut keep = Vec::with_capacity(b.len());
        let mut rec = Vec::new();
        let mark = cx.mark();
        for row in b.rows() {
            end_row(cx, mark, [&mut rec]);
            cx.st.tick()?;
            self.seq += 1;
            let mut k = self.key(cx, row)?;
            let len = k.len();
            if self.spill.is_none() && forced(self.seq) {
                self.switch(cx)?;
            }
            let mut at = from;
            let mut kept = true;
            while kept && at < self.ops.len() && self.spill.is_none() {
                if let Some(op) = self.filter(at) {
                    match self.update(cx, (&mut k, len), at, |n| keeps(op, n))? {
                        Some(pass) => kept = pass,
                        // The row meets this operator in the sorted mode.
                        None => break,
                    }
                }
                // Only that of an `OTHERWISE` is read.
                self.any[at] |= kept;
                at += 1;
            }
            if kept && let Some(s) = &mut self.spill {
                row_tail(&mut k, at, self.seq);
                cx.encode(row, &mut rec)?;
                s.a.push_in(&k, &rec, &mut s.wa.budget(cx))?;
                kept = false;
            }
            keep.push(kept);
        }
        end_row(cx, mark, [&mut rec]);
        self.note_peak();
        b.keep_rows(&keep);
        Ok(())
    }

    fn note_peak(&mut self) {
        if let Some(s) = &self.spill {
            self.peak = self.peak.max(s.wa.reserved() + s.wb.reserved());
        }
    }

    /// Passes the rows that wait in sorter A through the operators before
    /// `end`, and marks the `OTHERWISE` they reach. With `end` past the last
    /// operator, those kept go to sorter B keyed by their number. Otherwise
    /// they go there as rows of a sorter A that meet operator `end` next, with
    /// the counts of the operators after it.
    #[inline(never)]
    fn sweep(&mut self, cx: &mut Cx<'_>, s: Spill, end: usize) -> Result<Spill, Error> {
        let Spill {
            a,
            mut wa,
            mut b,
            mut wb,
        } = s;
        let last = end == self.ops.len();
        let mut counts = vec![0u64; end];
        let mut sa = finish_sort(a, &mut wa, cx)?;
        let mut prev: Option<Vec<u8>> = None;
        let mut buf = Vec::new();
        let mark = cx.mark();
        while let Some((key, val)) = sa.next_record()? {
            cx.st.tick()?;
            let (k, tail) = split_off(key, key.len().checked_sub(TAIL).ok_or_else(corrupt)?)?;
            if prev.as_deref() != Some(k) {
                keep_key(&mut prev, k, 1, mark, cx)?;
                counts.fill(0);
            }
            if tail[0] == COUNT {
                let n = val.try_into().map_err(|_| corrupt())?;
                match counts.get_mut(be32(tail, 1)?) {
                    Some(c) => *c = c.saturating_add(u64::from_le_bytes(n)),
                    None => b.push_in(key, val, &mut wb.budget(cx))?,
                }
                continue;
            }
            let mut at = be32(tail, 9)?;
            let mut kept = true;
            while kept && at < end {
                if let Some(op) = self.filter(at) {
                    (kept, counts[at]) = keeps(op, counts[at]);
                }
                self.any[at] |= kept;
                at += 1;
            }
            if !kept {
                continue;
            }
            if last {
                b.push_in(&tail[1..9], val, &mut wb.budget(cx))?;
            } else {
                self.any[end] = true;
                buf.clear();
                buf.extend_from_slice(&key[..key.len() - 4]);
                buf.extend_from_slice(&(at as u32).to_be_bytes());
                b.push_in(&buf, val, &mut wb.budget(cx))?;
            }
        }
        drop(prev);
        cx.forget(mark);
        self.peak = self.peak.max(wa.reserved() + wb.reserved());
        drop(sa);
        wa.release();
        Ok(Spill {
            a: b,
            wa: wb,
            b: cx.tx.engine().op_sorter(),
            wb: wa,
        })
    }

    /// Ends the sorted mode, then enters operand `next`.
    fn finish(&mut self, cx: &mut Cx<'_>, s: Spill, next: usize) -> Result<(), Error> {
        let s = self.sweep(cx, s, self.ops.len())?;
        let mut ws = s.wa;
        let sorted = finish_sort(s.a, &mut ws, cx)?;
        self.peak = self.peak.max(ws.reserved());
        self.phase = Phase::Emit(Box::new((sorted, ws)), next);
        Ok(())
    }

    /// Enters operand `i`: returns the rows that wait once no operator that
    /// counts is left, and skips an operand that is not to be read.
    fn enter(&mut self, cx: &mut Cx<'_>, i: usize) -> Result<(), Error> {
        if i >= self.free
            && let Some(s) = self.spill.take()
        {
            return self.finish(cx, *s, i);
        }
        if i >= self.ops.len() {
            self.end(cx);
            return Ok(());
        }
        let otherwise = i > 0 && self.ops[i].0 == Combination::Otherwise;
        if otherwise
            && !self.any[i]
            && let Some(s) = self.spill.take()
        {
            let mut s = self.sweep(cx, *s, i)?;
            s.wb.must_grow(cx, 0)?;
            self.spill = Some(Box::new(s));
        }
        self.phase = if self.counted(i) || (otherwise && self.any[i]) {
            Phase::Enter(i + 1)
        } else {
            Phase::Read(i)
        };
        Ok(())
    }
}

impl Operator for Combine {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        loop {
            match &mut self.phase {
                Phase::Start => {
                    self.start(cx)?;
                    self.phase = Phase::Count(self.ops.len() - 1);
                }
                Phase::Count(0) => self.phase = Phase::Enter(0),
                Phase::Count(i) => {
                    let i = *i;
                    if self.counted(i) {
                        while let Some(mut b) = cx.pull(&mut *self.operands[i].0)? {
                            self.rename(&mut b, i);
                            self.count(cx, &b, i)?;
                        }
                    }
                    self.phase = Phase::Count(i - 1);
                }
                Phase::Enter(i) => {
                    let i = *i;
                    cx.st.tick()?;
                    self.enter(cx, i)?;
                }
                Phase::Read(i) => {
                    let i = *i;
                    match cx.pull(&mut *self.operands[i].0) {
                        Ok(Some(mut b)) => {
                            self.rename(&mut b, i);
                            // Its own operator stops a row if it is a `UNION
                            // DISTINCT`.
                            let from = if self.ops[i].1 { i } else { i + 1 };
                            self.pass(cx, &mut b, from)?;
                            if !b.is_empty() {
                                return Ok(Some(b));
                            }
                        }
                        Ok(None) => self.phase = Phase::Enter(i + 1),
                        Err(e) => {
                            self.after.meet(cx, self.spill.is_some(), Err(e))?;
                            // The rows that wait, then the error.
                            self.phase = Phase::Enter(self.ops.len());
                        }
                    }
                }
                Phase::Emit(e, next) => {
                    let r = emit_sorted(&mut e.0, None, cx)?;
                    if r.is_some() {
                        return Ok(r);
                    }
                    self.phase = Phase::Enter(*next);
                }
                Phase::Done => {
                    self.after.due()?;
                    return Ok(None);
                }
            }
        }
    }

    fn reset(&mut self) {
        for (o, _) in &mut self.operands {
            o.reset();
        }
        if let Some((_, input)) = &mut self.input {
            input.reset();
        }
        self.phase = Phase::Start;
        self.any.fill(false);
        self.counts.clear();
        self.ws.release();
        self.spill = None;
        self.seq = 0;
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.extend(self.operands.iter_mut().map(|(o, _)| take(o)));
        if let Some((_, input)) = &mut self.input {
            out.push(take(input));
        }
    }

    fn held(&self) -> u64 {
        self.peak.max(self.ws.peak())
    }
}
