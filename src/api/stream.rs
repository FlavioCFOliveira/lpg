//! [`ResultStream`]: a statement's rows, one `next().await` at a time
//! (FR-API-010), and its [`Summary`] (`interfaces.md`
//! `ResultStream::summary()`, #39 point 11).
//!
//! Each pull of an empty buffer moves the cursor to a request thread,
//! runs one batch, counts it against the row and byte limits (FR-LIM-002)
//! and returns it. After the last batch, the same blocking call ends the
//! request: an auto-commit transaction commits, `COMMIT` or `ROLLBACK` in
//! the text ends the active one, `SESSION CLOSE` closes the session. A
//! stream dropped before its end drops the cursor, which releases the
//! statement's memory, and rolls back a transaction the request would have
//! ended; the session's explicit transaction stays active. A thread of the
//! crate does this, so the drop does not wait, and the session's next request
//! waits for it ([`Owned`]).
//!
//! The thread that ran the last batch, or a batch that failed or whose
//! statement was stopped, drops the cursor before it returns: what a stream
//! keeps after its end is its rows' names and its summary.

use std::collections::VecDeque;
use std::time::Instant;

use super::contents::{ContentBatch, Hold, Reader};
use super::database::{DbInner, InUse, Kept, TxShared};
use super::session::{
    Busy, Opened, Owned, Remote, SessionInner, fails_as_aborted, of_request, open_request,
    stoppable,
};
use super::threads::{self, Lane, Reply};
use crate::error::Error;
use crate::gqlstatus::record::{self, Operation};
use crate::gqlstatus::{GqlStatus, StatusObject, codes};
use crate::obs::names::query_execution;
use crate::query::bound::StatementKind;
use crate::query::exec::{Batch, Cursor};
use crate::query::lexer::only_ends_transaction;
use crate::query::plan::Description;
use crate::storage::counters;
use crate::sync::Arc;
use crate::types::Value;
use crate::types::limits::Given;
use crate::types::record::value_size;

/// What the end of a request does to its transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// Nothing: the session's active transaction goes on.
    Keep,
    /// Commits the request's own transaction (auto-commit).
    Auto,
    /// `COMMIT`: commits the active transaction.
    Commit,
    /// `ROLLBACK`: rolls the active transaction back.
    Rollback,
}

/// The write counters of a statement, as Neo4j's `SummaryCounters`
/// (`interfaces.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Nodes created.
    pub nodes_created: u64,
    /// Nodes deleted.
    pub nodes_deleted: u64,
    /// Edges created (Neo4j's relationships).
    pub edges_created: u64,
    /// Edges deleted.
    pub edges_deleted: u64,
    /// Properties set.
    pub properties_set: u64,
    /// Labels added.
    pub labels_added: u64,
    /// Labels removed.
    pub labels_removed: u64,
    /// Catalog objects created or dropped (Neo4j's `systemUpdates`).
    pub catalog_updates: u64,
}

impl Counters {
    /// Whether any counter is above zero.
    #[must_use]
    pub fn contains_updates(&self) -> bool {
        *self != Counters::default()
    }
}

/// What a statement does, as Bolt's `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementType {
    /// Reads only.
    Read,
    /// Writes only.
    Write,
    /// Reads and writes.
    ReadWrite,
    /// Modifies the catalog.
    Catalog,
}

/// The summary of a statement, available once its last row is pulled.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Its write counters.
    pub counters: Counters,
    /// Its type.
    pub statement_type: StatementType,
    /// Its completion condition: 00000 for a result with rows, 02000 for a
    /// result without rows, 00001 for a statement with no result columns.
    /// The first warning (class 01) that the statement raised takes the
    /// place of 00000 and 00001: 01004 when a `CAST` cut spaces from a
    /// character string, or X'00' from a byte string; 01G11 when an aggregate
    /// function skipped a null value; 01G03 or 01G04 when `IF EXISTS` found
    /// no graph or graph type to drop.
    pub gqlstatus: GqlStatus,
    /// Its GQL-status objects, each with its diagnostic record (GA08). The
    /// first is the primary one, whose condition is [`Summary::gqlstatus`];
    /// the others are the completion condition a warning took the place of,
    /// and the other warnings, one object per condition.
    pub statuses: Vec<StatusObject>,
    /// The profiled plan (PROFILE only); `None` for the `ROLLBACK` of a
    /// stopped or failed transaction, which runs no plan.
    pub profile: Option<Description>,
}

impl Summary {
    /// That of the `ROLLBACK` of an aborted transaction.
    fn of_rollback() -> Summary {
        Summary {
            counters: Counters::default(),
            statement_type: StatementType::Read,
            gqlstatus: codes::C00001,
            statuses: record::order(codes::C00001, &[]),
            profile: None,
        }
    }
}

/// What a statement has produced so far.
#[derive(Debug, Clone, Copy, Default)]
struct Progress {
    rows: u64,
    bytes: u64,
    hits: u64,
    misses: u64,
    peak: u64,
    /// The highest number of the statement's operators running at once
    /// (NFR-PERF-007), measured by PROFILE; for the conformance runner.
    #[cfg(test)]
    max_running: usize,
    /// Rows produced by its scans.
    #[cfg(test)]
    scan_rows: u64,
}

/// The outcome of one blocking step.
enum Step {
    Rows(Rows),
    /// The end, with what [`ResultStream::commit_timestamp`] returns.
    Done(Box<Summary>, Option<u64>),
}

/// The rows of one pull.
pub(super) enum Rows {
    Plain(Batch),
    /// With the contents of their elements, for a stream with a [`Reader`].
    Read(Box<ContentBatch>),
}

/// How a request is opened, besides its text and parameters.
#[derive(Default)]
pub(super) struct How {
    /// PROFILE.
    pub(super) profiling: bool,
    /// Each pull also reads the contents of the elements in its rows.
    pub(super) reader: Option<Box<Reader>>,
    /// What the request of a remote client has.
    pub(super) remote: Option<Remote>,
}

/// What a pull returns from its thread: the cursor, unless the statement
/// has ended, the reader, its progress and its outcome.
type Pulled = (
    Option<Kept>,
    Option<Box<Reader>>,
    Progress,
    Result<Step, Error>,
);

/// The rows of a statement (FR-API-010).
///
/// Dropping a stream before its last row releases the statement's memory
/// and aborts the transaction of an auto-commit statement; the session's
/// active transaction goes on. The drop does not wait: a thread of the crate
/// does this, and the session's next request waits until it is done.
pub struct ResultStream {
    /// The pull that runs, or whose outcome a dropped `next()` did not
    /// take.
    pull: Option<Reply<Pulled>>,
    /// The cursor between two pulls, the transaction, and the session's busy
    /// flag.
    owned: Owned,
    /// Where a pull runs when no request thread is to be had.
    lane: Lane,
    /// Reads the contents of the elements in the rows, for a
    /// [`super::contents::ContentStream`]; with the pull while one runs.
    reader: Option<Box<Reader>>,
    session: Arc<SessionInner>,
    columns: Vec<String>,
    buffer: VecDeque<Vec<Value>>,
    close: bool,
    /// [`Opened::only_rolls_back`].
    only_rolls_back: bool,
    done: bool,
    summary: Option<Summary>,
    committed: Option<u64>,
    progress: Progress,
    /// What the statement does and its working schema, for the diagnostic
    /// records (GA08).
    origin: (Operation, Arc<str>),
    span: tracing::Span,
    started: Instant,
}

impl std::fmt::Debug for ResultStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResultStream")
            .field("columns", &self.columns)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

/// The error of a row or byte limit (51N66, `interfaces.md`).
fn limit_error(what: &str) -> Error {
    Error::new(
        codes::C51N66,
        format!("resource exhaustion: the statement returned more {what} than its limit"),
    )
}

/// One step of a stream on its blocking thread (module documentation).
fn step(
    s: &Arc<SessionInner>,
    t: &Arc<TxShared>,
    (cursor, mut reader): (&mut Cursor, Option<&mut Reader>),
    end: End,
    close: bool,
    p: &mut Progress,
) -> Result<Step, Error> {
    let silent = cursor.columns().is_empty();
    loop {
        let mut tx = match s.db.txs.checkout(t) {
            Ok(tx) => tx,
            Err(e) => return Err(stop(s, t, end, e)),
        };
        let before = counters::current();
        // The rows of the last batch whose contents are still to be read come
        // before the next one.
        if let Some(read) = reader.as_mut().filter(|r| r.has_rest()) {
            let Some(rest) = read.take_rest(None) else {
                continue;
            };
            let r = match read.peeked(rest) {
                Ok(none) => Ok(none),
                Err(rest) => read.read(s, t, cursor.graphs(), &mut tx, rest),
            };
            return contents_step(s, t, end, tx, p, before, r);
        }
        let held = reader.as_ref().is_some_and(|r| r.hold == Hold::Ended);
        let r = if held {
            // It ended in an earlier step; a stop since then aborts it.
            t.status.check().map(|()| None)
        } else {
            cursor.next_batch(&mut tx)
        };
        #[cfg(test)]
        {
            p.max_running = p.max_running.max(cursor.max_running().unwrap_or(0));
            p.scan_rows = cursor.scan_rows();
        }
        let after = counters::current();
        p.hits += after.hits - before.hits;
        p.misses += after.misses - before.misses;
        p.peak = p.peak.max(cursor.peak_memory()).max(tx.memory_held());
        match r {
            Ok(Some(b)) => {
                if silent {
                    continue;
                }
                p.rows += b.len() as u64;
                let lim = t.limits;
                // Only the byte limit reads the sizes (rmp #415).
                if lim.bytes.is_some() {
                    p.bytes += b.rows().flat_map(|r| r.iter()).map(value_size).sum::<u64>();
                }
                let over = if lim.rows.is_some_and(|l| p.rows > l) {
                    Some(limit_error("rows"))
                } else if lim.bytes.is_some_and(|l| p.bytes > l) {
                    Some(limit_error("bytes"))
                } else {
                    None
                };
                if let Some(e) = over {
                    tx.fail_active();
                    drop(tx);
                    return Err(stop(s, t, end, e));
                }
                let Some(read) = reader.as_mut() else {
                    return Ok(Step::Rows(Rows::Plain(b)));
                };
                let Some(rest) = read.take_rest(Some(b)) else {
                    continue;
                };
                let before = counters::current();
                let r = match read.peeked(rest) {
                    Ok(none) => Ok(none),
                    Err(rest) => read.read(s, t, cursor.graphs(), &mut tx, rest),
                };
                return contents_step(s, t, end, tx, p, before, r);
            }
            Ok(None) => {
                drop(tx);
                if silent
                    && end == End::Auto
                    && !held
                    && let Some(r) = reader.as_mut()
                {
                    r.hold = Hold::Ended;
                    return Ok(Step::Rows(Rows::Read(Box::new(ContentBatch::empty()))));
                }
                let outcome = if silent {
                    codes::C00001
                } else if p.rows == 0 {
                    codes::C02000
                } else {
                    codes::C00000
                };
                let statuses = record::order(outcome, cursor.warnings());
                let summary = Summary {
                    counters: {
                        let c = cursor.counters();
                        Counters {
                            nodes_created: c.nodes_created,
                            nodes_deleted: c.nodes_deleted,
                            edges_created: c.edges_created,
                            edges_deleted: c.edges_deleted,
                            properties_set: c.properties_set,
                            labels_added: c.labels_added,
                            labels_removed: c.labels_removed,
                            catalog_updates: c.catalog_updates,
                        }
                    },
                    statement_type: if cursor.is_catalog() {
                        StatementType::Catalog
                    } else {
                        match cursor.kind() {
                            StatementKind::Read => StatementType::Read,
                            StatementKind::Write => StatementType::Write,
                            StatementKind::ReadWrite => StatementType::ReadWrite,
                        }
                    },
                    gqlstatus: statuses.first().map_or(outcome, StatusObject::status),
                    statuses,
                    profile: cursor.profile(),
                };
                let r = match end {
                    End::Keep => Ok(None),
                    End::Auto | End::Commit => s.db.txs.commit_tx(t).map(Some),
                    End::Rollback => {
                        s.db.txs.abandon(t);
                        Ok(None)
                    }
                };
                if matches!(end, End::Commit | End::Rollback) {
                    s.clear(t);
                }
                if close {
                    s.close();
                }
                return r.map(|ts| Step::Done(Box::new(summary), ts));
            }
            Err(e) => {
                drop(tx);
                return Err(stop(s, t, end, e));
            }
        }
    }
}

/// The outcome of a step that read the contents of rows in `tx` as `r`: a
/// failure aborts the transaction, as one of the statement does. `before` is
/// what the thread had counted when the reading began.
fn contents_step(
    s: &SessionInner,
    t: &Arc<TxShared>,
    end: End,
    mut tx: InUse<'_>,
    p: &mut Progress,
    before: counters::Counts,
    r: Result<ContentBatch, Error>,
) -> Result<Step, Error> {
    let after = counters::current();
    p.hits += after.hits - before.hits;
    p.misses += after.misses - before.misses;
    p.peak = p.peak.max(tx.memory_held());
    match r {
        Ok(b) => Ok(Step::Rows(Rows::Read(Box::new(b)))),
        Err(e) => {
            tx.fail_active();
            drop(tx);
            Err(stop(s, t, end, e))
        }
    }
}

/// Ends the request's transaction after its statement failed with `e`,
/// when the request would have ended it, and returns `e`.
fn stop(s: &SessionInner, t: &Arc<TxShared>, end: End, e: Error) -> Error {
    if end != End::Keep {
        s.db.txs.abandon(t);
        s.clear(t);
    }
    e
}

impl ResultStream {
    /// Opens the request `gql` (module documentation); a statement without
    /// result columns runs to its end here.
    pub(crate) async fn start(
        s: &Arc<SessionInner>,
        gql: &str,
        params: Given,
        profiling: bool,
        via: Option<&Arc<TxShared>>,
    ) -> Result<ResultStream, Error> {
        let how = How {
            profiling,
            ..How::default()
        };
        ResultStream::start_in(s.acquire().await?, gql, params, via, how).await
    }

    /// [`ResultStream::start`] for a request that has the session's busy
    /// flag, of which the caller may keep a clone.
    pub(super) async fn start_in(
        busy: Busy,
        gql: &str,
        params: Given,
        via: Option<&Arc<TxShared>>,
        how: How,
    ) -> Result<ResultStream, Error> {
        let How {
            profiling,
            reader,
            remote,
        } = how;
        let s = &busy.session.clone();
        let span = tracing::info_span!(
            target: "lpg::query",
            "query",
            query = %gql,
            tx_metadata = tracing::field::Empty,
            principal = %s.principal,
            transaction_id = tracing::field::Empty,
        );
        tracing::info!(target: "lpg::query", parent: &span, "start");
        let started = Instant::now();
        let (text, via2) = (gql.to_string(), via.cloned());
        let status = busy.status.clone();
        // The texts that only end a transaction, as the calls of
        // [`super::Transaction`] do. One with a statement before its COMMIT
        // may wait for a lock, and on the reserved thread the commit of the
        // lock's holder would wait behind it for ever.
        let lane = if only_ends_transaction(gql) {
            Lane::End
        } else {
            Lane::Request
        };
        let work = threads::blocking_on(lane, move || {
            let mut o = open_request(&busy, &text, &params, profiling, via2.as_ref(), remote)
                .map_err(|e| of_request(&busy.session, &text, e))?;
            // Dropped unused, the statement and its transaction end before
            // the session is free.
            o.owned.busy = Some(busy);
            Ok(o)
        });
        let opened = stoppable(&s.db, &status, work).await.and_then(|r| r);
        let Opened {
            owned,
            close,
            only_rolls_back,
        } = match opened {
            Ok(o) => o,
            Err(e) => {
                record_failure(s, &span, &e);
                return Err(e);
            }
        };
        span.record("transaction_id", owned.tx.id);
        span.record("tx_metadata", tracing::field::debug(&*owned.tx.metadata));
        let has_ended = owned.cursor.is_none();
        let origin = match &owned.cursor {
            Some(c) => {
                let control = c.control();
                let schema = control.schema.clone();
                (control.operation, schema.unwrap_or_else(|| s.schema_path()))
            }
            None => (Operation::Transaction, s.schema_path()),
        };
        let columns: Vec<String> = owned.cursor.as_ref().map_or_else(Vec::new, |c| {
            c.columns().iter().map(|c| (*c).to_string()).collect()
        });
        let silent = columns.is_empty();
        let progress = Progress {
            #[cfg(test)]
            scan_rows: owned.cursor.as_ref().map_or(0, |c| c.scan_rows()),
            ..Progress::default()
        };
        let mut stream = ResultStream {
            pull: None,
            owned,
            lane,
            reader,
            session: s.clone(),
            columns,
            buffer: VecDeque::new(),
            close,
            only_rolls_back,
            done: false,
            summary: None,
            committed: None,
            progress,
            origin,
            span,
            started,
        };
        if has_ended {
            stream.owned.busy = None;
            stream.succeeded(Summary::of_rollback(), None);
        } else if silent {
            // With a reader, the end of an auto-commit statement waits
            // ([`Hold`]).
            while stream.pull().await?.is_some() && stream.reader.is_none() {}
        }
        Ok(stream)
    }

    /// The highest number of operators of a profiled statement that ran at
    /// once (NFR-PERF-007); 0 for a statement that is not profiled.
    #[cfg(test)]
    pub(crate) fn max_running(&self) -> usize {
        self.progress.max_running
    }

    /// The result column names.
    #[must_use]
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The next row, one value per column; `None` after the last.
    ///
    /// Dropping the future while a batch runs cancels the statement and
    /// aborts its transaction, the session's active one included, as
    /// [`Session::cancel`](super::Session::cancel) does, unless the commit
    /// of an auto-commit statement has begun, which then goes on. The
    /// session is busy (25N03) until the batch has stopped. The next call of
    /// `next` waits for that and returns how the statement ended: 25N14 for
    /// one that was cancelled; `None`, with the summary, for one whose
    /// commit succeeded, so its writes are stored; the statement's or the
    /// commit's error otherwise. A future that finds a row already read
    /// returns it at its first poll.
    ///
    /// # Errors
    ///
    /// The statement's errors (its transaction is then aborted); 51N66 for
    /// a row or byte limit, or when no thread can be created; 25N14 when
    /// cancelled, terminated or timed out;
    /// the commit's errors for an auto-commit statement, 08007 among them if
    /// its outcome is unknown, as for
    /// [`Transaction::commit`](super::Transaction::commit).
    pub async fn next(&mut self) -> Result<Option<Vec<Value>>, Error> {
        loop {
            if let Some(r) = self.buffer.pop_front() {
                return Ok(Some(r));
            }
            match self.pull().await? {
                Some(Rows::Plain(b)) => self.buffer.extend(b.rows().map(<[Value]>::to_vec)),
                Some(Rows::Read(_)) => unreachable!("only a ContentStream sets a reader"),
                None => return Ok(None),
            }
        }
    }

    /// The rows of the next pull, or of one that a dropped future left;
    /// `None` after the last, or once the statement has failed. Dropping the
    /// future does what [`ResultStream::next`] says.
    ///
    /// # Errors
    ///
    /// As [`ResultStream::next`]; with a reader, those of its reading.
    pub(super) async fn pull(&mut self) -> Result<Option<Rows>, Error> {
        if self.done {
            return Ok(None);
        }
        // `None` when a previous `next()` was dropped before it returned:
        // that cancelled the statement, unless it was committing.
        let busy = self.owned.busy.take();
        let starts = match &busy {
            Some(b) if self.pull.is_none() => {
                let cursor = self.owned.cursor.take();
                cursor.map(|c| self.start_pull(c, b.clone()))
            }
            _ => None,
        };
        match starts {
            Some(Ok(p)) => self.pull = Some(p),
            Some(Err(e)) => return Err(self.failed(e, busy)),
            None => {}
        }
        let Some(pull) = &mut self.pull else {
            let e = self.owned.tx.ended();
            return Err(self.failed(e, busy));
        };
        let status = self.owned.tx.status.clone();
        let pulled = stoppable(&self.session.db, &status, pull.done()).await;
        self.pull = None;
        let (cursor, reader, p, r) = match pulled {
            Ok(x) => x,
            // The batch panicked, which ended its transaction.
            Err(e) => return Err(self.failed(e, busy)),
        };
        self.reader = reader;
        self.progress = p;
        // The statement of an abandoned pull ended its transaction, or
        // was cancelled with it.
        let ended = self.owned.end != End::Keep && matches!(r, Ok(Step::Done(..)));
        if busy.is_none() && r.is_ok() && !ended {
            self.owned.cursor = cursor;
            let e = self.owned.tx.ended();
            return Err(self.failed(e, None));
        }
        match r {
            Ok(Step::Rows(rows)) => {
                self.owned.cursor = cursor;
                self.owned.busy = busy;
                Ok(Some(rows))
            }
            Ok(Step::Done(summary, committed)) => {
                self.succeeded(*summary, committed);
                Ok(None)
            }
            Err(e) => {
                self.ended();
                record_failure(&self.session, &self.span, &e);
                Err(e)
            }
        }
    }

    /// Starts the pull of a batch from `cursor`, on a thread that keeps the
    /// session busy until it ends.
    ///
    /// # Errors
    ///
    /// 51N66 if no thread is to be had; the statement cannot go on then, so
    /// its transaction is aborted.
    fn start_pull(&mut self, mut cursor: Kept, busy: Busy) -> Result<Reply<Pulled>, Error> {
        let (t, end, close) = (self.owned.tx.clone(), self.owned.end, self.close);
        let only_rolls_back = self.only_rolls_back;
        let mut reader = self.reader.take();
        let mut p = self.progress;
        let (operation, schema) = self.origin.clone();
        let started = threads::start(self.lane, move || {
            let r = match step(
                &busy.session,
                &t,
                (&mut cursor, reader.as_deref_mut()),
                end,
                close,
                &mut p,
            ) {
                // It has ended its transaction, as it was asked to.
                Err(e) if only_rolls_back && fails_as_aborted(&t, &e) => {
                    Ok(Step::Done(Box::new(Summary::of_rollback()), None))
                }
                r => r.map_err(|e| e.within(operation, &schema, cursor.warnings())),
            };
            // The caller may be gone: a cursor that is of no more use is
            // dropped before the session is free.
            let more = matches!(r, Ok(Step::Rows(_))) && t.status.reason().is_none();
            (more.then_some(cursor), reader, p, r)
        });
        started.inspect_err(|_| {
            if end == End::Keep
                && let Ok(mut tx) = self.session.db.txs.checkout(&self.owned.tx)
            {
                tx.fail_active();
            }
        })
    }

    /// The statement has ended, and its transaction if the request ends it:
    /// nothing is left for the drop of the stream, which takes no lock then.
    fn ended(&mut self) {
        self.done = true;
        self.owned.end = End::Keep;
    }

    /// The statement has succeeded with `summary`.
    fn succeeded(&mut self, mut summary: Summary, committed: Option<u64>) {
        self.ended();
        let (operation, schema) = &self.origin;
        for s in &mut summary.statuses {
            s.record.operation = *operation;
            s.record.schema = Some(schema.clone());
        }
        self.committed = committed;
        self.summary = Some(summary);
        self.record_success();
    }

    /// Ends the stream, whose statement did not end by itself, with `e`;
    /// `busy` is the session's flag, if the stream still has it.
    fn failed(&mut self, e: Error, busy: Option<Busy>) -> Error {
        self.owned.busy = busy;
        self.owned.let_go();
        self.ended();
        let e = e.within(self.origin.0, &self.origin.1, &[]);
        record_failure(&self.session, &self.span, &e);
        e
    }

    /// The statement's transaction and its database: between two pulls no
    /// batch holds it, so a query-result export reads the contents of the
    /// nodes and edges of a row in it ([`crate::ops::bulk::export`]).
    pub(crate) fn shared(&self) -> (&DbInner, &Arc<TxShared>) {
        (&self.session.db, &self.owned.tx)
    }

    /// The summary, once the last row is pulled.
    #[must_use]
    pub fn summary(&self) -> Option<&Summary> {
        self.summary.as_ref()
    }

    /// The timestamp of the commit that ended the statement, or of the
    /// snapshot of its transaction if that wrote nothing: what a bookmark
    /// names (TS-22 Bookmarks). `None` until the summary is available, and for
    /// a statement whose end committed nothing: one of an explicit transaction
    /// that goes on, or a `ROLLBACK`.
    #[cfg_attr(
        not(any(test, feature = "bolt")),
        allow(dead_code, reason = "only the Bolt server endpoint calls it")
    )]
    pub(crate) fn commit_timestamp(&self) -> Option<u64> {
        self.committed
    }

    /// The reader, while no pull has it and the statement goes on.
    pub(super) fn reader_mut(&mut self) -> Option<&mut Reader> {
        if self.done {
            return None;
        }
        self.reader.as_deref_mut()
    }

    /// The reader, while no pull has it, also once the statement has ended.
    #[cfg(feature = "bolt")]
    pub(super) fn reader(&self) -> Option<&Reader> {
        self.reader.as_deref()
    }

    fn record_success(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let sink = &self.session.db.sink;
        sink.counter(query_execution::SUCCESS, 1);
        sink.histogram(query_execution::LATENCY_MILLIS, ms);
        tracing::info!(
            target: "lpg::query",
            parent: &self.span,
            elapsed_ms = ms,
            peak_memory_bytes = self.progress.peak,
            buffer_hits = self.progress.hits,
            buffer_misses = self.progress.misses,
            "success"
        );
    }

    /// Rows produced by the statement's scans so far (FR-API-010 checks).
    #[cfg(test)]
    pub(crate) fn scan_rows(&self) -> u64 {
        self.progress.scan_rows
    }

    /// The identifier of the statement's transaction.
    #[cfg(test)]
    pub(crate) fn transaction_id(&self) -> u64 {
        self.owned.tx.id
    }
}

/// Counts and reports a failed request.
fn record_failure(s: &SessionInner, span: &tracing::Span, e: &Error) {
    s.db.sink.counter(query_execution::FAILURE, 1);
    tracing::info!(
        target: "lpg::query",
        parent: span,
        gqlstatus = e.code(),
        message = e.message(),
        "fail"
    );
}
