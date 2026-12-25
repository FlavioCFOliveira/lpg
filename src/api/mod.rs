//! The public asynchronous API ([TS-02], `interfaces.md` "Public API
//! shape"; rmp #47 to #51).
//!
//! * [`Database`]: create, open, close with a timeout, sessions, the
//!   procedure and function registry, backup, restore, migration and the
//!   integrity check. A cheap clone of one engine.
//! * [`Session`]: GQL requests ([`Session::execute`]), transactions
//!   ([`Session::begin`]), EXPLAIN and PROFILE, cancellation, limits, the
//!   transaction list and termination, and the management of indexes,
//!   constraints and directories (FR-API-004, FR-CAT-005).
//! * [`Transaction`]: the session's active transaction through the API;
//!   GQL `START TRANSACTION`, `COMMIT` and `ROLLBACK` act on the same one
//!   (FR-GQL-005).
//! * [`ResultStream`]: one row per `next().await` (FR-API-010), then a
//!   [`Summary`].
//!
//! **Boundary** (TS-02): the engine is synchronous. Every request, and
//! every pull of a result batch, moves the work to a thread of the crate's
//! own pool, which runs one batch of at most 1 024
//! rows and returns; no thread is held while the caller does not pull. A
//! transaction owns what it uses (TS-02 "Owned transactions"), so it and
//! the statement's cursor move into the closure. The caller's `tracing`
//! dispatcher goes with it, so events of the blocking part reach the
//! caller's subscriber. Turso's Rust binding (R-TURSO @ `8cc059b`
//! `bindings/rust/src/{rows,connection,transaction}.rs`) and neo4rs's
//! `RowStream::next` were studied; nothing is copied.
//!
//! **Threads** (TS-02; rmp #410). A request that waits for a lock keeps its
//! thread, and only another request, the holder's commit or rollback, ends
//! that wait. On a bounded pool shared with the application the waiters can
//! take every thread, and the holder's request then waits for one behind
//! them for ever. So the pool is the crate's own and has no bound: a
//! request at work has a thread, as each PostgreSQL session has a process
//! (`src/backend/postmaster/launch_backend.c`) and each connection of
//! sqlx-sqlite (`sqlx-sqlite/src/connection/worker.rs`) and tokio-rusqlite
//! (`src/lib.rs`) has a thread. tokio's documentation gives the same
//! warning for `spawn_blocking`: a task that waits for others can exhaust
//! the pool. A request for which the system gives no thread fails (51N66);
//! a commit, a rollback and `close` then run on threads kept for them
//! ([`threads`]).
//!
//! **Runtimes.** The futures of this module need no runtime of a particular
//! kind, and no time driver: the crate has a thread of its own for the time
//! limits. The futures of the application's authoriser run with the
//! caller's tokio runtime as the current one, if there is one.
//!
//! **Dropped futures** (rmp #390, #425). A request whose future is dropped
//! is cancelled, as [`Session::cancel`] does, unless its commit has begun.
//! The calls that only end something, or that work on the whole database
//! ([`Transaction::commit`], [`Transaction::rollback`],
//! [`Database::close`], [`Database::backup`] and the others of
//! [`Database`]), go on to their end once polled. The session of an
//! abandoned call stays busy (25N03) until its work has stopped.
//!
//! **Drops** (rmp #409). Dropping a handle takes only locks that are held for
//! a few instructions, none of them while the application's code runs, and
//! leaves what may take long to a thread of the crate ([`threads`]). The
//! exception is the last handle of a database that was not closed
//! ([`Database`]).
//!
//! [TS-02]: ../../docs/technical-spec/architecture.md

#[cfg_attr(
    not(any(test, feature = "bolt")),
    allow(dead_code, reason = "only the Bolt server endpoint uses it")
)]
pub(crate) mod contents;
mod database;
mod external;
mod session;
mod stream;
#[cfg(test)]
mod tests;
mod threads;

pub use database::{DEFAULT_CLOSE_TIMEOUT, Database, IntegrityReport, Options};
pub use external::GraphTypeResolver;
pub use session::{
    ConstraintKind, Entity, IndexKind, Limits, Session, Transaction, TransactionInfo,
    TransactionOptions, TypeSpec,
};
#[cfg(feature = "bolt")]
pub(crate) use session::{Place, Remote};
pub use stream::{Counters, ResultStream, StatementType, Summary};
#[cfg(any(test, feature = "bench", feature = "bolt"))]
pub(crate) use threads::blocking;
pub(crate) use threads::dispose;
#[cfg(test)]
pub(crate) use threads::{PANIC_TIME_LIMIT, most_threads};

use std::collections::BTreeMap;

use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// The parameters of a request, by name without `$` (IW006).
pub type Parameters = BTreeMap<String, Value>;

/// An internal failure (50N00).
pub(crate) fn internal(what: &str) -> Error {
    Error::new(codes::C50N00, format!("internal error: {what}"))
}

/// The error of any call after `close` (08N09, `interfaces.md`).
pub(crate) fn closed_error() -> Error {
    Error::new(
        codes::C08N09,
        "database unavailable: the database is closed",
    )
}
