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
//! ended; the session's explicit transaction stays active.
//!
//! The thread that ran the last batch, or a batch that failed or whose
//! statement was stopped, drops the cursor before it returns: what a stream
//! keeps after its end is its rows' names and its summary.

use std::collections::VecDeque;
use std::time::Instant;

use super::database::{DbInner, TxShared};
use super::session::{Busy, Owned, SessionInner, open_request, stoppable};
use super::threads::{self, Lane, Reply};
use crate::error::Error;
use crate::gqlstatus::{GqlStatus, codes};
use crate::obs::names::query_execution;
use crate::query::bound::StatementKind;
use crate::query::exec::{Batch, Cursor};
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
    pub gqlstatus: GqlStatus,
    /// The profiled plan (PROFILE only).
    pub profile: Option<Description>,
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
    Rows(Batch),
    Done(Box<Summary>),
}

/// What a pull returns from its thread: the cursor, unless the statement
/// has ended, its progress and its outcome.
type Pulled = (Option<Cursor>, Progress, Result<Step, Error>);

/// The rows of a statement (FR-API-010).
///
/// Dropping a stream before its last row releases the statement's memory
/// and aborts the transaction of an auto-commit statement; the session's
/// active transaction goes on.
pub struct ResultStream {
    // Dropped in this order: the cursor's memory, then the transaction the
    // request must end, then the session's busy flag.
    cursor: Option<Cursor>,
    /// The pull that runs, or whose outcome a dropped `next()` did not
    /// take.
    pull: Option<Reply<Pulled>>,
    owned: Owned,
    busy: Option<Busy>,
    session: Arc<SessionInner>,
    columns: Vec<String>,
    buffer: VecDeque<Vec<Value>>,
    close: bool,
    done: bool,
    summary: Option<Summary>,
    progress: Progress,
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
    cursor: &mut Cursor,
    end: End,
    close: bool,
    p: &mut Progress,
) -> Result<Step, Error> {
    let silent = cursor.columns().is_empty();
    loop {
        let mut tx = match s.db.checkout(t) {
            Ok(tx) => tx,
            Err(e) => return Err(stop(s, t, end, e)),
        };
        let before = counters::current();
        let r = cursor.next_batch(&mut tx);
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
                p.bytes += b.rows().flat_map(|r| r.iter()).map(value_size).sum::<u64>();
                let lim = t.limits;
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
                return Ok(Step::Rows(b));
            }
            Ok(None) => {
                drop(tx);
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
                    gqlstatus: if silent {
                        codes::C00001
                    } else if p.rows == 0 {
                        codes::C02000
                    } else {
                        codes::C00000
                    },
                    profile: cursor.profile(),
                };
                let r = match end {
                    End::Keep => Ok(()),
                    End::Auto | End::Commit => s.db.commit_tx(t),
                    End::Rollback => {
                        s.db.abandon(t);
                        Ok(())
                    }
                };
                if matches!(end, End::Commit | End::Rollback) {
                    s.clear(t);
                }
                if close {
                    s.close();
                }
                return r.map(|()| Step::Done(Box::new(summary)));
            }
            Err(e) => {
                drop(tx);
                return Err(stop(s, t, end, e));
            }
        }
    }
}

/// Ends the request's transaction after its statement failed with `e`,
/// when the request would have ended it, and returns `e`.
fn stop(s: &SessionInner, t: &Arc<TxShared>, end: End, e: Error) -> Error {
    if end != End::Keep {
        s.db.abandon(t);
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
        ResultStream::start_in(s.acquire()?, gql, params, profiling, via).await
    }

    /// [`ResultStream::start`] for a request that has the session's busy
    /// flag, of which the caller may keep a clone.
    pub(crate) async fn start_in(
        busy: Busy,
        gql: &str,
        params: Given,
        profiling: bool,
        via: Option<&Arc<TxShared>>,
    ) -> Result<ResultStream, Error> {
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
        // The two texts that end a transaction, as the calls of
        // [`super::Transaction`] do.
        let ends = ["COMMIT", "ROLLBACK"]
            .iter()
            .any(|k| gql.trim().eq_ignore_ascii_case(k));
        let lane = if ends { Lane::End } else { Lane::Request };
        let work = threads::blocking_on(lane, move || {
            // Dropped unused, the statement and its transaction end before
            // the session is free.
            open_request(&busy, &text, &params, profiling, via2.as_ref()).map(|o| (o, busy))
        });
        let opened = stoppable(&s.db, &status, work).await.and_then(|r| r);
        let (o, busy) = match opened {
            Ok(x) => x,
            Err(e) => {
                record_failure(s, &span, &e);
                return Err(e);
            }
        };
        span.record("transaction_id", o.owned.tx.id);
        span.record("tx_metadata", tracing::field::debug(&*o.owned.tx.metadata));
        let columns = o
            .cursor
            .columns()
            .iter()
            .map(|c| (*c).to_string())
            .collect();
        let silent = o.cursor.columns().is_empty();
        let progress = Progress {
            #[cfg(test)]
            scan_rows: o.cursor.scan_rows(),
            ..Progress::default()
        };
        let mut stream = ResultStream {
            cursor: Some(o.cursor),
            pull: None,
            owned: o.owned,
            busy: Some(busy),
            session: s.clone(),
            columns,
            buffer: VecDeque::new(),
            close: o.close,
            done: false,
            summary: None,
            progress,
            span,
            started,
        };
        if silent {
            stream.next().await?;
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
    /// the commit's errors for an auto-commit statement.
    pub async fn next(&mut self) -> Result<Option<Vec<Value>>, Error> {
        loop {
            if let Some(r) = self.buffer.pop_front() {
                return Ok(Some(r));
            }
            if self.done {
                return Ok(None);
            }
            // `None` when a previous `next()` was dropped before it returned:
            // that cancelled the statement, unless it was committing.
            let busy = self.busy.take();
            if self.pull.is_none()
                && let (Some(cursor), Some(busy)) = (self.cursor.take(), &busy)
            {
                match self.start_pull(cursor, busy.clone()) {
                    Ok(p) => self.pull = Some(p),
                    Err(e) => return Err(self.failed(e)),
                }
            }
            let Some(pull) = &mut self.pull else {
                let e = self.owned.tx.ended();
                return Err(self.failed(e));
            };
            let status = self.owned.tx.status.clone();
            let pulled = stoppable(&self.session.db, &status, pull.done()).await;
            self.pull = None;
            let (cursor, p, r) = match pulled {
                Ok(x) => x,
                // The batch panicked, which ended its transaction.
                Err(e) => return Err(self.failed(e)),
            };
            self.progress = p;
            // The statement of an abandoned pull ended its transaction, or
            // was cancelled with it.
            let ended = self.owned.end != End::Keep && matches!(r, Ok(Step::Done(_)));
            if busy.is_none() && r.is_ok() && !ended {
                drop(cursor);
                let e = self.owned.tx.ended();
                return Err(self.failed(e));
            }
            match r {
                Ok(Step::Rows(b)) => {
                    self.cursor = cursor;
                    self.busy = busy;
                    self.buffer.extend(b.rows().map(<[Value]>::to_vec));
                }
                Ok(Step::Done(summary)) => {
                    self.done = true;
                    self.summary = Some(*summary);
                    self.record_success();
                    return Ok(None);
                }
                Err(e) => {
                    self.done = true;
                    record_failure(&self.session, &self.span, &e);
                    return Err(e);
                }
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
    fn start_pull(&self, mut cursor: Cursor, busy: Busy) -> Result<Reply<Pulled>, Error> {
        let (t, end, close) = (self.owned.tx.clone(), self.owned.end, self.close);
        let mut p = self.progress;
        let lane = match end {
            End::Commit | End::Rollback => Lane::End,
            End::Auto | End::Keep => Lane::Request,
        };
        let started = threads::start(lane, move || {
            let r = step(&busy.session, &t, &mut cursor, end, close, &mut p);
            // The caller may be gone: a cursor that is of no more use is
            // dropped before the session is free.
            let more = matches!(r, Ok(Step::Rows(_))) && t.status.reason().is_none();
            (more.then_some(cursor), p, r)
        });
        started.inspect_err(|_| {
            if end == End::Keep
                && let Ok(mut tx) = self.session.db.checkout(&self.owned.tx)
            {
                tx.fail_active();
            }
        })
    }

    /// Ends the stream, whose statement did not end by itself, with `e`.
    fn failed(&mut self, e: Error) -> Error {
        self.done = true;
        let e = stop(&self.session, &self.owned.tx, self.owned.end, e);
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
