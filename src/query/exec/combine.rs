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
    corrupt, emit_sorted, end_row, entered_sorted_mode, finish_output, finish_sort, forced,
    group_key, half_sorter, keep_key, split_off,
};
use super::{Batch, Cx, Operator, Workspace, take};
use crate::error::Error;
use crate::query::bound::Combination;
use crate::query::expr::Slot;
use crate::storage::sort::{Sorted, Sorter};
use crate::storage::spill::{OP_KIND, RowSpool};
use crate::sync::{Arc, Mutex, PoisonError, Weak};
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
            // As in [`Combine::start`].
            self.child.reset();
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
        let t = cx
            .st
            .tables
            .get(self.table)
            .and_then(Weak::upgrade)
            .expect("the composite query above fills the table first");
        let mut t = t.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.started {
            self.started = true;
            t.rows.rewind();
        }
        t.next(cx)
    }

    fn reset(&mut self) {
        self.started = false;
    }

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

/// What a [`Combine`] does next.
enum Phase {
    Start,
    /// Counts the rows of operand `.0`, then goes to the one before.
    Count(usize),
    /// Passes the rows of operand `.0`.
    Read(usize),
    /// Returns the rows of the sorted mode, in the order they were read.
    Emit(Box<(Sorted, Workspace)>),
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
/// The bytes after the key in a record of sorter A: a tag and a number.
const TAIL: usize = 9;

/// Appends the tail `tag ‖ BE64(seq)` of a record of sorter A.
fn tail(k: &mut Vec<u8>, tag: u8, seq: u64) {
    k.push(tag);
    k.extend_from_slice(&seq.to_be_bytes());
}

/// The value of a count of sorter A: `n` rows for counter `at`.
fn count_value(at: usize, n: u64) -> [u8; 12] {
    let mut v = [0; 12];
    v[..4].copy_from_slice(&(at as u32).to_be_bytes());
    v[4..].copy_from_slice(&n.to_be_bytes());
    v
}

/// Whether `op` keeps a row when a counter has `count` for its key, and the
/// count after it: of equal rows of the right operands left to match, or for
/// `EXCEPT DISTINCT`, whether there is one or it kept such a row.
fn keeps(op: Combination, count: u64) -> (bool, u64) {
    match op {
        // A row kept once must not be kept again.
        Combination::Except(false) => (count == 0, 1),
        Combination::Except(true) => (count == 0, count.saturating_sub(1)),
        Combination::Intersect(false) => (count > 0, 0),
        Combination::Intersect(true) => (count > 0, count.saturating_sub(1)),
        Combination::Union(_) | Combination::Otherwise => (true, count),
    }
}

/// [`crate::query::plan::Op::Combine`]: a chain of operands with one operator,
/// which associates to the left, run without recursion, whatever its length.
///
/// `UNION` returns the rows of its operands in order, and `OTHERWISE` those of
/// the first operand that has one. `EXCEPT` and `INTERSECT` first count the
/// rows of the operands after the first by the key encoding of the columns, as
/// `DISTINCT` compares them, then return each row of the first operand that
/// [`keeps`] keeps. `EXCEPT` has one counter for all those operands, since a
/// row that any of them has goes against the first one; `INTERSECT` has one for
/// each.
///
/// One map, keyed `K ‖ BE32(counter)`, holds all the counts. When the workspace
/// refuses to grow, the operator goes over to a sorted mode, as [`super::ops`]'
/// `Distinct`: every count goes to sorter A, keyed `K ‖ COUNT ‖ BE64(n)` with a
/// number `n` that tells them apart, as does every later row to count, with
/// count 1; a row of the first operand (number `n`) goes there keyed
/// `K ‖ ROW ‖ BE64(n)`. At the end the rows of each key pass in order, and those
/// kept go to sorter B keyed `BE64(n)`, which returns them in input order.
struct Combine {
    op: Combination,
    /// Whether a row was returned, which ends an `OTHERWISE` with its operand.
    any: bool,
    operands: Vec<(Box<dyn Operator>, Vec<Slot>)>,
    columns: Vec<Slot>,
    /// The operands' input, and the table it fills.
    input: Option<(usize, Box<dyn Operator>)>,
    /// That table, which [`State::tables`](super::State::tables) refers to: a
    /// `reset` drops it, wherever the operator stopped.
    table: Option<Arc<Mutex<Table>>>,
    phase: Phase,
    counts: HashMap<Vec<u8>, u64>,
    ws: Workspace,
    spill: Option<Box<Spill>>,
    /// Rows read by an operator that counts.
    seq: u64,
    /// The error of an operand, after the rows that wait in a sorter.
    after: Deferred,
    peak: u64,
}

pub(super) fn combine(
    op: Combination,
    operands: Vec<(Box<dyn Operator>, Vec<Slot>)>,
    columns: Vec<Slot>,
    input: Option<(usize, Box<dyn Operator>)>,
) -> Box<dyn Operator> {
    Box::new(Combine {
        op,
        any: false,
        operands,
        columns,
        input,
        table: None,
        phase: Phase::Start,
        counts: HashMap::new(),
        ws: Workspace::default(),
        spill: None,
        seq: 0,
        after: Deferred::default(),
        peak: 0,
    })
}

impl Combine {
    /// The number of counters; 0 for an operator that does not count. Operand
    /// `i` after the first uses the `i`-th of them, or the last there is.
    fn counters(&self) -> usize {
        match self.op {
            Combination::Union(_) | Combination::Otherwise => 0,
            Combination::Except(_) => 1,
            Combination::Intersect(_) => self.operands.len() - 1,
        }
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
                cx.st.tables.resize_with(*t + 1, Weak::new);
            }
            let mut table = Table::new(cx);
            table.fill(cx, &mut **input)?;
            input.reset();
            self.peak = self.peak.max(table.ws.peak());
            let table = Arc::new(Mutex::new(table));
            cx.st.tables[*t] = Arc::downgrade(&table);
            self.table = Some(table);
        }
        Ok(())
    }

    /// Gives back what operand `i` holds after its last row: a `LIMIT` stops
    /// the operators below it before their end, and what they keep would leave
    /// no room for the next operands (rmp #656).
    fn leave(&mut self, i: usize) {
        self.operands[i].0.reset();
    }

    /// Ends the operator.
    fn end(&mut self) {
        self.phase = Phase::Done;
        self.counts = HashMap::new();
        self.ws.release();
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
        // A count came with a row, so these numbers are below that of the row
        // read now.
        for (seq, (mut k, n)) in (0..).zip(std::mem::take(&mut self.counts)) {
            cx.st.tick()?;
            let at = be32(&k[k.len().checked_sub(4).ok_or_else(corrupt)?..])?;
            k.truncate(k.len() - 4);
            tail(&mut k, COUNT, seq);
            a.push_in(&k, &count_value(at, n), &mut wa.budget(cx))?;
        }
        self.spill = Some(Box::new(Spill { a, wa, b, wb }));
        entered_sorted_mode();
        Ok(())
    }

    /// Sets counter `at` for the key `k`, which is written after the key's
    /// `len` bytes, to what `f` makes of it. Returns what `f` says, or `None`,
    /// with nothing changed, after a change to the sorted mode for want of
    /// memory.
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
            k.truncate(len);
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
        let at = i.min(self.counters()) - 1;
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
                    .update(cx, (&mut k, len), at, |n| (true, n + 1))?
                    .is_some()
            {
                continue;
            }
            if let Some(s) = &mut self.spill {
                tail(&mut k, COUNT, self.seq);
                s.a.push_in(&k, &count_value(at, 1), &mut s.wa.budget(cx))?;
            }
        }
        cx.forget(mark);
        self.note_peak();
        Ok(())
    }

    /// Leaves in `b`, a batch of the first operand, the rows to return now.
    #[inline(never)]
    fn pass(&mut self, cx: &mut Cx<'_>, b: &mut Batch) -> Result<(), Error> {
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
            let (op, mut kept, mut at) = (self.op, true, 0);
            // Only the one counter of an `EXCEPT` can grow the map, so a row
            // that goes over to the sorted mode has changed no count.
            while kept && at < self.counters() && self.spill.is_none() {
                kept = self
                    .update(cx, (&mut k, len), at, |n| keeps(op, n))?
                    .unwrap_or(true);
                at += 1;
            }
            if kept && let Some(s) = &mut self.spill {
                tail(&mut k, ROW, self.seq);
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

    /// After the last row of the operands: ends the operator, or passes the
    /// rows that wait in sorter A, of which those kept go to sorter B.
    #[inline(never)]
    fn finish(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        // No operand reads it any more.
        self.table = None;
        let Some(s) = self.spill.take() else {
            self.end();
            return Ok(());
        };
        let Spill {
            a,
            mut wa,
            mut b,
            mut wb,
        } = *s;
        let mut counts = vec![0u64; self.counters()];
        let mut sa = finish_sort(a, &mut wa, cx)?;
        let mut prev: Option<Vec<u8>> = None;
        let mark = cx.mark();
        while let Some((key, val)) = sa.next_record()? {
            cx.st.tick()?;
            let (k, tail) = split_off(key, key.len().checked_sub(TAIL).ok_or_else(corrupt)?)?;
            if prev.as_deref() != Some(k) {
                keep_key(&mut prev, k, 1, mark, cx)?;
                counts.fill(0);
            }
            if tail[0] == COUNT {
                let n = val.get(4..).and_then(|n| n.try_into().ok());
                let n = u64::from_be_bytes(n.ok_or_else(corrupt)?);
                let c = counts.get_mut(be32(val)?).ok_or_else(corrupt)?;
                *c = c.saturating_add(n);
                continue;
            }
            let kept = counts.iter_mut().all(|c| {
                let (kept, now) = keeps(self.op, *c);
                *c = now;
                kept
            });
            if kept {
                b.push_in(&tail[1..], val, &mut wb.budget(cx))?;
            }
        }
        drop(prev);
        cx.forget(mark);
        self.peak = self.peak.max(wa.reserved() + wb.reserved());
        drop(sa);
        wa.release();
        let sorted = finish_output(b, &mut wb, cx)?;
        self.peak = self.peak.max(wb.reserved());
        self.phase = Phase::Emit(Box::new((sorted, wb)));
        Ok(())
    }
}

/// Reads the big-endian `u32` at the front of `b`.
fn be32(b: &[u8]) -> Result<usize, Error> {
    let n = b.get(..4).and_then(|n| n.try_into().ok());
    Ok(u32::from_be_bytes(n.ok_or_else(corrupt)?) as usize)
}

impl Operator for Combine {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        loop {
            match &mut self.phase {
                Phase::Start => {
                    self.start(cx)?;
                    self.phase = match self.counters() {
                        0 => Phase::Read(0),
                        _ => Phase::Count(self.operands.len() - 1),
                    };
                }
                Phase::Count(0) => self.phase = Phase::Read(0),
                Phase::Count(i) => {
                    let i = *i;
                    while let Some(mut b) = cx.pull(&mut *self.operands[i].0)? {
                        self.rename(&mut b, i);
                        self.count(cx, &b, i)?;
                    }
                    self.leave(i);
                    self.phase = Phase::Count(i - 1);
                }
                Phase::Read(i) => {
                    let i = *i;
                    cx.st.tick()?;
                    match cx.pull(&mut *self.operands[i].0) {
                        Ok(Some(mut b)) => {
                            self.rename(&mut b, i);
                            if self.counters() > 0 {
                                self.pass(cx, &mut b)?;
                            }
                            if !b.is_empty() {
                                self.any = true;
                                return Ok(Some(b));
                            }
                        }
                        Ok(None) => {
                            self.leave(i);
                            let last = i + 1 == self.operands.len()
                                || match self.op {
                                    Combination::Union(_) => false,
                                    Combination::Otherwise => self.any,
                                    Combination::Except(_) | Combination::Intersect(_) => true,
                                };
                            if last {
                                self.finish(cx)?;
                            } else {
                                self.phase = Phase::Read(i + 1);
                            }
                        }
                        Err(e) => {
                            // The rows that wait, then the error.
                            self.after.meet(cx, self.spill.is_some(), Err(e))?;
                            self.finish(cx)?;
                        }
                    }
                }
                Phase::Emit(e) => {
                    let r = emit_sorted(&mut e.0, None, cx)?;
                    if r.is_none() || e.0.ended() {
                        self.end();
                    }
                    if r.is_some() {
                        return Ok(r);
                    }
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
        self.table = None;
        self.phase = Phase::Start;
        self.any = false;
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
