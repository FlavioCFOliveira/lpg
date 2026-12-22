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
//! the pool.
//!
//! **Dropped futures** (rmp #390, #425). A request whose future is dropped
//! is cancelled, as [`Session::cancel`] does, unless its commit has begun.
//! The calls that only end something, or that work on the whole database
//! ([`Transaction::commit`], [`Transaction::rollback`],
//! [`Database::close`], [`Database::backup`] and the others of
//! [`Database`]), go on to their end once polled. The session of an
//! abandoned call stays busy (25N03) until its work has stopped.
//!
//! [TS-02]: ../../docs/technical-spec/architecture.md

mod database;
mod session;
mod stream;
#[cfg(test)]
mod tests;

pub use database::{DEFAULT_CLOSE_TIMEOUT, Database, IntegrityReport, Options};
pub use session::{
    ConstraintKind, Entity, IndexKind, Limits, Session, Transaction, TransactionInfo,
    TransactionOptions, TypeSpec,
};
pub use stream::{Counters, ResultStream, StatementType, Summary};

use std::collections::BTreeMap;
use std::sync::LazyLock;

use tokio::runtime::{Builder, Handle, Runtime};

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

/// The threads the crate's synchronous work runs on (module documentation,
/// "Threads"; rmp #410): the blocking pool of a runtime of the crate's own,
/// which runs nothing else. A thread ends after 10 seconds without work
/// (tokio's default `thread_keep_alive`).
static THREADS: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_current_thread()
        .thread_name("lpg-request")
        // One thread for each request at work; tokio counts them itself.
        .max_blocking_threads(usize::MAX)
        // The deepest plan runs on it (TS-20 Plan depth, rmp #382).
        .thread_stack_size(crate::query::plan::REQUEST_STACK)
        .build()
});

/// Runs `f` on a thread of [`THREADS`], with the caller's `tracing`
/// dispatcher and the caller's tokio runtime as the current one, so that a
/// time limit's timer and the authoriser's futures run there.
///
/// Dropping the returned future does not stop `f`: a request that must
/// stop runs under [`session::StopOnDrop`].
///
/// # Errors
///
/// 50N00 if `f` panicked, or if the pool's runtime cannot be made.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    let d = tracing::dispatcher::get_default(Clone::clone);
    // The algorithm trace of the caller's thread (rmp #71, test only):
    // every pooled thread adopts the caller's, or none.
    #[cfg(test)]
    let sink = crate::algo::trace::current();
    let runtime = Handle::try_current().ok();
    let threads = THREADS
        .as_ref()
        .map_err(|e| internal(&format!("the request threads: {e}")))?;
    let task = threads.spawn_blocking(move || {
        let _runtime = runtime.as_ref().map(Handle::enter);
        #[cfg(test)]
        crate::algo::trace::adopt(sink);
        tracing::dispatcher::with_default(&d, f)
    });
    task.await
        .map_err(|_| internal("a statement's thread panicked"))
}
