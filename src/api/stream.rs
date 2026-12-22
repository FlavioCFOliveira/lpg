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

use std::collections::VecDeque;
use std::time::Instant;

use super::database::{DbInner, TxShared};
use super::session::{Busy, Owned, SessionInner, open_request, stoppable};
use super::{Parameters, blocking};
use crate::error::Error;
use crate::gqlstatus::{GqlStatus, codes};
use crate::obs::names::query_execution;
use crate::query::bound::StatementKind;
use crate::query::exec::{Batch, Cursor};
use crate::query::plan::Description;
use crate::storage::counters;
use crate::sync::Arc;
use crate::types::Value;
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
}

/// The outcome of one blocking step.
enum Step {
    Rows(Batch),
    Done(Box<Summary>),
}

/// The rows of a statement (FR-API-010).
///
/// Dropping a stream before its last row releases the statement's memory
/// and aborts the transaction of an auto-commit statement; the session's
/// active transaction goes on.
pub struct ResultStream {
    // Dropped in this order: the cursor's memory, then the transaction the
    // request must end, then the session's busy flag.
    cursor: Option<Cursor>,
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
        params: Parameters,
        profiling: bool,
        via: Option<&Arc<TxShared>>,
    ) -> Result<ResultStream, Error> {
        let params = crate::types::limits::Given(params);
        let busy = s.acquire()?;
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
        let work = blocking(move || {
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
        span.record("tx_metadata", tracing::field::debug(&o.owned.tx.metadata));
        let columns = o
            .cursor
            .columns()
            .iter()
            .map(|c| (*c).to_string())
            .collect();
        let silent = o.cursor.columns().is_empty();
        let mut stream = ResultStream {
            cursor: Some(o.cursor),
            owned: o.owned,
            busy: Some(busy),
            session: s.clone(),
            columns,
            buffer: VecDeque::new(),
            close: o.close,
            done: false,
            summary: None,
            progress: Progress::default(),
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
    /// of an auto-commit statement has begun; the stream then returns 25N14
    /// and the session is busy (25N03) until the batch has stopped. A
    /// future that finds a row already read returns it at its first poll.
    ///
    /// # Errors
    ///
    /// The statement's errors (its transaction is then aborted); 51N66 for
    /// a row or byte limit; 25N14 when cancelled, terminated or timed out;
    /// the commit's errors for an auto-commit statement.
    pub async fn next(&mut self) -> Result<Option<Vec<Value>>, Error> {
        loop {
            if let Some(r) = self.buffer.pop_front() {
                return Ok(Some(r));
            }
            if self.done {
                return Ok(None);
            }
            let (Some(cursor), Some(busy)) = (self.cursor.take(), self.busy.take()) else {
                // A previous `next()` was dropped before it returned: its
                // batch was lost with its cursor.
                self.done = true;
                let t = &self.owned.tx;
                let e = stop(&self.session, t, self.owned.end, t.ended());
                record_failure(&self.session, &self.span, &e);
                return Err(e);
            };
            let (t, end, close) = (self.owned.tx.clone(), self.owned.end, self.close);
            let mut p = self.progress;
            let status = t.status.clone();
            let work = blocking(move || {
                let mut c = cursor;
                let r = step(&busy.session, &t, &mut c, end, close, &mut p);
                // The caller may be gone: the cursor is then dropped
                // before the session is free.
                (c, p, r, busy)
            });
            let (c, p, r, busy) = match stoppable(&self.session.db, &status, work).await {
                Ok(x) => x,
                Err(e) => {
                    // The batch panicked, which ended its transaction.
                    self.done = true;
                    let e = stop(&self.session, &self.owned.tx, end, e);
                    record_failure(&self.session, &self.span, &e);
                    return Err(e);
                }
            };
            self.cursor = Some(c);
            self.busy = Some(busy);
            self.progress = p;
            match r {
                Ok(Step::Rows(b)) => {
                    self.buffer.extend(b.rows().map(<[Value]>::to_vec));
                }
                Ok(Step::Done(summary)) => {
                    self.done = true;
                    self.summary = Some(*summary);
                    self.record_success();
                    self.busy = None;
                    return Ok(None);
                }
                Err(e) => {
                    self.done = true;
                    record_failure(&self.session, &self.span, &e);
                    self.busy = None;
                    return Err(e);
                }
            }
        }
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
        self.cursor.as_ref().map_or(0, Cursor::scan_rows)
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
