//! [`Database`]: one open database, a cheap clone of one engine (TS-02).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use super::session::{Limits, Session};
use super::threads::{self, Lane, blocking};
use super::{Parameters, closed_error};
use crate::auth::{self, Action, Authoriser, Object, Request};
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, Kind, TokenKind};
use crate::error::Error;
use crate::obs::MetricsSink;
use crate::obs::names::{data_counts, transactions};
use crate::proc::{
    Body, Function, Host, Parameter, ReadProcedure, Registry, Routine, Signature, WriteProcedure,
};
use crate::storage::Storage;
use crate::storage::engine::{Engine, Tuning};
use crate::storage::error::Error as StorageError;
use crate::storage::spill::temp::TempPlan;
use crate::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use crate::tx::cursor::ScanMode;
use crate::tx::lock::LockTable;
use crate::tx::status::{Reason, Status};
use crate::tx::{Isolation, Transaction};
use crate::types::limits::Given;
use crate::types::{DayToSecond, Value, ZonedDateTime};

/// The default timeout of [`Database::close`]: 10 seconds, Neo4j's
/// `db.shutdown_transaction_end_timeout` (FR-DB-008).
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// The application's abstractions for one database handle.
#[derive(Clone)]
pub struct Options {
    /// Authorises every catalog and data action (ABS-002, FR-AUTH-001).
    pub authoriser: Arc<dyn Authoriser>,
    /// Receives the database's metrics (ABS-004); `None` discards them.
    pub metrics: Option<Arc<dyn MetricsSink>>,
    /// The directories of temporary files (spill files, FR-LIM-008), in
    /// the order they are used: a file continues in the next directory
    /// when one has no room (`ENOSPC` or a quota's `EDQUOT`). `None`, the
    /// default, detects them: the RAM-backed file systems (tmpfs, ramfs)
    /// the process can write, within their free space and the process's
    /// memory cgroup, less a reserve; then a temporary directory on a
    /// solid-state device when the database is on a rotational one; then
    /// the database's `tmp` subfolder. Used with any storage whose
    /// [`crate::storage::Storage::allows_temp_locations`] returns `true`:
    /// the crate's [`crate::storage::FsStorage`], or a wrapper of it that
    /// forwards that call. Another storage keeps its temporary files in
    /// the database's `tmp` subfolder. In each directory the files live
    /// in a subfolder private to the process and the database, named
    /// `lpg-<dev>-<ino>.<pid>`: the device and inode numbers of the
    /// database directory, in hexadecimal, and the process identifier.
    ///
    /// The subfolder is removed when the database closes or is dropped. A
    /// process that is killed leaves it, with its files; the next open of
    /// the same database removes it from the directories that open uses
    /// or detects. When the database is deleted instead, nothing removes
    /// it: delete a subfolder of that form whose process `<pid>` no longer
    /// runs. The files in it hold data of the database and are readable by
    /// the process's user only.
    pub temp_dirs: Option<Vec<PathBuf>>,
}

impl Options {
    /// Options with `authoriser` and no metrics sink.
    #[must_use]
    pub fn new(authoriser: Arc<dyn Authoriser>) -> Options {
        Options {
            authoriser,
            metrics: None,
            temp_dirs: None,
        }
    }

    /// The options with `dirs` as the directories of temporary files, in
    /// order ([`Options::temp_dirs`]).
    #[must_use]
    pub fn with_temp_dirs(mut self, dirs: Vec<PathBuf>) -> Options {
        self.temp_dirs = Some(dirs);
        self
    }

    fn temp(&self) -> TempPlan {
        TempPlan::with_dirs(self.temp_dirs.clone())
    }

    /// The options with `sink` as the metrics sink.
    #[must_use]
    pub fn with_metrics(mut self, sink: Arc<dyn MetricsSink>) -> Options {
        self.metrics = Some(sink);
        self
    }

    fn sink(&self) -> Arc<dyn MetricsSink> {
        self.metrics
            .clone()
            .unwrap_or_else(|| Arc::new(NullSink) as Arc<dyn MetricsSink>)
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("metrics", &self.metrics.is_some())
            .field("temp_dirs", &self.temp_dirs)
            .finish_non_exhaustive()
    }
}

/// The sink of a database opened without one.
struct NullSink;

impl MetricsSink for NullSink {
    fn counter(&self, _: &'static str, _: u64) {}
    fn gauge(&self, _: &'static str, _: u64) {}
    fn histogram(&self, _: &'static str, _: u64) {}
}

/// The result of [`Database::check_integrity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityReport {
    /// Every problem found; empty when the database is intact.
    pub problems: Vec<String>,
}

impl IntegrityReport {
    /// Whether no problem was found.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// An open database (FR-DB-002): a cheap clone of one engine. `close`
/// acts on the engine; afterwards every clone fails with 08N09. Dropping
/// the last clone, and every session made from it, without `close` stops
/// the engine without a final checkpoint, which the next open treats as a
/// crash (FR-DB-009).
///
/// **The handle is an administrative capability.** Its methods have no
/// principal and ask the [`Authoriser`] nothing (FR-AUTH-004): whoever
/// holds it can back up, restore, migrate, check and close the database,
/// register routines, list them, and open a session of any principal. Give
/// it only to code trusted to administer the database, and a [`Session`] to
/// the rest: every action of a session is authorised.
#[derive(Clone)]
pub struct Database {
    pub(crate) inner: Arc<DbInner>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("location", &self.inner.location)
            .finish_non_exhaustive()
    }
}

/// The error of an open, create or restore: corruption found at open is
/// 51N40 (`interfaces.md`).
fn open_error(e: &StorageError) -> Error {
    Error::new(e.open_gqlstatus(), e.to_string())
}

impl Database {
    /// Creates a database at `location`, an existing directory, and opens
    /// it (FR-DB-003). `memory_cap` bounds the memory the database accounts
    /// for (FR-LIM-003). `owner` is recorded as the owner of the default
    /// schema `/public` and default graph `/public/lpg`; it is required and
    /// has no default (FR-DB-005). No authorisation request is made
    /// (FR-AUTH-001).
    ///
    /// Dropping the future once it was polled does not stop the creation:
    /// the database is created, then closed without a checkpoint, as when
    /// its last handle is dropped.
    ///
    /// # Errors
    ///
    /// 42N11 if the location holds a database; 22N11 for a cap too small
    /// or an empty owner; 51N40 if another handle holds the location; 51N66
    /// if the threads a database needs cannot be created; 50N00 for I/O
    /// errors.
    pub async fn create(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        owner: &str,
        options: Options,
    ) -> Result<Database, Error> {
        threads::reserve()?;
        let (loc, owner_s, sink) = (location.to_path_buf(), owner.to_string(), options.sink());
        let temp = options.temp();
        let engine = blocking(move || {
            Engine::create_with(
                &loc,
                storage,
                memory_cap,
                &owner_s,
                sink,
                Tuning::default(),
                &temp,
            )
        })
        .await?
        .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }

    /// Opens the database at `location` (FR-DB-004, FR-DB-006, FR-DB-007).
    ///
    /// Dropping the future once it was polled does not stop the open: the
    /// database is recovered if it must be, then closed, as when its last
    /// handle is dropped.
    ///
    /// # Errors
    ///
    /// 22N51 if the location holds no database; 51N40 if it is open
    /// elsewhere, needs migration, has a newer format or is corrupt; 51N66 if
    /// the threads a database needs cannot be created; 50N00 for I/O errors.
    pub async fn open(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        options: Options,
    ) -> Result<Database, Error> {
        threads::reserve()?;
        let (loc, sink, temp) = (location.to_path_buf(), options.sink(), options.temp());
        let engine = blocking(move || {
            Engine::open_with(&loc, storage, memory_cap, sink, Tuning::default(), &temp)
        })
        .await?
        .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }

    /// Restores the backup at `artefact` into `target`, a location that
    /// holds no database, and opens it (FR-OPS-002, FR-OPS-009). Backup and
    /// restore are API calls only (FR-OPS-010).
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// Dropping the future once it was polled does not stop the restore:
    /// the restored database is then closed, as when its last handle is
    /// dropped.
    ///
    /// # Errors
    ///
    /// 42N11 if `target` holds a database; 51N41 for an incomplete backup;
    /// 51N40 for another format or a corrupt artefact; 51N66 if the threads a
    /// database needs cannot be created; 50N00 for I/O errors.
    pub async fn restore(
        artefact: &Path,
        target: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        options: Options,
    ) -> Result<Database, Error> {
        threads::reserve()?;
        let (a, t, sink) = (artefact.to_path_buf(), target.to_path_buf(), options.sink());
        let temp = options.temp();
        let engine = blocking(move || {
            crate::ops::restore::restore_with(
                &a,
                &t,
                storage,
                memory_cap,
                sink,
                Tuning::default(),
                &temp,
            )
        })
        .await?
        .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }

    /// Migrates the closed database at `location` to the current format
    /// (FR-OPS-004). Returns whether it changed anything.
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// Dropping the future once it was polled does not stop the migration.
    ///
    /// # Errors
    ///
    /// 51N41 if the database was not closed cleanly or no migration path
    /// exists; 51N40 if it is open elsewhere; 50N00 for I/O errors.
    pub async fn migrate(location: &Path, storage: Arc<dyn Storage>) -> Result<bool, Error> {
        let loc = location.to_path_buf();
        blocking(move || crate::ops::migrate::migrate(&loc, &*storage))
            .await?
            .map(|m| m.is_some())
            .map_err(|e| open_error(&e))
    }

    /// The database of the open engine `engine`.
    pub(crate) fn wrap(engine: Engine, options: Options) -> Database {
        let core = engine.core_arc();
        let (location, sink) = (core.location.clone(), core.sink.clone());
        let locks = core.mvcc.locks.clone();
        drop(core);
        Database {
            inner: Arc::new(DbInner {
                location,
                sink,
                locks,
                engine: RwLock::new(Some(engine)),
                phase: AtomicU32::new(OPEN),
                auth: options.authoriser,
                registry: Arc::new(RwLock::new(Registry::with_builtins())),
                txs: Mutex::new(BTreeMap::new()),
                txs_changed: Condvar::new(),
                next_tx: AtomicU64::new(1),
            }),
        }
    }

    /// Opens a session of `principal`, trusted and not authenticated
    /// (FR-SES-001), with the home schema and home graph at the given
    /// paths, or the defaults `/public` and `/public/lpg` (FR-SES-002). Its
    /// time zone is UTC (FR-SES-003).
    ///
    /// Asks the authoriser nothing, for any principal: the handle is an
    /// administrative capability ([`Database`]). The session's own requests
    /// are authorised under `principal`.
    ///
    /// Dropping the future opens no session.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`; 22N51 if a home path names no schema or graph.
    pub async fn session(
        &self,
        principal: &str,
        home_schema: Option<&str>,
        home_graph: Option<&str>,
    ) -> Result<Session, Error> {
        self.inner.check_open()?;
        let db = self.inner.clone();
        let (hs, hg) = (
            home_schema.map(str::to_string),
            home_graph.map(str::to_string),
        );
        let (schema, graph) = blocking(move || -> Result<(u64, u64), Error> {
            let status = db.new_status();
            let _awaited = db.begin_unlisted(None, false, &status)?;
            let e = db.engine_handle()?.with_status(status);
            let mut tx = e.begin(Isolation::Snapshot)?;
            let mut find = |p: Option<String>, kind: Kind, default: u64| match p {
                None => Ok(default),
                Some(p) => {
                    let names: Vec<&str> = p.split('/').filter(|n| !n.is_empty()).collect();
                    match tx.resolve(&names)? {
                        Some(o) if o.kind == kind => Ok(o.id),
                        _ => Err(Error::new(
                            crate::gqlstatus::codes::C22N51,
                            "graph reference not found: the home path names no object of its kind",
                        )),
                    }
                }
            };
            let s = find(hs, Kind::Schema, DEFAULT_SCHEMA_ID)?;
            let g = find(hg, Kind::Graph, DEFAULT_GRAPH_ID)?;
            Ok((s, g))
        })
        .await??;
        Ok(Session::new(
            self.inner.clone(),
            principal.to_string(),
            schema,
            graph,
        ))
    }

    /// Registers the read-only procedure `procedure` under `signature`
    /// (FR-API-005). Registrations are not persisted (FR-PROC-003). The
    /// registry lives in memory: registering performs no I/O.
    ///
    /// Registering asks the authoriser nothing: the handle is an
    /// administrative capability ([`Database`]). Each call of the procedure
    /// asks `EXECUTE PROCEDURE` on its name for the caller's principal, and
    /// what its nested statements do is authorised as the caller's own
    /// (FR-AUTH-003). Its other effects are not known to the crate: that
    /// action is what guards them.
    ///
    /// # Errors
    ///
    /// 22N11 if the name is taken, empty or has a schema part, or if a
    /// parameter without a default follows one with a default.
    pub fn register_procedure(
        &self,
        signature: Signature,
        procedure: Arc<dyn ReadProcedure>,
    ) -> Result<(), Error> {
        self.add_routine(Routine {
            sig: signature,
            body: Body::Read(procedure),
        })
    }

    /// Registers the read-write procedure `procedure` under `signature`;
    /// it runs in the caller's transaction (FR-PROC-002). Authorised as
    /// [`Database::register_procedure`] describes.
    ///
    /// # Errors
    ///
    /// As [`Database::register_procedure`].
    pub fn register_write_procedure(
        &self,
        signature: Signature,
        procedure: Arc<dyn WriteProcedure>,
    ) -> Result<(), Error> {
        self.add_routine(Routine {
            sig: signature,
            body: Body::Write(procedure),
        })
    }

    /// Registers the function `function` named `name` with `params` and
    /// the one result column `column` (FR-API-006): it is called with
    /// `CALL` and returns one row. Authorised as
    /// [`Database::register_procedure`] describes, a call asking `EXECUTE
    /// FUNCTION`.
    ///
    /// # Errors
    ///
    /// As [`Database::register_procedure`].
    pub fn register_function(
        &self,
        name: &str,
        params: Vec<Parameter>,
        column: &str,
        function: Arc<dyn Function>,
    ) -> Result<(), Error> {
        self.add_routine(Routine {
            sig: Signature::new(name, params, &[column]),
            body: Body::Function(function),
        })
    }

    fn add_routine(&self, r: Routine) -> Result<(), Error> {
        self.inner.check_open()?;
        self.inner
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .register(r)
    }

    /// The names of every built-in and registered routine.
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    #[must_use]
    pub fn routines(&self) -> Vec<String> {
        self.inner
            .registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names()
    }

    /// Takes an online, consistent backup into `target`, an empty
    /// directory (FR-OPS-001, FR-OPS-007, FR-OPS-008).
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// Dropping the future once it was polled does not stop the backup,
    /// which goes on to its end without telling the caller its result.
    /// [`Database::close_with_timeout`] waits for it as for a transaction,
    /// and stops it after its timeout: the artefact is then incomplete and
    /// cannot be restored.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`; 22N11 if `target` is not empty; 51N41 while a
    /// fast initial load runs; 25N14 if `close` stopped it; 50N00 for I/O
    /// errors.
    pub async fn backup(&self, target: &Path) -> Result<(), Error> {
        self.inner.check_open()?;
        let (db, t) = (self.inner.clone(), target.to_path_buf());
        blocking(move || {
            let status = db.new_status();
            // Dropped after the handle: `close` waits for it.
            let _awaited = db.begin_unlisted(None, false, &status)?;
            let e = db.engine_handle()?.with_status(status);
            e.backup(&t).map(drop).map_err(Error::from)
        })
        .await?
    }

    /// Checks the whole open database (FR-REC-010) and sets the data count
    /// gauges from the elements it counts (TS-24 Metrics).
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// Dropping the future once it was polled does not stop the check.
    /// [`Database::close_with_timeout`] waits for it as for a transaction,
    /// and stops it after its timeout: at its next page while it checks the
    /// pages, then at the end of the graph, or of the pass over the indexes
    /// or the statistics, that it is at.
    ///
    /// # Errors
    ///
    /// 08N09 after `close` or once the database is unusable; 25N14 if
    /// `close` stopped it; 50N00 for I/O errors.
    pub async fn check_integrity(&self) -> Result<IntegrityReport, Error> {
        self.inner.check_open()?;
        let db = self.inner.clone();
        blocking(move || {
            let status = db.new_status();
            let _awaited = db.begin_unlisted(None, false, &status)?;
            db.check_integrity(&status)
        })
        .await?
    }

    /// Closes the database with the default timeout of 10 seconds
    /// ([`DEFAULT_CLOSE_TIMEOUT`], FR-DB-008).
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// Dropping the future once polled does not stop the close
    /// ([`Database::close_with_timeout`]).
    ///
    /// # Errors
    ///
    /// As [`Database::close_with_timeout`].
    pub async fn close(&self) -> Result<(), Error> {
        self.close_with_timeout(DEFAULT_CLOSE_TIMEOUT).await
    }

    /// Closes the database (FR-DB-008): waits up to `timeout` for the
    /// active transactions to end, aborts those that remain, then runs the
    /// final checkpoint. Afterwards every clone fails with 08N09.
    ///
    /// Asks the authoriser nothing: the handle is an administrative
    /// capability ([`Database`]).
    ///
    /// While it waits, a session with an active transaction may go on with
    /// it and end it, by commit or rollback; a new session, transaction,
    /// auto-commit statement or operation fails with 08N09. Imports,
    /// exports, index and constraint creations, backups and integrity checks
    /// count as active transactions. After the timeout those that remain
    /// fail with 25N14; a commit already under way is completed. What stops
    /// only at a step's end can delay the close further: an integrity check
    /// ([`Database::check_integrity`]), and a registered procedure or an
    /// authoriser that blocks its thread.
    ///
    /// Dropping the future once polled does not stop the close: it goes on
    /// to its end, and until then `open` finds the database open elsewhere
    /// (51N40).
    ///
    /// # Errors
    ///
    /// 08N09 if the database is already closed or unusable; 51N66 if no
    /// thread is to be had for it, which leaves the database open; 50N00 for
    /// I/O errors of the final checkpoint.
    pub async fn close_with_timeout(&self, timeout: Duration) -> Result<(), Error> {
        let db = self.inner.clone();
        {
            let _g = db.txs.lock().unwrap_or_else(PoisonError::into_inner);
            if db.phase.load(Ordering::Acquire) != OPEN {
                return Err(closed_error());
            }
            db.phase.store(CLOSING, Ordering::Release);
        }
        let db2 = db.clone();
        match threads::start(Lane::Close, move || db2.close(timeout)) {
            Ok(mut closing) => closing.done().await?,
            Err(e) => {
                let _g = db.txs.lock().unwrap_or_else(PoisonError::into_inner);
                db.phase.store(OPEN, Ordering::Release);
                Err(e)
            }
        }
    }

    /// The engine, for the crate's tests.
    #[cfg(test)]
    pub(crate) fn engine_handle(&self) -> Engine {
        self.inner.engine_handle().expect("an open database")
    }
}

/// The database takes every request.
const OPEN: u32 = 0;
/// `close` waits for the active transactions, whose sessions may go on
/// (FR-DB-008).
const CLOSING: u32 = 1;
/// `close` aborts what remains: no request is taken.
const CLOSED: u32 = 2;

/// The shared state of a database handle. It holds the engine's shared
/// state only through the owning handle, so that once `close` has dropped
/// it and the transactions have ended, the files are closed and `LOCK` is
/// released (TS-27) while clones of the `Database` still exist.
pub(crate) struct DbInner {
    pub(crate) location: std::path::PathBuf,
    pub(crate) sink: Arc<dyn MetricsSink>,
    /// The engine's lock table, whose waits a stop ends ([`Status`]).
    locks: Arc<LockTable>,
    /// The owning engine handle, until `close`.
    engine: RwLock<Option<Engine>>,
    /// [`OPEN`], [`CLOSING`] or [`CLOSED`]; changed under the lock of
    /// `txs`, so a transaction registers before a change or is refused.
    phase: AtomicU32,
    pub(crate) auth: Arc<dyn Authoriser>,
    pub(crate) registry: Arc<RwLock<Registry>>,
    /// The active transactions and operations, by identifier: `close` waits
    /// for each, so whatever holds a handle of the engine is here while it
    /// does.
    txs: Mutex<BTreeMap<u64, Arc<TxShared>>>,
    /// Signalled when a transaction ends.
    txs_changed: Condvar,
    next_tx: AtomicU64,
}

impl DbInner {
    /// Fails with 08N09 after the call of `close`, or once the database is
    /// unusable.
    pub(crate) fn check_open(&self) -> Result<(), Error> {
        self.check_phase(OPEN)
    }

    /// As [`DbInner::check_open`], for a request that may still be made
    /// while `close` waits: one of a session's active transaction, or one
    /// on the transaction list.
    pub(crate) fn check_not_closed(&self) -> Result<(), Error> {
        self.check_phase(CLOSING)
    }

    fn check_phase(&self, last: u32) -> Result<(), Error> {
        if self.phase.load(Ordering::Acquire) > last {
            return Err(closed_error());
        }
        self.with_engine(|e| e.check())?.map_err(Error::from)
    }

    /// Runs `f` with the engine, for a moment: `close` waits for its return.
    /// It takes no handle, so that a request that is not registered never
    /// keeps the database's files open.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`.
    pub(crate) fn with_engine<T>(&self, f: impl FnOnce(&Engine) -> T) -> Result<T, Error> {
        match &*self.engine.read().unwrap_or_else(PoisonError::into_inner) {
            Some(e) => Ok(f(e)),
            None => Err(closed_error()),
        }
    }

    /// A handle of the engine for a registered transaction or operation,
    /// which drops it before it ends.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`.
    pub(crate) fn engine_handle(&self) -> Result<Engine, Error> {
        self.with_engine(|e| Engine::handle(e.core_arc()))
    }

    /// Begins and registers a transaction of `principal` (rmp #47, #49)
    /// whose status is `status`: its memory limit is set in the kernel and
    /// its time limit starts a timer that stops it.
    ///
    /// # Errors
    ///
    /// 08N09 once `close` was called; 25N14 if `status` is stopped already;
    /// the errors of the kernel's begin.
    pub(crate) fn begin_tx(
        self: &Arc<Self>,
        principal: &str,
        isolation: Isolation,
        limits: &Limits,
        metadata: Given,
        status: &Arc<Status>,
    ) -> Result<Arc<TxShared>, Error> {
        let shared = Arc::new(TxShared::new(self, principal, limits, metadata, status));
        // Registered before it begins: `close` waits for every handle of
        // the engine a transaction holds.
        self.register(&shared, OPEN)?;
        let begun = self
            .engine_handle()
            .and_then(|e| Ok(e.with_status(status.clone()).begin(isolation)?));
        let mut tx = match begun {
            Ok(tx) => tx,
            Err(e) => {
                self.unregister(&shared);
                return Err(e);
            }
        };
        tx.memory_limit = limits.memory;
        self.sink.counter(transactions::STARTED, 1);
        tracing::info!(
            target: "lpg::transaction",
            transaction_id = shared.id,
            principal = %shared.principal,
            tx_metadata = ?*shared.metadata,
            "start"
        );
        // Checked in as after a statement, so an abandoned transaction ends
        // here.
        drop(InUse {
            db: self,
            t: &shared,
            tx: Some(Box::new(tx)),
        });
        if let Err(e) = status.check() {
            self.abandon(&shared);
            return Err(e);
        }
        Ok(shared)
    }

    /// Registers an operation of `principal` that runs transactions of its
    /// own, such as an import: `what` names it in the transaction list,
    /// which lists it, its time limit and a termination stop it, and
    /// `close` awaits it (rmp #391, #413). It ends when the returned guard
    /// is dropped, which must follow every engine handle the operation
    /// uses.
    ///
    /// # Errors
    ///
    /// 08N09 once `close` was called.
    pub(crate) fn begin_operation(
        self: &Arc<Self>,
        principal: &str,
        limits: &Limits,
        what: &str,
        status: &Arc<Status>,
    ) -> Result<Operation<'_>, Error> {
        let t = TxShared::new(self, principal, limits, Given(Parameters::new()), status);
        *t.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(what.to_string());
        self.operation(t, OPEN)
    }

    /// Registers work with `status` that `close` awaits, and stops after its
    /// timeout, and that the transaction list does not show: a part of a
    /// request, or a call of the database's handle. `time` limits it, if
    /// given. `within`: it belongs to a transaction, which goes on while
    /// `close` waits. It ends as [`DbInner::begin_operation`] says.
    ///
    /// # Errors
    ///
    /// 08N09 once `close` was called or, with `within`, once it no longer
    /// waits.
    pub(crate) fn begin_unlisted(
        self: &Arc<Self>,
        time: Option<Duration>,
        within: bool,
        status: &Arc<Status>,
    ) -> Result<Operation<'_>, Error> {
        let limits = Limits {
            time,
            ..Limits::default()
        };
        let mut t = TxShared::new(self, "", &limits, Given(Parameters::new()), status);
        t.listed = false;
        self.operation(t, if within { CLOSING } else { OPEN })
    }

    fn operation(self: &Arc<Self>, t: TxShared, last: u32) -> Result<Operation<'_>, Error> {
        t.slot().kernel = Kernel::Gone;
        let t = Arc::new(t);
        self.register(&t, last)?;
        Ok(Operation { db: self, t })
    }

    /// Registers `t`, in a phase up to `last`, and its time limit.
    ///
    /// # Errors
    ///
    /// 08N09 in a later phase; 51N66 if nothing can watch the time limit.
    fn register(self: &Arc<Self>, t: &Arc<TxShared>, last: u32) -> Result<(), Error> {
        {
            let mut txs = self.txs.lock().unwrap_or_else(PoisonError::into_inner);
            if self.phase.load(Ordering::Acquire) > last {
                return Err(closed_error());
            }
            txs.insert(t.id, t.clone());
        }
        if let Some(d) = t.limits.time {
            match threads::stop_after(d, Arc::downgrade(self), t.status.clone()) {
                Ok(d) => *t.deadline.lock().unwrap_or_else(PoisonError::into_inner) = d,
                Err(e) => {
                    self.unregister(t);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Forgets the time limit of `t` and takes it from the registry. Returns
    /// whether it was there.
    fn unregister(&self, t: &TxShared) -> bool {
        let deadline = t
            .deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(d) = deadline {
            threads::forget(d);
        }
        let mut txs = self.txs.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = txs.remove(&t.id).is_some();
        self.txs_changed.notify_all();
        listed
    }

    /// Ends `t`: unregisters it and reports it.
    /// `committed` is the duration of its storage commit call when it
    /// committed, `None` when it rolled back.
    fn end_tx(&self, t: &TxShared, committed: Option<Duration>) {
        if !self.unregister(t) {
            return;
        }
        // `transaction.committed` counts user transactions only, read-only
        // ones included, as Neo4j and Memgraph do (rmp #151); the storage
        // commits of tokens, index builds and bulk installs are not counted.
        // `transaction.commit_latency` has one sample per counted commit
        // (rmp #153).
        if let Some(latency) = committed {
            self.sink.counter(transactions::COMMITTED, 1);
            self.sink.histogram(
                transactions::COMMIT_LATENCY,
                u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX),
            );
        } else {
            self.sink.counter(transactions::ROLLBACKS, 1);
        }
        tracing::info!(
            target: "lpg::transaction",
            transaction_id = t.id,
            principal = %t.principal,
            tx_metadata = ?*t.metadata,
            "{}",
            if committed.is_some() {
                "commit"
            } else {
                "rollback"
            }
        );
    }

    /// Takes the kernel transaction of `t` for one statement or one batch;
    /// the guard gives it back.
    ///
    /// # Errors
    ///
    /// 25N14 for a stopped transaction that has ended; 25N05 for another
    /// one that has.
    pub(crate) fn checkout<'a>(&'a self, t: &'a TxShared) -> Result<InUse<'a>, Error> {
        match t.take() {
            Some(tx) => Ok(InUse {
                db: self,
                t,
                tx: Some(tx),
            }),
            None => Err(t.ended()),
        }
    }

    /// Commits `t` (rmp #49 cancel against commit): a stopped transaction
    /// is aborted instead. `t` has ended when this returns, or panics.
    ///
    /// # Errors
    ///
    /// 25N14 for a stopped transaction; 25N05 for one already ended; the
    /// commit's errors.
    pub(crate) fn commit_tx(&self, t: &TxShared) -> Result<(), Error> {
        /// Ends the transaction, also when the commit panics.
        struct Ending<'a>(&'a DbInner, &'a TxShared, Option<Duration>);
        impl Drop for Ending<'_> {
            fn drop(&mut self) {
                self.0.end_tx(self.1, self.2);
            }
        }
        if let Err(r) = t.status.begin_commit() {
            self.abandon(t);
            return Err(r.error());
        }
        let mut ending = Ending(self, t, None);
        let tx = t.take().ok_or_else(ended)?;
        let started = Instant::now();
        tx.commit()?;
        ending.2 = Some(started.elapsed());
        Ok(())
    }

    /// Aborts `t` and ends it, without waiting: when a statement holds its
    /// kernel transaction, that statement is stopped and its thread does
    /// both when it gives the transaction back ([`InUse`]). Nothing happens
    /// to a transaction that has ended or is committing.
    pub(crate) fn abandon(&self, t: &TxShared) {
        let tx = {
            let mut s = t.slot();
            s.abandoned = true;
            match std::mem::replace(&mut s.kernel, Kernel::Gone) {
                Kernel::Idle(tx) => tx,
                Kernel::Out => {
                    s.kernel = Kernel::Out;
                    drop(s);
                    t.status.stop(Reason::Terminated);
                    return;
                }
                Kernel::Gone => return,
            }
        };
        tx.abort();
        self.end_tx(t, None);
    }

    /// The listed transaction whose status is `status`.
    fn of_status(&self, status: &Arc<Status>) -> Option<Arc<TxShared>> {
        self.txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|t| t.listed && Arc::ptr_eq(&t.status, status))
            .cloned()
    }

    /// Stops the request or transaction of `status` for `reason`
    /// (FR-API-009, FR-OBS-004, FR-API-007). A transaction with no
    /// statement running gives its locks, snapshot and memory back at once;
    /// it stays listed as terminated until its session ends it. Returns
    /// whether this call stopped it.
    pub(crate) fn stop(&self, status: &Arc<Status>, reason: Reason) -> bool {
        if !status.stop(reason) {
            return false;
        }
        self.give_back(status);
        true
    }

    /// Aborts in place the transaction of `status`, which is stopped, if no
    /// statement of it runs; one that runs does it when it ends.
    pub(crate) fn give_back(&self, status: &Arc<Status>) {
        if let Some(t) = self.of_status(status) {
            // Given back, a stopped transaction is aborted.
            drop(self.checkout(&t));
        }
    }

    /// Cancels the request of `status`, whose caller has gone, and ends its
    /// transaction (rmp #390). A commit under way goes on.
    pub(crate) fn cancel_abandoned(&self, status: &Arc<Status>) {
        status.stop(Reason::Cancelled);
        if status.reason().is_some()
            && let Some(t) = self.of_status(status)
        {
            self.abandon(&t);
        }
    }

    /// A status for a new request.
    pub(crate) fn new_status(&self) -> Arc<Status> {
        Arc::new(Status::new(self.locks.clone()))
    }

    /// The active transactions and operations the list shows.
    pub(crate) fn transactions(&self) -> Vec<Arc<TxShared>> {
        self.txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|t| t.listed)
            .cloned()
            .collect()
    }

    /// Asks every request for `principal`, from a request's thread
    /// ([`threads::wait`]), until the authoriser answers or `status` is
    /// stopped.
    ///
    /// # Errors
    ///
    /// 42NFF for a refused request; 25N14 for a stop.
    pub(crate) fn authorise_blocking(
        &self,
        principal: &str,
        requests: &[Request],
        status: Option<&Arc<Status>>,
    ) -> Result<(), Error> {
        if requests.is_empty() {
            return Ok(());
        }
        threads::wait(async {
            let mut asked = pin!(auth::ask_all(&*self.auth, principal, requests));
            let Some(status) = status else {
                return asked.await;
            };
            let mut stopped = pin!(status.stopped());
            std::future::poll_fn(|cx| match stopped.as_mut().poll(cx) {
                Poll::Ready(r) => Poll::Ready(Err(r.error())),
                Poll::Pending => asked.as_mut().poll(cx),
            })
            .await
        })
    }

    /// Waits up to `timeout` for the transactions and operations to end,
    /// stops those that remain, waits until each has ended, and closes the
    /// engine: from then on no thread of a request uses it.
    fn close(&self, timeout: Duration) -> Result<(), Error> {
        // A timeout too long for the clock waits without a deadline.
        let deadline = Instant::now().checked_add(timeout);
        let mut txs = self.txs.lock().unwrap_or_else(PoisonError::into_inner);
        while !txs.is_empty() {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                break;
            }
            txs = self
                .txs_changed
                .wait_timeout(txs, left.unwrap_or(DEFAULT_CLOSE_TIMEOUT))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        self.phase.store(CLOSED, Ordering::Release);
        if !txs.is_empty() {
            let left: Vec<Arc<TxShared>> = txs.values().cloned().collect();
            drop(txs);
            // Every status first, so that no waiter for a lock is granted
            // it only to be stopped next.
            Status::stop_all(left.iter().map(|t| &*t.status), Reason::Terminated);
            for t in &left {
                self.abandon(t);
            }
            txs = self.txs.lock().unwrap_or_else(PoisonError::into_inner);
            // Each one ends now, one whose commit was under way too: a stop
            // takes effect when it goes on ([`Status::resume`]). None is
            // added.
            while !txs.is_empty() {
                txs = self
                    .txs_changed
                    .wait(txs)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        drop(txs);
        let engine = self
            .engine
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match engine {
            Some(e) => e.close().map_err(Error::from),
            None => Err(closed_error()),
        }
    }

    fn check_integrity(&self, status: &Arc<Status>) -> Result<IntegrityReport, Error> {
        let e = self.engine_handle()?.with_status(status.clone());
        let mut problems = e.store().check_while(&|| e.check_stopped())?.problems;
        problems.extend(e.check_graphs()?);
        // The data counts (TS-24): every node and edge the snapshot sees,
        // counted by bulk cursors, which hold one leaf (TS-14 Cursors).
        let mut tx = e.begin(Isolation::Snapshot)?;
        let (mut nodes, mut edges) = (0u64, 0u64);
        for g in tx.graph_ids()? {
            let g = tx.graph(g)?;
            for (tree, n) in [(g.nodes, &mut nodes), (g.edges, &mut edges)] {
                let mut c = tx.cursor(tree, b"", None, ScanMode::Bulk)?;
                while c.next()?.is_some() {
                    if n.is_multiple_of(crate::query::exec::CHECK_EVERY as u64) {
                        e.check_stopped()?;
                    }
                    *n += 1;
                }
            }
        }
        tx.abort();
        let types = e
            .core()
            .catalog
            .tokens
            .all()
            .iter()
            .filter(|(_, k, _)| *k == TokenKind::EdgeType)
            .count() as u64;
        let sink = &self.sink;
        sink.gauge(data_counts::NODE, nodes);
        sink.gauge(data_counts::RELATIONSHIP, edges);
        sink.gauge(data_counts::RELATIONSHIP_TYPES, types);
        Ok(IntegrityReport { problems })
    }

    /// Whether `principal` must ask the authoriser to see `t`
    /// (FR-OBS-003): the request, or `None` for its own.
    fn show_request(principal: &str, t: &TxShared) -> Option<Request> {
        (t.principal != principal).then(|| {
            (
                Action::ShowTransaction,
                Object::Transaction(t.id),
                t.principal.clone(),
            )
        })
    }

    /// The transactions `principal` may see: its own, and those of others
    /// the authoriser lets it see (FR-OBS-003).
    pub(crate) async fn visible(&self, principal: &str) -> Vec<Arc<TxShared>> {
        let mut out = Vec::new();
        for t in self.transactions() {
            let seen = match DbInner::show_request(principal, &t) {
                Some(r) => auth::ask_all(&*self.auth, principal, &[r]).await.is_ok(),
                None => true,
            };
            if seen {
                out.push(t);
            }
        }
        out
    }
}

impl Host for DbInner {
    fn authorise(
        &self,
        principal: &str,
        requests: &[Request],
        status: Option<&Arc<Status>>,
    ) -> Result<(), Error> {
        self.authorise_blocking(principal, requests, status)
    }

    fn transactions(&self, principal: &str, status: Option<&Arc<Status>>) -> Vec<Vec<Value>> {
        DbInner::transactions(self)
            .iter()
            .filter(|t| {
                DbInner::show_request(principal, t)
                    .is_none_or(|r| self.authorise_blocking(principal, &[r], status).is_ok())
            })
            .map(|t| t.row())
            .collect()
    }
}

/// A registered operation ([`DbInner::begin_operation`]).
pub(crate) struct Operation<'a> {
    db: &'a DbInner,
    t: Arc<TxShared>,
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.db.unregister(&self.t);
    }
}

/// The kernel transaction of `t`, held by the thread that runs a statement
/// or a batch in it ([`DbInner::checkout`]). Dropping it gives the
/// transaction back, unless:
///
/// * the thread is panicking: the statement may have done half of a
///   change, so the transaction is aborted and ended (rmp #407);
/// * the transaction was abandoned meanwhile: it is aborted and ended here,
///   by the thread that holds it, so nobody waits for the statement
///   (rmp #409);
/// * it was stopped meanwhile: it is aborted in place.
pub(crate) struct InUse<'a> {
    db: &'a DbInner,
    t: &'a TxShared,
    /// `None` only while dropped.
    tx: Option<Box<Transaction>>,
}

impl std::ops::Deref for InUse<'_> {
    type Target = Transaction;

    fn deref(&self) -> &Transaction {
        self.tx.as_ref().expect("held until the drop")
    }
}

impl std::ops::DerefMut for InUse<'_> {
    fn deref_mut(&mut self) -> &mut Transaction {
        self.tx.as_mut().expect("held until the drop")
    }
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        let Some(mut tx) = self.tx.take() else {
            return;
        };
        loop {
            {
                let mut s = self.t.slot();
                if s.abandoned || crate::sync::thread::panicking() {
                    s.kernel = Kernel::Gone;
                    break;
                }
                // A stop that comes after this check finds the transaction
                // idle and aborts it itself ([`DbInner::stop`]).
                if self.t.status.reason().is_none() || !tx.is_active() {
                    s.kernel = Kernel::Idle(tx);
                    return;
                }
            }
            tx.fail_active();
        }
        tx.abort();
        self.db.end_tx(self.t, None);
    }
}

/// The error of a request on a transaction that has ended.
pub(crate) fn ended() -> Error {
    Error::new(
        crate::gqlstatus::codes::C25N05,
        "invalid transaction state: the transaction has ended",
    )
}

/// Where the kernel transaction of a [`TxShared`] is.
enum Kernel {
    /// Here: no statement runs.
    Idle(Box<Transaction>),
    /// With the thread that runs a statement in it ([`InUse`]).
    Out,
    /// Ended; or never here, for an operation.
    Gone,
}

struct Slot {
    kernel: Kernel,
    /// The transaction must end when it is given back.
    abandoned: bool,
}

/// One active transaction or operation, as the session, the transaction
/// list and close share it.
pub(crate) struct TxShared {
    pub(crate) id: u64,
    pub(crate) principal: String,
    pub(crate) metadata: Given,
    pub(crate) started: Instant,
    start_ts: jiff::Timestamp,
    pub(crate) status: Arc<Status>,
    /// Held for a few instructions, never while a statement runs, so a
    /// `Drop` may take it (rmp #409).
    slot: Mutex<Slot>,
    /// The text of the statement running or last run.
    pub(crate) current: Mutex<Option<String>>,
    pub(crate) limits: Limits,
    deadline: Mutex<Option<threads::Deadline>>,
    /// Whether the transaction list shows it, and a stop of its status gives
    /// back its kernel transaction.
    listed: bool,
}

impl TxShared {
    /// A transaction not yet registered, its kernel transaction still with
    /// the caller.
    fn new(
        db: &DbInner,
        principal: &str,
        limits: &Limits,
        metadata: Given,
        status: &Arc<Status>,
    ) -> TxShared {
        TxShared {
            id: db.next_tx.fetch_add(1, Ordering::Relaxed),
            principal: principal.to_string(),
            metadata,
            started: Instant::now(),
            start_ts: crate::types::temporal::now(),
            status: status.clone(),
            slot: Mutex::new(Slot {
                kernel: Kernel::Out,
                abandoned: false,
            }),
            current: Mutex::new(None),
            limits: *limits,
            deadline: Mutex::new(None),
            listed: true,
        }
    }

    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the kernel transaction out, if it is here.
    fn take(&self) -> Option<Box<Transaction>> {
        let mut s = self.slot();
        match std::mem::replace(&mut s.kernel, Kernel::Out) {
            Kernel::Idle(tx) => Some(tx),
            other => {
                s.kernel = other;
                None
            }
        }
    }

    /// The error of a request on this transaction once it has ended: why
    /// it was stopped, if it was.
    pub(crate) fn ended(&self) -> Error {
        self.status.check().err().unwrap_or_else(ended)
    }

    /// The status as the transaction list shows it: `Running`, or
    /// `Terminated` with the reason.
    pub(crate) fn status_text(&self) -> String {
        match self.status.reason() {
            None => "Running".to_string(),
            Some(r) => format!("Terminated with reason: {}", r.text()),
        }
    }

    /// The text of the current statement, if any.
    pub(crate) fn current_query(&self) -> Option<String> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The `show_transactions` row (FR-PROC-004).
    fn row(&self) -> Vec<Value> {
        let elapsed = self.started.elapsed();
        let since = DayToSecond::new(
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
            i64::from(elapsed.subsec_nanos()),
        )
        .map_or(Value::Null, Value::DayToSecond);
        let start = Value::ZonedDateTime(Box::new(ZonedDateTime::new(
            self.start_ts.to_zoned(jiff::tz::TimeZone::UTC),
        )));
        let meta: Vec<(Arc<str>, Value)> = self
            .metadata
            .iter()
            .map(|(k, v)| (Arc::from(k.as_str()), v.clone()))
            .collect();
        vec![
            Value::string(&format!("transaction-{}", self.id)),
            Value::string(&self.principal),
            self.current_query()
                .map_or(Value::Null, |q| Value::string(&q)),
            start,
            Value::string(&self.status_text()),
            since,
            Value::Record(meta.into()),
        ]
    }
}
