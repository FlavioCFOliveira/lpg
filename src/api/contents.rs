//! [`ContentStream`]: the rows of a statement with the contents of their
//! elements, for the Bolt server endpoint (TS-22 Values, Several open
//! results; rmp #512).
//!
//! A runtime value holds only the identifiers of nodes and edges. Bolt sends
//! their labels, type, end nodes and properties, as the statement's
//! transaction sees them, with its own writes.
//!
//! * **When they are read.** The step that produces a batch also reads its
//!   contents, on the same thread, before it gives the transaction back. The
//!   end of an auto-commit statement is a later step, and between two steps
//!   the session refuses every other request (25N03). So no caller can read
//!   them too late, and none are kept from one statement to the next.
//! * **How.** As a query-result export does ([`read_contents`]): the
//!   authoriser is asked `TRAVERSE` and `READ` on the graph of each element,
//!   once per graph and statement, and a refusal aborts the transaction.
//! * **Memory.** The contents are charged to the transaction before they are
//!   kept, one element at a time. Those of a batch are handed over in parts of
//!   about [`PART`] bytes, one row at least, so 1 024 rows of large nodes need
//!   no more memory at once than a few of them.
//! * **Rows nobody receives.** [`ContentStream::skip`] passes rows, and
//!   [`ContentStream::more`] tells whether there is another one, without
//!   reading contents: a Bolt `DISCARD`, or a `COMMIT` with an open result,
//!   does not fail because the principal may not read an element of a row that
//!   it never asked for.
//! * **Draining.** [`ContentStream::drain`] reads the rest and keeps it,
//!   charged with its rows, so the transaction can run another statement. A
//!   result kept has no spill to fall back on: one beyond the limit fails with
//!   51N73, or 51N72 for the cap (FR-LIM-001, FR-LIM-003).

use std::collections::{BTreeSet, VecDeque};

use super::database::TxShared;
use super::session::{Remote, SessionInner};
use super::stream::{How, ResultStream, Rows, Summary};
use crate::auth::Request;
use crate::error::Error;
use crate::ops::bulk::export::{ContentsMap, EdgeContents, NodeContents, Reading, read_contents};
#[cfg(feature = "bolt")]
use crate::query::exec::deferred::is_row_error;
use crate::query::exec::{Batch, Held, row_bytes};
use crate::storage::graph::Graph;
use crate::sync::Arc;
use crate::tx::Transaction;
use crate::types::Value;
use crate::types::limits::Given;

/// The bytes of contents at which a part of a batch ends; a sixteenth of the
/// memory cap or of the transaction's limit, if that is less, as the quota of
/// an operator is.
const PART: u64 = 1 << 20;

/// Rows of a batch whose contents are still to be read, from the given one.
pub(super) type Rest = (Arc<Batch>, usize);

/// What a [`ContentStream`]'s pulls need besides the cursor.
#[derive(Default)]
pub(super) struct Reader {
    /// The graphs whose elements the principal may read.
    asked: BTreeSet<u64>,
    rest: Option<Rest>,
    /// Whether the rows are kept ([`ContentStream::drain`]): they are charged,
    /// and a batch is not divided.
    keep: bool,
    /// The rows to pass without reading their contents.
    skip: u64,
    /// The next pull only finds whether there is a row, which stays in
    /// `rest`.
    peek: bool,
    /// Where an auto-commit statement without result columns is.
    pub(super) hold: Hold,
}

/// An auto-commit statement without result columns runs when it is opened,
/// and commits when its end is asked for, as in Neo4j: a Bolt `RESET` between
/// `RUN` and `PULL` still discards its writes (FR-BOLT-015).
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hold {
    /// Not yet at its end.
    #[default]
    Runs,
    /// At its end, before its commit.
    Ended,
}

impl Reader {
    /// Whether the next step has something to do with rows of the last batch.
    pub(super) fn has_rest(&self) -> bool {
        self.rest.is_some()
    }

    /// Takes the rows still to be read, or `new` ones: those left after the
    /// rows to pass. `None` when none is left.
    pub(super) fn take_rest(&mut self, new: Option<Batch>) -> Option<Rest> {
        let (rows, from) = new.map(|b| (Arc::new(b), 0)).or_else(|| self.rest.take())?;
        let left = rows.len() - from;
        let pass = usize::try_from(self.skip).map_or(left, |n| n.min(left));
        self.skip -= pass as u64;
        (pass < left).then(|| (rows, from + pass))
    }

    /// With [`Reader::peek`], keeps `rest` for the next pull: the outcome of
    /// this one, which has no rows.
    pub(super) fn peeked(&mut self, rest: Rest) -> Result<ContentBatch, Rest> {
        if !self.peek {
            return Err(rest);
        }
        let none = ContentBatch::none(rest.0.clone());
        self.rest = Some(rest);
        Ok(none)
    }

    /// Reads the contents of `rest`, or of its first rows, in `tx`, the
    /// kernel transaction of `t`. `graphs` are those the statement names.
    ///
    /// # Errors
    ///
    /// 25N14 for a stopped transaction; those of [`read_contents`]. The caller aborts the transaction.
    pub(super) fn read(
        &mut self,
        s: &SessionInner,
        t: &TxShared,
        graphs: &[Option<Graph>],
        tx: &mut Transaction,
        rest: Rest,
    ) -> Result<ContentBatch, Error> {
        // As a cursor does first: one stopped between two pulls was aborted in
        // place, and its reads would say no more than that (25N05).
        t.status.check()?;
        let graphs: Vec<Graph> = graphs.iter().flatten().copied().collect();
        let engine = tx.engine().share();
        let auth = |r: &[Request]| s.db.authorise_blocking(&s.principal, r, Some(&t.status));
        let mut held = Held::default();
        let (rows, from) = if self.keep {
            // The charges of the batch end with the statement.
            let rows = rest.0.uncharged_from(rest.1);
            held.grow_in(tx, rows.rows().map(row_bytes).sum())?;
            (Arc::new(rows), 0)
        } else {
            rest
        };
        let part = if self.keep {
            u64::MAX
        } else {
            let most = tx.memory_limit.unwrap_or(u64::MAX);
            PART.min(most.min(engine.core().accountant.cap()) / 16)
        };
        let mut contents = ContentsMap::default();
        let mut end = from;
        let mut how = Reading::new(&engine, &mut self.asked, &auth).charged(&graphs, &mut held);
        while end < rows.len() && how.held.as_ref().is_none_or(|h| h.used() < part) {
            read_contents(&mut how, tx, rows.row(end), &mut contents)?;
            end += 1;
        }
        if self.keep {
            // Exact, since many small batches may be kept.
            held.shrink_to(held.used());
        } else if end < rows.len() {
            self.rest = Some((rows.clone(), end));
        }
        Ok(ContentBatch {
            rows,
            at: from,
            end,
            contents,
            _held: held,
        })
    }
}

/// Rows with the contents of their elements, and the memory these are charged
/// to.
pub(super) struct ContentBatch {
    rows: Arc<Batch>,
    /// The next row to give out.
    at: usize,
    end: usize,
    contents: ContentsMap,
    /// Last: it is released once the rest is dropped.
    _held: Held,
}

impl ContentBatch {
    /// No row of `rows`.
    fn none(rows: Arc<Batch>) -> ContentBatch {
        ContentBatch {
            rows,
            at: 0,
            end: 0,
            contents: ContentsMap::default(),
            _held: Held::default(),
        }
    }

    /// No row at all.
    pub(super) fn empty() -> ContentBatch {
        ContentBatch::none(Arc::new(Batch::new(0)))
    }
}

/// A row of a [`ContentStream`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Row<'a> {
    /// One value per column.
    pub(crate) values: &'a [Value],
    contents: &'a ContentsMap,
}

impl<'a> Row<'a> {
    /// The labels and properties of node `id`, which the row holds; `None` if
    /// no graph of the transaction does, because it was deleted or never
    /// existed.
    pub(crate) fn node(&self, id: u64) -> Option<&'a NodeContents> {
        self.contents.nodes.get(&id)
    }

    /// The type, start node, end node and properties of edge `id`, as
    /// [`Row::node`].
    pub(crate) fn edge(&self, id: u64) -> Option<&'a EdgeContents> {
        self.contents.edges.get(&id)
    }
}

/// The rows of a statement with the contents of the nodes and edges in them
/// (module documentation). Dropped, it does what a [`ResultStream`] does.
pub(crate) struct ContentStream {
    stream: ResultStream,
    /// The rows read and not yet given out: of one pull, or of all the rest
    /// once drained.
    ready: VecDeque<ContentBatch>,
    /// The error of the row after those of `ready`, met by a caller that only
    /// asked whether there was one ([`ContentStream::more`]).
    failed: Option<Error>,
    /// Whether the caller has passed the row of `failed`
    /// ([`ContentStream::skip`]).
    #[cfg(feature = "bolt")]
    passed: bool,
}

impl std::fmt::Debug for ContentStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentStream")
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl ContentStream {
    /// Opens the request `gql`, as [`ResultStream::start`].
    pub(super) async fn start(
        s: &Arc<SessionInner>,
        gql: &str,
        params: Given,
        via: Option<&Arc<TxShared>>,
        remote: Remote,
    ) -> Result<ContentStream, Error> {
        let how = How {
            profiling: false,
            reader: Some(Box::<Reader>::default()),
            remote: Some(remote),
        };
        let busy = s.acquire().await?;
        Ok(ContentStream {
            stream: ResultStream::start_in(busy, gql, params, via, how).await?,
            ready: VecDeque::new(),
            failed: None,
            #[cfg(feature = "bolt")]
            passed: false,
        })
    }

    /// The result column names.
    pub(crate) fn columns(&self) -> &[String] {
        self.stream.columns()
    }

    /// The summary, once the statement has ended: when [`ContentStream::row`]
    /// has returned `None`, or after [`ContentStream::drain`], which leaves
    /// rows to give out.
    pub(crate) fn summary(&self) -> Option<&Summary> {
        self.stream.summary()
    }

    /// As [`ResultStream::commit_timestamp`].
    pub(crate) fn commit_timestamp(&self) -> Option<u64> {
        self.stream.commit_timestamp()
    }

    /// The current row, read if it is not there yet; `None` after the last,
    /// when an auto-commit statement has committed. It stays the current one
    /// until [`ContentStream::advance`], so a caller that has given out the
    /// rows asked for learns here whether there are more.
    ///
    /// Dropping the future cancels a statement that runs, as
    /// [`ResultStream::next`] says.
    ///
    /// # Errors
    ///
    /// As [`ResultStream::next`]; 42NFF if the authoriser refuses the contents
    /// of an element; 51N72 and 51N73 for contents that do not fit the memory.
    /// The transaction is then aborted.
    pub(crate) async fn row(&mut self) -> Result<Option<Row<'_>>, Error> {
        while self.ready.front().is_none_or(|b| b.at == b.end) {
            // Its memory is given back before more is read.
            self.ready.pop_front();
            if self.ready.is_empty() {
                if let Some(e) = self.failed.take() {
                    return Err(e);
                }
                if !self.pull().await? {
                    return Ok(None);
                }
            }
        }
        Ok(self.ready.front().map(|b| Row {
            values: b.rows.row(b.at),
            contents: &b.contents,
        }))
    }

    /// The current row, if it was read.
    #[cfg(feature = "bolt")]
    pub(crate) fn current(&self) -> Option<Row<'_>> {
        let b = self.ready.front().filter(|b| b.at < b.end)?;
        Some(Row {
            values: b.rows.row(b.at),
            contents: &b.contents,
        })
    }

    /// Passes the current row, if there is one.
    pub(crate) fn advance(&mut self) {
        if let Some(b) = self.ready.front_mut() {
            b.at += 1;
            if b.at >= b.end {
                self.ready.pop_front();
            }
        }
    }

    /// Passes the next `n` rows, or all of them if there are fewer, without
    /// reading the contents of any that were not read yet. The statement
    /// produces them at the next call that needs a row.
    #[cfg(feature = "bolt")]
    pub(crate) fn skip(&mut self, mut n: u64) {
        while n > 0
            && let Some(b) = self.ready.front_mut()
        {
            let pass = usize::try_from(n).map_or(b.end - b.at, |n| n.min(b.end - b.at));
            b.at += pass;
            n -= pass as u64;
            if b.at >= b.end {
                self.ready.pop_front();
            }
        }
        self.passed |= n > 0 && self.failed.is_some();
        if let Some(reader) = self.stream.reader_mut() {
            reader.skip = reader.skip.saturating_add(n);
        }
    }

    /// Whether there is a row after those passed; at the end, an auto-commit
    /// statement has committed. No contents are read. A row that fails counts:
    /// the call that asks for it gives its error, as Neo4j 2026.09.0 does
    /// (rmp #523). The caller that passes it ([`ContentStream::skip`]) gets
    /// the error here.
    ///
    /// Dropping the future does what [`ContentStream::row`] says.
    ///
    /// # Errors
    ///
    /// As [`ResultStream::next`].
    #[cfg(feature = "bolt")]
    pub(crate) async fn more(&mut self) -> Result<bool, Error> {
        loop {
            if self.ready.iter().any(|b| b.at < b.end) {
                return Ok(true);
            }
            if self.failed.is_some() && !self.passed {
                return Ok(true);
            }
            if let Some(e) = self.failed.take() {
                return Err(e);
            }
            let Some(reader) = self.stream.reader_mut() else {
                return Ok(false);
            };
            if reader.has_rest() && reader.skip == 0 {
                return Ok(true);
            }
            reader.peek = true;
            let pulled = self.pull().await;
            if let Some(reader) = self.stream.reader_mut() {
                reader.peek = false;
            }
            match pulled {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                // It is the next row, not one of those passed.
                Err(e) if is_row_error(&e) && self.stream.reader().is_some_and(|r| r.skip == 0) => {
                    self.failed = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Runs the statement to its end and keeps the rows not yet given out,
    /// with their contents, charged to the transaction's memory. The session
    /// is then free, and [`ContentStream::row`] gives out the same rows as
    /// without this call, whatever later statements change. A second call does
    /// nothing.
    ///
    /// Dropping the future does what [`ContentStream::row`] says.
    ///
    /// # Errors
    ///
    /// As [`ContentStream::row`]; 51N73 also when the rows exceed the
    /// transaction's memory limit, and 51N72 when they do not fit the cap. No
    /// row is left then.
    pub(crate) async fn drain(&mut self) -> Result<(), Error> {
        if let Some(reader) = self.stream.reader_mut()
            && !reader.keep
        {
            reader.keep = true;
            // Rows left of the last pull are read again, now to be charged:
            // nothing has changed since. Those after them are in its batch.
            if let Some(b) = self.ready.pop_front() {
                reader.rest = Some((b.rows.clone(), b.at));
            }
        }
        if let Some(e) = self.failed.take() {
            self.ready.clear();
            return Err(e);
        }
        loop {
            match self.pull().await {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(e) => {
                    self.ready.clear();
                    return Err(e);
                }
            }
        }
    }

    /// Reads more rows; `false` at the end.
    async fn pull(&mut self) -> Result<bool, Error> {
        match self.stream.pull().await? {
            Some(Rows::Read(b)) => self.ready.push_back(*b),
            Some(Rows::Plain(_)) => unreachable!("the stream has a reader"),
            None => return Ok(false),
        }
        Ok(true)
    }
}
