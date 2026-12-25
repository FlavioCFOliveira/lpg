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

/// Which operand of a [`Combine`] is read.
enum Phase {
    Start,
    Left,
    Right,
    /// The kept rows of the sorted mode, in the order of the left operand.
    Emit(Box<(Sorted, Workspace)>),
    Done,
}

/// The sorters of the sorted mode of an `EXCEPT` or `INTERSECT`.
struct Spill {
    a: Sorter,
    wa: Workspace,
    b: Sorter,
    wb: Workspace,
}

/// Tag of a count of sorter A; it sorts before the rows of the key.
const COUNT: u8 = 0;
/// Tag of a row of the left operand in sorter A.
const ROW: u8 = 1;

/// Whether `op` keeps a left row of which `count` equal ones are left to
/// match, and the count after it.
fn keeps(op: Combination, count: u64) -> (bool, u64) {
    match op {
        // A row kept once must not be kept again.
        Combination::Except(false) => (count == 0, 1),
        Combination::Except(true) => (count == 0, count.saturating_sub(1)),
        Combination::Intersect(false) => (count > 0, 0),
        Combination::Intersect(true) => (count > 0, count.saturating_sub(1)),
        Combination::Union | Combination::Otherwise => (true, count),
    }
}

/// [`crate::query::plan::Op::Combine`]. `UNION ALL` and `OTHERWISE` stream.
///
/// `EXCEPT` and `INTERSECT` count the rows of the right operand by the key
/// encoding of their columns, as `DISTINCT` compares them, then pass each
/// left row that [`keeps`] keeps. When the workspace refuses to grow they
/// change for good to a sorted mode, as [`super::ops`]' `Distinct`: every
/// count goes to sorter A keyed `K ‖ COUNT ‖ BE64(n)`, as does every later
/// right row, with count 1; a later left row (number `n`) goes there keyed `K
/// ‖ ROW ‖ BE64(n)`. At the end, the rows kept of each key go to sorter B
/// keyed `BE64(n)`, which returns them in input order.
struct Combine {
    op: Combination,
    columns: Vec<(Slot, Slot, Slot)>,
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    /// The operand's input, and the table it fills.
    input: Option<(usize, Box<dyn Operator>)>,
    phase: Phase,
    /// Whether the left operand has given a row.
    any: bool,
    counts: HashMap<Vec<u8>, u64>,
    ws: Workspace,
    spill: Option<Box<Spill>>,
    /// Records written to sorter A, and rows read.
    seq: u64,
    /// The error of the left operand, after the rows that wait in a sorter.
    after: Deferred,
    peak: u64,
}

pub(super) fn combine(
    op: Combination,
    columns: Vec<(Slot, Slot, Slot)>,
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    input: Option<(usize, Box<dyn Operator>)>,
) -> Box<dyn Operator> {
    Box::new(Combine {
        op,
        columns,
        left,
        right,
        input,
        phase: Phase::Start,
        any: false,
        counts: HashMap::new(),
        ws: Workspace::default(),
        spill: None,
        seq: 0,
        after: Deferred::default(),
        peak: 0,
    })
}

impl Combine {
    /// Copies the columns of an operand's rows into those of the result.
    fn rename(&self, b: &mut Batch, right: bool) {
        for i in 0..b.rows {
            let row = &mut b.data[i * b.width..(i + 1) * b.width];
            for (s, l, r) in &self.columns {
                row[*s] = row[if right { *r } else { *l }].clone();
            }
        }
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
        self.ws.release();
        let (mut a, mut wa) = half_sorter(cx);
        let (b, mut wb) = half_sorter(cx);
        wa.must_grow(cx, 0)?;
        wb.must_grow(cx, 0)?;
        for (mut k, n) in std::mem::take(&mut self.counts) {
            cx.st.tick()?;
            k.push(COUNT);
            k.extend_from_slice(&0u64.to_be_bytes());
            a.push_in(&k, &n.to_le_bytes(), &mut wa.budget(cx))?;
        }
        self.spill = Some(Box::new(Spill { a, wa, b, wb }));
        entered_sorted_mode();
        Ok(())
    }

    /// Reads the rows of `b`: counts them by key, or, for a batch of the left
    /// operand, leaves in it those to return now.
    #[inline(never)]
    fn read(&mut self, cx: &mut Cx<'_>, b: &mut Batch, right: bool) -> Result<(), Error> {
        let mut keep = Vec::with_capacity(b.len());
        let mut rec = Vec::new();
        let mark = cx.mark();
        for row in b.rows() {
            end_row(cx, mark, [&mut rec]);
            cx.st.tick()?;
            self.seq += 1;
            let vals: Vec<_> = self
                .columns
                .iter()
                .map(|(s, _, _)| row[*s].clone())
                .collect();
            let mut k = group_key(&vals, 9, cx)?;
            if self.spill.is_none() && forced(self.seq) {
                self.switch(cx)?;
            }
            if self.spill.is_none() {
                let count = self.counts.get_mut(&k);
                let had = count.as_deref().copied().unwrap_or(0);
                let (kept, now) = if right {
                    (false, had + 1)
                } else {
                    keeps(self.op, had)
                };
                let fits = match count {
                    Some(c) => {
                        *c = now;
                        true
                    }
                    None if now == 0 => true,
                    None if self.ws.try_grow(cx, k.capacity() as u64 + 56)? => {
                        self.counts.insert(std::mem::take(&mut k), now);
                        true
                    }
                    None => false,
                };
                if fits {
                    keep.push(kept);
                    continue;
                }
                self.peak = self.peak.max(self.ws.reserved());
                self.switch(cx)?;
            }
            if let Some(s) = &mut self.spill {
                k.push(if right { COUNT } else { ROW });
                k.extend_from_slice(&self.seq.to_be_bytes());
                if right {
                    rec.extend_from_slice(&1u64.to_le_bytes());
                } else {
                    cx.encode(row, &mut rec)?;
                }
                s.a.push_in(&k, &rec, &mut s.wa.budget(cx))?;
            }
            keep.push(false);
        }
        end_row(cx, mark, [&mut rec]);
        if let Some(s) = &self.spill {
            self.peak = self.peak.max(s.wa.reserved() + s.wb.reserved());
        }
        b.keep_rows(&keep);
        Ok(())
    }

    /// Ends the sorted mode: the rows kept of each key, in sorter B.
    #[inline(never)]
    fn finish(&mut self, cx: &mut Cx<'_>, s: Spill) -> Result<(), Error> {
        let Spill {
            a,
            mut wa,
            mut b,
            mut wb,
        } = s;
        let mut sa = finish_sort(a, &mut wa, cx)?;
        let mut prev: Option<Vec<u8>> = None;
        let mut count = 0u64;
        let mark = cx.mark();
        while let Some((key, val)) = sa.next_record()? {
            cx.st.tick()?;
            let (k, tail) = split_off(key, key.len().checked_sub(9).ok_or_else(corrupt)?)?;
            if prev.as_deref() != Some(k) {
                keep_key(&mut prev, k, 1, mark, cx)?;
                count = 0;
            }
            if tail[0] == COUNT {
                let n = val.try_into().map_err(|_| corrupt())?;
                count = count.saturating_add(u64::from_le_bytes(n));
                continue;
            }
            let (kept, now) = keeps(self.op, count);
            count = now;
            if kept {
                b.push_in(&tail[1..], val, &mut wb.budget(cx))?;
            }
        }
        drop(prev);
        cx.forget(mark);
        self.peak = self.peak.max(wa.reserved() + wb.reserved());
        drop(sa);
        wa.release();
        let sb = finish_sort(b, &mut wb, cx)?;
        self.peak = self.peak.max(wb.reserved());
        self.phase = Phase::Emit(Box::new((sb, wb)));
        Ok(())
    }

    /// Whether the right operand is counted before the left one is read.
    fn counting(&self) -> bool {
        matches!(self.op, Combination::Except(_) | Combination::Intersect(_))
    }
}

impl Operator for Combine {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        loop {
            match &mut self.phase {
                Phase::Start => {
                    self.start(cx)?;
                    self.phase = if self.counting() {
                        Phase::Right
                    } else {
                        Phase::Left
                    };
                }
                Phase::Right => match cx.pull(&mut *self.right)? {
                    Some(mut b) => {
                        self.rename(&mut b, true);
                        if !self.counting() {
                            return Ok(Some(b));
                        }
                        self.read(cx, &mut b, true)?;
                    }
                    None if self.counting() => self.phase = Phase::Left,
                    None => self.end(cx),
                },
                Phase::Left => {
                    let next = match cx.pull(&mut *self.left) {
                        Ok(b) => b,
                        Err(e) => {
                            self.after.meet(cx, self.spill.is_some(), Err(e))?;
                            None
                        }
                    };
                    match next {
                        Some(mut b) => {
                            self.rename(&mut b, false);
                            self.any = true;
                            if self.counting() {
                                self.read(cx, &mut b, false)?;
                            }
                            if !b.is_empty() {
                                return Ok(Some(b));
                            }
                        }
                        None if self.counting() => match self.spill.take() {
                            Some(s) => self.finish(cx, *s)?,
                            None => self.end(cx),
                        },
                        None if self.op == Combination::Otherwise && self.any => self.end(cx),
                        None => self.phase = Phase::Right,
                    }
                }
                Phase::Emit(e) => {
                    let r = emit_sorted(&mut e.0, None, cx)?;
                    if r.is_some() {
                        return Ok(r);
                    }
                    self.end(cx);
                }
                Phase::Done => {
                    self.after.due()?;
                    return Ok(None);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        if let Some((_, input)) = &mut self.input {
            input.reset();
        }
        self.phase = Phase::Start;
        self.any = false;
        self.counts.clear();
        self.ws.release();
        self.spill = None;
        self.seq = 0;
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.extend([take(&mut self.left), take(&mut self.right)]);
        if let Some((_, input)) = &mut self.input {
            out.push(take(input));
        }
    }

    fn held(&self) -> u64 {
        self.peak.max(self.ws.peak())
    }
}
