//! [`Database`]: one open database, a cheap clone of one engine (TS-02).

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use super::external::GraphTypeResolver;
use super::session::{Clearing, Limits, Session, SessionInner};
use super::threads::{self, Lane, blocking};
use super::{Parameters, closed_error, internal};
use crate::auth::{self, Action, Authoriser, Object, Request};
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, Kind, TokenKind};
use crate::error::Error;
use crate::index::build::{Phase, pause};
use crate::obs::MetricsSink;
use crate::obs::names::{data_counts, transactions};
use crate::proc::{
    Body, Function, Host, Parameter, ReadProcedure, Registry, Routine, Signature, WriteProcedure,
};
use crate::query::exec::Cursor;
use crate::storage::Storage;
use crate::storage::engine::{Engine, Tuning};
use crate::storage::error::{Error as StorageError, Health};
use crate::storage::spill::temp::TempPlan;
use crate::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use crate::tx::cursor::ScanMode;
use crate::tx::lock::LockTable;
use crate::tx::status::{Reason, Status};
use crate::tx::{AccessMode, Isolation, Transaction};
use crate::types::limits::Given;
use crate::types::{IsoDuration, Value, ZonedDateTime};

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
    /// Gives the graph types that `CREATE GRAPH TYPE ... AS COPY OF '<uri>'`
    /// names (GH01). With `None`, the default, such a statement fails with
    /// 42002.
    pub graph_types: Option<Arc<dyn GraphTypeResolver>>,
}

impl Options {
    /// Options with `authoriser` and no metrics sink.
    #[must_use]
    pub fn new(authoriser: Arc<dyn Authoriser>) -> Options {
        Options {
            authoriser,
            metrics: None,
            temp_dirs: None,
            graph_types: None,
        }
    }

    /// The options with `resolver` for external object references
    /// ([`Options::graph_types`]).
    #[must_use]
    pub fn with_graph_types(mut self, resolver: Arc<dyn GraphTypeResolver>) -> Options {
        self.graph_types = Some(resolver);
        self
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
            .field("graph_types", &self.graph_types.is_some())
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
/// **The last drop waits.** Dropping the last of the clones, the sessions and
/// the streams of a database that is still open waits until its transactions
/// have been rolled back and the database's own threads have ended. The
/// location can then be opened again, unless a request whose future was
/// dropped still runs. The threads may be reading or writing files, so this
/// drop can take long: do not make it on a thread that must not block, such
/// as one that runs a tokio runtime. Await [`Database::close`] before
/// it, which waits without holding the thread; the drop has then nothing left
/// to do.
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
    /// for (FR-LIM-003), in bytes. `owner` is recorded as the owner of the default
    /// schema `/public` and default graph `/public/lpg`; it is required and
    /// has no default (FR-DB-005). No authorisation request is made
    /// (FR-AUTH-001).
    ///
    /// A cap that a database can be created with may still be too small for
    /// statements, which then fail with 51N72 and change nothing. In
    /// particular, `CREATE GRAPH` needs a cap of at least about 736 KiB
    /// (753 664 bytes): this was measured on a new database with one session
    /// and no other work, and concurrent work needs more.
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
    /// `memory_cap` is that of [`Database::create`], and may be another one
    /// at each open.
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
    /// The restored database has an identity of its own: a Bolt bookmark that
    /// the source issued, before or after the backup, is refused.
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
        let txs = Arc::new(Txs {
            active: Mutex::default(),
            changed: Condvar::new(),
            phase: AtomicU32::new(OPEN),
            sink: sink.clone(),
            locks: core.mvcc.locks.clone(),
            health: core.health.clone(),
        });
        drop(core);
        Database {
            inner: Arc::new(DbInner {
                location,
                sink,
                engine: RwLock::new(Some(engine)),
                auth: options.authoriser,
                graph_types: options.graph_types,
                registry: Arc::new(RwLock::new(Registry::with_builtins())),
                txs,
                next_tx: AtomicU64::new(1),
                with_parameters: Mutex::default(),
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
    /// 08N09 after `close`; 22N51 if a home path names no schema or graph;
    /// 25N14 if `close` stopped it.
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
        let (schema, graph) = blocking(move || -> Result<((u64, Arc<str>), u64), Error> {
            let status = db.new_status();
            let _awaited = db.begin_unlisted(None, false, &status)?;
            let e = db.engine_handle()?.with_status(status);
            pause(e.core(), Phase::OpeningSession);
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
            let path = format!("/{}", tx.path(s)?.unwrap_or_default().join("/"));
            // No session of a database that is closing.
            e.check_stopped()?;
            Ok(((s, path.into()), g))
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
    /// 22N11 if the name is taken, empty or has a schema part, if a parameter
    /// without a default follows one with a default, if the type of a column
    /// of a table parameter is no GQL value type, or if a default is or holds
    /// a graph or a binding table.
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
    /// fast initial load runs or waits for its turn; 25N14 if `close` stopped it; 50N00 for I/O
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
    /// and stops it after its timeout: the check ends at the next page it
    /// reads, in every part of it.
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
    /// fail with 25N14; a commit already under way is completed. A registered
    /// procedure or an authoriser that blocks its thread can delay the close
    /// further.
    ///
    /// Dropping the future once polled does not stop the close: it goes on
    /// to its end, and until then `open` finds the database open elsewhere
    /// (51N40).
    ///
    /// # Errors
    ///
    /// 08N09 if the database is already closed or unusable; 51N66 if no
    /// thread is to be had for it, which leaves the database open; 50N00 for
    /// I/O errors of the final checkpoint, or if the close panicked, as a
    /// metrics sink can make it do: the database is then closed as if its
    /// last handle had been dropped.
    pub async fn close_with_timeout(&self, timeout: Duration) -> Result<(), Error> {
        let txs = &self.inner.txs;
        if !txs.enter(OPEN, CLOSING) {
            return Err(closed_error());
        }
        let db = self.inner.clone();
        match threads::start(Lane::Close, move || db.close(timeout)) {
            Ok(mut closing) => closing.done().await?,
            Err(e) => {
                txs.enter(CLOSING, OPEN);
                Err(e)
            }
        }
    }

    /// The database's UUID, drawn when the database is created or restored.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`.
    #[cfg_attr(
        not(any(test, feature = "bolt")),
        allow(dead_code, reason = "only the Bolt server endpoint calls it")
    )]
    pub(crate) fn uuid(&self) -> Result<[u8; 16], Error> {
        self.inner.with_engine(|e| e.core().wal.database_uuid())
    }

    /// The highest published commit timestamp: a transaction that begins
    /// from here on sees that commit and every earlier one.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`.
    #[cfg_attr(
        not(any(test, feature = "bolt")),
        allow(dead_code, reason = "only the Bolt server endpoint calls it")
    )]
    pub(crate) fn last_commit(&self) -> Result<u64, Error> {
        self.inner.with_engine(|e| e.core().wal.published())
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
    /// The owning engine handle, until `close`.
    engine: RwLock<Option<Engine>>,
    pub(crate) auth: Arc<dyn Authoriser>,
    graph_types: Option<Arc<dyn GraphTypeResolver>>,
    pub(crate) registry: Arc<RwLock<Registry>>,
    pub(crate) txs: Arc<Txs>,
    next_tx: AtomicU64,
    /// The sessions that have had parameters, whose files `close` removes.
    with_parameters: Mutex<Vec<Weak<SessionInner>>>,
}

impl Drop for DbInner {
    /// The last handle of a database that was not closed: ends what is left
    /// of its transactions and stops the engine's threads ([`Database`]).
    fn drop(&mut self) {
        let engine = self
            .engine
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(engine) = engine else {
            return;
        };
        let txs = self.txs.clone();
        let stop = move || {
            txs.end_all(Duration::ZERO);
            drop(engine);
        };
        if threads::on_reserved() {
            // Others wait for this thread. The job comes after every
            // clean-up handed over before it, so it can wait for them.
            threads::hand(stop, || ());
        } else {
            stop();
        }
    }
}

/// The active transactions and operations of a database, and the way they
/// end.
///
/// It keeps neither the engine nor the database open. The thread of the time
/// limits and the jobs that clean up after a drop hold only this, so none of
/// them can be the last holder of the database unnoticed and have the files
/// open after the application dropped its last handle: that drop, and
/// `close`, wait for them ([`Txs::end_all`]).
pub(crate) struct Txs {
    active: Mutex<Active>,
    /// Signalled when a transaction or a clean-up ends.
    changed: Condvar,
    /// [`OPEN`], [`CLOSING`] or [`CLOSED`]; changed under the lock of
    /// `active`, so a transaction registers before a change or is refused.
    phase: AtomicU32,
    pub(crate) sink: Arc<dyn MetricsSink>,
    /// The engine's lock table, whose waits a stop ends ([`Status`]).
    locks: Arc<LockTable>,
    /// The engine's unusable latch.
    health: Arc<Health>,
}

#[derive(Default)]
struct Active {
    /// The transactions and operations, by identifier: `close` waits for
    /// each, so whatever holds a handle of the engine is here while it does.
    by_id: BTreeMap<u64, Arc<TxShared>>,
    /// The clean-ups under way ([`Txs::clear_up`]).
    clearing: usize,
}

impl Active {
    fn is_over(&self) -> bool {
        self.by_id.is_empty() && self.clearing == 0
    }
}

/// Takes `t` from the registry when dropped, unless disarmed: its kernel
/// transaction did not begin.
struct Registered<'a>(Option<(&'a Txs, &'a TxShared)>);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        if let Some((txs, t)) = self.0 {
            txs.unregister(t);
        }
    }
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
        if self.txs.phase.load(Ordering::Acquire) > last {
            return Err(closed_error());
        }
        self.with_engine(|e| e.check())?.map_err(Error::from)
    }

    fn sessions(&self) -> MutexGuard<'_, Vec<Weak<SessionInner>>> {
        self.with_parameters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a session that got its first parameter: `close` drops them.
    pub(super) fn note_parameters(&self, s: Weak<SessionInner>) {
        let mut list = self.sessions();
        // Each growth of the list pays for one pass over it.
        if list.len() == list.capacity() {
            list.retain(|s| s.strong_count() > 0);
        }
        list.push(s);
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
    /// its time limit starts a timer that stops it. Calls the application's
    /// metrics sink and its `tracing` subscriber: the caller holds no lock
    /// that the drop of a handle takes (rmp #409). A panic of theirs, or of
    /// the kernel, leaves nothing registered.
    ///
    /// # Errors
    ///
    /// 08N09 once `close` was called; 25N14 if `status` is stopped already;
    /// the errors of the kernel's begin.
    pub(crate) fn begin_tx(
        &self,
        principal: &str,
        (isolation, access): (Isolation, AccessMode),
        limits: &Limits,
        metadata: Given,
        status: &Arc<Status>,
    ) -> Result<Arc<TxShared>, Error> {
        let mut shared = TxShared::new(self, principal, limits, metadata, status);
        shared.access = access;
        let shared = Arc::new(shared);
        // Registered before it begins: `close` waits for every handle of
        // the engine a transaction holds.
        self.txs.register(&shared, OPEN)?;
        let mut registered = Registered(Some((&self.txs, &shared)));
        // This handle of the engine ends with the statement: once the
        // transaction has ended, `close` would not wait for it.
        let begun = self
            .engine_handle()?
            .with_status(status.clone())
            .begin(isolation)?;
        let mut tx = Box::new(begun);
        tx.memory_limit = limits.memory;
        // Checked in as after a statement, so an abandoned transaction ends
        // here, and so does one whose report panics.
        let begun = InUse {
            txs: &self.txs,
            t: &shared,
            tx: Some(tx),
        };
        registered.0 = None;
        drop(registered);
        self.sink.counter(transactions::STARTED, 1);
        tracing::info!(
            target: "lpg::transaction",
            transaction_id = shared.id,
            principal = %shared.principal,
            tx_metadata = ?*shared.metadata,
            "start"
        );
        drop(begun);
        if let Err(e) = status.check() {
            self.txs.abandon(&shared);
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
        &self,
        principal: &str,
        limits: &Limits,
        what: &str,
        status: &Arc<Status>,
    ) -> Result<Operation, Error> {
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
        &self,
        time: Option<Duration>,
        within: bool,
        status: &Arc<Status>,
    ) -> Result<Operation, Error> {
        let limits = Limits {
            time,
            ..Limits::default()
        };
        let mut t = TxShared::new(self, "", &limits, Given(Parameters::new()), status);
        t.listed = false;
        self.operation(t, if within { CLOSING } else { OPEN })
    }

    fn operation(&self, t: TxShared, last: u32) -> Result<Operation, Error> {
        t.slot().kernel = Kernel::Gone;
        let t = Arc::new(t);
        self.txs.register(&t, last)?;
        Ok(Operation {
            txs: self.txs.clone(),
            t,
        })
    }

    /// A status for a new request.
    pub(crate) fn new_status(&self) -> Arc<Status> {
        Arc::new(Status::new(self.txs.locks.clone()))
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
        until_stopped(auth::ask_all(&*self.auth, principal, requests), status)
    }

    /// Asks the application's resolver for the text of the graph type that
    /// `uri` means for `principal`, as [`DbInner::authorise_blocking`] asks
    /// the authoriser.
    ///
    /// # Errors
    ///
    /// The resolver's; 25N14 for a stop.
    fn external_type(
        &self,
        principal: &str,
        uri: &str,
        status: Option<&Arc<Status>>,
    ) -> Result<Option<String>, Error> {
        match &self.graph_types {
            Some(r) => until_stopped(r.graph_type(principal, uri), status),
            None => Ok(None),
        }
    }

    /// Waits up to `timeout` for the transactions and operations to end,
    /// stops those that remain, waits until each has ended, and closes the
    /// engine: from then on no thread of a request uses it.
    ///
    /// # Panics
    ///
    /// If ending a transaction panics, once all have ended; the engine then
    /// stops as if it had been dropped.
    fn close(&self, timeout: Duration) -> Result<(), Error> {
        let ended = catch_unwind(AssertUnwindSafe(|| {
            self.txs.end_all(timeout);
            // A binding table can have a file, and the next open of the
            // database uses the names again.
            let sessions = std::mem::take(&mut *self.sessions());
            for s in sessions.iter().filter_map(Weak::upgrade) {
                s.reset_parameters();
            }
        }));
        let engine = self
            .engine
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Err(p) = ended {
            drop(engine);
            resume_unwind(p);
        }
        match engine {
            Some(e) => e.close().map_err(Error::from),
            None => Err(closed_error()),
        }
    }

    fn check_integrity(&self, status: &Arc<Status>) -> Result<IntegrityReport, Error> {
        let e = self.engine_handle()?.with_status(status.clone());
        let mut problems = e.request_store().check()?.problems;
        problems.extend(e.check_graphs()?);
        // The data counts (TS-24): every node and edge the snapshot sees,
        // counted by bulk cursors, which hold one leaf (TS-14 Cursors) and
        // end at their next page once the check is stopped.
        let mut tx = e.begin(Isolation::Snapshot)?;
        let (mut nodes, mut edges) = (0u64, 0u64);
        for g in tx.graph_ids()? {
            let g = tx.graph(g)?;
            for (tree, n) in [(g.nodes, &mut nodes), (g.edges, &mut edges)] {
                let mut c = tx.cursor(tree, b"", None, ScanMode::Bulk)?;
                while c.next()?.is_some() {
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
        for t in self.txs.transactions() {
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

impl Txs {
    fn active(&self) -> MutexGuard<'_, Active> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the phase from `from` to `to`; `false` if it is another one.
    fn enter(&self, from: u32, to: u32) -> bool {
        let _active = self.active();
        let was = self.phase.load(Ordering::Acquire) == from;
        if was {
            self.phase.store(to, Ordering::Release);
        }
        was
    }

    /// Registers `t`, in a phase up to `last`, and its time limit.
    ///
    /// # Errors
    ///
    /// 08N09 in a later phase; 51N66 if nothing can watch the time limit.
    fn register(self: &Arc<Self>, t: &Arc<TxShared>, last: u32) -> Result<(), Error> {
        {
            let mut active = self.active();
            if self.phase.load(Ordering::Acquire) > last {
                return Err(closed_error());
            }
            active.by_id.insert(t.id, t.clone());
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
        let listed = self.active().by_id.remove(&t.id).is_some();
        self.changed.notify_all();
        listed
    }

    /// Waits until every transaction, operation and clean-up has ended, at
    /// most until `until`. `false` if some remain.
    fn wait_over(&self, until: Option<Instant>) -> bool {
        let mut active = self.active();
        while !active.is_over() {
            active = match until {
                None => self
                    .changed
                    .wait(active)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(at) => {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return false;
                    }
                    self.changed
                        .wait_timeout(active, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
        true
    }

    /// Waits up to `timeout` for the transactions and operations to end,
    /// stops those that remain and waits until each has ended, as has every
    /// clean-up. No other begins.
    ///
    /// # Panics
    ///
    /// If ending one panics, once all have ended.
    fn end_all(self: &Arc<Self>, timeout: Duration) {
        // A timeout too long for the clock waits without a deadline.
        self.wait_over(Instant::now().checked_add(timeout));
        let left: Vec<Arc<TxShared>> = {
            let active = self.active();
            self.phase.store(CLOSED, Ordering::Release);
            active.by_id.values().cloned().collect()
        };
        // Every status first, so that no waiter for a lock is granted it
        // only to be stopped next.
        Status::stop_all(left.iter().map(|t| &*t.status), Reason::Terminated);
        let mut panicked = None;
        for t in &left {
            if let Err(p) = catch_unwind(AssertUnwindSafe(|| self.abandon(t))) {
                panicked.get_or_insert(p);
            }
        }
        // Each one ends now, one whose commit was under way too: a stop
        // takes effect when it goes on ([`Status::resume`]). None is added.
        self.wait_over(None);
        if let Some(p) = panicked {
            resume_unwind(p);
        }
    }

    /// The clean-ups under way.
    #[cfg(test)]
    pub(crate) fn clearing(&self) -> usize {
        self.active().clearing
    }

    /// Makes the database unusable, after a panic of a thread that worked
    /// for it.
    pub(crate) fn break_down(&self) {
        self.health.fail(StorageError::Unusable);
    }

    /// Ends `t`: unregisters it and reports it.
    /// `committed` is the duration of its storage commit call when it
    /// committed, `None` when it rolled back.
    fn end_tx(&self, t: &TxShared, how: Ended) {
        if !self.unregister(t) {
            return;
        }
        // Nothing else takes it: a request on it fails as ended.
        t.slot().kernel = Kernel::Gone;
        let tell = || self.report_end(t, how);
        if crate::sync::thread::panicking() {
            // A second panic, of the application's sink or subscriber, would
            // end the process.
            let _ = catch_unwind(AssertUnwindSafe(tell));
        } else {
            tell();
        }
    }

    /// Counts and reports the end of `t` ([`Txs::end_tx`]).
    fn report_end(&self, t: &TxShared, how: Ended) {
        // `transaction.committed` counts user transactions only, read-only
        // ones included, as Neo4j and Memgraph do (rmp #151); the storage
        // commits of tokens, index builds and bulk installs are not counted.
        // `transaction.commit_latency` has one sample per counted commit
        // (rmp #153). A commit with an unknown outcome counts in neither
        // (rmp #520): the kernel has counted it as a failed commit.
        let event = match how {
            Ended::Committed(latency) => {
                self.sink.counter(transactions::COMMITTED, 1);
                self.sink.histogram(
                    transactions::COMMIT_LATENCY,
                    u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX),
                );
                "commit"
            }
            Ended::RolledBack => {
                self.sink.counter(transactions::ROLLBACKS, 1);
                "rollback"
            }
            Ended::Unknown => "commit_unknown",
        };
        tracing::info!(
            target: "lpg::transaction",
            transaction_id = t.id,
            principal = %t.principal,
            tx_metadata = ?*t.metadata,
            "{event}",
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
                txs: self,
                t,
                tx: Some(tx),
            }),
            None => Err(t.ended()),
        }
    }

    /// Commits `t` (rmp #49 cancel against commit): a stopped transaction
    /// is aborted instead. `t` has ended when this returns.
    /// Returns the timestamp of the commit, or of the transaction's snapshot,
    /// the last commit it could see, if it wrote nothing.
    ///
    /// The kernel transaction is taken out first. Begun with it still here,
    /// the commit could lose it to a `close` or a drop that aborts what is
    /// idle, and fail with 25N05 although nothing had stopped it.
    ///
    /// # Errors
    ///
    /// 25N14 for a stopped transaction; 25N05 for one already ended; the
    /// commit's errors, among them 08007 if the transaction may be stored
    /// all the same. A panic of the commit, or of the application's metrics
    /// sink or `tracing` subscriber when it is told of a stored one, is that
    /// too, with the cause 50N00; it is reported.
    pub(crate) fn commit_tx(self: &Arc<Self>, t: &Arc<TxShared>) -> Result<u64, Error> {
        let Some(tx) = t.take() else {
            // The thread that aborts it in place has it, or it has ended.
            self.abandon(t);
            return Err(t.ended());
        };
        if let Err(r) = t.status.begin_commit() {
            self.roll_back(t, tx);
            return Err(r.error());
        }
        let started = Instant::now();
        let snapshot = tx.snapshot();
        let done = threads::guarded(|| tx.commit());
        let how = match &done {
            Some(Ok(_)) => Ended::Committed(started.elapsed()),
            Some(Err(StorageError::CommitUnknown(_))) | None => Ended::Unknown,
            Some(Err(_)) => Ended::RolledBack,
        };
        // It ends also when the commit panicked.
        let told = threads::guarded(|| self.end_tx(t, how));
        match (done, told) {
            (Some(Err(e)), _) => Err(e.into()),
            (Some(Ok(ts)), Some(())) => Ok(ts.unwrap_or(snapshot)),
            // It wrote nothing, so there is no outcome to know.
            (Some(Ok(None)), None) => Err(internal("a commit's report panicked")),
            _ => Err(Error::commit_unknown(internal("a commit panicked"))),
        }
    }

    /// Aborts `tx`, the kernel transaction of `t`, and ends `t`, also when
    /// that panics.
    fn roll_back(&self, t: &TxShared, tx: Box<Transaction>) {
        t.slot().abandoned = true;
        drop(InUse {
            txs: self,
            t,
            tx: Some(tx),
        });
    }

    /// Aborts `t` and ends it, without waiting: when a statement holds its
    /// kernel transaction, that statement is stopped and its thread does
    /// both when it gives the transaction back ([`InUse`]). On a thread of
    /// the crate it has ended when this returns; from another one, whose
    /// caller drops something, a thread of the crate ends a large one
    /// ([`Txs::clear_up`]). Nothing happens to a transaction that has ended
    /// or is committing.
    pub(crate) fn abandon(self: &Arc<Self>, t: &Arc<TxShared>) {
        if let Some(tx) = self.take_to_end(t) {
            self.clear_up(Some((tx, t.clone())), None, None);
        }
    }

    /// Takes the kernel transaction of `t` to end it; `None` if there is
    /// none to end or the thread that has it will ([`Txs::abandon`]).
    pub(crate) fn take_to_end(&self, t: &TxShared) -> Option<Box<Transaction>> {
        let out = {
            let mut s = t.slot();
            s.abandoned = true;
            match std::mem::replace(&mut s.kernel, Kernel::Out) {
                Kernel::Idle(tx) => return Some(tx),
                Kernel::Out => true,
                Kernel::Gone => {
                    s.kernel = Kernel::Gone;
                    false
                }
            }
        };
        if out {
            t.status.stop(Reason::Terminated);
        }
        None
    }

    /// Drops `cursor` and then rolls back `tx`, on this thread if it is one
    /// of the crate's; `cleared` follows.
    ///
    /// Another thread is the application's, which drops a stream, a session
    /// or a future and must not wait (rmp #409): it ends a small transaction
    /// itself ([`Transaction::ends_quickly`]) and hands the rest to a thread
    /// of the crate. That is every cursor: what it holds may be large, in
    /// temporary files, or nested too deep for this thread's stack (rmp
    /// #411), and it does not tell. A transaction handed over stays
    /// registered until it has ended.
    pub(crate) fn clear_up(
        self: &Arc<Self>,
        mut tx: Option<(Box<Transaction>, Arc<TxShared>)>,
        cursor: Option<Cursor>,
        cleared: Option<Clearing>,
    ) {
        let here = threads::at_work();
        if let Some((tx, t)) = tx.take_if(|(tx, _)| !here && tx.ends_quickly()) {
            self.roll_back(&t, tx);
        }
        if tx.is_none() && cursor.is_none() {
            return;
        }
        let txs = self.clone();
        let work = move || {
            let (tx, t) = tx.unzip();
            // Last, and also when the drop of the cursor panics.
            let _tx = t.as_ref().map(|t| InUse { txs: &txs, t, tx });
            drop(cursor);
        };
        if here {
            work();
            return;
        }
        self.active().clearing += 1;
        let under_way = UnderWay(self.clone());
        threads::hand(work, move || {
            drop(cleared);
            drop(under_way);
        });
    }

    /// The listed transaction whose status is `status`.
    fn of_status(&self, status: &Arc<Status>) -> Option<Arc<TxShared>> {
        self.active()
            .by_id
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
    pub(crate) fn cancel_abandoned(self: &Arc<Self>, status: &Arc<Status>) {
        status.stop(Reason::Cancelled);
        if status.reason().is_some()
            && let Some(t) = self.of_status(status)
        {
            self.abandon(&t);
        }
    }

    /// The active transactions and operations the list shows.
    pub(crate) fn transactions(&self) -> Vec<Arc<TxShared>> {
        self.active()
            .by_id
            .values()
            .filter(|t| t.listed)
            .cloned()
            .collect()
    }
}

/// A clean-up under way, which `close` and the last drop of the database
/// wait for.
struct UnderWay(Arc<Txs>);

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.active().clearing -= 1;
        self.0.changed.notify_all();
    }
}

/// A statement's cursor on its way between the caller and the threads of the
/// crate. Dropped, it is cleared up without making the caller wait
/// ([`Txs::clear_up`]).
pub(crate) struct Kept {
    /// `None` only while dropped.
    cursor: Option<Cursor>,
    txs: Arc<Txs>,
}

impl Kept {
    pub(crate) fn new(cursor: Cursor, txs: &Arc<Txs>) -> Kept {
        Kept {
            cursor: Some(cursor),
            txs: txs.clone(),
        }
    }

    /// The cursor, for a clean-up of more than it.
    pub(crate) fn into_inner(mut self) -> Option<Cursor> {
        self.cursor.take()
    }
}

impl std::ops::Deref for Kept {
    type Target = Cursor;

    fn deref(&self) -> &Cursor {
        self.cursor.as_ref().expect("held until the drop")
    }
}

impl std::ops::DerefMut for Kept {
    fn deref_mut(&mut self) -> &mut Cursor {
        self.cursor.as_mut().expect("held until the drop")
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(c) = self.cursor.take() {
            self.txs.clear_up(None, Some(c), None);
        }
    }
}

/// What a session's statements ask of the database ([`Host`]). It does not
/// keep the database open: a stream's cursor holds it, whose clean-up on
/// another thread must not be the database's last holder ([`Txs`]).
pub(crate) struct WeakHost(pub(crate) Weak<DbInner>);

impl Host for WeakHost {
    fn authorise(
        &self,
        principal: &str,
        requests: &[Request],
        status: Option<&Arc<Status>>,
    ) -> Result<(), Error> {
        // A statement runs for a session, which holds the database.
        let db = self.0.upgrade().ok_or_else(closed_error)?;
        db.authorise_blocking(principal, requests, status)
    }

    fn graph_type(
        &self,
        principal: &str,
        uri: &str,
        status: Option<&Arc<Status>>,
    ) -> Result<Option<String>, Error> {
        let db = self.0.upgrade().ok_or_else(closed_error)?;
        db.external_type(principal, uri, status)
    }

    fn transactions(&self, principal: &str, status: Option<&Arc<Status>>) -> Vec<Vec<Value>> {
        let Some(db) = self.0.upgrade() else {
            return Vec::new();
        };
        db.txs
            .transactions()
            .iter()
            .filter(|t| {
                DbInner::show_request(principal, t)
                    .is_none_or(|r| db.authorise_blocking(principal, &[r], status).is_ok())
            })
            .map(|t| t.row())
            .collect()
    }
}

/// Waits on a request's thread ([`threads::wait`]) for `answer`, a future of
/// the application, until it ends or `status` is stopped.
///
/// # Errors
///
/// Those of `answer`; 25N14 for a stop.
fn until_stopped<T>(
    answer: impl Future<Output = Result<T, Error>>,
    status: Option<&Arc<Status>>,
) -> Result<T, Error> {
    threads::wait(async {
        let mut answer = pin!(answer);
        let Some(status) = status else {
            return answer.await;
        };
        let mut stopped = pin!(status.stopped());
        std::future::poll_fn(|cx| match stopped.as_mut().poll(cx) {
            Poll::Ready(r) => Poll::Ready(Err(r.error())),
            Poll::Pending => answer.as_mut().poll(cx),
        })
        .await
    })
}

/// A registered operation ([`DbInner::begin_operation`]).
pub(crate) struct Operation {
    txs: Arc<Txs>,
    t: Arc<TxShared>,
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.txs.unregister(&self.t);
    }
}

/// How a transaction ended ([`Txs::end_tx`]).
#[derive(Debug, Clone, Copy)]
enum Ended {
    /// Committed, by a storage commit that took this long.
    Committed(Duration),
    RolledBack,
    /// Its commit failed when it may already have been stored (TS-16 Unknown
    /// outcome).
    Unknown,
}

/// The kernel transaction of `t`, held by the thread that runs a statement
/// or a batch in it ([`Txs::checkout`]). Dropping it gives the
/// transaction back, unless:
///
/// * the thread is panicking: the statement may have done half of a
///   change, so the transaction is aborted and ended (rmp #407);
/// * the transaction was abandoned meanwhile: it is aborted and ended here,
///   by the thread that holds it, so nobody waits for the statement
///   (rmp #409);
/// * it was stopped meanwhile: it is aborted in place.
pub(crate) struct InUse<'a> {
    txs: &'a Txs,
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
        let panicking = crate::sync::thread::panicking();
        let mut failed = None;
        while failed.is_none() {
            {
                let mut s = self.t.slot();
                if s.abandoned || panicking {
                    break;
                }
                // A stop that comes after this check finds the transaction
                // idle and aborts it itself ([`Txs::stop`]).
                if self.t.status.reason().is_none() || !tx.is_active() {
                    s.kernel = Kernel::Idle(tx);
                    return;
                }
            }
            failed = catch_unwind(AssertUnwindSafe(|| tx.fail_active())).err();
        }
        // It ends, whatever panics: otherwise `close` would wait for ever.
        let aborted = catch_unwind(AssertUnwindSafe(|| tx.abort())).err();
        self.txs.end_tx(self.t, Ended::RolledBack);
        // A second panic while this thread panics would end the process.
        if let Some(p) = failed.or(aborted)
            && !panicking
        {
            resume_unwind(p);
        }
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
    /// Whether its statements may write (GT02).
    pub(crate) access: AccessMode,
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
            access: AccessMode::default(),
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
        let since = IsoDuration::new(
            0,
            0,
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
            i64::from(elapsed.subsec_nanos()),
        )
        .map_or(Value::Null, Value::from);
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

#[cfg(all(test, shuttle, not(loom)))]
mod shuttle_tests {
    use super::*;
    use crate::test_support::OWNER;
    use crate::test_support::algo::AllowAll;
    use crate::tx::tests::{db, read, reopen, tree};

    /// The commit of a transaction and a `close` that stops it at once, on
    /// the real engine: the commit is stored, or fails as stopped, and
    /// `close` ends in both cases. Never 25N05, which says that the
    /// transaction had ended before.
    #[test]
    fn shuttle_a_commit_that_meets_close_is_stored_or_stopped() {
        crate::test_support::concurrent::check_random(
            || {
                let (d, e) = db();
                let t = tree(&e);
                let db = Database::wrap(e, Options::new(Arc::new(AllowAll))).inner;
                let status = db.new_status();
                let tx = db
                    .begin_tx(
                        OWNER,
                        (Isolation::Serializable, AccessMode::ReadWrite),
                        &Limits::default(),
                        Given(Parameters::new()),
                        &status,
                    )
                    .unwrap();
                let mut kernel = db.txs.checkout(&tx).unwrap();
                kernel.put(t, b"k", b"v").unwrap();
                drop(kernel);
                let db2 = db.clone();
                let commit = ::shuttle::thread::spawn(move || db2.txs.commit_tx(&tx));
                db.close(Duration::ZERO).unwrap();
                let stored = match commit.join().unwrap() {
                    Ok(_) => Some(b"v".to_vec()),
                    Err(e) => {
                        assert_eq!(e.code(), "25N14", "{e}");
                        None
                    }
                };
                let e = reopen(d.path());
                assert_eq!(read(&e, t, b"k"), stored);
                e.close().unwrap();
            },
            1_000,
        );
    }
}
