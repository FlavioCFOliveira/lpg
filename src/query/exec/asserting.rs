//! `AssertingOperator` (tests, rmp #102; TS-30 Asserting and cranky
//! wrappers): each operator that [`super::ops::build`] makes is wrapped in
//! one, when the engine's `asserting_ops` switch is on (the default in
//! tests; the test framework's environment turns it off rarely).
//!
//! Lucene wraps its components in asserting versions that check the
//! documented contract on every call, such as `AssertingScorer`, which
//! fails `nextDoc()` after `NO_MORE_DOCS` (`search/AssertingScorer.java:168`
//! @ `3d903e3`). The rules checked here are those the executor documents
//! (`src/query/exec/mod.rs`):
//!
//! - A returned batch is never empty ([`Operator::next_batch`]).
//! - A batch holds at most [`BATCH`] rows, each of the statement's frame
//!   width (module documentation: "one batch of at most `BATCH` rows";
//!   "Rows are the statement's frame of slots").
//! - `reset` starts again from the beginning ([`Operator::reset`]): two
//!   complete runs on the same argument row return the same rows. The
//!   rows are compared as a multiset (count and a commutative sum of row
//!   hashes), since an aggregation may emit its groups in a different
//!   order on each run. The check applies only where the result is fixed
//!   by the argument row and the transaction's state: a subtree without a
//!   write or a procedure call, with no write counted in between.
//!
//! - After an error an operator is not called again before a `reset`
//!   ([`Operator::next_batch`]): a consumer that went on would lose the
//!   error (rmp #523).
//!
//! The executor does not document what `next_batch` does after it returned
//! `None` without a `reset`, so that is not checked.

use std::hash::Hasher;

use super::{BATCH, Batch, Counters, Cx, Operator, take};
use crate::error::Error;
use crate::query::plan::{Node, Op};
use crate::types::record::encode_row;

/// The rows of one run, as a multiset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Digest {
    rows: u64,
    sum: u64,
}

/// One run of the wrapped operator: from its first call after a `reset`
/// (or its construction) to `None`.
#[derive(Debug, Clone, Copy)]
struct Run {
    /// The hash of the argument row at the first call.
    argument: u64,
    /// The write counters at the first call.
    writes: [u64; 8],
    digest: Digest,
    /// Whether the run reached `None` without an error.
    complete: bool,
}

/// An operator checked against the executor's contract (module
/// documentation).
pub(crate) struct AssertingOperator {
    inner: Box<dyn Operator>,
    name: &'static str,
    /// Whether the reset rule applies: a subtree without writes or
    /// procedure calls.
    pure: bool,
    /// Whether the current run has had its first call.
    started: bool,
    /// Whether the current run has failed.
    failed: bool,
    /// The current run, while it can be compared.
    run: Option<Run>,
    previous: Option<Run>,
    buf: Vec<u8>,
}

/// The name of an operator, as a violation message shows it.
fn name(op: &Op) -> &'static str {
    match op {
        Op::Argument => "Argument",
        Op::AllNodesScan { .. } => "AllNodesScan",
        Op::LabelScan { .. } => "LabelScan",
        Op::IndexSeek { .. } => "IndexSeek",
        Op::Expand { .. } => "Expand",
        Op::Repeat(_) => "Repeat",
        Op::Select { .. } => "Select",
        Op::Product(_) => "Product",
        Op::Filter(_) => "Filter",
        Op::Apply { .. } => "Apply",
        Op::Project(_) => "Project",
        Op::Aggregate { .. } => "Aggregate",
        Op::Distinct(_) => "Distinct",
        Op::Sort(_) => "Sort",
        Op::Top { .. } => "Top",
        Op::Unwind { .. } => "Unwind",
        Op::Eager => "Eager",
        Op::Define(_) => "Define",
        Op::Table(_) => "Table",
        Op::Combine { .. } => "Combine",
        Op::Limit { .. } => "Limit",
        Op::Insert { .. } => "Insert",
        Op::Set { .. } => "Set",
        Op::Remove { .. } => "Remove",
        Op::Delete { .. } => "Delete",
        Op::Catalog(_) => "Catalog",
        Op::ProcedureCall { .. } => "ProcedureCall",
        Op::Produce(_) => "Produce",
    }
}

/// Whether the subtree `n` holds no write and no procedure call.
fn pure(n: &Node) -> bool {
    !matches!(
        n.op,
        Op::Insert { .. }
            | Op::Set { .. }
            | Op::Remove { .. }
            | Op::Delete { .. }
            | Op::Catalog(_)
            | Op::ProcedureCall { .. }
    ) && n.children.iter().all(pure)
}

fn writes(c: &Counters) -> [u64; 8] {
    [
        c.nodes_created,
        c.nodes_deleted,
        c.edges_created,
        c.edges_deleted,
        c.properties_set,
        c.labels_added,
        c.labels_removed,
        c.catalog_updates,
    ]
}

thread_local! {
    /// The `AssertingOperator`s this thread has made, for the test that
    /// proves statements are wrapped.
    static MADE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The `AssertingOperator`s this thread has made so far.
pub(crate) fn made() -> u64 {
    MADE.with(std::cell::Cell::get)
}

impl AssertingOperator {
    /// `inner`, the operator of the plan node `n`, checked.
    pub(crate) fn new(inner: Box<dyn Operator>, n: &Node) -> AssertingOperator {
        MADE.with(|m| m.set(m.get() + 1));
        AssertingOperator {
            inner,
            name: name(&n.op),
            pure: pure(n),
            started: false,
            failed: false,
            run: None,
            previous: None,
            buf: Vec::new(),
        }
    }

    /// A hash of `row`, by its record encoding (TS-21); `None` for a row
    /// the encoding refuses (too large), which ends the reset check.
    fn hash(&mut self, row: &[crate::types::Value]) -> Option<u64> {
        self.buf.clear();
        encode_row(row, &mut self.buf).ok()?;
        // `DefaultHasher::new` has fixed keys: equal rows hash alike within
        // the process, which is all the comparison needs.
        let mut h = std::hash::DefaultHasher::new();
        h.write(&self.buf);
        Some(h.finish())
    }

    fn violated(&self, what: &str) -> ! {
        panic!("AssertingOperator: {} {what}", self.name);
    }

    /// Checks `b` and adds its rows to the current run.
    fn batch(&mut self, b: &Batch, width: usize) {
        if b.is_empty() {
            self.violated("returned an empty batch; a returned batch is never empty");
        }
        if b.len() > BATCH {
            self.violated(&format!(
                "returned {} rows; a batch holds at most {BATCH}",
                b.len()
            ));
        }
        if b.width() != width {
            self.violated(&format!(
                "returned rows of {} slots; the statement's frame has {width}",
                b.width()
            ));
        }
        if !self.pure || self.run.is_none() {
            return;
        }
        let mut digest = self.run.map(|r| r.digest);
        for row in b.rows() {
            let h = self.hash(row);
            digest = digest.zip(h).map(|(d, h)| Digest {
                rows: d.rows + 1,
                sum: d.sum.wrapping_add(crate::test_support::random::fmix64(h)),
            });
        }
        match (digest, &mut self.run) {
            (Some(d), Some(r)) => r.digest = d,
            _ => self.run = None,
        }
    }

    /// The end of a complete run: compared with the previous complete run
    /// on the same argument row and write counters.
    fn finished(&mut self) {
        let Some(run) = &mut self.run else { return };
        if run.complete {
            return;
        }
        run.complete = true;
        let run = *run;
        if let Some(p) = self.previous
            && p.argument == run.argument
            && p.writes == run.writes
            && p.digest != run.digest
        {
            self.violated(&format!(
                "returned other rows after reset on the same argument row: {} rows (hash {:016X}) \
                 before, {} rows (hash {:016X}) after; reset starts again from the beginning",
                p.digest.rows, p.digest.sum, run.digest.rows, run.digest.sum
            ));
        }
    }
}

impl Operator for AssertingOperator {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if self.failed {
            self.violated("was called again after an error; only a reset may follow one");
        }
        if !self.started {
            self.started = true;
            let argument = if self.pure {
                cx.st.argument()
            } else {
                Vec::new()
            };
            if let Some(argument) = self.pure.then(|| self.hash(&argument)).flatten() {
                self.run = Some(Run {
                    argument,
                    writes: writes(&cx.st.counters),
                    digest: Digest { rows: 0, sum: 0 },
                    complete: false,
                });
            }
        }
        match self.inner.next_batch(cx) {
            Ok(Some(b)) => {
                self.batch(&b, cx.st.width);
                Ok(Some(b))
            }
            Ok(None) => {
                if let Some(r) = &self.run
                    && r.writes != writes(&cx.st.counters)
                {
                    self.run = None;
                }
                self.finished();
                Ok(None)
            }
            Err(e) => {
                self.failed = true;
                self.run = None;
                Err(e)
            }
        }
    }

    fn reset(&mut self) {
        // An operator may be reset twice between two runs (rmp #656).
        if let Some(run) = self.run.take() {
            self.previous = Some(run).filter(|r| r.complete);
        }
        self.started = false;
        self.failed = false;
        self.inner.reset();
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.inner));
    }

    fn held(&self) -> u64 {
        self.inner.held()
    }
}

#[cfg(test)]
mod tests;
