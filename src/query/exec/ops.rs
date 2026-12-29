// Portions ported from Grafeo; licensed under the Apache License, Version
// 2.0 (see `LICENSE-APACHE` at the repository root).
//
// NOTICE of the source project:
//   Grafeo
//   Copyright 2025-2026 S.T. Grond
//   This product includes software developed at
//   https://github.com/GrafeoDB/grafeo
//   Licensed under the Apache License, Version 2.0.

//! The read operators of the executor (rmp #45) and the construction of
//! an operator tree from a plan.
//!
//! The algorithms of expansion, aggregation, distinct and sort are ported
//! from Grafeo @ `3c23dbe` (<https://github.com/GrafeoDB/grafeo>,
//! Apache-2.0, see `LICENSE-APACHE`),
//! `crates/grafeo-core/src/execution/operators/{expand,aggregate,distinct,sort}.rs`:
//! an expansion keeps its input chunk, the row it is at and that row's
//! neighbours, and fills its output chunk across calls; aggregation and
//! sort drain their input, then emit; distinct keeps the keys it has
//! seen. Adapted: rows of lpg [`Value`]s, adjacency from lpg's trees, the
//! memory of the blocking ones reserved in chunks ([`Held`]), and a status
//! check every 1 024 iterations. DataFusion @ `54a4bbf`
//! `physical-plan/src/sorts/sort.rs` (reservation per batch) and Kuzu @
//! `89f0263` `src/processor/operator/` were studied.
//!
//! Sort, aggregation and distinct spill to disk instead of failing when
//! their workspace refuses to grow (rmp #89, #90; TS-20 Sort, Aggregation
//! spill, Distinct spill), with results identical to the in-memory path:
//! the sort is an external sort, aggregation and distinct switch to a
//! sorted mode built on the same sorter.

use crate::obs::names::indexes;

use super::adjacency::EdgeCheck;
use super::ahead::{Ahead, Reads};
use super::charge::{Charge, Charges, SCRATCH, shallow_bytes};
use super::deferred::Deferred;
use super::profile::{Profiled, Profiler};
use super::write;
use super::{
    BATCH, Batch, CHUNK, Cx, Held, MIN_WORKSPACE, Operator, Workspace, row_bytes, take, value_bytes,
};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::aggregate::{Accumulator, AggKind, same_percentile, varying_percentile};
use crate::query::bound::Dirs;
use crate::query::expr::{Env, Expr, Slot, admit, condition, eval};
use crate::query::groups::Groups;
use crate::query::plan::{Node, Op, Seek};
use crate::storage::error::Error as StorageError;
use crate::storage::graph::{Adj, OUT, element_of};
use crate::storage::sort::{Sorted, Sorter};
use crate::storage::spill::{OP_KIND, RowSpool};
use crate::sync::{Arc, Mutex, PoisonError};
use crate::types::record::{
    TooLarge, decode_value, encode_row, encode_value, value_built, value_size,
};
use crate::types::{Value, key, limits};

/// Rows produced and not yet returned; a call returns at most the rows of
/// a batch ([`super::charge`]).
///
/// PERF: the rows are kept one after the other in one vector, which
/// becomes the returned batch, instead of one vector per row moved into
/// the batch: an allocation per batch, not per row (rmp #221 FINDING:
/// `Expand::next_batch` made 291 MB of allocations per SNB IC10), as
/// DuckDB refills a chunk's vectors from their cache instead of
/// allocating them per chunk (R-DUCKDB @ `7d751a9`
/// `src/common/types/data_chunk.cpp:124-136` `DataChunk::Reset`; MIT,
/// studied, nothing copied).
#[derive(Debug, Default)]
pub(super) struct Queue {
    data: Vec<Value>,
    rows: usize,
    /// The values of the last batch returned whole: the capacity of the
    /// next one.
    hint: usize,
    /// The bytes of the values built for the queued rows, by the operator or
    /// by an input it reads once per row ([`Queue::inherit`]).
    values: u64,
    charges: Charges,
    /// The error that follows the queued rows.
    after: Deferred,
}

impl Queue {
    /// Whether the operator has failed: it queues no more rows.
    pub(super) fn waits(&self) -> bool {
        self.after.waits()
    }

    /// The outcome of a call that ended filling the queue with `r`: the next
    /// batch ([`Queue::take`]), or, once no row is queued, the error that
    /// waits ([`super::deferred`]).
    ///
    /// # Errors
    ///
    /// As [`Deferred::meet`] and [`Deferred::due`].
    pub(super) fn finish(
        &mut self,
        cx: &Cx<'_>,
        input: Option<&Batch>,
        r: Result<(), Error>,
    ) -> Result<Option<Batch>, Error> {
        self.after.meet(cx, self.rows > 0, r)?;
        let b = self.take(cx, input);
        if b.is_none() {
            self.after.due()?;
        }
        Ok(b)
    }

    /// Room for the next batch when a whole batch was returned.
    fn ready(&mut self) {
        if self.data.capacity() == 0 {
            self.data.reserve(self.hint);
        }
    }

    pub(super) fn push(&mut self, row: Vec<Value>) {
        self.ready();
        self.data.extend(row);
        self.rows += 1;
    }

    /// Queues a copy of `row`.
    pub(super) fn push_slice(&mut self, row: &[Value]) {
        self.ready();
        self.data.extend_from_slice(row);
        self.rows += 1;
    }

    /// Queues a copy of `row` changed by `f`.
    pub(super) fn push_with(&mut self, row: &[Value], f: impl FnOnce(&mut [Value])) {
        self.ready();
        let start = self.data.len();
        self.data.extend_from_slice(row);
        f(&mut self.data[start..]);
        self.rows += 1;
    }

    /// Whether the queue holds the rows of a batch.
    pub(super) fn full(&self, cx: &Cx<'_>) -> bool {
        self.rows >= cx.batch_rows() || (self.rows > 0 && self.values >= cx.batch_values())
    }

    /// Queues `row`, for which `bytes` of values are built, charging them.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn push_built(
        &mut self,
        cx: &mut Cx<'_>,
        bytes: u64,
        row: impl FnOnce() -> Result<Vec<Value>, Error>,
    ) -> Result<(), Error> {
        cx.build(bytes)?;
        self.push_charged(bytes, row()?);
        Ok(())
    }

    /// Queues `row`, for which `bytes` of values were built and charged.
    pub(super) fn push_charged(&mut self, bytes: u64, row: Vec<Value>) {
        self.values += bytes;
        self.push(row);
    }

    /// The bytes of the queued rows: their slots and the values built.
    pub(super) fn bytes(&self) -> u64 {
        (size_of::<Value>() * self.data.len()) as u64 + self.values
    }

    /// Queues the row of the row codec `rec`, charging its values.
    ///
    /// # Errors
    ///
    /// As [`Cx::decode_row`].
    pub(super) fn push_decoded(&mut self, cx: &mut Cx<'_>, rec: &[u8]) -> Result<(), Error> {
        let mark = cx.mark();
        let row = cx.decode_row(rec)?;
        self.values += cx.mark() - mark;
        self.push(row);
        Ok(())
    }

    /// Charges the queued rows, before the operator pulls its input again.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn settle(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        cx.settle(&mut self.charges, self.data.capacity())
    }

    /// Whether the queued rows share so many bytes of values with the input
    /// batches read so far that they are returned before the next one is
    /// pulled. A selective input leaves few rows in a batch that keeps the
    /// charge of all its values, so that the batches a queue of
    /// [`Cx::batch_rows`] rows comes from could together be charged for more
    /// than the statement's memory.
    ///
    /// The batch being read does not count: it may pass the bytes on its own,
    /// and its rows are queued together.
    pub(super) fn heavy(&self, cx: &Cx<'_>) -> bool {
        self.rows > 0 && self.charges.value_bytes() >= cx.batch_values()
    }

    /// The operator reads `input` next: the rows queued from now on share its
    /// values.
    pub(super) fn read(&mut self, input: &Batch) {
        if self.rows == 0 {
            // The inputs before it gave no row that is still queued.
            self.charges.clear_values();
        }
        self.charges.inherit(&input.charges);
    }

    /// The rows queued from now on share the values of `from`, which count
    /// as built for them.
    pub(super) fn inherit(&mut self, from: &Batch) {
        self.values += self.charges.inherit(&from.charges);
    }

    /// A batch of the queued rows, at most those of a batch; `None` if none
    /// is queued. `input`: the batch the operator is still reading, whose
    /// values the next rows share.
    pub(super) fn take(&mut self, cx: &Cx<'_>, input: Option<&Batch>) -> Option<Batch> {
        if self.rows == 0 {
            return None;
        }
        let width = cx.st.width;
        let n = self.rows.min(cx.batch_rows());
        let mut charges = Charges::default();
        let data = if n == self.rows {
            self.hint = self.data.len();
            std::mem::swap(&mut charges, &mut self.charges);
            if let Some(b) = input {
                self.charges.inherit(&b.charges);
            }
            self.values = 0;
            std::mem::take(&mut self.data)
        } else {
            // The rows left share the same charges, so the bytes still count.
            charges.inherit(&self.charges);
            self.data.drain(..n * width).collect()
        };
        self.rows -= n;
        let mut b = Batch::from_parts(width, n, data);
        b.charges = charges;
        Some(b)
    }

    pub(super) fn clear(&mut self) {
        *self = Queue {
            hint: self.hint,
            ..Queue::default()
        };
    }
}

/// Builds the operator tree of `n`; with a profiler, each operator is
/// wrapped in its decorator, numbered in pre-order. With `asserting`
/// (tests only), each operator is first wrapped in an `AssertingOperator`
/// ([`super::asserting`]). `columns`: the column of each slot
/// ([`crate::query::plan::Plan::columns`]).
pub(super) fn build(
    n: &Node,
    columns: &[Slot],
    prof: &mut Option<Profiler>,
    asserting: bool,
) -> Box<dyn Operator> {
    // The plan of the statement, or of a subquery: a body of its own.
    build_in(n, columns, prof, asserting, None)
}

/// [`build`], within the body whose definitions go to `scope`; `None` for the
/// root of a body.
fn build_in(
    n: &Node,
    columns: &[Slot],
    prof: &mut Option<Profiler>,
    asserting: bool,
    scope: Option<&Scope>,
) -> Box<dyn Operator> {
    let Some(scope) = scope else {
        let scope = Scope::default();
        let child = build_in(n, columns, prof, asserting, Some(&scope));
        return if defines(n) {
            Box::new(Body { child, scope })
        } else {
            child
        };
    };
    let id = prof.as_mut().map(Profiler::register);
    let mut kids: Vec<Box<dyn Operator>> = Vec::with_capacity(n.children.len());
    for (i, c) in n.children.iter().enumerate() {
        let scope = (!is_body(n, i)).then_some(scope);
        kids.push(build_in(c, columns, prof, asserting, scope));
    }
    let op = operator(n, columns, kids, scope);
    let op = if matches!(n.op, Op::Produce(_)) {
        op
    } else {
        checked(op, n, asserting)
    };
    match id {
        Some(i) => Box::new(Profiled::new(op, i)),
        None => op,
    }
}

/// The operator of `n` over its built inputs. A function of its own: the
/// recursion of [`build`] takes a frame per level of the plan, which this
/// one, with room for every operator, would make several times larger.
#[inline(never)]
fn operator(
    n: &Node,
    columns: &[Slot],
    mut kids: Vec<Box<dyn Operator>>,
    scope: &Scope,
) -> Box<dyn Operator> {
    let mut op = n.op.clone();
    op.map_slots(&mut |s| column(columns, s));
    let mut child = || kids.remove(0);
    match op {
        Op::Argument => Box::new(Argument { done: false }),
        Op::AllNodesScan { graph, slot } => Box::new(Scan::new(graph, slot, ScanKind::All)),
        Op::LabelScan {
            graph,
            slot,
            label,
            index,
        } => Box::new(
            Scan::new(
                graph,
                slot,
                ScanKind::Index {
                    index,
                    lo: label.to_be_bytes().to_vec(),
                    hi: label.checked_add(1).map(|l| l.to_be_bytes().to_vec()),
                },
            )
            .counting(indexes::LOOKUP_QUERIED),
        ),
        Op::IndexSeek {
            graph,
            slot,
            index,
            seek,
            props,
            ..
        } => {
            let metric = match seek {
                Seek::Point(_) => indexes::POINT_QUERIED,
                Seek::Range(..) => indexes::RANGE_QUERIED,
                Seek::Eq(_) if props.len() > 1 => indexes::COMPOSITE_QUERIED,
                Seek::Eq(_) => indexes::SINGLE_PROPERTY_QUERIED,
            };
            Box::new(Scan::new(graph, slot, ScanKind::Seek { index, seek }).counting(metric))
        }
        Op::Expand {
            graph,
            from,
            edge,
            to,
            dirs,
            ty,
            into,
            bound_edge,
        } => Box::new(Expand {
            child: child(),
            graph,
            from,
            edge,
            to,
            dirs,
            ty,
            into,
            bound_edge,
            input: None,
            row: 0,
            adj: Vec::new(),
            pos: 0,
            node: 0,
            target: None,
            resume: None,
            phase: OUT,
            left: Dirs::NONE,
            ahead: Ahead::default(),
            out: Queue::default(),
            done: false,
        }),
        Op::Repeat(spec) => {
            let input = child();
            let fwd = child();
            let bwd = child();
            Box::new(super::path::Repeat::new(input, fwd, bwd, *spec))
        }
        Op::Select {
            selector,
            ends,
            path,
        } => Box::new(super::path::Select::new(child(), selector, ends, path)),
        Op::Product(spec) => Box::new(super::product::Match::new(child(), *spec)),
        Op::Filter(e) => Box::new(Filter {
            child: child(),
            node: e.iter().find_map(property_of),
            ahead: Ahead::default(),
            preds: e,
            keep: Vec::new(),
            after: Deferred::default(),
        }),
        Op::Apply { optional, nulls } => {
            let left = child();
            let right = child();
            Box::new(Apply {
                left,
                right,
                optional,
                nulls,
                input: None,
                row: 0,
                active: None,
                kept: None,
                matched: false,
                out: Queue::default(),
                done: false,
            })
        }
        Op::Eager => super::combine::eager(child()),
        Op::Define(items) => Box::new(Define {
            child: child(),
            items,
            scope: scope.clone(),
            done: false,
        }),
        Op::Table(t) => super::combine::table(t),
        Op::Combine {
            op,
            operands,
            columns,
            table,
            names: _,
        } => {
            let mut inputs = std::mem::take(&mut kids);
            let input = table.and_then(|t| Some((t, inputs.pop()?)));
            let operands = inputs.into_iter().zip(operands).collect();
            super::combine::combine(op, operands, columns, input)
        }
        Op::Project(items) => Box::new(Project {
            child: child(),
            items,
            input: None,
            row: 0,
            after: Deferred::default(),
        }),
        Op::Aggregate {
            keys,
            aggs,
            post,
            having,
        } => Box::new(Aggregate {
            child: child(),
            keys,
            aggs,
            post,
            having,
            out: None,
            sorted: None,
            failed: None,
            after: Deferred::default(),
            ws: Workspace::default(),
            room: Workspace::default(),
            limit: None,
            peak: 0,
            done: false,
        }),
        Op::Distinct(slots) => Box::new(Distinct {
            child: child(),
            slots,
            seen: std::collections::HashSet::new(),
            ws: Workspace::default(),
            seq: 0,
            phase: DistinctPhase::Hash,
            after: Deferred::default(),
            peak: 0,
        }),
        Op::Sort(keys) => Box::new(Sort {
            child: child(),
            keys,
            ws: Workspace::default(),
            sorted: None,
            done: false,
        }),
        Op::Top {
            keys,
            offset,
            limit,
            exhaustive,
        } => Box::new(Top {
            child: child(),
            keys,
            offset,
            limit,
            exhaustive,
            defines: definitions(n, columns),
            scope: scope.clone(),
            ws: Workspace::default(),
            out: TopOut::Start,
        }),
        Op::Unwind {
            slot,
            source,
            position,
        } => Box::new(Unwind {
            child: child(),
            slot,
            source,
            position,
            input: None,
            row: 0,
            list: None,
            kept: None,
            pos: 0,
            table: None,
            done: false,
            after: Deferred::default(),
        }),
        Op::Limit {
            offset,
            limit,
            exhaustive,
        } => Box::new(Limit {
            child: child(),
            offset,
            limit,
            exhaustive,
            defines: definitions(n, columns),
            scope: scope.clone(),
            window: None,
            done: false,
        }),
        Op::Insert { graph, pattern } => write::insert(child(), graph, pattern),
        Op::Set { graph, items } => write::set(child(), graph, items),
        Op::Remove { graph, items } => write::remove(child(), graph, items),
        Op::Delete {
            graph,
            detach,
            items,
        } => write::delete(child(), graph, detach, items),
        Op::Catalog(ops) => {
            let input = (!n.children.is_empty()).then(&mut child);
            write::catalog(input, ops)
        }
        Op::ProcedureCall {
            routine,
            args,
            yields,
            graph,
        } => Box::new(Call {
            child: child(),
            routine,
            args,
            yields,
            graph,
            input: None,
            row: 0,
            current: None,
            tables: None,
            asked: Vec::new(),
            held: Held::default(),
            peak: 0,
            after: Deferred::default(),
        }),
        // The child is already wrapped.
        Op::Produce(_) => child(),
    }
}

/// The column of slot `s`.
pub(super) fn column(columns: &[Slot], s: Slot) -> Slot {
    columns.get(s).copied().unwrap_or(s)
}

/// `op`, the operator of `n`, in an `AssertingOperator` when `asserting`.
#[cfg(test)]
fn checked(op: Box<dyn Operator>, n: &Node, asserting: bool) -> Box<dyn Operator> {
    if asserting {
        Box::new(super::asserting::AssertingOperator::new(op, n))
    } else {
        op
    }
}

/// `op`: outside tests no operator is wrapped.
#[cfg(not(test))]
fn checked(op: Box<dyn Operator>, _: &Node, _: bool) -> Box<dyn Operator> {
    op
}

/// The argument row, once.
struct Argument {
    done: bool,
}

impl Operator for Argument {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        let mut b = Batch::new(cx.st.width);
        // PERF: the argument row copied once into the batch, not cloned
        // first (rmp #221).
        match cx.st.args.last() {
            Some(a) => b.push(a),
            None => b.push_owned(vec![Value::Null; cx.st.width]),
        }
        Ok(Some(b))
    }

    fn reset(&mut self) {
        self.done = false;
    }

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

/// A key range: from, and up to (exclusive) or the end.
type KeyRange = (Vec<u8>, Option<Vec<u8>>);

/// What a scan reads.
enum ScanKind {
    /// The node tree.
    All,
    /// A range of an index: a label lookup index.
    Index {
        index: u64,
        lo: Vec<u8>,
        hi: Option<Vec<u8>>,
    },
    /// An index seek, whose range comes from the argument row.
    Seek { index: u64, seek: Seek },
}

/// A scan or seek: the argument row extended by each node found, read in
/// chunks of a batch's rows, at most [`BATCH`] entries (FR-API-010).
struct Scan {
    graph: usize,
    slot: Slot,
    kind: ScanKind,
    /// The key to resume from; `None` before the first chunk.
    resume: Option<Vec<u8>>,
    /// The seek's range, computed at the first chunk.
    range: Option<KeyRange>,
    arg: Option<Vec<Value>>,
    /// The charge of `arg`.
    kept: Option<Charge>,
    done: bool,
    /// The `index.<kind>.queried` metric of an index read (TS-24), counted
    /// once per run of the scan.
    metric: Option<&'static str>,
    counted: bool,
    /// This transaction's record changes as index keys, derived at the
    /// first chunk of an index read (TS-18 Own writes).
    own: Option<crate::index::OwnKeys>,
    /// The search of a point seek, from its first chunk to its last.
    within: Option<crate::index::WithinScan>,
}

impl Scan {
    fn new(graph: usize, slot: Slot, kind: ScanKind) -> Scan {
        Scan {
            graph,
            slot,
            kind,
            resume: None,
            range: None,
            arg: None,
            kept: None,
            done: false,
            metric: None,
            counted: false,
            own: None,
            within: None,
        }
    }

    /// The scan, counting `metric` once per run.
    fn counting(mut self, metric: &'static str) -> Scan {
        self.metric = Some(metric);
        self
    }

    /// The key range of a range seek.
    fn seek_range(
        &self,
        seek: &Seek,
        cx: &mut Cx<'_>,
        arg: &[Value],
    ) -> Result<Option<KeyRange>, Error> {
        let succ = |p: &[u8]| crate::tx::conflict::Interval::prefix(p).hi;
        Ok(match seek {
            Seek::Eq(values) => {
                let mut vs = Vec::new();
                for e in values {
                    let v = eval(e, arg, cx)?;
                    if v.is_null() {
                        return Ok(None);
                    }
                    vs.push(v);
                }
                let lo = key::encode_all(&vs);
                let hi = succ(&lo);
                Some((lo, hi))
            }
            Seek::Range(lo, hi) => {
                let lo = lo.as_ref().map(|e| eval(e, arg, cx)).transpose()?;
                let hi = hi.as_ref().map(|e| eval(e, arg, cx)).transpose()?;
                if lo.as_ref().is_some_and(Value::is_null)
                    || hi.as_ref().is_some_and(Value::is_null)
                {
                    return Ok(None);
                }
                let enc = |v: &Value| {
                    let mut k = Vec::new();
                    key::encode(v, &mut k);
                    k
                };
                // The bounds' type group: a range never crosses it.
                let group = enc(lo.as_ref().or(hi.as_ref()).expect("a range has a bound"))[0];
                let l = lo.as_ref().map_or_else(|| vec![group], enc);
                let h = match &hi {
                    Some(v) => succ(&enc(v)),
                    None => group.checked_add(1).map(|g| vec![g]),
                };
                Some((l, h))
            }
            Seek::Point(_) => None,
        })
    }
}

impl Operator for Scan {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if self.done {
            return Ok(None);
        }
        if !self.counted {
            self.counted = true;
            if let Some(m) = self.metric {
                cx.tx.engine().core().sink.counter(m, 1);
            }
        }
        let arg = match &self.arg {
            Some(a) => a.clone(),
            None => {
                self.kept = cx.keep_row()?;
                let a = cx.st.argument();
                self.arg = Some(a.clone());
                a
            }
        };
        let g = cx.st.graph(self.graph)?;
        let chunk = cx.batch_rows();
        let mut ids: Vec<u64> = Vec::new();
        // A chunk can hold no id and still not end the scan: its entries
        // may all belong to elements this transaction deleted (rmp #214).
        // Read on until a chunk yields ids or the scan is done.
        loop {
            match &self.kind {
                ScanKind::All => {
                    let lo = self.resume.take().unwrap_or_default();
                    let r = cx.tx.scan_chunk(g.nodes, &lo, None, chunk, |k, _| {
                        if let Some(id) = element_of(k) {
                            ids.push(id);
                        }
                        true
                    })?;
                    self.done = r.is_none();
                    self.resume = r;
                }
                ScanKind::Index { index, lo, hi } => {
                    let from = self.resume.take().unwrap_or_else(|| lo.clone());
                    let (v, r) = cx.tx.index_scan_chunk(
                        &g,
                        *index,
                        &from,
                        hi.as_deref(),
                        chunk,
                        &mut self.own,
                    )?;
                    ids = v;
                    self.done = r.is_none();
                    self.resume = r;
                }
                ScanKind::Seek { index, seek } => {
                    if let Seek::Point(e) = seek {
                        let mut scan = match self.within.take() {
                            Some(s) => s,
                            None => match eval(e, &arg, cx)? {
                                Value::Point(p) => cx.tx.within_scan(&g, *index, &p, 0.0)?,
                                _ => {
                                    self.done = true;
                                    break;
                                }
                            },
                        };
                        let mut found = Vec::new();
                        self.done = !cx.tx.within_chunk(&g, &mut scan, chunk, &mut found)?;
                        ids.extend(found.into_iter().map(|(id, _)| id));
                        self.within = Some(scan);
                    } else {
                        let range = match &self.range {
                            Some(r) => Some(r.clone()),
                            None => self.seek_range(seek, cx, &arg)?,
                        };
                        match range {
                            None => self.done = true,
                            Some((lo, hi)) => {
                                let from = self.resume.take().unwrap_or_else(|| lo.clone());
                                let (v, r) = cx.tx.index_scan_chunk(
                                    &g,
                                    *index,
                                    &from,
                                    hi.as_deref(),
                                    chunk,
                                    &mut self.own,
                                )?;
                                ids = v;
                                self.done = r.is_none();
                                self.resume = r;
                                self.range = Some((lo, hi));
                            }
                        }
                    }
                }
            }
            if !ids.is_empty() || self.done {
                break;
            }
            // An empty chunk returns no row to tick for; check the
            // statement's status so a long run of them stays interruptible.
            cx.st.tick()?;
        }
        if ids.is_empty() {
            return Ok(None);
        }
        cx.st.scan_rows += ids.len() as u64;
        let mut b = Batch::new(cx.st.width);
        for id in ids {
            cx.st.tick()?;
            let mut row = arg.clone();
            row[self.slot] = Value::Node(id);
            b.push_owned(row);
        }
        // A chunk holds at most its limit of elements, own writes included
        // (rmp #212), so the batch is never over its limit.
        Ok(Some(b))
    }

    fn reset(&mut self) {
        self.resume = None;
        self.own = None;
        self.within = None;
        self.range = None;
        self.arg = None;
        self.kept = None;
        self.done = false;
        self.counted = false;
    }

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

/// `Expand(All)` and `Expand(Into)`.
struct Expand {
    child: Box<dyn Operator>,
    graph: usize,
    from: Slot,
    edge: Slot,
    to: Slot,
    dirs: Dirs,
    ty: Option<u64>,
    into: bool,
    bound_edge: bool,
    input: Option<Batch>,
    row: usize,
    /// One chunk of the current row's adjacency, at most [`BATCH`]
    /// entries (TS-20: a node's adjacency is pulled 1 024 entries at a
    /// time), and the key its next chunk resumes from.
    adj: Vec<Adj>,
    pos: usize,
    node: u64,
    /// `Expand(Into)`: the bound target of the current row, whose entries
    /// alone are read (rmp #144 typed, #154 untyped).
    target: Option<u64>,
    resume: Option<Vec<u8>>,
    /// The direction being read, and the ones of the current row still to
    /// read: outgoing entries first, then incoming, then undirected ones.
    phase: u8,
    left: Dirs,
    ahead: Ahead,
    out: Queue,
    done: bool,
}

impl Expand {
    /// Reads the next chunk of node `self.node`'s adjacency from `from`:
    /// only the entries towards `self.target` when it is set (TS-20
    /// `ExpandInto`, a point lookup of `(node, direction, type,
    /// neighbour)`; without a type, that lookup for each type the node
    /// has in the direction, by a skip scan).
    fn chunk(&mut self, cx: &mut Cx<'_>, from: Option<&[u8]>) -> Result<(), Error> {
        let g = cx.st.graph(self.graph)?;
        self.adj.clear();
        self.pos = 0;
        let dir = self.phase;
        let before = cx.tx.far_reads();
        self.resume = match (self.ty, self.target) {
            (Some(ty), Some(nbr)) => {
                cx.tx
                    .expand_into_chunk(&g, self.node, dir, ty, nbr, from, BATCH, &mut self.adj)?
            }
            (None, Some(nbr)) => cx.tx.expand_into_any_type_chunk(
                &g,
                self.node,
                dir,
                nbr,
                from,
                BATCH,
                &mut self.adj,
            )?,
            (_, None) => {
                cx.tx
                    .expand_chunk(&g, self.node, dir, self.ty, from, BATCH, &mut self.adj)?
            }
        };
        self.ahead.count(cx, before);
        Ok(())
    }
}

impl Expand {
    /// Finds the leaves in which the adjacency of the nodes of `b`, the next
    /// batch, starts. An `Expand(Into)` has [`super::adjacency`] instead.
    fn look_ahead(&mut self, cx: &mut Cx<'_>, b: &Batch) {
        let mut dirs = self.dirs;
        // A graph that cannot be read fails at the first row that needs it.
        if !self.into
            && let Some(dir) = dirs.take()
            && let Ok(g) = cx.st.graph(self.graph)
        {
            let reads = Reads::Edges(dir, self.ty);
            self.ahead.start(cx, &g, reads, b, self.from);
        }
    }

    /// Queues rows until the queue is full or the input ends.
    fn fill(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        while !self.out.full(cx) && !self.done {
            if self.pos >= self.adj.len()
                && let Some(from) = self.resume.take()
            {
                self.chunk(cx, Some(&from))?;
                continue;
            }
            if self.pos >= self.adj.len()
                && let Some(dir) = self.left.take()
            {
                self.phase = dir;
                self.chunk(cx, None)?;
                continue;
            }
            if self.pos < self.adj.len() {
                let a = self.adj[self.pos];
                self.pos += 1;
                cx.st.tick()?;
                if self.dirs.met(&a) {
                    // A self-loop, already met as an outgoing entry.
                    continue;
                }
                let input = self.input.as_ref().expect("an input row");
                let row = input.row(self.row - 1);
                if self.into && row[self.to] != Value::Node(a.nbr) {
                    continue;
                }
                if self.bound_edge && row[self.edge] != Value::Edge(a.edge) {
                    continue;
                }
                // Only the slots that this operator sets: a bound one may be
                // read here for the last time, and share its column.
                let edge = (!self.bound_edge).then_some(self.edge);
                let to = (!self.into).then_some(self.to);
                self.out.push_with(row, |r| {
                    if let Some(s) = edge {
                        r[s] = Value::Edge(a.edge);
                    }
                    if let Some(s) = to {
                        r[s] = Value::Node(a.nbr);
                    }
                });
                continue;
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
                        self.look_ahead(cx, &b);
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => {
                        self.done = true;
                        break;
                    }
                }
            }
            self.ahead.at_row(cx, self.row);
            let input = self.input.as_ref().expect("an input batch");
            let row = input.row(self.row);
            let from = row[self.from].clone();
            // An `Expand(Into)` reads only the entries towards its bound
            // target; a target that is not a node matches no entry.
            let target = match (&row[self.to], self.into) {
                (_, false) => Some(None),
                (Value::Node(t), true) => Some(Some(*t)),
                (_, true) => None,
            };
            self.row += 1;
            self.pos = 0;
            self.adj.clear();
            self.resume = None;
            if let (Value::Node(id), Some(target)) = (from, target) {
                self.node = id;
                self.target = target;
                // The edges of a pair of nodes that repeat are in memory
                // (`super::adjacency`).
                let known = match target {
                    Some(to) => {
                        let pair = EdgeCheck {
                            from: id,
                            to,
                            dirs: self.dirs,
                            ty: self.ty,
                        };
                        cx.known_edges(self.graph, pair, &mut self.adj)?
                    }
                    None => false,
                };
                self.left = if known { Dirs::NONE } else { self.dirs };
            }
        }
        Ok(())
    }
}

impl Operator for Expand {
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
        self.adj.clear();
        self.resume = None;
        self.target = None;
        self.pos = 0;
        self.phase = OUT;
        self.left = Dirs::NONE;
        self.ahead = Ahead::default();
        self.out.clear();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// The slot of the first element whose property `e` reads. The record of an
/// element read for its labels alone does not count.
fn property_of(e: &Expr) -> Option<Slot> {
    let mut slot = None;
    e.walk(&mut |e| {
        if let Expr::Prop(x, _) = e
            && let Expr::Slot(s) = **x
        {
            slot = slot.or(Some(s));
        }
    });
    slot
}

/// Keeps the rows whose predicates are all TRUE.
struct Filter {
    child: Box<dyn Operator>,
    preds: Vec<Expr>,
    /// The slot whose element's properties are read.
    node: Option<Slot>,
    ahead: Ahead,
    /// Whether each row of the current batch is kept, up to the first that
    /// failed.
    keep: Vec<bool>,
    after: Deferred,
}

impl Filter {
    /// Tests the rows of `b` into `keep`, up to the first that fails.
    fn test(&mut self, cx: &mut Cx<'_>, b: &Batch) -> Result<(), Error> {
        self.keep.clear();
        if let Some(s) = self.node
            && let [Some(g)] = cx.st.graphs[..]
        {
            self.ahead.start(cx, &g, Reads::Nodes, b, s);
        }
        let before = cx.tx.far_reads();
        let mark = cx.mark();
        for (i, row) in b.rows().enumerate() {
            self.ahead.at_row(cx, i);
            let mut keep = true;
            for p in &self.preds {
                cx.st.tick()?;
                let r = eval(p, row, cx).and_then(|v| condition(&v));
                cx.forget(mark);
                keep = r?;
                if !keep {
                    break;
                }
            }
            self.keep.push(keep);
        }
        self.ahead.count(cx, before);
        Ok(())
    }
}

impl Operator for Filter {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.after.due()?;
        loop {
            let Some(b) = cx.pull(&mut *self.child)? else {
                return Ok(None);
            };
            let mut b = b;
            let r = self.test(cx, &b);
            // PERF: the kept rows stay in the child's batch, moved up in
            // place, instead of copied into a new one (rmp #221), as
            // DuckDB's filter selects rows of its input chunk without a
            // copy (R-DUCKDB @ `7d751a9`
            // `src/execution/operator/filter/physical_filter.cpp:45-55`).
            b.keep_rows(&self.keep);
            self.after.meet(cx, !b.is_empty(), r)?;
            if !b.is_empty() {
                return Ok(Some(b));
            }
        }
    }

    fn reset(&mut self) {
        self.child.reset();
        self.ahead = Ahead::default();
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// `Apply` and `Optional`: the right side once per left row.
struct Apply {
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    optional: bool,
    nulls: Vec<Slot>,
    input: Option<Batch>,
    row: usize,
    /// The place of the argument row while the right side runs.
    active: Option<usize>,
    /// The charge of the argument row.
    kept: Option<Charge>,
    matched: bool,
    out: Queue,
    done: bool,
}

impl Apply {
    /// Queues rows until the queue is full or the input ends.
    fn fill(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        while !self.out.full(cx) && !self.done {
            if let Some(at) = self.active {
                self.out.settle(cx)?;
                let r = cx.pull(&mut *self.right);
                match r {
                    Ok(Some(b)) => {
                        self.matched = true;
                        self.out.inherit(&b);
                        for row in b.rows() {
                            self.out.push_slice(row);
                        }
                    }
                    Ok(None) => {
                        let left = cx.pop_row(at).expect("the argument of this Apply");
                        self.active = None;
                        self.kept = None;
                        // What it holds does not wait for the next left row
                        // (rmp #656).
                        self.right.reset();
                        if self.optional && !self.matched {
                            let mut row = left;
                            for s in &self.nulls {
                                row[*s] = Value::Null;
                            }
                            self.out.push(row);
                        }
                    }
                    Err(e) => {
                        cx.pop_row(at);
                        self.active = None;
                        self.kept = None;
                        return Err(e);
                    }
                }
                continue;
            }
            let need = self.input.as_ref().is_none_or(|b| self.row >= b.len());
            if need {
                if self.out.heavy(cx) {
                    break;
                }
                self.out.settle(cx)?;
                match cx.pull(&mut *self.left)? {
                    Some(b) => {
                        self.out.read(&b);
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => {
                        self.done = true;
                        break;
                    }
                }
            }
            let row = self
                .input
                .as_ref()
                .expect("a left batch")
                .row(self.row)
                .to_vec();
            self.row += 1;
            cx.st.tick()?;
            self.kept = cx.keep_row()?;
            self.active = Some(cx.push_row(row));
            self.matched = false;
        }
        Ok(())
    }
}

impl Operator for Apply {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let r = if self.out.waits() {
            Ok(())
        } else {
            self.fill(cx)
        };
        self.out.finish(cx, self.input.as_ref(), r)
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.input = None;
        self.row = 0;
        self.active = None;
        self.kept = None;
        self.out.clear();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.extend([take(&mut self.left), take(&mut self.right)]);
    }
}

/// `ProcedureCall` (rmp #50): for each input row, calls the routine once
/// with its arguments and returns the input row extended by each row the
/// routine returns. The values it returns are charged as built for the
/// batch, before the next row is asked for, so a batch of large ones ends
/// early and their charge lasts as long as a batch shares them (FR-LIM-006,
/// rmp #415).
struct Call {
    child: Box<dyn Operator>,
    routine: crate::proc::RoutineRef,
    args: Vec<Expr>,
    yields: Vec<(usize, Slot)>,
    graph: usize,
    input: Option<Batch>,
    row: usize,
    /// The input row of the running call, and the rows it still returns.
    current: Option<(Vec<Value>, crate::proc::Rows)>,
    /// The charge of its arguments when one is a binding table, which those
    /// rows may read.
    tables: Option<Charge>,
    /// The graphs given to the routine that the principal may read.
    asked: Vec<u64>,
    /// What the running call reserved ([`crate::proc::ReadContext::reserve`]),
    /// released with its rows ([`Call::end`]).
    held: Held,
    /// The most bytes that `held` and the slots and returned values of a
    /// batch took together.
    peak: u64,
    after: Deferred,
}

impl Call {
    /// Ends the running call: drops the rows it still returns, then releases
    /// what it reserved for them.
    fn end(&mut self) {
        self.current = None;
        self.tables = None;
        self.held.release();
    }

    /// Ends the transaction after a call of a read-write routine failed: what
    /// the call has written must not be stored, not even by an application
    /// that never asks for the row that failed.
    fn abort(routine: &crate::proc::RoutineRef, cx: &mut Cx<'_>) {
        if routine.get().mode() == crate::proc::Mode::ReadWrite {
            cx.tx.fail_active();
        }
    }

    /// Fills `out`. [`Operator::next_batch`] ends the call when this fails.
    fn fill(&mut self, cx: &mut Cx<'_>, out: &mut Batch) -> Result<(), Error> {
        let mark = cx.mark();
        if let Some(b) = &self.input {
            out.inherit(b);
        }
        let columns = self.routine.get().sig.columns.len();
        let slots = (cx.st.width * size_of::<Value>()) as u64;
        let mut bytes = 0;
        loop {
            if let Some((input, rows)) = &mut self.current {
                while !cx.full(out.len(), mark) {
                    cx.st.tick()?;
                    let Some(r) = rows.next() else {
                        self.end();
                        break;
                    };
                    let values = match r.and_then(|r| accepted(r, columns)) {
                        Ok(v) => v,
                        Err(e) => {
                            discard_rows(rows);
                            Call::abort(&self.routine, cx);
                            return Err(e);
                        }
                    };
                    let mut row = input.clone();
                    let mut built = 0;
                    for (c, s) in &self.yields {
                        // The batch's slots are charged apart (`Cx::settle`).
                        built += (value_bytes(&values[*c]) - size_of::<Value>()) as u64;
                        row[*s] = values[*c].clone();
                    }
                    cx.build(built)?;
                    bytes += built + slots;
                    self.peak = self.peak.max(self.held.used().saturating_add(bytes));
                    out.push_owned(row);
                }
                if cx.full(out.len(), mark) {
                    return Ok(());
                }
            }
            if self.input.as_ref().is_none_or(|b| self.row >= b.len()) {
                // As in `Queue::heavy` and `Queue::read`.
                if out.is_empty() {
                    out.charges.clear_values();
                } else if out.charges.value_bytes() >= cx.batch_values() {
                    return Ok(());
                }
                match cx.pull(&mut *self.child)? {
                    Some(b) => {
                        out.inherit(&b);
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => return Ok(()),
                }
            }
            let input = self
                .input
                .as_ref()
                .expect("an input batch")
                .row(self.row)
                .to_vec();
            self.row += 1;
            let before = cx.mark();
            let mut args = Vec::with_capacity(self.args.len());
            for (a, p) in self.args.iter().zip(&self.routine.get().sig.params) {
                let v = eval(a, &input, cx);
                match crate::proc::argument::accept(cx, p, v, &mut self.asked) {
                    Ok(v) => args.push(v),
                    Err(e) => {
                        cx.forget(before);
                        return Err(e);
                    }
                }
            }
            let graphs = cx.tx.dropped_graphs.len();
            let rows = self
                .routine
                .get()
                .invoke(cx, &mut self.held, self.graph, &args);
            // A statement of the routine may have dropped a graph that this
            // one has open, or created a late one.
            let late =
                !cx.st.late.is_empty() && self.routine.get().mode() == crate::proc::Mode::ReadWrite;
            if late || cx.tx.dropped_graphs.len() != graphs {
                cx.reopen_graphs()?;
            }
            if args.iter().any(|v| matches!(v, Value::Table(_))) {
                self.tables = cx.claim(before);
            } else {
                cx.forget(before);
            }
            let rows = match rows {
                Ok(r) => r,
                Err(e) => {
                    Call::abort(&self.routine, cx);
                    return Err(e);
                }
            };
            self.current = Some((input, rows));
        }
    }
}

impl Operator for Call {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.after.due()?;
        let mut out = Batch::new(cx.st.width);
        let r = self.fill(cx, &mut out);
        if r.is_err() {
            self.end();
        }
        self.after.meet(cx, !out.is_empty(), r)?;
        Ok((!out.is_empty()).then_some(out))
    }

    fn reset(&mut self) {
        self.child.reset();
        self.input = None;
        self.row = 0;
        self.end();
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.peak.max(self.held.peak())
    }
}

/// `row`, returned by a routine of `columns` result columns, if every value
/// keeps to the limits of a value ([`limits`]): an application's procedure
/// may return any.
///
/// # Errors
///
/// 22N11 past them, for a record with a repeated field, and for a graph or a
/// binding table, which no procedure returns; 50N00 for a row of another width.
fn accepted(row: Vec<Value>, columns: usize) -> Result<Vec<Value>, Error> {
    let refused = row
        .iter()
        .find_map(|v| limits::enter(v, limits::MAX_BYTES).err())
        .map(|r| super::refused("a value returned by a procedure", r))
        .or_else(|| {
            row.iter().any(super::table::holds_reference).then(|| {
                Error::new(
                    codes::C22N11,
                    "invalid argument: a value returned by a procedure is or holds a graph or a \
                     binding table",
                )
            })
        })
        .or_else(|| {
            (row.len() != columns).then(|| {
                Error::new(
                    codes::C50N00,
                    "internal error: a procedure returned a row of the wrong width",
                )
            })
        });
    match refused {
        None => Ok(row),
        Some(e) => {
            row.into_iter().for_each(limits::discard);
            Err(e)
        }
    }
}

/// How long [`discard_rows`] may take rows from a procedure.
const DISCARD_TIME: std::time::Duration = std::time::Duration::from_secs(1);

/// Drops the rows that a failed call still returns, each value without
/// recursion ([`limits::discard`]), as the refused row is: they may be as
/// deep.
///
/// Rows are taken only when the procedure bounds their number, as a vector
/// does, and for at most [`DISCARD_TIME`]: an iterator that makes its rows as
/// it goes holds none of them, and each may take it long.
fn discard_rows(rows: &mut crate::proc::Rows) {
    if rows.size_hint().1.is_none() {
        return;
    }
    let end = std::time::Instant::now() + DISCARD_TIME;
    for row in rows.by_ref() {
        if let Ok(row) = row {
            row.into_iter().for_each(limits::discard);
        }
        if std::time::Instant::now() >= end {
            return;
        }
    }
}

/// Computes slots per row. A batch of large values ends early, so the
/// input batch and the row it is at are kept across calls.
struct Project {
    child: Box<dyn Operator>,
    items: Vec<(Slot, Expr)>,
    input: Option<Batch>,
    row: usize,
    after: Deferred,
}

impl Project {
    /// Computes the rows of `b` from the current one into `out`, until it is
    /// full, `b` ends or a row fails.
    fn fill(&mut self, cx: &mut Cx<'_>, b: &Batch, out: &mut Batch) -> Result<(), Error> {
        let mark = cx.mark();
        while self.row < b.len() && !cx.full(out.len(), mark) {
            cx.st.tick()?;
            let row = b.row(self.row);
            self.row += 1;
            let before = cx.mark();
            let mut r = row.to_vec();
            for (s, e) in &self.items {
                match eval(e, row, cx) {
                    Ok(v) => r[*s] = v,
                    Err(e) => {
                        cx.forget(before);
                        return Err(e);
                    }
                }
            }
            out.push_owned(r);
        }
        Ok(())
    }
}

impl Operator for Project {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.after.due()?;
        let b = match self.input.take() {
            Some(b) => b,
            None => {
                self.row = 0;
                match cx.pull(&mut *self.child)? {
                    Some(b) => b,
                    None => return Ok(None),
                }
            }
        };
        let mut out = Batch::new(b.width());
        out.inherit(&b);
        let r = self.fill(cx, &b, &mut out);
        self.after.meet(cx, !out.is_empty(), r)?;
        if self.row < b.len() && !self.after.waits() {
            self.input = Some(b);
        }
        Ok(Some(out))
    }

    fn reset(&mut self) {
        self.child.reset();
        self.input = None;
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// Whether the tests force the sorted mode at input row `seq`.
#[cfg(test)]
pub(super) fn forced(seq: u64) -> bool {
    let f = spy::SPILL_AT_ROW.with(|c| c.get().is_some_and(|n| seq >= n));
    if f {
        spy::FORCED.with(|c| c.set(c.get() + 1));
    }
    f
}

#[cfg(not(test))]
pub(super) fn forced(_: u64) -> bool {
    false
}

/// Whether the tests refuse the table of an aggregation a new group at input
/// row `seq`.
#[cfg(test)]
fn full_at(seq: u64) -> bool {
    spy::FULL_AT_ROW.with(|c| c.get().is_some_and(|n| seq >= n))
}

#[cfg(not(test))]
fn full_at(_: u64) -> bool {
    false
}

/// Counts an entry into a sorted mode (tests).
pub(super) fn entered_sorted_mode() {
    #[cfg(test)]
    spy::SORTED_MODES.with(|c| c.set(c.get() + 1));
}

/// Empties the encoding buffer `b`, freeing it when a large value filled
/// it: its charge ends with the row ([`Cx::room`]).
pub(super) fn fresh(b: &mut Vec<u8>) {
    b.clear();
    b.shrink_to(SCRATCH as usize);
}

/// Ends a row: frees the large ones of its encoding buffers `bufs`, then ends
/// the charge of what was built since `mark`.
pub(super) fn end_row<const N: usize>(cx: &mut Cx<'_>, mark: u64, bufs: [&mut Vec<u8>; N]) {
    for b in bufs {
        fresh(b);
    }
    cx.forget(mark);
}

/// Makes `out` the sort key of `row`, input row `seq`: the order key of each
/// of `keys`, then `BE64(seq)` (TS-20 Sort). `values` is empty before and
/// after, and holds the values of the keys meanwhile.
fn sort_key(
    keys: &[(Expr, bool)],
    row: &[Value],
    seq: u64,
    values: &mut Vec<Value>,
    out: &mut Vec<u8>,
    cx: &mut Cx<'_>,
) -> Result<(), Error> {
    for (e, _) in keys {
        values.push(eval(e, row, cx)?);
    }
    cx.room(out, key::size(values) + 8)?;
    for (v, (_, desc)) in values.iter().zip(keys) {
        key::encode_order(v, *desc, out);
    }
    out.extend_from_slice(&seq.to_be_bytes());
    values.clear();
    Ok(())
}

/// The key encoding of `values` ([`key::encode_all`]), with room for `more`
/// bytes after it, charged first when it is large.
pub(super) fn group_key(values: &[Value], more: u64, cx: &mut Cx<'_>) -> Result<Vec<u8>, Error> {
    let bytes = key::size(values) + more;
    cx.exact(bytes)?;
    let mut out = Vec::with_capacity(bytes as usize);
    for v in values {
        key::encode(v, &mut out);
    }
    Ok(out)
}

/// The error of a row that the row codec cannot encode.
pub(super) fn too_large(_: TooLarge) -> Error {
    StorageError::InvalidArgument("a row too large or with a value out of range to spill").into()
}

/// The error of a spilled record that does not decode: the spill file is
/// damaged (an I/O error, as a block that fails its CRC-32C).
pub(super) fn corrupt() -> Error {
    StorageError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "a spilled record that does not decode",
    ))
    .into()
}

/// A new sorter of a statement's operator, with its workspace of half the
/// operator quota (TS-20 Memory: two sorters alive at once).
pub(super) fn half_sorter(cx: &Cx<'_>) -> (Sorter, Workspace) {
    (cx.tx.engine().op_sorter(), Workspace::part(2))
}

/// Ends the input of `s` and returns its records in key order.
pub(super) fn finish_sort(s: Sorter, ws: &mut Workspace, cx: &mut Cx<'_>) -> Result<Sorted, Error> {
    #[cfg(test)]
    spy::RUNS.with(|c| c.set(c.get() + s.runs() as u64));
    s.finish_in(&mut ws.budget(cx))
}

/// As [`finish_sort`], for a sort whose rows the operator returns, over any
/// number of calls: while memory is short its rows go to a file and it keeps
/// only the minimum workspace, since the operators that run meanwhile need
/// theirs (rmp #662).
pub(super) fn finish_output(
    s: Sorter,
    ws: &mut Workspace,
    cx: &mut Cx<'_>,
) -> Result<Sorted, Error> {
    if s.granted() <= MIN_WORKSPACE || !cx.memory_is_short() {
        return finish_sort(s, ws, cx);
    }
    #[cfg(test)]
    spy::RUNS.with(|c| c.set(c.get() + s.runs() as u64 + 1));
    let sorted = s.finish_within(MIN_WORKSPACE, &mut ws.budget(cx))?;
    ws.shrink_to(sorted.granted());
    Ok(sorted)
}

/// Decodes the rows of one batch of `sorted`, whose values are rows of the
/// row codec, into a batch; `None` when it has no record left, or none
/// before `end`, for records keyed by a row number.
pub(super) fn emit_sorted(
    sorted: &mut Sorted,
    end: Option<u64>,
    cx: &mut Cx<'_>,
) -> Result<Option<Batch>, Error> {
    let mark = cx.mark();
    let mut b = Batch::new(cx.st.width);
    while !cx.full(b.len(), mark) {
        let Some((k, v)) = sorted.next_record()? else {
            break;
        };
        if end.is_some_and(|n| k >= &n.to_be_bytes()[..]) {
            break;
        }
        let row = cx.decode_row(v)?;
        if row.len() != cx.st.width {
            return Err(corrupt());
        }
        b.push_owned(row);
        cx.st.tick()?;
    }
    Ok((!b.is_empty()).then_some(b))
}

/// Makes `last` a copy of `key`, a key read from a sorter that is compared
/// with the next one. It may hold a large value, so `copies` times its bytes
/// are charged first, in place of all that was built since `mark`: the copy
/// it replaces, freed before.
pub(super) fn keep_key(
    last: &mut Option<Vec<u8>>,
    key: &[u8],
    copies: u64,
    mark: u64,
    cx: &mut Cx<'_>,
) -> Result<(), Error> {
    *last = None;
    cx.forget(mark);
    cx.build(copies * key.len() as u64)?;
    *last = Some(key.to_vec());
    Ok(())
}

/// Splits `n` bytes off the front of `b`.
pub(super) fn split_off(b: &[u8], n: usize) -> Result<(&[u8], &[u8]), Error> {
    if b.len() < n {
        return Err(corrupt());
    }
    Ok(b.split_at(n))
}

/// Reads a little-endian `u32` length at the front of `b`.
fn read_len(b: &[u8]) -> Result<(usize, &[u8]), Error> {
    let (n, rest) = split_off(b, 4)?;
    let n = u32::from_le_bytes(n.try_into().map_err(|_| corrupt())?);
    Ok((n as usize, rest))
}

/// Appends a big-endian `u32`, the class field of a sort key.
fn put_be32(out: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    let n = u32::try_from(n).map_err(|_| corrupt())?;
    out.extend_from_slice(&n.to_be_bytes());
    Ok(())
}

/// Appends `row` in the row codec, preceded by its length as a
/// little-endian `u32`.
fn put_row(out: &mut Vec<u8>, row: &[Value]) -> Result<(), Error> {
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    encode_row(row, out).map_err(too_large)?;
    let n = u32::try_from(out.len() - at - 4).map_err(|_| too_large(TooLarge::Size))?;
    out[at..at + 4].copy_from_slice(&n.to_le_bytes());
    Ok(())
}

/// The length of a group key as a little-endian `u32`, the head of the
/// value of a record of sorter A.
fn key_len(gk: &[u8]) -> Result<[u8; 4], Error> {
    Ok(u32::try_from(gk.len())
        .map_err(|_| too_large(TooLarge::Size))?
        .to_le_bytes())
}

/// The aggregate of a key of sorter A, whose group key takes `klen` bytes.
fn rank_of(prefix: &[u8], klen: usize) -> Result<usize, Error> {
    let (_, rest) = split_off(prefix, klen)?;
    let (i, _) = split_off(rest, 4)?;
    Ok(u32::from_be_bytes(i.try_into().map_err(|_| corrupt())?) as usize)
}

/// Makes `k` the key in sorter B of the input `seq` of the aggregate of the
/// key `prefix` of sorter A.
fn rank_key(prefix: &[u8], klen: usize, seq: u64, k: &mut Vec<u8>) -> Result<(), Error> {
    let i = rank_of(prefix, klen)?;
    fresh(k);
    k.reserve_exact(klen + 12);
    k.extend_from_slice(&prefix[..klen]);
    put_be32(k, i + 1)?;
    k.extend_from_slice(&seq.to_be_bytes());
    Ok(())
}

/// Writes to sorter B, before the values of a percentile, the percentile and
/// the number of values, unless there are none: `len` is the length of its
/// part of `prev`, the last key read of it.
fn put_count(
    prev: &[u8],
    (len, p, n): &(usize, Vec<u8>, u64),
    k: &mut Vec<u8>,
    b: &mut Sorter,
    wb: &mut Workspace,
    cx: &mut Cx<'_>,
) -> Result<(), Error> {
    if *n == 0 {
        return Ok(());
    }
    rank_key(prev, len.checked_sub(4).ok_or_else(corrupt)?, 0, k)?;
    let v = [&n.to_le_bytes()[..], p].concat();
    b.push_in(k, &v, &mut wb.budget(cx))?;
    Ok(())
}

/// Charges a decoded element of `COLLECT_LIST`, of `bytes`, to the workspace
/// `wg` of its group's list, in place of its charge as built since `mark`:
/// the list keeps the value itself, so the two together would refuse a list
/// that fits.
fn grow_list(wg: &mut Workspace, bytes: u64, mark: u64, cx: &mut Cx<'_>) -> Result<(), Error> {
    let built = cx.mark().saturating_sub(mark);
    cx.uncharge(bytes.min(built));
    wg.must_grow(cx, bytes)
}

/// One group read back in the sorted mode of an aggregation: its key values,
/// its accumulators and the number that orders it among the groups.
struct Group {
    kv: Vec<Value>,
    accs: Vec<Accumulator>,
    first: u64,
}

/// The two sorters of a sorted mode, each with its workspace (TS-20
/// Aggregation spill, Distinct spill). For an aggregation, **A** receives
/// the inputs of the `DISTINCT` aggregates and **B** the continuation
/// states and the rows; for a distinct, **A** receives the markers and the
/// rows and **B**, empty until the end of the input, holds its minimum.
struct Pair {
    a: Sorter,
    wa: Workspace,
    b: Sorter,
    wb: Workspace,
}

/// Tag of a continuation-state record in sorter B.
const STATE: u8 = 0;
/// Tag of a row record in sorter B.
const ROW: u8 = 1;

/// `EagerAggregation`: groups by the keys (implicit grouping), then
/// computes the aggregates, the items over them and `HAVING`.
///
/// Groups and accumulators live in a hash table charged to a workspace
/// (TS-20 Memory; [`Groups`]). When the workspace refuses a new group, the
/// table takes no more of them, and its groups still take their rows; the
/// rows of the other groups go to a spool, as in the spill mode of
/// PostgreSQL's hash aggregation (rmp #674; R-PG @ `9d8a5ab`
/// `src/backend/executor/nodeAgg.c:1916-1945, 2211-2240`
/// `hash_agg_enter_spill_mode`, `lookup_hash_entries`; studied). At the end of
/// the input, or once an accumulator is refused what a row adds to it, the
/// operator switches for good to its sorted mode (rmp #90; TS-20 Aggregation
/// spill), which merges no partial states, so that every accumulator sees
/// exactly the inputs of the in-memory path, in the same order:
///
/// * each group becomes a continuation state in sorter B, keyed
///   `K ‖ 0 ‖ BE64(0)` (`K` the key encoding of its key values), and each
///   key of its `DISTINCT` sets a marker in sorter A, keyed
///   `K ‖ BE32(i) ‖ vk ‖ BE64(0)`;
/// * each row of the spool and each later row (number `n`) goes to B keyed `K ‖ 0 ‖ BE64(n)` with
///   the inputs of the other aggregates, and each non-null input of a
///   `DISTINCT` aggregate `i` to A keyed `K ‖ BE32(i) ‖ vk ‖ BE64(n)`;
/// * at the end of the input, the first record of each `(K, i, vk)` of A
///   that is not a marker goes to B keyed `K ‖ BE32(1 + i) ‖ BE64(n)`: the
///   first occurrence of each value not seen before the switch;
/// * the values of a percentile, those before the switch included, go to A
///   in the same way, `DISTINCT` or not, and from there to B keyed
///   `K ‖ BE32(1 + i) ‖ BE64(rank)`, ranks from 1; rank 0 holds the
///   percentile and their number, so that B gives a group's values in order
///   after how many they are, and none need be kept (rmp #563);
/// * B is then read group by group (state, rows in input order, then each
///   `DISTINCT` aggregate's new values in input order), and each output
///   row goes to sorter C keyed by the group's first row number, so groups
///   come out in order of first appearance, as from the hash table.
///
/// A and B, then B and C, are alive at once: each has half the quota.
struct Aggregate {
    child: Box<dyn Operator>,
    keys: Vec<(Slot, Expr)>,
    aggs: Vec<(Slot, AggKind, bool, Expr)>,
    post: Vec<(Slot, Expr)>,
    having: Option<Expr>,
    /// The output of the hash mode: the groups, the place of the next one, and
    /// the argument row.
    out: Option<(Groups, (usize, usize), Vec<Value>)>,
    /// The output of the sorted mode: sorter C and its workspace.
    sorted: Option<(Sorted, Workspace)>,
    /// The first group, by its first row number, whose output row failed in
    /// the sorted mode: its error follows the rows of the groups before it.
    failed: Option<(u64, Error)>,
    after: Deferred,
    /// The workspace of the hash table.
    ws: Workspace,
    /// The workspace of the spool, reserved once the table is large
    /// ([`Aggregate::reserve_room`]), and the bytes that the table then keeps
    /// to, so that both fit the quota.
    room: Workspace,
    limit: Option<u64>,
    /// The most bytes the operator's workspaces reserved at once.
    peak: u64,
    done: bool,
}

/// Where the rows of an aggregation go.
struct Grouping {
    /// The hash table; empty in the sorted mode.
    groups: Groups,
    /// The rows of the groups that a full table does not hold.
    spool: Option<RowSpool>,
    /// The sorters, in the sorted mode.
    sorted: Option<Pair>,
}

/// The bytes of a hash table from which on an aggregation reserves room for a
/// spool. A smaller one is soon written out whole.
const LARGE_TABLE: u64 = 512 << 10;

impl Aggregate {
    /// Records the bytes reserved now: the hash table's and `extra`.
    fn sample(&mut self, extra: u64) {
        self.peak = self
            .peak
            .max(self.ws.reserved() + self.room.reserved() + extra);
    }

    /// The output row of a group, `None` if `HAVING` rejects it. `built`:
    /// the group's values are charged as built already.
    fn output(
        &self,
        kv: Vec<Value>,
        accs: &[Accumulator],
        base: &[Value],
        built: bool,
        cx: &mut Cx<'_>,
    ) -> Result<Option<Vec<Value>>, Error> {
        let width = cx.st.width;
        let mut row = if base.len() == width {
            base.to_vec()
        } else {
            vec![Value::Null; width]
        };
        // The row takes its values over from the group, which is freed.
        for ((s, _), v) in self.keys.iter().zip(kv) {
            if !built {
                cx.build(shallow_bytes(&v))?;
            }
            row[*s] = v;
        }
        for ((s, _, _, _), a) in self.aggs.iter().zip(accs) {
            // A collected list is copied out of the group, then into the
            // shared slice the value keeps.
            let copied = a.collected_bytes();
            let scratch = 2 * copied + a.ranking_bytes();
            cx.build(scratch)?;
            let v = a.finish()?;
            cx.uncharge(scratch);
            // Any other value is shared with the group.
            if copied > 0 || !built {
                cx.build(shallow_bytes(&v))?;
            }
            row[*s] = if copied > 0 { admit(v, &*cx)? } else { v };
        }
        if let Some(h) = &self.having {
            let mark = cx.mark();
            let keep = condition(&eval(h, &row, cx)?)?;
            cx.forget(mark);
            if !keep {
                return Ok(None);
            }
        }
        // After `HAVING`, which reads none of them: a group it rejects cannot
        // fail in them (rmp #523).
        for (s, e) in &self.post {
            let v = eval(e, &row, cx)?;
            row[*s] = v;
        }
        Ok(Some(row))
    }

    /// The accumulators of a new group.
    fn fresh(&self) -> impl Iterator<Item = Accumulator> {
        self.aggs
            .iter()
            .map(|(_, kind, d, _)| Accumulator::new(*kind, *d))
    }

    /// Reads the whole input, `next` its first batch, and prepares the
    /// output.
    #[inline(never)]
    fn run(&mut self, cx: &mut Cx<'_>, mut next: Option<Batch>) -> Result<(), Error> {
        let kinds = self.aggs.iter().map(|(_, kind, d, _)| (*kind, *d));
        let mut to = Grouping {
            groups: Groups::new(self.keys.len(), kinds),
            spool: None,
            sorted: None,
        };
        let mut seq = 0u64;
        let mut kv = Vec::with_capacity(self.keys.len());
        let (mut k, mut buf) = (Vec::new(), Vec::new());
        let mark = cx.mark();
        while let Some(b) = next {
            for row in b.rows() {
                kv.clear();
                end_row(cx, mark, [&mut k]);
                cx.st.tick()?;
                seq += 1;
                for (_, e) in &self.keys {
                    kv.push(eval(e, row, cx)?);
                }
                cx.room(&mut k, key::size(&kv))?;
                for v in &kv {
                    key::encode(v, &mut k);
                }
                self.take_row(cx, &mut to, (&k, &kv), row, seq, &mut buf)?;
            }
            if let Some(s) = &to.sorted {
                self.sample(s.wa.reserved() + s.wb.reserved());
            }
            kv.clear();
            end_row(cx, mark, [&mut k]);
            drop(b);
            next = cx.pull(&mut *self.child)?;
        }
        // The input is at its end: nothing below keeps its memory (rmp #656).
        self.child.reset();
        let s = match (to.sorted, to.spool) {
            (Some(s), _) => s,
            (None, Some(rows)) => self.switch(cx, to.groups, Some(rows))?,
            (None, None) => {
                self.finish_hash(cx, to.groups);
                return Ok(());
            }
        };
        self.finish_sorted(cx, s)
    }

    /// Takes input row `seq`, of the group key `k` and its values `kv`.
    fn take_row(
        &mut self,
        cx: &mut Cx<'_>,
        to: &mut Grouping,
        (k, kv): (&[u8], &[Value]),
        row: &[Value],
        seq: u64,
        buf: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // The first aggregate whose input of this row goes to the sorted mode:
        // 0 unless the switch comes in the middle of the row.
        let mut from = 0;
        if to.sorted.is_none() && !forced(seq) {
            let at = match to.groups.find(k) {
                None if to.spool.is_none() => self.admit(cx, &mut to.groups, k, kv, seq)?,
                at => at,
            };
            if let Some(at) = at {
                match self.advance(cx, to.groups.accs(at), row)? {
                    None => return Ok(()),
                    Some(i) => from = i,
                }
            } else {
                if to.spool.is_none() && self.limit.is_some() {
                    #[cfg(test)]
                    spy::FULL_TABLES.with(|c| c.set(c.get() + 1));
                    to.spool = Some(RowSpool::new(cx.tx.engine().spill_dir(OP_KIND)));
                }
                if let Some(rows) = &mut to.spool {
                    return self.spool(cx, rows, kv, row, seq, buf);
                }
            }
        }
        let s = match &mut to.sorted {
            Some(s) => s,
            none => {
                let empty = Groups::new(0, std::iter::empty());
                let groups = std::mem::replace(&mut to.groups, empty);
                none.insert(self.switch(cx, groups, to.spool.take())?)
            }
        };
        let mut input = |i: usize, cx: &mut Cx<'_>| self.input(i, row, cx);
        self.route(cx, s, k, kv, &mut input, seq, from, buf)
    }

    /// The input of aggregate `i` in `row`.
    fn input(&self, i: usize, row: &[Value], cx: &mut Cx<'_>) -> Result<Value, Error> {
        let (_, kind, _, e) = &self.aggs[i];
        let v = eval(e, row, cx)?;
        if kind.skips(&v) {
            cx.st.warn(codes::C01G11);
        }
        Ok(v)
    }

    /// Asks the workspace of the table for `bytes` more.
    fn grant(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<bool, Error> {
        if self
            .limit
            .is_some_and(|l| self.ws.used().saturating_add(bytes) > l)
        {
            return Ok(false);
        }
        self.ws.try_grow(cx, bytes)
    }

    /// Reserves what the spool of a full table writes with, while there is
    /// memory: a spool reserved then could be refused, and the table is to stay.
    fn reserve_room(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let quota = Workspace::quota(cx);
        // At least a chunk and less than two of them.
        self.room = Workspace::part(quota / CHUNK);
        if self.room.try_grow(cx, CHUNK)? {
            self.room.give_back(CHUNK);
            // The table's reservation is up to a chunk above what it uses.
            self.limit = Some(quota.saturating_sub(3 * CHUNK));
        }
        Ok(())
    }

    /// Adds the group of input row `seq` to the table and returns its number;
    /// `None` when the workspace refuses.
    fn admit(
        &mut self,
        cx: &mut Cx<'_>,
        groups: &mut Groups,
        k: &[u8],
        kv: &[Value],
        seq: u64,
    ) -> Result<Option<usize>, Error> {
        let used = self.ws.used();
        if full_at(seq) {
            if self.limit.is_none() {
                self.room.must_grow(cx, 0)?;
                self.limit = Some(u64::MAX);
            }
            return Ok(None);
        }
        let g = groups.growth(k.len(), kv);
        if used < LARGE_TABLE && used.saturating_add(g.ask) >= LARGE_TABLE && self.limit.is_none() {
            self.reserve_room(cx)?;
        }
        if !self.grant(cx, g.ask)? {
            return Ok(None);
        }
        let at = groups.add(k, kv, self.fresh());
        self.ws.give_back(g.back);
        Ok(Some(at))
    }

    /// Adds the inputs of `row` to the accumulators `accs` of its group.
    ///
    /// The growth of an accumulator (a new DISTINCT value, a larger MIN or MAX
    /// value) is asked before its update. If it is refused, the number of its
    /// aggregate is returned: those before it keep this row's input in the
    /// state, and the row's other inputs go to the sorted mode.
    fn advance(
        &mut self,
        cx: &mut Cx<'_>,
        accs: &mut [Accumulator],
        row: &[Value],
    ) -> Result<Option<usize>, Error> {
        for (i, acc) in accs.iter_mut().enumerate() {
            let before = cx.mark();
            let v = self.input(i, row, cx)?;
            cx.walked(value_size(&v))?;
            let (_, kind, d, _) = &self.aggs[i];
            if kind.dedupes(*d) {
                // `growth` and `update` each encode its key.
                cx.growing(key::size(std::slice::from_ref(&v)))?;
            }
            let g = acc.growth(&v);
            if g.ask > 0 && !self.grant(cx, g.ask)? {
                return Ok(Some(i));
            }
            acc.update(&v)?;
            self.ws.give_back(g.back);
            // What the accumulator keeps is in the workspace.
            drop(v);
            cx.forget(before);
        }
        Ok(None)
    }

    /// Writes input row `seq`, whose group is not in the full table, to
    /// `rows`: its number, its key values and the inputs of the aggregates.
    fn spool(
        &mut self,
        cx: &mut Cx<'_>,
        rows: &mut RowSpool,
        kv: &[Value],
        row: &[Value],
        seq: u64,
        buf: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let mark = cx.mark();
        let mut inputs = Vec::with_capacity(self.aggs.len());
        for (i, (_, kind, _, _)) in self.aggs.iter().enumerate() {
            let v = self.input(i, row, cx)?;
            if kind.ranks() && !v.is_null() {
                // Its errors come with the row, as in the table.
                kind.ranked(&v)?;
            }
            inputs.push(v);
        }
        // A number, a length and two slot counts besides the values.
        let size = 32 + kv.iter().chain(&inputs).map(value_size).sum::<u64>();
        cx.room(buf, size)?;
        buf.extend_from_slice(&seq.to_le_bytes());
        put_row(buf, kv)?;
        encode_row(&inputs, buf).map_err(too_large)?;
        rows.push(buf, &mut self.room.budget(cx))?;
        #[cfg(test)]
        spy::SPOOLED.with(|c| c.set(c.get() + 1));
        drop(inputs);
        end_row(cx, mark, [buf]);
        Ok(())
    }

    /// Sends the rows of `rows` to the sorted mode `s`.
    fn replay(&mut self, cx: &mut Cx<'_>, s: &mut Pair, mut rows: RowSpool) -> Result<(), Error> {
        let (mut k, mut buf) = (Vec::new(), Vec::new());
        let mark = cx.mark();
        while let Some(rec) = rows.next(&mut self.room.budget(cx))? {
            cx.st.tick()?;
            let (seq, rest) = split_off(rec, 8)?;
            let seq = u64::from_le_bytes(seq.try_into().map_err(|_| corrupt())?);
            let (n, rest) = read_len(rest)?;
            let (kv, inputs) = split_off(rest, n)?;
            let kv = cx.decode_row(kv)?;
            let mut inputs = cx.decode_row(inputs)?;
            cx.room(&mut k, key::size(&kv))?;
            for v in &kv {
                key::encode(v, &mut k);
            }
            let mut input = |i: usize, _: &mut Cx<'_>| {
                let v = inputs.get_mut(i).ok_or_else(corrupt)?;
                Ok(std::mem::replace(v, Value::Null))
            };
            self.route(cx, s, &k, &kv, &mut input, seq, 0, &mut buf)?;
            drop((kv, inputs));
            end_row(cx, mark, [&mut k]);
        }
        Ok(())
    }

    /// Hands the groups of the hash table over to be emitted.
    fn finish_hash(&mut self, cx: &mut Cx<'_>, mut groups: Groups) {
        self.sample(0);
        self.room.release();
        if groups.len() == 0 && self.keys.is_empty() {
            groups.add(&[], &[], self.fresh());
        }
        self.out = Some((groups, (0, 0), cx.st.argument()));
    }

    /// The next batch of the groups of the hash table, which is freed with the
    /// last one.
    fn emit_hash(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let Some((groups, mut at, base)) = self.out.take() else {
            return Ok(None);
        };
        let mark = cx.mark();
        let mut b = Batch::new(cx.st.width);
        let mut last = groups.len() == 0;
        while !last && !cx.full(b.len(), mark) {
            let Some((g, next)) = groups.read(at) else {
                break;
            };
            at = next;
            last = g.number + 1 == groups.len();
            cx.st.tick()?;
            let before = cx.mark();
            match self.output(g.values, g.accs, &base, false, cx) {
                Ok(Some(row)) => b.push_owned(row),
                // Its values are gone: the batch is full of rows, never of
                // the bytes of groups it does not hold.
                Ok(None) => cx.forget(before),
                Err(e) => {
                    cx.forget(before);
                    drop(groups);
                    self.ws.release();
                    self.after.meet(cx, !b.is_empty(), Err(e))?;
                    return Ok(Some(b));
                }
            }
        }
        if last {
            // The operators above may run long before they ask again (rmp
            // #656).
            drop(groups);
            self.ws.release();
            return Ok((!b.is_empty()).then_some(b));
        }
        self.out = Some((groups, at, base));
        Ok(Some(b))
    }

    /// Switches to the sorted mode: writes every group as a continuation
    /// state to B and the keys of its `DISTINCT` sets as markers to A, and
    /// frees the hash table; the rows of its spool `rows` follow.
    ///
    /// The hash table's reservation is given back first and the minimum
    /// workspaces of A and B are reserved before either grows: the switch
    /// comes when the quota, the cap or the transaction's memory limit
    /// refused, so the sorters' minimum must not wait for memory the
    /// table holds, and A must not take B's minimum. The table's own
    /// memory, at most the quota, is freed when the dump ends.
    fn switch(
        &mut self,
        cx: &mut Cx<'_>,
        groups: Groups,
        rows: Option<RowSpool>,
    ) -> Result<Pair, Error> {
        self.sample(0);
        self.ws.release();
        let (a, mut wa) = half_sorter(cx);
        let (b, mut wb) = half_sorter(cx);
        wa.must_grow(cx, 0)?;
        wb.must_grow(cx, 0)?;
        let mut s = Pair { a, wa, b, wb };
        let mut k = Vec::new();
        let mut v = Vec::new();
        let mut at = (0, 0);
        while let Some((g, next)) = groups.read(at) {
            at = next;
            let gk = g.key;
            k.clear();
            k.extend_from_slice(gk);
            put_be32(&mut k, 0)?;
            k.extend_from_slice(&0u64.to_be_bytes());
            v.clear();
            v.push(STATE);
            put_row(&mut v, &g.values)?;
            // Its place among the groups, below the number of every row that
            // is not in the table.
            v.extend_from_slice(&(g.number as u64 + 1).to_le_bytes());
            for acc in g.accs {
                acc.encode_state(&mut v).map_err(too_large)?;
            }
            s.b.push_in(&k, &v, &mut s.wb.budget(cx))?;
            let klen = key_len(gk)?;
            for (i, acc) in g.accs.iter().enumerate() {
                if let Some((p, values)) = acc.unranked() {
                    // Not markers: the sorted mode ranks them with the later
                    // ones. Their places are before those of later rows.
                    // Without a value, a null one keeps the percentile.
                    let values = if values.is_empty() {
                        &[Value::Null]
                    } else {
                        values
                    };
                    for (n, x) in (1u64..).zip(values) {
                        cx.st.tick()?;
                        k.clear();
                        k.extend_from_slice(gk);
                        put_be32(&mut k, i)?;
                        key::encode(x, &mut k);
                        k.extend_from_slice(&n.to_be_bytes());
                        v.clear();
                        v.extend_from_slice(&klen);
                        encode_value(p, &mut v).map_err(too_large)?;
                        encode_value(x, &mut v).map_err(too_large)?;
                        s.a.push_in(&k, &v, &mut s.wa.budget(cx))?;
                    }
                    continue;
                }
                for vk in acc.distinct_keys() {
                    k.clear();
                    k.extend_from_slice(gk);
                    put_be32(&mut k, i)?;
                    k.extend_from_slice(vk);
                    k.extend_from_slice(&0u64.to_be_bytes());
                    s.a.push_in(&k, &klen, &mut s.wa.budget(cx))?;
                }
            }
        }
        drop(groups);
        drop((k, v));
        if let Some(rows) = rows {
            self.replay(cx, &mut s, rows)?;
        }
        self.sample(s.wa.reserved() + s.wb.reserved());
        self.room.release();
        entered_sorted_mode();
        Ok(s)
    }

    /// Writes input row `seq` of the sorted mode, from aggregate `from`
    /// on (the earlier ones took this row in the hash table), `input` the
    /// input of an aggregate in it: its key
    /// values and the inputs of the aggregates without a distinct set to
    /// B, each non-null input of a `DISTINCT` aggregate to A, and each pair
    /// of a percentile, also one of a null value, whose `p` must be that of
    /// the others.
    #[expect(
        clippy::too_many_arguments,
        reason = "the row, its group key and values, and the sorted mode"
    )]
    fn route(
        &self,
        cx: &mut Cx<'_>,
        s: &mut Pair,
        gk: &[u8],
        kv: &[Value],
        input: &mut dyn FnMut(usize, &mut Cx<'_>) -> Result<Value, Error>,
        seq: u64,
        from: usize,
        buf: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // Each record holds the group's key again, and the one of B the
        // group's values too: they may be large, so both are charged.
        let klen = key_len(gk)?;
        let key_bytes = gk.len() as u64;
        let mut inputs = Vec::new();
        for (i, (_, kind, d, _)) in self.aggs.iter().enumerate().skip(from) {
            let mark = cx.mark();
            let v = input(i, cx)?;
            if kind.apart(*d) {
                if v.is_null() {
                    continue;
                }
                let (p, v) = if kind.ranks() {
                    let (p, x) = kind.ranked(&v)?;
                    (Some(p), x.unwrap_or(&Value::Null))
                } else {
                    (None, &v)
                };
                cx.room(buf, key_bytes + key::size(std::slice::from_ref(v)) + 12)?;
                let size = klen.len() as u64 + p.map_or(0, value_size) + value_size(v);
                cx.build(size)?;
                buf.extend_from_slice(gk);
                put_be32(buf, i)?;
                key::encode(v, buf);
                buf.extend_from_slice(&seq.to_be_bytes());
                let mut val = Vec::with_capacity(size as usize);
                val.extend_from_slice(&klen);
                if let Some(p) = p {
                    encode_value(p, &mut val).map_err(too_large)?;
                }
                encode_value(v, &mut val).map_err(too_large)?;
                s.a.push_in(buf, &val, &mut s.wa.budget(cx))?;
                fresh(buf);
                cx.forget(mark);
            } else {
                inputs.push(v);
            }
        }
        // The tag, two lengths and two slot counts besides the values.
        let size = 32 + kv.iter().chain(&inputs).map(value_size).sum::<u64>();
        cx.build(size)?;
        cx.room(buf, key_bytes + 12)?;
        buf.extend_from_slice(gk);
        put_be32(buf, 0)?;
        buf.extend_from_slice(&seq.to_be_bytes());
        let mut val = Vec::with_capacity(size as usize);
        val.push(ROW);
        put_row(&mut val, kv)?;
        val.extend_from_slice(&u32::try_from(from).map_err(|_| corrupt())?.to_le_bytes());
        encode_row(&inputs, &mut val).map_err(too_large)?;
        s.b.push_in(buf, &val, &mut s.wb.budget(cx))?;
        fresh(buf);
        Ok(())
    }

    /// Applies the inputs of a row record (after its key values: the first
    /// aggregate it feeds, then the inputs) to the aggregates without a
    /// distinct set, in their order.
    /// `wg` is the workspace of the group's `COLLECT_LIST` elements (rmp
    /// #202): each element is charged to it before it is added. What the
    /// other aggregates keep of the row stays charged as built.
    fn apply_row(
        &self,
        accs: &mut [Accumulator],
        rest: &[u8],
        wg: &mut Workspace,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let (from, inputs) = read_len(rest)?;
        let mark = cx.mark();
        let inputs = cx.decode_row(inputs)?;
        // The change of the `MIN` and `MAX` values, which outlive the row.
        let mut kept = 0i64;
        let mut it = inputs.iter();
        for ((_, kind, d, _), acc) in self.aggs.iter().zip(accs.iter_mut()).skip(from) {
            if !kind.apart(*d) {
                let v = it.next().ok_or_else(corrupt)?;
                let g = acc.list_growth(v);
                if g > 0 {
                    grow_list(wg, g, mark, cx)?;
                }
                kept += acc.best_change(v);
                acc.update(v)?;
            }
        }
        if it.next().is_some() {
            return Err(corrupt());
        }
        if kept > 0 {
            cx.forget(mark);
            cx.build(kept.unsigned_abs())?;
        } else {
            cx.forget(mark.saturating_sub(kept.unsigned_abs()));
        }
        Ok(())
    }

    /// Ends the sorted mode: deduplicates A into B, reads B group by group
    /// and sorts the output rows by first appearance in C.
    fn finish_sorted(&mut self, cx: &mut Cx<'_>, s: Pair) -> Result<(), Error> {
        let Pair {
            a,
            mut wa,
            mut b,
            mut wb,
        } = s;
        let mut sa = finish_sort(a, &mut wa, cx)?;
        let mut prev: Option<Vec<u8>> = None;
        let mut k = Vec::new();
        // The percentile whose values are being read: the length of its part
        // of `prev`, its `p` and the values so far.
        let mut ranks: Option<(usize, Vec<u8>, u64)> = None;
        let mut null = Vec::new();
        key::encode(&Value::Null, &mut null);
        let mark = cx.mark();
        while let Some((key, val)) = sa.next_record()? {
            cx.st.tick()?;
            let (prefix, seq) = split_off(key, key.len().checked_sub(8).ok_or_else(corrupt)?)?;
            let same = prev.as_deref() == Some(prefix);
            let (klen, rest) = read_len(val)?;
            let i = rank_of(prefix, klen)?;
            let (_, kind, distinct, _) = self.aggs.get(i).ok_or_else(corrupt)?;
            let ranked = kind.ranks();
            if same && !ranked {
                continue;
            }
            if let (Some(r), Some(old)) = (&ranks, &prev)
                && old.get(..r.0) != prefix.get(..r.0)
            {
                put_count(old, r, &mut k, &mut b, &mut wb, cx)?;
                ranks = None;
            }
            if !same {
                // Twice: `k` holds the group's part of it again.
                keep_key(&mut prev, prefix, 2, mark, cx)?;
            }
            if ranked {
                let (_, n) = value_built(rest).ok_or_else(corrupt)?;
                let (p, v) = split_off(rest, n)?;
                let r = ranks.get_or_insert_with(|| (klen + 4, p.to_vec(), 0));
                // One number can be a value of several types.
                if r.1 != p {
                    let (a, _) = decode_value(&r.1).ok_or_else(corrupt)?;
                    let (b, _) = decode_value(p).ok_or_else(corrupt)?;
                    if !same_percentile(&a, &b) {
                        return Err(varying_percentile());
                    }
                }
                if same && *distinct || prefix.get(klen + 4..) == Some(&null[..]) {
                    continue;
                }
                r.2 += 1;
                rank_key(prefix, klen, r.2, &mut k)?;
                b.push_in(&k, v, &mut wb.budget(cx))?;
                continue;
            }
            if seq == [0u8; 8] {
                // A marker: the value was applied before the switch.
                continue;
            }
            let seq = u64::from_be_bytes(seq.try_into().map_err(|_| corrupt())?);
            rank_key(prefix, klen, seq, &mut k)?;
            b.push_in(&k, rest, &mut wb.budget(cx))?;
        }
        if let (Some(r), Some(old)) = (ranks, &prev) {
            put_count(old, &r, &mut k, &mut b, &mut wb, cx)?;
        }
        drop((prev, k));
        cx.forget(mark);
        self.sample(wa.reserved() + wb.reserved());
        drop(sa);
        wa.release();
        // C's minimum, while A's memory is free (as at the switch).
        let (mut c, mut wc) = half_sorter(cx);
        wc.must_grow(cx, 0)?;
        let mut sb = finish_sort(b, &mut wb, cx)?;
        let base = cx.st.argument();
        let mut cur: Option<(Vec<u8>, Group)> = None;
        let mut row_buf = Vec::new();
        // The `COLLECT_LIST` elements of the group being read: one group's
        // list cannot spill, so its memory is granted past the quota and
        // released when the group's row is written to C.
        let mut wg = Workspace::part(1);
        // The key, its values and the states of the group being read are
        // charged as built, until its row is written to C.
        while let Some((key, val)) = sb.next_record()? {
            cx.st.tick()?;
            let (gk, rest) = split_off(key, key.len().checked_sub(12).ok_or_else(corrupt)?)?;
            let (class, seq) = rest.split_at(4);
            let class = u32::from_be_bytes(class.try_into().map_err(|_| corrupt())?) as usize;
            let seq = u64::from_be_bytes(seq.try_into().map_err(|_| corrupt())?);
            if cur.as_ref().is_none_or(|(k, _)| k.as_slice() != gk) {
                if let Some((_, g)) = cur.take() {
                    self.emit_group(g, &base, &mut c, &mut wc, &mut row_buf, cx)?;
                    self.sample(wb.reserved() + wc.reserved() + wg.reserved());
                    wg.release();
                    cx.forget(mark);
                }
                // The first record of a group is its state or its first row.
                let (&tag, v) = val.split_first().ok_or_else(corrupt)?;
                if class != 0 {
                    return Err(corrupt());
                }
                let (n, v) = read_len(v)?;
                let (kvb, mut v) = split_off(v, n)?;
                cx.build(gk.len() as u64)?;
                let gk = gk.to_vec();
                let kv = cx.decode_row(kvb)?;
                let g = match tag {
                    STATE => {
                        let (first, rest) = split_off(v, 8)?;
                        let first = u64::from_le_bytes(first.try_into().map_err(|_| corrupt())?);
                        v = rest;
                        let mut accs = Vec::with_capacity(self.aggs.len());
                        for _ in &self.aggs {
                            let (acc, n) = cx.decode(Accumulator::state_built(v), || {
                                Accumulator::decode_state(v)
                            })?;
                            accs.push(acc);
                            v = &v[n..];
                        }
                        if !v.is_empty() {
                            return Err(corrupt());
                        }
                        Group { kv, accs, first }
                    }
                    ROW => {
                        let mut accs: Vec<Accumulator> = self.fresh().collect();
                        self.apply_row(&mut accs, v, &mut wg, cx)?;
                        Group {
                            kv,
                            accs,
                            first: seq,
                        }
                    }
                    _ => return Err(corrupt()),
                };
                cur = Some((gk, g));
                continue;
            }
            let (_, g) = cur.as_mut().expect("a group");
            if class == 0 {
                let (&tag, v) = val.split_first().ok_or_else(corrupt)?;
                if tag != ROW {
                    return Err(corrupt());
                }
                let (n, v) = read_len(v)?;
                let (_, inputs) = split_off(v, n)?;
                self.apply_row(&mut g.accs, inputs, &mut wg, cx)?;
            } else {
                let acc = g.accs.get_mut(class - 1).ok_or_else(corrupt)?;
                if self.aggs.get(class - 1).is_some_and(|a| a.1.ranks()) {
                    // The count and the percentile, then the values by rank.
                    match seq.checked_sub(1) {
                        None => {
                            let (n, p) = split_off(val, 8)?;
                            let n = u64::from_le_bytes(n.try_into().map_err(|_| corrupt())?);
                            let (p, _) = decode_value(p).ok_or_else(corrupt)?;
                            acc.rank(&p, n);
                        }
                        Some(i) if acc.wants(i) => {
                            let (v, _) = decode_value(val).ok_or_else(corrupt)?;
                            acc.feed(i, &v);
                        }
                        Some(_) => {}
                    }
                    continue;
                }
                let before = cx.mark();
                let built = value_built(val).map(|(s, _)| s);
                let (v, n) = cx.decode(built, || decode_value(val))?;
                if n != val.len() {
                    return Err(corrupt());
                }
                let g = acc.list_growth(&v);
                if g > 0 {
                    grow_list(&mut wg, g, before, cx)?;
                }
                acc.update_deduped(&v)?;
                // A collected element is charged to `wg`; no other aggregate
                // over distinct values keeps one.
                cx.forget(before);
            }
        }
        if let Some((_, g)) = cur.take() {
            self.emit_group(g, &base, &mut c, &mut wc, &mut row_buf, cx)?;
            self.sample(wb.reserved() + wc.reserved() + wg.reserved());
            wg.release();
        }
        cx.forget(mark);
        self.sample(wb.reserved() + wc.reserved());
        drop(sb);
        wb.release();
        let sc = finish_output(c, &mut wc, cx)?;
        self.sample(wc.reserved());
        self.sorted = Some((sc, wc));
        Ok(())
    }

    /// Writes the output row of group `g`, unless `HAVING` rejects it, to
    /// sorter C keyed by its first row number. The groups come in key order: the
    /// error of a row is kept, since a group read later may come before it.
    fn emit_group(
        &mut self,
        g: Group,
        base: &[Value],
        c: &mut Sorter,
        wc: &mut Workspace,
        buf: &mut Vec<u8>,
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let first = g.first;
        if self.failed.as_ref().is_some_and(|(n, _)| *n < first) {
            return Ok(());
        }
        let mark = cx.mark();
        // The caller's charge of the group's values lasts until its row is
        // written.
        match self.output(g.kv, &g.accs, base, true, cx) {
            Ok(Some(row)) => {
                cx.encode(&row, buf)?;
                c.push_in(&first.to_be_bytes(), buf, &mut wc.budget(cx))?;
            }
            Ok(None) => {}
            Err(e) if cx.is_of_row(&e) => self.failed = Some((first, e)),
            Err(e) => return Err(e),
        }
        end_row(cx, mark, [buf]);
        Ok(())
    }
}

impl Operator for Aggregate {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.after.due()?;
        if !self.done {
            self.done = true;
            let next = cx.pull(&mut *self.child)?;
            self.run(cx, next)?;
        }
        if let Some((c, _)) = &mut self.sorted {
            let b = emit_sorted(c, self.failed.as_ref().map(|(n, _)| *n), cx)?;
            if b.is_none() {
                self.sorted = None;
                let r = self.failed.take().map_or(Ok(()), |(_, e)| Err(e));
                self.after.meet(cx, false, r)?;
            } else if c.ended() && self.failed.is_none() {
                self.sorted = None;
            }
            return Ok(b);
        }
        self.emit_hash(cx)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.out = None;
        self.sorted = None;
        self.failed = None;
        self.after = Deferred::default();
        self.ws.release();
        self.room.release();
        self.limit = None;
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.peak.max(self.ws.peak())
    }
}

/// The phase of a [`Distinct`].
enum DistinctPhase {
    /// First occurrences are emitted as they come; the keys seen are in a
    /// hash set.
    Hash,
    /// The sorted mode: rows go to sorter A; sorter B, empty, holds its
    /// minimum workspace.
    Spill(Box<Pair>),
    /// The later first occurrences, in input order, from sorter B (its
    /// workspace is held until the phase ends).
    Emit(Box<(Sorted, Workspace)>),
    /// Exhausted.
    Done,
}

/// Removes duplicate rows over its slots.
///
/// The keys seen live in a hash set charged to a workspace (TS-20
/// Memory). When the workspace refuses to grow, the operator switches for
/// good to its sorted mode (rmp #90; TS-20 Distinct spill): every key seen
/// becomes a marker `K ‖ BE64(0)` in sorter A and every later row (number
/// `n`) a record `K ‖ BE64(n)`; at the end of the input, the first record
/// of each `K` that is not a marker, a first occurrence, goes to sorter B
/// keyed `BE64(n)`, which returns them in input order after the rows
/// already emitted. PostgreSQL's `Unique` likewise keeps the first row of
/// each run of equal rows in sorted input (R-PG @ `71e406c`
/// `src/backend/executor/nodeUnique.c:1-12`).
struct Distinct {
    child: Box<dyn Operator>,
    slots: Vec<Slot>,
    seen: std::collections::HashSet<Vec<u8>>,
    ws: Workspace,
    /// Input rows read.
    seq: u64,
    phase: DistinctPhase,
    /// In the sorted mode, the error of the input: it follows the rows that
    /// wait in the sorter.
    after: Deferred,
    /// The most bytes the operator's workspaces reserved at once.
    peak: u64,
}

impl Distinct {
    /// Switches to the sorted mode: writes every key seen as a marker to
    /// sorter A and frees the hash set. As for an aggregation, the set's
    /// reservation is given back first and the minimum workspaces of A and
    /// B are reserved before A grows.
    fn switch(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        self.peak = self.peak.max(self.ws.reserved());
        self.ws.release();
        let (mut a, mut wa) = half_sorter(cx);
        let (b, mut wb) = half_sorter(cx);
        wa.must_grow(cx, 0)?;
        wb.must_grow(cx, 0)?;
        let mut k = Vec::new();
        for key in self.seen.drain() {
            k.clear();
            k.extend_from_slice(&key);
            k.extend_from_slice(&0u64.to_be_bytes());
            a.push_in(&k, &[], &mut wa.budget(cx))?;
        }
        self.seen = std::collections::HashSet::new();
        self.peak = self.peak.max(wa.reserved() + wb.reserved());
        self.phase = DistinctPhase::Spill(Box::new(Pair { a, wa, b, wb }));
        entered_sorted_mode();
        Ok(())
    }

    /// Ends the sorted mode: keeps the first record of each key of A that
    /// is not a marker and sorts them by row number in B.
    fn finish(
        &mut self,
        (a, mut wa): (Sorter, Workspace),
        (mut b, mut wb): (Sorter, Workspace),
        cx: &mut Cx<'_>,
    ) -> Result<(), Error> {
        let mut sa = finish_sort(a, &mut wa, cx)?;
        let mut prev: Option<Vec<u8>> = None;
        let mark = cx.mark();
        while let Some((key, val)) = sa.next_record()? {
            cx.st.tick()?;
            let (k, seq) = split_off(key, key.len().checked_sub(8).ok_or_else(corrupt)?)?;
            if prev.as_deref() == Some(k) {
                continue;
            }
            keep_key(&mut prev, k, 1, mark, cx)?;
            if seq == [0u8; 8] {
                // A marker: the row was emitted before the switch.
                continue;
            }
            b.push_in(seq, val, &mut wb.budget(cx))?;
        }
        drop(prev);
        cx.forget(mark);
        self.peak = self.peak.max(wa.reserved() + wb.reserved());
        drop(sa);
        wa.release();
        let sb = finish_output(b, &mut wb, cx)?;
        self.peak = self.peak.max(wb.reserved());
        self.phase = DistinctPhase::Emit(Box::new((sb, wb)));
        Ok(())
    }
}

impl Distinct {
    /// The rows of `b` with a key not seen, or, in the sorted mode, none:
    /// they go to the sorter.
    #[inline(never)]
    fn first_of(&mut self, cx: &mut Cx<'_>, b: &Batch) -> Result<Batch, Error> {
        let mut out = Batch::new(b.width());
        out.inherit(b);
        let mut rec = Vec::new();
        let mark = cx.mark();
        for row in b.rows() {
            end_row(cx, mark, [&mut rec]);
            cx.st.tick()?;
            self.seq += 1;
            let vals: Vec<Value> = self.slots.iter().map(|s| row[*s].clone()).collect();
            let mut k = group_key(&vals, 8, cx)?;
            if matches!(self.phase, DistinctPhase::Hash) {
                if forced(self.seq) {
                    self.switch(cx)?;
                } else if self.seen.contains(&k) {
                    continue;
                } else if self.ws.try_grow(cx, k.len() as u64 + 48)? {
                    self.seen.insert(k);
                    out.push(row);
                    continue;
                } else {
                    self.switch(cx)?;
                }
            }
            if let DistinctPhase::Spill(p) = &mut self.phase {
                k.extend_from_slice(&self.seq.to_be_bytes());
                cx.encode(row, &mut rec)?;
                p.a.push_in(&k, &rec, &mut p.wa.budget(cx))?;
            }
        }
        end_row(cx, mark, [&mut rec]);
        if let DistinctPhase::Spill(p) = &self.phase {
            self.peak = self.peak.max(p.wa.reserved() + p.wb.reserved());
        }
        Ok(out)
    }
}

impl Operator for Distinct {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        loop {
            match &mut self.phase {
                DistinctPhase::Emit(e) => {
                    let r = emit_sorted(&mut e.0, None, cx)?;
                    if r.is_none() || e.0.ended() {
                        self.phase = DistinctPhase::Done;
                    }
                    if r.is_some() {
                        return Ok(r);
                    }
                    continue;
                }
                DistinctPhase::Done => {
                    self.after.due()?;
                    return Ok(None);
                }
                DistinctPhase::Hash | DistinctPhase::Spill(_) => {}
            }
            let next = match cx.pull(&mut *self.child) {
                Ok(b) => b,
                Err(e) => {
                    let spilled = matches!(self.phase, DistinctPhase::Spill(_));
                    self.after.meet(cx, spilled, Err(e))?;
                    None
                }
            };
            let Some(b) = next else {
                match std::mem::replace(&mut self.phase, DistinctPhase::Done) {
                    DistinctPhase::Spill(p) => {
                        let Pair { a, wa, b, wb } = *p;
                        self.finish((a, wa), (b, wb), cx)?;
                        continue;
                    }
                    _ => {
                        self.seen = std::collections::HashSet::new();
                        self.ws.release();
                        return Ok(None);
                    }
                }
            };
            let out = self.first_of(cx, &b)?;
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
    }

    fn reset(&mut self) {
        self.child.reset();
        self.seen.clear();
        self.ws.release();
        self.seq = 0;
        self.phase = DistinctPhase::Hash;
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.peak.max(self.ws.peak())
    }
}

/// Sorts its input by its keys (stable), NULL last ascending (IS001).
///
/// An external sort (rmp #89; TS-20 Sort): every row goes to one sorter
/// with the operator's workspace, keyed by the sort keys of its key values
/// ([`key::encode_order`], every byte complemented for a descending key)
/// and then its input row number `BE64(n)`, so equal keys keep the input
/// order; its value is the row in the row codec. When the rows fit the
/// workspace the sorter sorts them in memory and writes no file;
/// otherwise it writes runs and merges them (PostgreSQL `tuplesort.c`,
/// DataFusion `ExternalSorter`, see [`crate::storage::sort`]). The rows
/// come back decoded, a batch at a time.
struct Sort {
    child: Box<dyn Operator>,
    keys: Vec<(Expr, bool)>,
    ws: Workspace,
    sorted: Option<Sorted>,
    done: bool,
}

impl Sort {
    /// Sorts the whole input, `next` its first batch.
    #[inline(never)]
    fn run(&mut self, cx: &mut Cx<'_>, mut next: Option<Batch>) -> Result<(), Error> {
        let mut sorter = cx.tx.engine().op_sorter();
        let mut seq = 0u64;
        let mut k = Vec::new();
        let mut v = Vec::new();
        let mut values = Vec::with_capacity(self.keys.len());
        let mark = cx.mark();
        while let Some(b) = next {
            for row in b.rows() {
                cx.st.tick()?;
                sort_key(&self.keys, row, seq, &mut values, &mut k, cx)?;
                seq += 1;
                cx.encode(row, &mut v)?;
                sorter.push_in(&k, &v, &mut self.ws.budget(cx))?;
                end_row(cx, mark, [&mut k, &mut v]);
            }
            drop(b);
            next = cx.pull(&mut *self.child)?;
        }
        // The input is at its end: nothing below keeps its memory (rmp #656).
        self.child.reset();
        self.sorted = Some(finish_output(sorter, &mut self.ws, cx)?);
        Ok(())
    }
}

impl Operator for Sort {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if !self.done {
            self.done = true;
            let next = cx.pull(&mut *self.child)?;
            self.run(cx, next)?;
        }
        let Some(s) = &mut self.sorted else {
            return Ok(None);
        };
        let b = emit_sorted(s, None, cx)?;
        if b.is_none() || s.ended() {
            self.sorted = None;
            self.ws.release();
        }
        Ok(b)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.sorted = None;
        self.ws.release();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.ws.peak()
    }
}

/// The value of an `OFFSET` or `LIMIT` (`what`), a literal or a parameter
/// (rmp #164): a non-negative INT64; 22G02 for a negative one (rmp #593),
/// 22G03 for any other value (ID062: the declared type of a non-negative
/// integer specification is INT64). PostgreSQL
/// (`nodeLimit.c` `recompute_limits`) and Memgraph (`LimitCursor::Pull`)
/// evaluate it at the operator's first call, as here.
///
/// The message names the clause, never the value (IV016, FR-OBS-002).
fn page_count(e: &Expr, what: &str, cx: &mut Cx<'_>) -> Result<u64, Error> {
    match eval(e, &[], cx)? {
        Value::Int(n) if n >= 0 => Ok(n.unsigned_abs()),
        Value::Int(_) => Err(Error::new(
            codes::C22G02,
            format!(
                "data exception: negative limit value: the value of {what} must not be negative"
            ),
        )),
        _ => Err(Error::new(
            codes::C22G03,
            format!("invalid value type: the value of {what} must be a non-negative integer"),
        )),
    }
}

/// Reads `child` to its end, discarding its rows: a page over writes
/// (`exhaustive`) lets every write happen.
fn drain(child: &mut dyn Operator, cx: &mut Cx<'_>) -> Result<(), Error> {
    while cx.pull(child)?.is_some() {}
    Ok(())
}

/// `OFFSET` and `LIMIT` (rmp #164; TS-20 Limit): skips `offset` rows,
/// returns at most `limit`, then returns `None` without pulling its input
/// again, so the operators below stop early (PostgreSQL `nodeLimit.c`
/// `ExecLimit`, Memgraph `LimitCursor`). A limit of 0 pulls nothing, and
/// evaluates the definitions below it itself (rmp #626). With
/// `exhaustive` (its input writes) it reads its input to the end instead.
struct Limit {
    child: Box<dyn Operator>,
    offset: Option<Expr>,
    limit: Option<Expr>,
    exhaustive: bool,
    /// The definitions below it ([`definitions`]), which a limit of 0
    /// evaluates in the place of its input.
    defines: Vec<Definitions>,
    scope: Scope,
    /// Rows still to skip and still to return (`None`: no limit),
    /// computed at the first call.
    window: Option<(u64, Option<u64>)>,
    done: bool,
}

impl Operator for Limit {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if self.done {
            return Ok(None);
        }
        let (mut skip, mut left) = match self.window {
            Some(w) => w,
            None => {
                let skip = match &self.offset {
                    Some(e) => page_count(e, "OFFSET", cx)?,
                    None => 0,
                };
                let left = match &self.limit {
                    Some(e) => Some(page_count(e, "LIMIT", cx)?),
                    None => None,
                };
                if left == Some(0) && !self.exhaustive {
                    define(&self.defines, None, &self.scope, cx)?;
                }
                (skip, left)
            }
        };
        let out = loop {
            if left == Some(0) {
                if self.exhaustive {
                    drain(&mut *self.child, cx)?;
                }
                break None;
            }
            let Some(b) = cx.pull(&mut *self.child)? else {
                break None;
            };
            let n = b.len() as u64;
            if skip >= n {
                skip -= n;
                continue;
            }
            let take = left.map_or(n - skip, |l| l.min(n - skip));
            left = left.map(|l| l - take);
            if skip == 0 && take == n {
                break Some(b);
            }
            let mut part = Batch::new(b.width());
            part.inherit(&b);
            for i in skip..skip + take {
                part.push(b.row(i as usize));
            }
            skip = 0;
            break Some(part);
        };
        if left == Some(0) && !self.exhaustive {
            // The operators below stopped before their end: what they hold
            // must not wait for the end of those above (rmp #656).
            self.child.reset();
        }
        self.window = Some((skip, left));
        self.done = out.is_none();
        Ok(out)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.window = None;
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// `FOR slot IN source` (rmp #172; TS-20 Unwind): for each input row, one
/// row per element of the list `source` evaluates to, the element in
/// `slot`, in list order. A NULL source gives no row, as Cypher's `UNWIND
/// null` (openCypher 9 "UNWIND"; Neo4j, Memgraph `Unwind`), and an empty
/// list none; a binding table gives a record per row (GQ23); any other value
/// fails with 22G03: the ISO BNF insert makes `<for item source>` a list or a
/// binding table expression, where Neo4j would return a scalar as one row. The operator keeps
/// the input batch, the row it is at and that row's list, and returns at
/// most one batch per call (PostgreSQL's `unnest` is a set-returning
/// function evaluated per row in the same way, `ProjectSet`).
struct Unwind {
    child: Box<dyn Operator>,
    slot: Slot,
    source: Expr,
    /// The slot of the element's position, and the first position.
    position: Option<(Slot, i64)>,
    input: Option<Batch>,
    row: usize,
    /// The current row's list, and the next element to return.
    list: Option<Arc<[Value]>>,
    /// The charge of the list, when the source builds it.
    kept: Option<Arc<Charge>>,
    pos: usize,
    /// The current row's binding table (GQ23), instead of a list; its rows
    /// are the elements, each a record.
    table: Option<super::table::Reader>,
    done: bool,
    after: Deferred,
}

impl Unwind {
    /// Fills `out`.
    fn fill(&mut self, cx: &mut Cx<'_>, out: &mut Batch) -> Result<(), Error> {
        if let Some(b) = &self.input {
            out.inherit(b);
        }
        // The bytes of the lists the batch shares elements of.
        let mut lists = match (&self.list, &self.kept) {
            (Some(l), Some(c)) if self.pos < l.len() => out.charges.share(c),
            _ => 0,
        };
        while out.len() < cx.batch_rows() {
            if let (Some(b), Some(l)) = (&self.input, &self.list) {
                if self.pos < l.len() {
                    let mut r = b.row(self.row).to_vec();
                    r[self.slot] = l[self.pos].clone();
                    if let Some((s, first)) = self.position {
                        r[s] = Value::Int(first + self.pos as i64);
                    }
                    self.pos += 1;
                    out.push_owned(r);
                    cx.st.tick()?;
                    continue;
                }
                self.list = None;
                self.kept = None;
                self.row += 1;
            }
            if self.done || (lists >= cx.batch_values() && !out.is_empty()) {
                break;
            }
            if let (Some(b), Some(t)) = (&self.input, &mut self.table) {
                if let Some((record, bytes)) = t.record(cx)? {
                    let mut r = b.row(self.row).to_vec();
                    r[self.slot] = record;
                    if let Some((s, first)) = self.position {
                        r[s] = Value::Int(first + self.pos as i64);
                    }
                    self.pos += 1;
                    lists += bytes;
                    out.push_owned(r);
                    cx.st.tick()?;
                    continue;
                }
                self.table = None;
                self.row += 1;
            }
            let have_row = self.input.as_ref().is_some_and(|b| self.row < b.len());
            if !have_row {
                // As in `Queue::heavy` and `Queue::read`.
                if out.is_empty() {
                    out.charges.clear_values();
                } else if out.charges.value_bytes() >= cx.batch_values() {
                    break;
                }
                cx.settle(&mut out.charges, out.data.capacity())?;
                match cx.pull(&mut *self.child)? {
                    Some(b) => {
                        out.inherit(&b);
                        self.input = Some(b);
                        self.row = 0;
                    }
                    None => {
                        self.input = None;
                        self.done = true;
                        break;
                    }
                }
            }
            let Some(b) = &self.input else { break };
            // Only what the source builds, not the records of a table.
            let mark = cx.mark();
            let source = match eval(&self.source, b.row(self.row), cx) {
                Ok(v) => v,
                Err(e) => {
                    cx.forget(mark);
                    return Err(e);
                }
            };
            let built = cx.claim(mark).map(Arc::new);
            match source {
                // An empty list gives no row, so the batch does not share
                // what was built to make it.
                Value::List(l) if l.is_empty() => self.row += 1,
                Value::List(l) => {
                    self.list = Some(l);
                    self.pos = 0;
                    self.kept = built;
                    lists += self.kept.as_ref().map_or(0, |c| out.charges.share(c));
                }
                Value::Table(t) => {
                    // The value query that made it is done: what it built is
                    // the table, which is charged for itself.
                    drop(built);
                    self.table = Some(super::table::Reader::new(t, cx)?);
                    self.pos = 0;
                }
                Value::Null => self.row += 1,
                _ => {
                    return Err(Error::new(
                        codes::C22G03,
                        "invalid value type: the source of FOR must be a list or a binding table",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Operator for Unwind {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.after.due()?;
        let mut out = Batch::new(cx.st.width);
        let r = self.fill(cx, &mut out);
        self.after.meet(cx, !out.is_empty(), r)?;
        Ok((!out.is_empty()).then_some(out))
    }

    fn reset(&mut self) {
        self.child.reset();
        self.input = None;
        self.row = 0;
        self.list = None;
        self.kept = None;
        self.pos = 0;
        self.table = None;
        self.done = false;
        self.after = Deferred::default();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// The binding variable definitions of a procedure body (GP17): evaluates them
/// in order when the body starts and returns its rows. They read a row only in
/// a body that runs for one row; one that runs for many, or for none, has its
/// definitions all the same.
///
/// An operator that returns rows without pulling its input would read a
/// definition before it has its value. Only a page with a limit of 0 does, and
/// it evaluates the definitions below it first ([`definitions`]).
struct Define {
    child: Box<dyn Operator>,
    items: Definitions,
    scope: Scope,
    /// Whether this run of the body has evaluated them.
    done: bool,
}

/// The definitions of one body, which its operator and the pages above it share.
type Definitions = Arc<[(Slot, Expr)]>;

/// A definition in force: its slot, its value and the value's charge.
pub(crate) type Constant = (Slot, Value, Option<Charge>);

/// The definitions in force of one run of a body. They outlive the operators
/// that evaluated them, which a `LIMIT` may reset while the rest of the body
/// still reads them, and end with the run ([`Body`]).
type Scope = Arc<Mutex<Vec<Arc<Constant>>>>;

/// The root of a body that has definitions: its `reset`, which follows each run
/// of an operand, of the right side of an [`Apply`] and of a subquery, ends
/// them (rmp #661).
struct Body {
    child: Box<dyn Operator>,
    scope: Scope,
}

impl Operator for Body {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        self.child.next_batch(cx)
    }

    fn reset(&mut self) {
        self.child.reset();
        let mut scope = self.scope.lock().unwrap_or_else(PoisonError::into_inner);
        *scope = Vec::new();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.child.held()
    }
}

/// Evaluates the definitions `items` in order over `row`, or over the argument
/// row without one, and keeps them in `scope`.
fn define(
    items: &[Definitions],
    row: Option<&[Value]>,
    scope: &Scope,
    cx: &mut Cx<'_>,
) -> Result<(), Error> {
    if items.is_empty() {
        return Ok(());
    }
    let own;
    let row = match row {
        Some(row) => row,
        None => {
            own = match cx.st.args.last() {
                Some(a) => a.to_vec(),
                None => vec![Value::Null; cx.st.width],
            };
            &own
        }
    };
    for (slot, e) in items.iter().flat_map(|i| i.iter()) {
        scope
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|c| c.0 != *slot);
        let mark = cx.mark();
        let v = match eval(e, row, cx) {
            Ok(v) => v,
            Err(e) => {
                cx.forget(mark);
                return Err(e);
            }
        };
        let charge = cx.claim(mark);
        let c = Arc::new((*slot, v, charge));
        cx.st.constants.retain(|(s, _)| s != slot);
        cx.st.constants.push((*slot, Arc::downgrade(&c)));
        scope.lock().unwrap_or_else(PoisonError::into_inner).push(c);
    }
    Ok(())
}

/// The input of `n`, in the same body as `n`: its first child, or, for a
/// composite query, the last one, which fills the table of its operands. The
/// other children are bodies of their own ([`is_body`]), whose definitions
/// nothing above them reads.
fn input(n: &Node) -> Option<&Node> {
    match n.op {
        Op::Combine { table: None, .. } => None,
        Op::Combine { .. } => n.children.last(),
        _ => n.children.first(),
    }
}

/// Whether child `i` of `n` is a body of its own: the right side of an
/// `Apply`, or an operand.
fn is_body(n: &Node, i: usize) -> bool {
    match n.op {
        Op::Apply { .. } => i > 0,
        Op::Combine { table, .. } => table.is_none() || i + 1 < n.children.len(),
        _ => false,
    }
}

/// Whether the body whose root is `n` has definitions.
fn defines(n: &Node) -> bool {
    std::iter::successors(Some(n), |n| input(n)).any(|n| matches!(n.op, Op::Define(_)))
}

/// The definitions that the input of the page `n` evaluates, in their order,
/// for the page that does not pull it.
fn definitions(n: &Node, columns: &[Slot]) -> Vec<Definitions> {
    let mut found: Vec<_> = std::iter::successors(input(n), |n| input(n))
        .filter_map(|n| match &n.op {
            Op::Define(items) => {
                let mut items = items.to_vec();
                for (_, e) in &mut items {
                    e.map_slots(&mut |s| column(columns, s));
                }
                Some(items.into())
            }
            _ => None,
        })
        .collect();
    found.reverse();
    found
}

impl Operator for Define {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let b = cx.pull(&mut *self.child)?;
        if !std::mem::replace(&mut self.done, true) {
            let row = b.as_ref().filter(|b| !b.is_empty()).map(|b| b.row(0));
            define(std::slice::from_ref(&self.items), row, &self.scope, cx)?;
        }
        Ok(b)
    }

    fn reset(&mut self) {
        self.done = false;
        self.child.reset();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }
}

/// One row of the bounded heap of [`Top`]: its sort key, the row, and the
/// bytes charged for it.
struct TopRow {
    key: Vec<u8>,
    row: Vec<Value>,
    bytes: u64,
}

impl PartialEq for TopRow {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for TopRow {}

impl PartialOrd for TopRow {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TopRow {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key.cmp(&other.key)
    }
}

/// The bytes charged for a heap row beyond its key and its values: the
/// [`TopRow`] and the heap slot.
const TOP_ROW_OVERHEAD: u64 = 64;

/// What [`Top`] returns from.
enum TopOut {
    /// Before its first call.
    Start,
    /// The heap's rows in order, from the offset on.
    Memory(std::vec::IntoIter<TopRow>),
    /// The sorter's records (the heap outgrew the workspace), with the rows
    /// still to skip and to return.
    Sorted(Box<Sorted>, u64, u64),
    /// Done.
    End,
}

/// `ORDER BY … [OFFSET o] LIMIT l` (rmp #164; TS-20 Top): the first
/// `k = o + l` rows in sort order, of which it returns those from `o`.
///
/// Rows are keyed exactly as [`Sort`] keys them (each key's
/// [`key::encode_order`], then `BE64(n)`, `n` the input row number), so
/// ties keep the input order and the result is the full sort's `[o, o+l)`.
/// The `k` smallest keys live in a max-heap charged to the operator's
/// workspace: a row whose key is not below the heap's top is discarded
/// after one comparison, otherwise it replaces the top (PostgreSQL
/// `tuplesort.c` `TSS_BOUNDED`, R-PG @ `71e406c` lines 1137-1205; DuckDB
/// @ `7d751a9` `src/common/sort/topn_heap.cpp`, `heap_size = limit +
/// offset`). When the workspace refuses to grow (a large `k`), the heap's
/// rows and the rest of the input go to the external sorter, as `Sort`
/// does (PostgreSQL keeps its tape sort, DuckDB its full sort), and the
/// window is read from its output. A limit of 0 pulls nothing unless
/// `exhaustive`, as that of a [`Limit`].
struct Top {
    child: Box<dyn Operator>,
    keys: Vec<(Expr, bool)>,
    offset: Option<Expr>,
    limit: Expr,
    exhaustive: bool,
    /// As [`Limit::defines`].
    defines: Vec<Definitions>,
    scope: Scope,
    ws: Workspace,
    out: TopOut,
}

impl Top {
    /// The offset and the limit.
    fn window(&self, cx: &mut Cx<'_>) -> Result<(u64, u64), Error> {
        let skip = match &self.offset {
            Some(e) => page_count(e, "OFFSET", cx)?,
            None => 0,
        };
        Ok((skip, page_count(&self.limit, "LIMIT", cx)?))
    }

    /// Reads the whole input, `next` its first batch, into the heap, or into
    /// the sorter once the heap outgrows the workspace; returns what to emit
    /// from.
    #[inline(never)]
    fn fill(
        &mut self,
        cx: &mut Cx<'_>,
        (skip, limit): (u64, u64),
        mut next: Option<Batch>,
    ) -> Result<TopOut, Error> {
        let k = skip.saturating_add(limit);
        let mut heap: std::collections::BinaryHeap<TopRow> = std::collections::BinaryHeap::new();
        let mut sorter: Option<Sorter> = None;
        let mut seq = 0u64;
        let mut key = Vec::new();
        let mut v = Vec::new();
        let mut values = Vec::with_capacity(self.keys.len());
        let mark = cx.mark();
        while let Some(b) = next {
            for row in b.rows() {
                end_row(cx, mark, [&mut key, &mut v]);
                cx.st.tick()?;
                sort_key(&self.keys, row, seq, &mut values, &mut key, cx)?;
                seq += 1;
                if let Some(s) = &mut sorter {
                    cx.encode(row, &mut v)?;
                    s.push_in(&key, &v, &mut self.ws.budget(cx))?;
                    continue;
                }
                if heap.len() as u64 >= k {
                    if heap.peek().is_some_and(|top| key >= top.key) {
                        continue;
                    }
                    if let Some(out) = heap.pop() {
                        self.ws.give_back(out.bytes);
                    }
                }
                let bytes = row_bytes(row) + key.len() as u64 + TOP_ROW_OVERHEAD;
                if self.ws.try_grow(cx, bytes)? {
                    heap.push(TopRow {
                        key: key.clone(),
                        row: row.to_vec(),
                        bytes,
                    });
                    #[cfg(test)]
                    spy::TOP_ROWS.with(|c| c.set(c.get().max(heap.len() as u64)));
                    continue;
                }
                // The heap outgrew the workspace: every row goes to the
                // external sorter from now on (a row popped above ranks
                // after k others, so it is not part of the window).
                #[cfg(test)]
                spy::TOP_SPILLS.with(|c| c.set(c.get() + 1));
                let mut s = cx.tx.engine().op_sorter();
                let before = cx.mark();
                for r in heap.drain() {
                    self.ws.give_back(r.bytes);
                    cx.encode(&r.row, &mut v)?;
                    s.push_in(&r.key, &v, &mut self.ws.budget(cx))?;
                    end_row(cx, before, [&mut v]);
                }
                cx.encode(row, &mut v)?;
                s.push_in(&key, &v, &mut self.ws.budget(cx))?;
                sorter = Some(s);
            }
            end_row(cx, mark, [&mut key, &mut v]);
            drop(b);
            next = cx.pull(&mut *self.child)?;
        }
        // The input is at its end: nothing below keeps its memory (rmp #656).
        self.child.reset();
        if let Some(s) = sorter {
            let sorted = finish_output(s, &mut self.ws, cx)?;
            return Ok(TopOut::Sorted(Box::new(sorted), skip, limit));
        }
        let mut rows = heap.into_vec();
        rows.sort_unstable();
        let mut it = rows.into_iter();
        // `skip` < k <= rows held, or the input was shorter than the offset.
        if skip > 0 {
            it.nth(usize::try_from(skip - 1).unwrap_or(usize::MAX));
        }
        Ok(TopOut::Memory(it))
    }

    /// The next batch of the window.
    #[inline(never)]
    fn emit(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let mark = cx.mark();
        let mut b = Batch::new(cx.st.width);
        let ended = match &mut self.out {
            TopOut::Start | TopOut::End => true,
            TopOut::Memory(it) => {
                for r in it.by_ref() {
                    b.push_owned(r.row);
                    cx.st.tick()?;
                    if cx.full(b.len(), mark) {
                        break;
                    }
                }
                it.len() == 0
            }
            TopOut::Sorted(sorted, skip, left) => {
                while *skip > 0 {
                    if sorted.next_record()?.is_none() {
                        break;
                    }
                    *skip -= 1;
                    cx.st.tick()?;
                }
                while *left > 0 && !cx.full(b.len(), mark) {
                    let Some((_, v)) = sorted.next_record()? else {
                        break;
                    };
                    let row = cx.decode_row(v)?;
                    if row.len() != cx.st.width {
                        return Err(corrupt());
                    }
                    b.push_owned(row);
                    *left -= 1;
                    cx.st.tick()?;
                }
                *left == 0 || sorted.ended()
            }
        };
        if ended || b.is_empty() {
            self.out = TopOut::End;
            self.ws.release();
        }
        Ok((!b.is_empty()).then_some(b))
    }
}

impl Operator for Top {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if matches!(self.out, TopOut::Start) {
            let window = self.window(cx)?;
            self.out = if window.1 > 0 {
                let next = cx.pull(&mut *self.child)?;
                self.fill(cx, window, next)?
            } else {
                if self.exhaustive {
                    drain(&mut *self.child, cx)?;
                } else {
                    define(&self.defines, None, &self.scope, cx)?;
                }
                TopOut::End
            };
        }
        self.emit(cx)
    }

    fn reset(&mut self) {
        self.child.reset();
        self.out = TopOut::Start;
        self.ws.release();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.ws.peak()
    }
}

/// Test hooks of the spilling operators (rmp #89, #90).
#[cfg(test)]
pub(crate) mod spy {
    use std::cell::Cell;

    thread_local! {
        /// `Aggregate` and `Distinct` switch to their sorted mode before
        /// this input row (counted from 1), as if their workspace had
        /// refused to grow there.
        pub(crate) static SPILL_AT_ROW: Cell<Option<u64>> = const { Cell::new(None) };
        /// Times an `Aggregate` or a `Distinct` entered its sorted mode.
        pub(crate) static SORTED_MODES: Cell<u64> = const { Cell::new(0) };
        /// Times [`SPILL_AT_ROW`] made an operator switch. An operator asks
        /// only while it is in its hash mode, so a count equal to
        /// [`SORTED_MODES`] means that no switch came earlier from a
        /// refused growth.
        pub(crate) static FORCED: Cell<u64> = const { Cell::new(0) };
        /// The table of an `Aggregate` takes no new group from this input row
        /// on, as if its workspace had refused it.
        pub(crate) static FULL_AT_ROW: Cell<Option<u64>> = const { Cell::new(None) };
        /// Tables of an `Aggregate` that took no more groups and kept those
        /// they had, and the rows that went to their spools.
        pub(crate) static FULL_TABLES: Cell<u64> = const { Cell::new(0) };
        pub(crate) static SPOOLED: Cell<u64> = const { Cell::new(0) };
        /// Runs written by the operators' sorters, counted when each ends
        /// its input.
        pub(crate) static RUNS: Cell<u64> = const { Cell::new(0) };
        /// The most rows a `Top` heap held at once (rmp #164).
        pub(crate) static TOP_ROWS: Cell<u64> = const { Cell::new(0) };
        /// Times a `Top` heap outgrew its workspace and moved to the
        /// external sorter (rmp #164).
        pub(crate) static TOP_SPILLS: Cell<u64> = const { Cell::new(0) };
    }
}
