//! [`Session`] and [`Transaction`] (TS-02; FR-SES-001 to FR-SES-004,
//! FR-GQL-005, FR-API-004, FR-API-007 to FR-API-009, FR-CAT-005,
//! FR-OBS-003 to FR-OBS-006).

use std::collections::{BTreeSet, HashMap};
use std::pin::pin;
use std::time::Duration;

use tokio::sync::Notify;

use super::contents::ContentStream;
use super::database::{DbInner, Kept, TxShared, Txs, WeakHost, ended};
use super::stream::{End, How, ResultStream};
use super::threads::{self, Lane, blocking, blocking_on};
use super::{Parameters, internal};
use crate::auth::{self, Action, Object, Request};
use crate::catalog::{Kind, ROOT, TokenKind};
use crate::error::{Error, Position};
use crate::gqlstatus::codes;
use crate::gqlstatus::record::Operation;
use crate::index::{SchemaKind, TypeSet};
use crate::proc::Procs;
use crate::query::ast::{EndTransaction, ProgramActivity};
use crate::query::binder::{SessionCtx, SessionParams, access_mode, session_zone};
use crate::query::bound::{SessionCmd, StatementKind};
use crate::query::exec::{self, Cursor};
use crate::query::lexer::only_ends_transaction;
use crate::query::plan::Description;
use crate::query::span::{Span, Spanned};
use crate::storage::engine::Engine;
use crate::storage::memory::Reservation;
use crate::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use crate::sync::{Arc, Mutex, PoisonError};
use crate::tx::status::{Reason, Status};
use crate::tx::{AccessMode, Isolation};
use crate::types::limits::{Given, MAX_BYTES, enter};
use crate::types::temporal::Zone;
use crate::types::{Value, temporal};

pub use crate::index::PropertyType;

/// The resource limits of a transaction (FR-API-007, FR-LIM-002). Each is
/// optional and none has a default: `Limits::default()` sets none.
///
/// **An open transaction holds back space.** While a transaction is open,
/// the database keeps every version its snapshot may still read, so one
/// left open and idle makes the data file grow with every update of
/// others. Without a time limit nothing ends it: set [`Limits::time`], or
/// watch the metric `transaction.oldest_snapshot_age`
/// ([`crate::obs::names::transactions::OLDEST_SNAPSHOT_AGE`]) and end it
/// with [`Session::terminate_transaction`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Time, measured from the start of the transaction, waits for locks
    /// and for the authoriser included; at its end the transaction fails
    /// with 25N14. It also limits an import, a graph or database export and
    /// an index or constraint creation.
    pub time: Option<Duration>,
    /// Bytes the transaction may hold from the memory accountant: its
    /// operators' reservations, its writes and the old versions they create
    /// (FR-LIM-007).
    pub memory: Option<u64>,
    /// Rows each statement may return.
    pub rows: Option<u64>,
    /// Bytes each statement may return, as the sizes of its values in the
    /// record encoding (FR-LIM-002).
    pub bytes: Option<u64>,
}

/// The options of [`Session::begin`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransactionOptions {
    /// Serializable (the default) or snapshot isolation (FR-TX-004).
    pub isolation: Isolation,
    /// Whether the transaction may write, as `START TRANSACTION READ ONLY`
    /// and `READ WRITE` (the default) say (GT02).
    pub access_mode: AccessMode,
    /// The transaction's limits; `None` inherits the session's.
    pub limits: Option<Limits>,
    /// The `tx_metadata` shown by the transaction list and in its events.
    pub metadata: Parameters,
}

/// An active transaction as [`Session::list_transactions`] shows it
/// (FR-OBS-003).
#[derive(Debug, Clone, PartialEq)]
pub struct TransactionInfo {
    /// Its identifier.
    pub id: u64,
    /// Its principal.
    pub principal: String,
    /// `Running`, or `Terminated with reason: …`.
    pub status: String,
    /// The time since it started.
    pub elapsed: Duration,
    /// The statement running or last run, if any.
    pub current_query: Option<String>,
    /// Its `tx_metadata`.
    pub metadata: Parameters,
}

/// The kind of an index (FR-IDX-001). A single-property, a range and a
/// composite index are one structure, a range index (TS-18): the first
/// two on one property, the third on several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexKind {
    /// A range index on exactly one property.
    SingleProperty,
    /// A range index on two or more properties.
    Composite,
    /// A label or edge-type lookup index: no label and no property.
    Lookup,
    /// A range (ordered) index on one or more properties.
    Range,
    /// A point index on one property (FR-TYPE-005).
    Point,
}

/// The elements an index or constraint covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entity {
    /// Nodes, by label.
    Node,
    /// Edges, by edge type.
    Relationship,
}

/// One type of a property type constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeSpec {
    /// The property type `T`.
    Of(PropertyType),
    /// `LIST<T NOT NULL>`.
    ListOf(PropertyType),
    /// A type as GQL writes it, with its length, precision or width:
    /// `STRING(20)`, `DECIMAL(10, 2)`, `UINT8`, `LIST<BYTES(16) NOT NULL>`. A
    /// type of a property, or a list of one whose elements are not null.
    Declared(String),
}

/// The kind of a constraint (FR-IDX-002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintKind {
    /// Uniqueness of the properties' values.
    Unique,
    /// Existence of the property.
    Exists,
    /// The property's type is one of a closed union of types.
    PropertyType(Vec<TypeSpec>),
    /// Node key: existence and uniqueness.
    NodeKey,
}

/// What a session's requests run against.
struct SessionState {
    current_schema: u64,
    /// The path of the current schema when it became current, for the
    /// diagnostic records (GA08): a statement does not read it again.
    schema_path: Arc<str>,
    current_graph: u64,
    /// The time zone (GS15).
    zone: Zone,
    /// The parameters (GS01-GS03), and the memory reserved for each.
    params: SessionParams,
    held: HashMap<Box<str>, Reservation>,
    /// Whether the database knows that the session may have parameters
    /// ([`DbInner::note_parameters`]).
    noted: bool,
    /// The active transaction (FR-GQL-005): one at most, begun by `START
    /// TRANSACTION` or [`Session::begin`].
    active: Option<Arc<TxShared>>,
    /// The status of the request that runs ([`Busy`]), for
    /// [`Session::cancel`].
    running: Option<Arc<Status>>,
}

/// The parameters of a session and their memory.
type Parted = (SessionParams, HashMap<Box<str>, Reservation>);

impl SessionInner {
    /// Drops every parameter, once the state's lock is free: the file of a
    /// binding table reports to the application's metrics sink when it goes.
    pub(super) fn reset_parameters(&self) {
        let old = self.state().take_parameters();
        drop(old);
    }
}

impl SessionState {
    /// Takes every parameter out of the session.
    fn take_parameters(&mut self) -> Parted {
        (
            std::mem::take(&mut self.params),
            std::mem::take(&mut self.held),
        )
    }
}

/// The shared state of a session.
pub(crate) struct SessionInner {
    pub(crate) db: Arc<DbInner>,
    pub(crate) principal: String,
    home_schema: u64,
    /// The path of the home schema.
    home_path: Arc<str>,
    home_graph: u64,
    /// Held for a few instructions and never while the application's code
    /// runs, so a `Drop` may take it (rmp #409).
    state: Mutex<SessionState>,
    gate: Arc<Gate>,
    closed: AtomicBool,
    limits: Mutex<Limits>,
    procs: Procs,
}

impl Drop for SessionInner {
    /// Dropping the session rolls back its active transaction (FR-GQL-005).
    fn drop(&mut self) {
        // Before the database: their files are among its own.
        self.reset_parameters();
        let t = self
            .state
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .take();
        if let Some(t) = t {
            self.db.txs.abandon(&t);
        }
    }
}

/// No request of the session runs.
const FREE: u32 = 0;
/// One runs: another fails with 25N03 (FR-SES-004).
const BUSY: u32 = 1;
/// A thread of the crate clears up after a stream that was dropped: the next
/// request waits for it, since its caller has not made two at once.
const CLEARING: u32 = 2;

/// Whether the session takes a request: [`FREE`], [`BUSY`] or [`CLEARING`].
#[derive(Default)]
struct Gate {
    state: AtomicU32,
    /// Notified when a clean-up ends.
    cleared: Notify,
}

/// A clean-up of a session's last request ([`CLEARING`]). Dropped, it lets
/// the next one start.
pub(crate) struct Clearing(Arc<Gate>);

impl Drop for Clearing {
    fn drop(&mut self) {
        self.0.state.store(FREE, Ordering::Release);
        self.0.cleared.notify_waiters();
    }
}

/// The session's busy flag, held while a request runs (FR-SES-004), with
/// the request's status. The thread that does the request's work holds a
/// clone, so a session whose caller dropped the request's future stays busy
/// until the work has stopped (rmp #425). The last clone frees the session.
#[derive(Clone)]
pub(crate) struct Busy(Arc<Held>);

impl std::ops::Deref for Busy {
    type Target = Held;

    fn deref(&self) -> &Held {
        &self.0
    }
}

/// What [`Busy`] shares.
pub(crate) struct Held {
    pub(crate) session: Arc<SessionInner>,
    /// The active transaction's status, or a new one, which the request's
    /// own transaction or operation takes.
    pub(crate) status: Arc<Status>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.session.state().running = None;
        // Unless a clean-up has taken it over.
        let _ = self.session.gate.state.compare_exchange(
            BUSY,
            FREE,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
}

impl Busy {
    /// Leaves the session to a clean-up. `None` while another clone keeps it
    /// busy: a query-result export goes on after its stream.
    fn clearing(self) -> Option<Clearing> {
        if Arc::strong_count(&self.0) > 1 {
            return None;
        }
        let gate = self.session.gate.clone();
        // From here `Session::cancel` finds no request.
        self.session.state().running = None;
        gate.state.store(CLEARING, Ordering::Release);
        Some(Clearing(gate))
    }
}

/// Cancels the request of `status` when dropped before it is disarmed: the
/// caller has dropped the future that awaits the request (rmp #390).
pub(crate) struct StopOnDrop<'a> {
    txs: &'a Arc<Txs>,
    status: &'a Arc<Status>,
    armed: bool,
}

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.txs.cancel_abandoned(self.status);
        }
    }
}

/// Awaits `work`, the request of `status`, cancelling it if this future is
/// dropped first.
pub(crate) async fn stoppable<T>(
    db: &DbInner,
    status: &Arc<Status>,
    work: impl Future<Output = T>,
) -> T {
    let mut guard = StopOnDrop {
        txs: &db.txs,
        status,
        armed: true,
    };
    let r = work.await;
    guard.armed = false;
    r
}

/// What a request holds between the threads that work for it: its
/// transaction, which it must itself end or leave to the session, its cursor
/// and the session's busy flag. Dropped, it ends what is left (rmp #407),
/// without waiting for it (rmp #409). Nothing is left once the request has
/// ended.
pub(crate) struct Owned {
    pub(crate) session: Arc<SessionInner>,
    pub(crate) tx: Arc<TxShared>,
    /// [`End::Keep`] once the transaction has ended, too.
    pub(crate) end: End,
    pub(crate) cursor: Option<Kept>,
    pub(crate) busy: Option<Busy>,
}

impl Owned {
    /// Drops the cursor and ends the transaction, if the request must, then
    /// frees the session ([`Txs::clear_up`]).
    pub(crate) fn let_go(&mut self) {
        let end = std::mem::replace(&mut self.end, End::Keep);
        let cursor = self.cursor.take().and_then(Kept::into_inner);
        let busy = self.busy.take();
        let txs = &self.session.db.txs;
        let tx = match end {
            End::Keep => None,
            End::Auto => txs.take_to_end(&self.tx),
            End::Commit | End::Rollback => {
                self.session.clear(&self.tx);
                txs.take_to_end(&self.tx)
            }
        };
        if tx.is_none() && cursor.is_none() {
            return;
        }
        let tx = tx.map(|tx| (tx, self.tx.clone()));
        txs.clear_up(tx, cursor, busy.and_then(Busy::clearing));
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        self.let_go();
    }
}

impl SessionInner {
    /// Takes the busy flag for a request in the active transaction, or in
    /// one of its own, once the clean-up after a dropped stream has ended.
    ///
    /// # Errors
    ///
    /// 08N09 after the database's `close`, and while it waits unless the
    /// session has an active transaction; 08000 on a closed session; 25N03
    /// while another request of the session runs.
    pub(crate) async fn acquire(self: &Arc<Self>) -> Result<Busy, Error> {
        self.take_busy(false).await
    }

    /// Takes the busy flag for an operation, which runs transactions of its
    /// own: its status is never the active transaction's.
    ///
    /// # Errors
    ///
    /// As [`SessionInner::acquire`]; 08N09 while `close` waits.
    pub(crate) async fn acquire_operation(self: &Arc<Self>) -> Result<Busy, Error> {
        self.take_busy(true).await
    }

    async fn take_busy(self: &Arc<Self>, operation: bool) -> Result<Busy, Error> {
        loop {
            // Made before the gate is looked at: it completes for every
            // clean-up that ends from here on (`Notify::notify_waiters`).
            let cleared = pin!(self.gate.cleared.notified());
            if !operation && self.active().is_some() {
                self.db.check_not_closed()?;
            } else {
                self.db.check_open()?;
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(session_closed());
            }
            match self
                .gate
                .state
                .compare_exchange(FREE, BUSY, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(CLEARING) => cleared.await,
                Err(_) => {
                    return Err(Error::new(
                        codes::C25N03,
                        "concurrent access violation: another request of the session is running",
                    ));
                }
            }
        }
        let status = {
            let mut st = self.state();
            let status = match &st.active {
                Some(t) if !operation => t.status.clone(),
                _ => self.db.new_status(),
            };
            st.running = Some(status.clone());
            status
        };
        Ok(Busy(Arc::new(Held {
            session: self.clone(),
            status,
        })))
    }

    fn state(&self) -> crate::sync::MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ctx(&self, st: &SessionState) -> SessionCtx {
        SessionCtx {
            principal: self.principal.clone(),
            home_schema: self.home_schema,
            home_graph: self.home_graph,
            current_schema: st.current_schema,
            current_graph: st.current_graph,
            zone: st.zone.clone(),
            params: st.params.clone(),
            procs: self.procs.clone(),
        }
    }

    /// The path of the current schema.
    pub(crate) fn schema_path(&self) -> Arc<str> {
        self.state().schema_path.clone()
    }

    /// The active transaction.
    pub(crate) fn active(&self) -> Option<Arc<TxShared>> {
        self.state().active.clone()
    }

    /// Clears the active transaction if it is `t`.
    pub(crate) fn clear(&self, t: &Arc<TxShared>) {
        let mut st = self.state();
        if st.active.as_ref().is_some_and(|a| Arc::ptr_eq(a, t)) {
            st.active = None;
        }
    }

    /// Ends the session (`SESSION CLOSE`): rolls back its active
    /// transaction; later requests fail with 08000.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.reset_parameters();
        let t = self.state().active.take();
        if let Some(t) = t {
            self.db.txs.abandon(&t);
        }
    }

    fn limits(&self) -> Limits {
        *self.limits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` as operation `what` ([`DbInner::begin_operation`]) of the
    /// request of `status`, with an engine handle that the status stops.
    fn operation<T>(
        &self,
        what: &str,
        status: &Arc<Status>,
        f: impl FnOnce(&Engine) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Dropped after `engine`: `close` waits for it.
        let _listed = self
            .db
            .begin_operation(&self.principal, &self.limits(), what, status)?;
        let engine = self.db.engine_handle()?.with_status(status.clone());
        f(&engine)
    }

    /// [`SessionInner::operation`] for one that commits by itself. A panic once
    /// its last commit has begun is 08007 with the cause 50N00, since what it
    /// made may be stored (TS-16 Unknown outcome); it is reported.
    fn storing<T>(
        &self,
        what: &str,
        status: &Arc<Status>,
        f: impl FnOnce(&Engine) -> Result<T, Error>,
    ) -> Result<T, Error> {
        threads::guarded(|| self.operation(what, status, f)).unwrap_or_else(|| {
            let e = internal("a statement's thread panicked");
            Err(if status.commit_begun() {
                Error::commit_unknown(e)
            } else {
                e
            })
        })
    }

    /// Runs `f`, which looks an object up for a request in the active
    /// transaction, or in one of its own to come, with an engine handle that
    /// `status` stops; `close` awaits it ([`DbInner::begin_unlisted`]).
    fn lookup<T>(
        &self,
        status: &Arc<Status>,
        f: impl FnOnce(&Engine) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let within = self.active().is_some();
        // The active transaction has its own time limit.
        let time = if within { None } else { self.limits().time };
        // Dropped after `engine`.
        let _awaited = self.db.begin_unlisted(time, within, status)?;
        let engine = self.db.engine_handle()?.with_status(status.clone());
        f(&engine)
    }

    /// Asks the authoriser one request on the catalog object at `path`,
    /// until it answers or `status` is stopped.
    fn ask(
        &self,
        action: Action,
        path: String,
        owner: String,
        status: &Arc<Status>,
    ) -> Result<(), Error> {
        self.db.authorise_blocking(
            &self.principal,
            &[(action, Object::Catalog(path), owner)],
            Some(status),
        )
    }

    /// Runs `f` on the active transaction, or on a transaction of its own
    /// committed after it (management calls that join a transaction,
    /// FR-CAT-004).
    fn in_transaction<T>(
        &self,
        status: &Arc<Status>,
        f: impl FnOnce(&mut crate::tx::Transaction) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if let Some(t) = self.active() {
            t.status.check()?;
            let mut tx = self.db.txs.checkout(&t)?;
            if t.access == AccessMode::ReadOnly {
                tx.fail_active();
                return Err(writes_in_read_only());
            }
            return f(&mut tx).inspect_err(|_| tx.fail_active());
        }
        let t = self.db.begin_tx(
            &self.principal,
            (Isolation::Serializable, AccessMode::ReadWrite),
            &self.limits(),
            Given(Parameters::new()),
            status,
        )?;
        let r = self.db.txs.checkout(&t).and_then(|mut tx| f(&mut tx));
        match r {
            Ok(v) => {
                self.db.txs.commit_tx(&t)?;
                Ok(v)
            }
            Err(e) => {
                self.db.txs.abandon(&t);
                Err(e)
            }
        }
    }
}

/// Reads the graph at the absolute path `graph` with `e`: its identifier,
/// path and owner.
fn graph_of(e: &Engine, graph: &str) -> Result<(u64, String, String), Error> {
    graph_at(&mut e.begin(Isolation::Snapshot)?, graph)
}

/// As [`graph_of`], in `tx`.
fn graph_at(tx: &mut crate::tx::Transaction, graph: &str) -> Result<(u64, String, String), Error> {
    let names: Vec<&str> = graph.split('/').filter(|n| !n.is_empty()).collect();
    match tx.resolve(&names)? {
        Some(o) if o.kind == Kind::Graph => Ok((o.id, format!("/{}", names.join("/")), o.owner)),
        _ => Err(Error::new(
            codes::C22N51,
            "graph reference not found: the path names no graph",
        )),
    }
}

/// The set of the property type that `text` writes.
///
/// # Errors
///
/// 22N11 for a text that is no value type, or that of no property.
fn declared_type(
    text: &str,
    tx: &mut crate::tx::Transaction,
    ctx: &SessionCtx,
) -> Result<TypeSet, Error> {
    let bad = || {
        Error::new(
            codes::C22N11,
            format!("invalid argument: '{text}' is not a type of a property type constraint"),
        )
    };
    let t = crate::query::binder::bind_value_type(text, tx, ctx).map_err(|e| {
        if e.code() == "25N14" {
            return e;
        }
        bad().caused_by(e)
    })?;
    TypeSet::declared(t).ok_or_else(bad)
}

/// The error of a request on a closed session (08000, FR-GQL-005).
fn session_closed() -> Error {
    Error::new(codes::C08000, "connection exception: the session is closed")
}

/// A statement opened in its transaction, authorised and not yet pulled.
pub(crate) struct Opened {
    /// With its cursor; without one when the request has ended: it is the
    /// `ROLLBACK` of an aborted transaction.
    pub(crate) owned: Owned,
    pub(crate) close: bool,
    /// The request is nothing but a `ROLLBACK` ([`only_rolls_back`]).
    pub(crate) only_rolls_back: bool,
}

/// What the request of a remote client has besides its text and parameters
/// (TS-22 Sessions): it holds no session or transaction statement
/// (FR-BOLT-016).
#[derive(Default)]
#[cfg_attr(
    not(any(test, feature = "bolt")),
    allow(dead_code, reason = "only the Bolt server endpoint makes one")
)]
pub(crate) struct Remote {
    /// The statement must not modify data or the catalog.
    pub(crate) read_only: bool,
    /// The limits of its auto-commit transaction; `None` for the session's.
    pub(crate) limits: Option<Limits>,
    /// The metadata of its auto-commit transaction.
    pub(crate) metadata: Parameters,
}

/// The error of a session or transaction statement in `text`, a [`Remote`]
/// request. It has the position of that statement.
fn controls_remotely(text: &str) -> Error {
    let e = Error::new(
        codes::C42000,
        "syntax error or access rule violation: a session or transaction statement in a Bolt \
         request: use BEGIN, COMMIT, ROLLBACK and RESET",
    );
    let Ok(ast) = crate::query::parser::parse_program(text) else {
        return e;
    };
    let span = match &ast.activity {
        // A statement before the end of its transaction.
        Some(Spanned(ProgramActivity::Transaction(t), _))
            if t.start.is_none() && t.end.is_some() =>
        {
            t.end.as_ref().map(|e| e.1)
        }
        Some(Spanned(ProgramActivity::Transaction(t), _)) if t.start.is_none() => {
            session_close(text)
        }
        Some(Spanned(_, span)) => Some(*span),
        None => session_close(text),
    };
    match span {
        Some(s) => e.at(Position::of(text, s.start.offset as usize)),
        None => e,
    }
}

/// The span of the `SESSION CLOSE` that ends `text`: its last two tokens.
fn session_close(text: &str) -> Option<Span> {
    let tokens = crate::query::lexer::tokenize(text, None).ok()?;
    let at = tokens.len().checked_sub(3)?;
    Some(tokens[at].span)
}

/// The error of a statement that modifies data in read access mode, as
/// Neo4j's: 08N03 with the cause 42N02.
fn writes_in_read_mode() -> Error {
    Error::new(
        codes::C08N03,
        "failed to write to graph: the access mode of the transaction is read",
    )
    .caused_by(Error::new(
        codes::C42N02,
        "writing in read access mode: the statement modifies data",
    ))
}

/// The error of a statement that modifies data or the catalog in a
/// transaction whose access mode is read only (GT02).
fn writes_in_read_only() -> Error {
    Error::new(
        codes::C25G03,
        "invalid transaction state: a write in a read-only GQL-transaction",
    )
}

/// What a request does to the session's transaction.
fn end_of(e: Option<EndTransaction>) -> End {
    match e {
        Some(EndTransaction::Commit) => End::Commit,
        Some(EndTransaction::Rollback) => End::Rollback,
        None => End::Keep,
    }
}

/// Whether the request `text`, which ends its transaction as `end`, is
/// nothing but a `ROLLBACK` that lpg supports. That its transaction was
/// stopped, before it or while it runs, or aborted by an earlier failure does
/// not make it fail ([`fails_as_aborted`]), as it does not make
/// [`Transaction::rollback`] fail (rmp #434, FR-GQL-005).
fn only_rolls_back(text: &str, end: End) -> bool {
    end == End::Rollback && only_ends_transaction(text)
}

/// Whether `e`, the error of a request in its active transaction `t`, only
/// tells that `t` is aborted, by a stop (25N14) or by an earlier failure
/// (25N05). A transaction whose commit has begun also gives 25N05 once it has
/// ended, and may be stored. Another error, such as that of an unusable
/// database, is the request's own.
pub(crate) fn fails_as_aborted(t: &TxShared, e: &Error) -> bool {
    matches!(e.code(), "25N14" | "25N05") && !t.status.commit_begun()
}

/// `e`, the error of the request `text` that did not start, with what the
/// request does and its working schema (GA08). The text is parsed again: most
/// failures come before the plan that says it.
fn of_request(s: &SessionInner, status: &Status, text: &str, e: Error) -> Error {
    let operation = crate::query::parser::parse_request(text, Some(status))
        .map(|p| p.operation())
        .unwrap_or_default();
    e.within(operation, &s.schema_path(), &[])
}

/// Opens the request `text` ([`open`]). Its error says what the request does
/// and its working schema (GA08). Runs on a request thread.
pub(crate) fn open_request(
    busy: &Busy,
    text: &str,
    params: &Parameters,
    profiling: bool,
    via: Option<&Arc<TxShared>>,
    remote: Option<Remote>,
) -> Result<Opened, Error> {
    let mut operation = None;
    open(busy, text, params, profiling, via, remote, &mut operation).map_err(|e| match operation {
        Some(o) => e.within(o, &busy.session.schema_path(), &[]),
        None => of_request(&busy.session, &busy.status, text, e),
    })
}

/// Parses, chooses the transaction for, binds, plans and authorises the
/// request `text` (TS-02, TS-23; FR-GQL-005). `via` is the API
/// transaction the request is made through, which must be the active one.
/// If it parses the text, it leaves in `operation` what the text does.
fn open(
    busy: &Busy,
    text: &str,
    params: &Parameters,
    profiling: bool,
    via: Option<&Arc<TxShared>>,
    remote: Option<Remote>,
    operation: &mut Option<Operation>,
) -> Result<Opened, Error> {
    let (s, status) = (&busy.session, &busy.status);
    // A failed statement aborts its transaction (TS-20).
    let fail = |e| {
        if let Some(t) = s.active()
            && let Ok(mut tx) = s.db.txs.checkout(&t)
        {
            tx.fail_active();
        }
        e
    };
    // A statement the plan cache holds compiled is not parsed again here
    // (rmp #220).
    let cached =
        s.db.with_engine(|e| crate::query::exec::cached_activity(e, text))
            .ok()
            .flatten();
    let (start, end, session) = match cached {
        Some(a) => a,
        None => {
            // `close` awaits the parse and the time limit stops it (rmp #628):
            // the active transaction sees to both, if there is one.
            let _awaited = match s.active() {
                Some(_) => None,
                None => {
                    let given = remote.as_ref().and_then(|r| r.limits.as_ref());
                    let time = given.map_or_else(|| s.limits().time, |l| l.time);
                    Some(s.db.begin_unlisted(time, false, status)?)
                }
            };
            // A ROLLBACK ends a stopped transaction, however many comments
            // it has.
            let watched = (!only_ends_transaction(text)).then_some(&**status);
            let ast = crate::query::parser::parse_request(text, watched);
            // A text that does not parse does nothing that is known.
            *operation = Some(ast.as_ref().map(|p| p.operation()).unwrap_or_default());
            let ast = ast.map_err(fail)?;
            let close = ast.session_close;
            match &ast.activity {
                Some(Spanned(ProgramActivity::Transaction(t), _)) => {
                    // A list with both modes starts no transaction.
                    let start = match &t.start {
                        Some(Spanned(start, span)) => Some(access_mode(start).map_err(|e| {
                            fail(e.at(Position::of(text, span.start.offset as usize)))
                        })?),
                        None => None,
                    };
                    (start, t.end.as_ref().map(|e| e.0), close)
                }
                Some(Spanned(ProgramActivity::Session(_), _)) => (None, None, true),
                None => (None, None, close),
            }
        }
    };
    if remote.is_some() && (start.is_some() || end.is_some() || session) {
        return Err(fail(controls_remotely(text)));
    }
    let Remote {
        read_only,
        limits,
        metadata,
    } = remote.unwrap_or_default();
    // The busy flag keeps the session's other requests out, so what is read
    // here holds without the state's lock, which the application's code,
    // called when a transaction begins, must not run under.
    let active = s.active();
    if let Some(v) = via
        && !active.as_ref().is_some_and(|a| Arc::ptr_eq(a, v))
    {
        return Err(ended());
    }
    if start.is_some() && active.is_some() {
        return Err(Error::new(
            codes::C25G01,
            "invalid transaction state: active GQL-transaction",
        ));
    }
    if end.is_some() && active.is_none() && start.is_none() {
        return Err(Error::new(
            codes::C2D000,
            "invalid transaction termination: no transaction is active",
        ));
    }
    let (t, end) = match active {
        Some(a) => (a, end_of(end)),
        None => {
            let t = s.db.begin_tx(
                &s.principal,
                (Isolation::Serializable, start.unwrap_or_default()),
                &limits.unwrap_or_else(|| s.limits()),
                Given(metadata),
                status,
            )?;
            if start.is_some() {
                s.state().active = Some(t.clone());
                (t, end_of(end))
            } else {
                (t, End::Auto)
            }
        }
    };
    // From here a failure or a panic ends the request's transaction.
    let mut owned = Owned {
        session: s.clone(),
        tx: t,
        end,
        cursor: None,
        busy: None,
    };
    let ctx = s.ctx(&s.state());
    let only_rolls_back = only_rolls_back(text, end);
    let cursor = match open_in(
        s,
        &owned.tx,
        text,
        params,
        profiling,
        &ctx,
        (end == End::Auto, read_only),
    ) {
        Ok(c) => c,
        Err(e) if only_rolls_back && fails_as_aborted(&owned.tx, &e) => {
            owned.let_go();
            return Ok(Opened {
                owned,
                close: false,
                only_rolls_back,
            });
        }
        Err(e) => return Err(e),
    };
    let close = cursor.control().close;
    owned.cursor = Some(Kept::new(cursor, &s.db.txs));
    Ok(Opened {
        owned,
        close,
        only_rolls_back,
    })
}

fn open_in(
    s: &Arc<SessionInner>,
    t: &Arc<TxShared>,
    text: &str,
    params: &Parameters,
    profiling: bool,
    ctx: &SessionCtx,
    (auto_commit, read_only): (bool, bool),
) -> Result<Cursor, Error> {
    let mut guard = s.db.txs.checkout(t)?;
    let tx = &mut *guard;
    // The request's own transaction, committed when its statement ends
    // (FR-GQL-005): a read statement in it drops its read set (rmp #243).
    tx.auto_commit = auto_commit;
    // Given back stopped, the transaction is aborted.
    t.status.check()?;
    // A statement of a transaction an earlier failure aborted fails with
    // 25N05, even one that reads nothing (TS-20).
    tx.check_active()?;
    *t.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_string());
    let mut cursor = if profiling {
        exec::profile(text, tx, ctx, params)?
    } else {
        exec::run(text, tx, ctx, params)?
    };
    // TS-23: every pair the plan can perform, asked before any effect.
    let writes = cursor.is_catalog() || cursor.kind() != StatementKind::Read;
    let allowed = if read_only && writes {
        Err(writes_in_read_mode())
    } else if writes && t.access == AccessMode::ReadOnly {
        Err(writes_in_read_only())
    } else {
        Ok(())
    };
    let asked = allowed
        .and_then(|()| cursor.requests(tx))
        .and_then(|r| s.db.authorise_blocking(&s.principal, &r, Some(&t.status)))
        .and_then(|()| cursor.resolve(tx));
    if let Err(e) = asked {
        tx.fail_active();
        return Err(match &cursor.control().schema {
            Some(schema) => e.in_schema(schema),
            None => e,
        });
    }
    let status = t.status.clone();
    cursor.set_check(Arc::new(move |_| status.check()));
    if !cursor.control().session.is_empty() {
        apply(s, &mut cursor, tx)?;
    }
    Ok(cursor)
}

/// Applies the session commands of `cursor`, in order: the values of the
/// parameters are all evaluated before the first command changes the session.
/// The session keeps them whatever becomes of the transaction, as it keeps its
/// schema and its graph.
fn apply(
    s: &Arc<SessionInner>,
    cursor: &mut Cursor,
    tx: &mut crate::tx::Transaction,
) -> Result<(), Error> {
    let commands = cursor.control().session.clone();
    let sets = |c: &SessionCmd| matches!(c, SessionCmd::Parameter { .. });
    let mut paths = Vec::new();
    for c in &commands {
        if let SessionCmd::Schema(id) = c {
            paths.push(if *id == s.home_schema {
                s.home_path.clone()
            } else {
                format!("/{}", tx.path(*id)?.unwrap_or_default().join("/")).into()
            });
        }
    }
    let mut paths = paths.into_iter();
    let mut held = Vec::new();
    let mut values = Vec::new();
    if commands.iter().any(sets) {
        values = cursor.session_values(tx)?;
        for v in &values {
            let bytes = exec::value_bytes(v) as u64 + exec::table::table_bytes(v);
            let r = tx.engine().core().pool.reserve(bytes);
            held.push(Some(r.inspect_err(|_| tx.fail_active())?));
        }
    }
    // Dropped after the lock ([`SessionInner::reset_parameters`]).
    let mut old: (Vec<Value>, Vec<Parted>) = (Vec::new(), Vec::new());
    let mut st = s.state();
    for cmd in commands {
        match cmd {
            SessionCmd::Schema(id) => {
                st.current_schema = id;
                if let Some(path) = paths.next() {
                    st.schema_path = path;
                }
            }
            SessionCmd::Graph(id) => st.current_graph = id,
            SessionCmd::TimeZone(zone) => st.zone = zone,
            SessionCmd::Parameter { name, column } => {
                let (Some(v), Some(Some(r))) =
                    (values.get(column), held.get_mut(column).map(Option::take))
                else {
                    return Err(internal("a session parameter without a value"));
                };
                old.0
                    .extend(Arc::make_mut(&mut st.params.0).insert(name.to_string(), v.clone()));
                st.held.insert(name, r);
            }
            SessionCmd::ResetParameters => old.1.push(st.take_parameters()),
            SessionCmd::ResetParameter(name) => {
                if st.held.remove(&name).is_some() {
                    old.0.extend(Arc::make_mut(&mut st.params.0).remove(&*name));
                }
            }
        }
    }
    let first = !st.noted && !st.held.is_empty();
    st.noted |= first;
    drop(st);
    drop(old);
    if first {
        s.db.note_parameters(Arc::downgrade(s));
    }
    Ok(())
}

/// A session (FR-SES-001): a principal, a home schema and graph, at most
/// one active transaction and the limits its transactions inherit. A
/// cheap clone; requests of clones share the busy flag, so a request that
/// arrives while another runs fails with 25N03 (FR-SES-004). Dropping the
/// last clone, or `SESSION CLOSE`, rolls back the active transaction
/// (FR-GQL-005).
///
/// The drop does not wait for a large rollback, which a thread of the crate
/// does. A session keeps its database open, though: the drop of the last one,
/// after that of the last [`Database`](super::Database) and without
/// [`Database::close`](super::Database::close), waits for the rollback and
/// for the database's threads, as described there. Await `close` first.
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<SessionInner>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("principal", &self.inner.principal)
            .finish_non_exhaustive()
    }
}

impl Session {
    pub(crate) fn new(
        db: Arc<DbInner>,
        principal: String,
        (home_schema, home_path): (u64, Arc<str>),
        home_graph: u64,
    ) -> Session {
        let procs = Procs {
            registry: db.registry.clone(),
            host: Some(Arc::new(WeakHost(Arc::downgrade(&db)))),
        };
        Session {
            inner: Arc::new(SessionInner {
                db,
                principal,
                home_schema,
                home_path: home_path.clone(),
                home_graph,
                state: Mutex::new(SessionState {
                    current_schema: home_schema,
                    schema_path: home_path,
                    current_graph: home_graph,
                    zone: Zone::UTC,
                    params: SessionParams::default(),
                    held: HashMap::new(),
                    noted: false,
                    active: None,
                    running: None,
                }),
                gate: Arc::default(),
                closed: AtomicBool::new(false),
                limits: Mutex::new(Limits::default()),
                procs,
            }),
        }
    }

    /// The session's principal.
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.inner.principal
    }

    /// The limits the session's transactions inherit.
    #[must_use]
    pub fn limits(&self) -> Limits {
        *self
            .inner
            .limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the limits the session's later transactions inherit, and that
    /// its auto-commit statements use (FR-API-007).
    pub fn set_limits(&self, limits: Limits) {
        *self
            .inner
            .limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = limits;
    }

    /// The session's time zone (GS15): the name of an IANA zone, or an offset
    /// such as `+05:30`. A new session has `+00:00`.
    #[must_use]
    pub fn time_zone(&self) -> String {
        let zone = self.inner.state().zone.clone();
        match zone.name() {
            Some(name) => name.to_string(),
            None => temporal::offset_text(zone.offset(temporal::now()).seconds()),
        }
    }

    /// Sets the session's time zone, as `SESSION SET TIME ZONE` does: an
    /// offset such as `+05:30`, or the name of an IANA zone. The
    /// current-time functions of later requests are in it, and so is a zoned
    /// value made from a text or a record that states no zone.
    ///
    /// # Errors
    ///
    /// 22007 for any other text; the session keeps its zone.
    pub fn set_time_zone(&self, zone: &str) -> Result<(), Error> {
        let zone = session_zone(zone)?;
        self.inner.state().zone = zone;
        Ok(())
    }

    /// Gives the session back its home schema, its home graph and the time
    /// zone UTC, and drops its parameters, as `SESSION RESET` does for later
    /// requests (GS04).
    pub fn reset(&self) {
        self.reset_schema();
        self.reset_graph();
        self.reset_time_zone();
        self.reset_parameters();
    }

    /// Drops the session's parameters, as with `SESSION RESET ALL PARAMETERS`
    /// (GS08).
    pub fn reset_parameters(&self) {
        self.inner.reset_parameters();
    }

    /// The graph at the absolute path `path`, such as `/public/lpg`, as the
    /// value of a parameter (GE04): `USE $g` works in it. The active
    /// transaction, if there is one, looks it up. A statement that reads or
    /// changes the graph is authorised for it as with its name.
    ///
    /// # Errors
    ///
    /// 22N51 if the path names no graph; those of [`Session::execute`] for a
    /// session that is busy or closed.
    pub async fn graph(&self, path: &str) -> Result<Value, Error> {
        let busy = self.inner.acquire().await?;
        let path = path.to_string();
        self.request(busy, move |s, status| {
            let id = match s.active() {
                Some(t) => {
                    t.status.check()?;
                    graph_at(&mut *s.db.txs.checkout(&t)?, &path)?.0
                }
                None => s.lookup(status, |e| graph_of(e, &path))?.0,
            };
            Ok(Value::Graph(id))
        })
        .await
    }

    /// The path of the graph that `reference`, a value of a result column
    /// ([`Value::Graph`]), refers to: what [`Session::graph`] turns into the
    /// same reference. The active transaction, if there is one, looks it up.
    ///
    /// # Errors
    ///
    /// 22G03 for a value that is not a graph reference; 22G11 for a graph
    /// that was dropped; those of [`Session::execute`] for a session that is
    /// busy or closed.
    pub async fn graph_path(&self, reference: &Value) -> Result<String, Error> {
        let Value::Graph(id) = *reference else {
            return Err(crate::query::expr::invalid_type(
                "a value that is not a graph reference has no path",
            ));
        };
        let busy = self.inner.acquire().await?;
        self.request(busy, move |s, status| {
            let names = match s.active() {
                Some(t) => {
                    t.status.check()?;
                    s.db.txs.checkout(&t)?.path(id)?
                }
                None => s.lookup(status, |e| {
                    e.begin(Isolation::Snapshot)?.path(id).map_err(Error::from)
                })?,
            };
            names.map(|n| format!("/{}", n.join("/"))).ok_or_else(|| {
                Error::new(
                    codes::C22G11,
                    "reference value, referent deleted: the graph was dropped",
                )
            })
        })
        .await
    }

    /// The current schema becomes the home schema, as with `SESSION RESET
    /// SCHEMA` (GS05).
    pub fn reset_schema(&self) {
        let mut st = self.inner.state();
        st.current_schema = self.inner.home_schema;
        st.schema_path = self.inner.home_path.clone();
    }

    /// The current graph becomes the home graph, as with `SESSION RESET
    /// GRAPH` (GS06).
    pub fn reset_graph(&self) {
        self.inner.state().current_graph = self.inner.home_graph;
    }

    /// The time zone becomes UTC, as with `SESSION RESET TIME ZONE` (GS07).
    pub fn reset_time_zone(&self) {
        self.inner.state().zone = Zone::UTC;
    }

    /// Runs `f` on a request thread for the request of `busy`, cancelled if
    /// the returned future is dropped first.
    async fn request<T: Send + 'static>(
        &self,
        busy: Busy,
        f: impl FnOnce(&SessionInner, &Arc<Status>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let status = busy.status.clone();
        let work = blocking(move || {
            let r = f(&busy.session, &busy.status);
            drop(busy);
            r
        });
        stoppable(&self.inner.db, &status, work).await?
    }

    /// Runs the GQL request `gql` with `parameters` (FR-API-001): in the
    /// active transaction if there is one, else in a transaction of its
    /// own committed when its last row is pulled (auto-commit). Session
    /// and transaction commands in the text act on the session as the API
    /// calls do (FR-GQL-005). A request without result columns runs to its
    /// end before `execute` returns.
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::cancel`] does: its transaction, the session's active one
    /// included, is aborted, unless the commit of an auto-commit request
    /// has begun, which then goes on to its end. The work stops at its next
    /// check; until then the session is busy (25N03).
    ///
    /// # Errors
    ///
    /// The request's GQLSTATUS errors; 25N03 while another request of the
    /// session runs; 08000 on a closed session; 25G01, 2D000 for
    /// transaction commands that do not fit the session's state; 42NFF for
    /// an action the authoriser refuses.
    pub fn execute(
        &self,
        gql: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<ResultStream, Error>> + Send {
        // Here, and not in the future, which may never be polled ([`Given`]);
        // so in every call that takes values.
        let parameters = Given(parameters);
        async move { ResultStream::start(&self.inner, gql, parameters, false, None).await }
    }

    /// [`Session::execute`], with the contents of the nodes and edges in the
    /// rows ([`super::contents`]).
    ///
    /// # Errors
    ///
    /// As [`Session::execute`] and [`ContentStream::row`].
    #[cfg_attr(
        not(any(test, feature = "bolt")),
        allow(dead_code, reason = "only the Bolt server endpoint calls it")
    )]
    pub(crate) fn execute_with_contents(
        &self,
        gql: &str,
        parameters: Parameters,
        remote: Remote,
    ) -> impl Future<Output = Result<ContentStream, Error>> + Send {
        let parameters = Given(parameters);
        async move { ContentStream::start(&self.inner, gql, parameters, None, remote).await }
    }

    /// Runs the graph algorithm routine `name`, such as
    /// `gds.pageRank.stream`, with `parameters` keyed by the routine's
    /// parameter names (`configuration` for the GDS-named routines), as
    /// [`Session::execute`] runs the `CALL` of it (FR-ALG-002, TS-25 Rust
    /// API): the same registry entry, binder and run.
    ///
    /// # Provided algorithms
    ///
    /// The library provides the 97 entries of the inventory (FR-ALG-001,
    /// `docs/functional-spec/graph-algorithms.md`), under these routine
    /// names. A `.stream` routine returns rows; a `.write` routine writes
    /// its result through the caller's transaction and returns one summary
    /// row; the `gds.similarity.*` and `gds.linkprediction.*` routines
    /// return one value. A parallel entry runs on up to `concurrency`
    /// workers (FR-ALG-006); every entry returns the same result at every
    /// `concurrency`.
    ///
    /// | ALG | Entry | Parallel | Routines |
    /// |---|---|---|---|
    /// | 001 | Breadth-first search | yes | `gds.bfs.stream` |
    /// | 002 | Depth-first search | no | `gds.dfs.stream` |
    /// | 003 | Neighbourhood at hop | no | `neighbors.at_hop`, `neighbors.by_hop` |
    /// | 004 | Path expansion and reachable subgraph | no | `gds.pathExpand.stream`, `gds.pathSubgraphNodes.stream`, `gds.pathSubgraphAll.stream` |
    /// | 006 | Random walk | yes | `gds.randomWalk.stream` |
    /// | 007 | Topological sort | yes | `gds.dag.topologicalSort.stream` |
    /// | 008 | Ancestors and descendants | no | `graph_util.ancestors`, `graph_util.descendants` |
    /// | 009 | Reachability test | no | `gds.hasPathConnecting.stream` |
    /// | 011 | Dominators | no | `gds.dominatorsSimpleFast.stream`, `gds.dominatorsSimpleFast.write` |
    /// | 013 | Unweighted shortest paths | no | `gds.unweightedShortestPaths.stream`, `gds.unweightedShortestPaths.write` |
    /// | 014 | Dijkstra | no | `gds.shortestPath.dijkstra.stream`, `gds.shortestPath.dijkstra.write`, `gds.allShortestPaths.dijkstra.stream`, `gds.allShortestPaths.dijkstra.write` |
    /// | 015 | Bidirectional Dijkstra | no | `gds.bidirectionalDijkstra.stream`, `gds.bidirectionalDijkstra.write` |
    /// | 018 | A* | no | `gds.shortestPath.astar.stream`, `gds.shortestPath.astar.write` |
    /// | 019 | Bellman-Ford | yes | `gds.bellmanFord.stream`, `gds.bellmanFord.write` |
    /// | 020 | Negative-cycle detection | no | `gds.findNegativeCycle.stream` |
    /// | 021 | SPFA | no | `gds.spfa.stream`, `gds.spfa.write` |
    /// | 023 | Delta-stepping | yes | `gds.allShortestPaths.delta.stream`, `gds.allShortestPaths.delta.write` |
    /// | 024 | Johnson | yes | `gds.johnson.stream` |
    /// | 025 | Floyd-Warshall | no | `gds.floydWarshall.stream` |
    /// | 026 | Seidel | no | `gds.seidel.stream` |
    /// | 027 | All-pairs shortest distances | yes | `gds.allShortestPaths.stream` |
    /// | 028 | All shortest paths between nodes | no | `gds.allShortestPathsBetweenNodes.stream`, `gds.allShortestPathsBetweenNodes.write` |
    /// | 029 | Yen's k shortest paths | yes | `gds.shortestPath.yens.stream`, `gds.shortestPath.yens.write` |
    /// | 030 | Length of the k-th shortest path | no | `gds.kShortestPath.stream`, `gds.kShortestPath.write` |
    /// | 031 | All simple paths | no | `algo.all_simple_paths` |
    /// | 032 | Longest path in a DAG | yes | `gds.dag.longestPath.stream` |
    /// | 034 | Degree centrality | yes | `gds.degree.stream`, `gds.degree.write` |
    /// | 035 | Betweenness centrality | yes | `gds.betweenness.stream`, `gds.betweenness.write` |
    /// | 038 | Closeness centrality | yes | `gds.closeness.stream`, `gds.closeness.write` |
    /// | 039 | Harmonic centrality | yes | `gds.closeness.harmonic.stream`, `gds.closeness.harmonic.write` |
    /// | 040 | Eigenvector centrality | yes | `gds.eigenvector.stream`, `gds.eigenvector.write` |
    /// | 041 | Katz centrality | no | `katz_centrality.get` |
    /// | 042 | PageRank | yes | `gds.pageRank.stream`, `gds.pageRank.write` |
    /// | 043 | Personalised PageRank | yes | `gds.pageRank.stream`, `gds.pageRank.write` |
    /// | 044 | ArticleRank | yes | `gds.articleRank.stream`, `gds.articleRank.write` |
    /// | 045 | HITS | yes | `gds.hits.stream`, `gds.hits.write` |
    /// | 059 | Influence maximisation (CELF) | yes | `gds.influenceMaximization.celf.stream`, `gds.influenceMaximization.celf.write` |
    /// | 061 | Louvain | yes | `gds.louvain.stream`, `gds.louvain.write` |
    /// | 062 | Leiden | yes | `gds.leiden.stream`, `gds.leiden.write` |
    /// | 063 | Label propagation | yes | `gds.labelPropagation.stream`, `gds.labelPropagation.write` |
    /// | 064 | SLLPA | yes | `gds.sllpa.stream`, `gds.sllpa.write` |
    /// | 065 | Modularity optimisation | yes | `gds.modularityOptimization.stream`, `gds.modularityOptimization.write` |
    /// | 076 | Spectral clustering | no | `cugraph.spectral_clustering.get` |
    /// | 077 | Balanced-cut clustering | no | `cugraph.balanced_cut_clustering.get` |
    /// | 078 | Approximate maximum k-cut | yes | `gds.maxkcut.stream` |
    /// | 080 | K-means | yes | `gds.kmeans.stream`, `gds.kmeans.write` |
    /// | 081 | HDBSCAN | yes | `gds.hdbscan.stream`, `gds.hdbscan.write` |
    /// | 082 | Partition quality | yes | `gds.modularity.stream`, `gds.conductance.stream` |
    /// | 083 | Weakly connected components | yes | `gds.wcc.stream`, `gds.wcc.write` |
    /// | 084 | Connected components | no | `gds.connectedComponents.stream`, `gds.connectedComponents.write` |
    /// | 085 | Strongly connected components | no | `gds.scc.stream`, `gds.scc.write` |
    /// | 086 | Condensation | no | `gds.condensation.stream`, `gds.condensation.write` |
    /// | 089 | Biconnected components | no | `biconnected_components.get` |
    /// | 090 | Articulation points | no | `gds.articulationPoints.stream`, `gds.articulationPoints.write` |
    /// | 091 | Bridges | no | `gds.bridges.stream` |
    /// | 093 | k-core decomposition | yes | `gds.kcore.stream`, `gds.kcore.write` |
    /// | 105 | Node similarity | yes | `gds.nodeSimilarity.stream`, `gds.nodeSimilarity.write`, `gds.nodeSimilarity.filtered.stream`, `gds.nodeSimilarity.filtered.write` |
    /// | 106 | K-nearest neighbours | yes | `gds.knn.stream`, `gds.knn.write`, `gds.knn.filtered.stream`, `gds.knn.filtered.write` |
    /// | 107 | Vector similarity functions | no | `gds.similarity.cosine`, `gds.similarity.pearson`, `gds.similarity.euclideanDistance`, `gds.similarity.euclidean`, `gds.similarity.jaccard`, `gds.similarity.overlap` |
    /// | 112 | Adamic-Adar | no | `gds.linkprediction.adamicAdar` |
    /// | 113 | Common neighbours | no | `gds.linkprediction.commonNeighbors` |
    /// | 114 | Preferential attachment | no | `gds.linkprediction.preferentialAttachment` |
    /// | 115 | Resource allocation | no | `gds.linkprediction.resourceAllocation` |
    /// | 116 | Same community | no | `gds.linkprediction.sameCommunity` |
    /// | 117 | Total neighbours | no | `gds.linkprediction.totalNeighbors` |
    /// | 120 | Triangle count and listing | yes | `gds.triangleCount.stream`, `gds.triangleCount.write`, `gds.triangles` |
    /// | 121 | Clustering coefficient | yes | `gds.localClusteringCoefficient.stream`, `gds.localClusteringCoefficient.write` |
    /// | 123 | Eccentricity and related measures | no | `gds.eccentricity.stream`, `gds.eccentricity.write` |
    /// | 128 | Girth | no | `gds.girth.stream` |
    /// | 143 | Laplacian matrix | no | `gds.laplacianMatrix.stream` |
    /// | 147 | Minimum spanning tree | no | `gds.spanningTree.stream`, `gds.spanningTree.write` |
    /// | 149 | k-spanning tree | no | `gds.kSpanningTree.write` |
    /// | 151 | Number of spanning trees | no | `gds.countSpanningTrees.stream` |
    /// | 153 | Steiner tree | yes | `gds.steinerTree.stream`, `gds.steinerTree.write` |
    /// | 154 | Prize-collecting Steiner tree | no | `gds.prizeSteinerTree.stream`, `gds.prizeSteinerTree.write` |
    /// | 155 | Maximum flow | yes | `gds.maxFlow.stream`, `gds.maxFlow.write` |
    /// | 157 | Minimum-cost flow | no | `gds.maxFlow.minCost.stream`, `gds.maxFlow.minCost.write` |
    /// | 161 | Maximum and maximal matching | no | `gds.maximumMatching.stream`, `gds.maximumMatching.write` |
    /// | 163 | Bipartite matching | no | `bipartite_matching.max` |
    /// | 169 | Maximal cliques | no | `gds.maximalCliques.stream` |
    /// | 171 | Clique counting | yes | `gds.cliqueCounting.stream`, `gds.cliqueCounting.write` |
    /// | 173 | Greedy colouring | no | `graph_coloring.color_graph` |
    /// | 174 | DSatur colouring | no | `gds.dsaturColoring.stream`, `gds.dsaturColoring.write` |
    /// | 176 | K-1 colouring | yes | `gds.k1coloring.stream`, `gds.k1coloring.write` |
    /// | 177 | Greedy feedback arc set | no | `gds.greedyFeedbackArcSet.stream`, `gds.greedyFeedbackArcSet.write` |
    /// | 178 | Set cover | no | `set_cover.greedy` |
    /// | 180 | Cycle detection | no | `cycles.get` |
    /// | 181 | Simple-cycle enumeration | no | `gds.elementaryCircuits.stream` |
    /// | 187 | Travelling salesman | no | `tsp.solve` |
    /// | 188 | Vehicle routing | no | `vrp.route` |
    /// | 189 | Graph isomorphism | no | `gds.isIsomorphic.stream` |
    /// | 190 | Subgraph isomorphism | no | `gds.isIsomorphicSubgraph.stream` |
    /// | 194 | Bipartiteness | no | `gds.isBipartiteUndirected.stream`, `gds.isBipartiteUndirected.write` |
    /// | 203 | Tournament tests | no | `gds.isTournament.stream` |
    /// | 204 | Degree-sequence realisability | no | `gds.isDegreeSequenceGraphlike.stream` |
    /// | 205 | Transitive closure | no | `gds.transitiveClosure.stream`, `gds.transitiveClosure.write` |
    /// | 206 | Transitive reduction | no | `gds.transitiveReduction.stream`, `gds.transitiveReduction.write` |
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// 42N08 if `name` is no algorithm routine; 22N11 for a key that is
    /// no parameter of it; as [`Session::execute`].
    pub fn run_algorithm(
        &self,
        name: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<ResultStream, Error>> + Send {
        let parameters = Given(parameters);
        async move {
            let (gql, params) = crate::algo::call(&self.inner.procs, name, parameters)?;
            ResultStream::start(&self.inner, &gql, params, false, None).await
        }
    }

    /// Runs `gql` as [`Session::execute`] with every operator measured
    /// (FR-OBS-006); the stream's summary holds the profiled plan once its
    /// last row is pulled.
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// As [`Session::execute`].
    pub fn profile(
        &self,
        gql: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<ResultStream, Error>> + Send {
        let parameters = Given(parameters);
        async move { ResultStream::start(&self.inner, gql, parameters, true, None).await }
    }

    /// The plan of `gql` with estimated rows, without running it
    /// (FR-OBS-005). It asks the authoriser what running `gql` asks before
    /// it starts, and a refusal fails it alike: a plan shows names and
    /// estimates taken from the graph's statistics. What the statements of a
    /// called procedure ask is not known, since the procedure does not run.
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// The errors of parsing, binding and planning; 42NFF for an action the
    /// authoriser refuses.
    pub fn explain(
        &self,
        gql: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<Description, Error>> + Send {
        let parameters = Given(parameters);
        async move { self.explain_given(gql, parameters).await }
    }

    async fn explain_given(&self, gql: &str, parameters: Given) -> Result<Description, Error> {
        let busy = self.inner.acquire().await?;
        let text = gql.to_string();
        self.request(busy, move |s, status| {
            let ctx = s.ctx(&s.state());
            // Its error says what the text does while the time limit counts.
            let explain = |tx: &mut crate::tx::Transaction| {
                exec::explain(&text, tx, &ctx, &parameters)
                    .map_err(|e| of_request(s, status, &text, e))
            };
            let plan = match s.active() {
                Some(t) => s.db.txs.checkout(&t).map(|mut tx| explain(&mut tx)),
                None => s.lookup(status, |e| {
                    Ok(explain(&mut e.begin(Isolation::Serializable)?))
                }),
            };
            plan.unwrap_or_else(|e| Err(of_request(s, status, &text, e)))
        })
        .await
    }

    /// Begins the session's transaction (FR-GQL-005, FR-TX-004) with
    /// `options`.
    ///
    /// An open transaction holds back space: the database keeps every
    /// version its snapshot may read until it ends ([`Limits`]). End it
    /// with [`Transaction::commit`] or [`Transaction::rollback`]; another
    /// session of the same principal, or one the authoriser allows, ends it
    /// with [`Session::terminate_transaction`].
    ///
    /// The future completes at its first poll, unless the clean-up after a
    /// stream of the session that was dropped still runs, which it waits for.
    /// Dropped before it completes, it does nothing.
    ///
    /// # Errors
    ///
    /// 25G01 if a transaction is active; 22N11 for a value of the metadata
    /// that nests more than 256 levels deep, is larger than 1 GiB or holds a
    /// record with two fields of one name, as for a parameter; 25N03, 08000 as [`Session::execute`].
    pub fn begin(
        &self,
        options: TransactionOptions,
    ) -> impl Future<Output = Result<Transaction, Error>> + Send {
        let TransactionOptions {
            isolation,
            access_mode,
            limits,
            metadata,
        } = options;
        let metadata = Given(metadata);
        async move {
            self.begin_given((isolation, access_mode), limits, metadata)
                .await
        }
    }

    async fn begin_given(
        &self,
        modes: (Isolation, AccessMode),
        limits: Option<Limits>,
        metadata: Given,
    ) -> Result<Transaction, Error> {
        for (name, v) in metadata.iter() {
            enter(v, MAX_BYTES)
                .map_err(|r| exec::refused(&format!("the transaction metadata {name}"), r))?;
        }
        let busy = self.inner.acquire().await?;
        if self.inner.active().is_some() {
            return Err(Error::new(
                codes::C25G01,
                "invalid transaction state: active GQL-transaction",
            ));
        }
        let limits = limits.unwrap_or_else(|| self.limits());
        let t = self.inner.db.begin_tx(
            &self.inner.principal,
            modes,
            &limits,
            metadata,
            &busy.status,
        )?;
        self.inner.state().active = Some(t.clone());
        Ok(Transaction {
            session: self.clone(),
            shared: t,
        })
    }

    /// Cancels the session's running request (FR-API-008, FR-API-009): a
    /// statement, in the active transaction or auto-commit, from the call of
    /// [`Session::execute`] until its stream ends; an import, an export or
    /// an index or constraint creation. The request fails with 25N14 at its
    /// next check, a wait for a lock or for the authoriser ends at once, and
    /// its transaction is aborted. With no request running, cancels the
    /// active transaction. A request that is nothing but `ROLLBACK` succeeds
    /// all the same, during the cancel or after it. Returns whether anything
    /// was stopped; a commit under way is not.
    pub fn cancel(&self) -> bool {
        let status = {
            let st = self.inner.state();
            st.running
                .clone()
                .or_else(|| st.active.as_ref().map(|t| t.status.clone()))
        };
        status.is_some_and(|s| self.inner.db.txs.stop(&s, Reason::Cancelled))
    }

    /// The active transactions the session's principal may see: its own,
    /// and others' with the authoriser's consent (FR-OBS-003). An import,
    /// a graph or database export and an index or constraint creation are
    /// listed too, their current query being the name of the operation.
    ///
    /// Dropping the future does nothing else.
    ///
    /// # Errors
    ///
    /// 08N09 after `close`.
    pub async fn list_transactions(&self) -> Result<Vec<TransactionInfo>, Error> {
        self.inner.db.check_not_closed()?;
        let visible = self.inner.db.visible(&self.inner.principal).await;
        Ok(visible
            .iter()
            .map(|t| TransactionInfo {
                id: t.id,
                principal: t.principal.clone(),
                status: t.status_text(),
                elapsed: t.started.elapsed(),
                current_query: t.current_query(),
                metadata: t.metadata.clone(),
            })
            .collect())
    }

    /// Terminates transaction `id` (FR-OBS-004): its running statement
    /// fails with 25N14, as [`Session::cancel`] describes, and it is
    /// aborted: its locks, its snapshot and the space it held back are
    /// released. It stays listed as terminated until its session ends it. A principal may terminate its
    /// own transactions; another's needs the authoriser's consent. Returns
    /// whether it was stopped (`false` if it is committing or already
    /// stopped).
    ///
    /// Dropping the future while the authoriser is asked terminates
    /// nothing.
    ///
    /// # Errors
    ///
    /// 22N11 if no active transaction has that identifier; 42NFF if the
    /// authoriser refuses; 08N09 after `close`.
    pub async fn terminate_transaction(&self, id: u64) -> Result<bool, Error> {
        self.inner.db.check_not_closed()?;
        let Some(t) = self
            .inner
            .db
            .txs
            .transactions()
            .into_iter()
            .find(|t| t.id == id)
        else {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: no active transaction has this identifier",
            ));
        };
        if t.principal != self.inner.principal {
            let req: Request = (
                Action::TerminateTransaction,
                Object::Transaction(id),
                t.principal.clone(),
            );
            auth::ask_all(&*self.inner.db.auth, &self.inner.principal, &[req]).await?;
        }
        Ok(self.inner.db.txs.stop(&t.status, Reason::Terminated))
    }

    /// Creates an index of `kind` on the graph at path `graph`, for
    /// `entity` with label or edge type `label` and `properties`
    /// (FR-API-004, FR-IDX-001), authorised as `CREATE INDEX` on the graph.
    /// Returns its identifier once its definition is committed; it is built
    /// in the background and used once ONLINE (TS-18). It runs in a
    /// transaction of its own (TS-18 Online build).
    ///
    /// Dropping the future before it completes cancels the creation, as
    /// [`Session::cancel`] does, unless its commit has begun: the index
    /// then exists. The session is busy (25N03) until the work has stopped.
    ///
    /// # Errors
    ///
    /// 22N11 if the properties do not fit the kind; 22N51 if `graph` names
    /// no graph; 42NFF if the authoriser refuses; 08007 if the index may
    /// exist although its commit failed, as for [`Transaction::commit`].
    pub async fn create_index(
        &self,
        graph: &str,
        kind: IndexKind,
        entity: Entity,
        label: &str,
        properties: &[&str],
    ) -> Result<u64, Error> {
        let n = properties.len();
        let fits = match kind {
            IndexKind::SingleProperty | IndexKind::Point => n == 1,
            IndexKind::Composite => n >= 2,
            IndexKind::Range => n >= 1,
            IndexKind::Lookup => n == 0,
        };
        if !fits {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: the number of properties does not fit the index kind",
            ));
        }
        let busy = self.inner.acquire_operation().await?;
        let (graph, label, props) = (graph.to_string(), label.to_string(), owned(properties));
        self.request(busy, move |s, status| {
            s.storing("create_index", status, |e| {
                let (id, path, owner) = graph_of(e, &graph)?;
                s.ask(Action::CreateIndex, path, owner, status)?;
                let (entity, token) = tokens(e, entity, &label, kind == IndexKind::Lookup)?;
                let props = prop_tokens(e, &props)?;
                let kind = match kind {
                    IndexKind::Lookup => SchemaKind::Lookup,
                    IndexKind::Point => SchemaKind::Point,
                    _ => SchemaKind::Range,
                };
                e.create_index(id, kind, entity, token, &props)
                    .map_err(Error::from)
            })
        })
        .await
    }

    /// Creates a constraint of `kind` on the graph at path `graph`
    /// (FR-API-004, FR-IDX-002), authorised as `CREATE CONSTRAINT` on the
    /// graph. It validates the existing data and commits in a transaction
    /// of its own (TS-18 Constraints).
    ///
    /// Dropping the future before it completes cancels the creation, as
    /// [`Session::cancel`] does, unless its commit has begun: the
    /// constraint then exists. The session is busy (25N03) until the work
    /// has stopped.
    ///
    /// # Errors
    ///
    /// 22N79, 22N77, 22N78 if existing data violates it; 22N11 for an
    /// empty type union, a text that is no type of a property, or properties that do not fit; 22N51; 42NFF; 08007
    /// if the constraint may exist although its commit failed, as for
    /// [`Transaction::commit`].
    pub async fn create_constraint(
        &self,
        graph: &str,
        kind: ConstraintKind,
        entity: Entity,
        label: &str,
        properties: &[&str],
    ) -> Result<u64, Error> {
        let busy = self.inner.acquire_operation().await?;
        let (graph, label, props) = (graph.to_string(), label.to_string(), owned(properties));
        self.request(busy, move |s, status| {
            s.storing("create_constraint", status, |e| {
                let (id, path, owner) = graph_of(e, &graph)?;
                s.ask(Action::CreateConstraint, path, owner, status)?;
                let (entity, token) = tokens(e, entity, &label, false)?;
                let props = prop_tokens(e, &props)?;
                let kind = match kind {
                    ConstraintKind::Unique => SchemaKind::Unique,
                    ConstraintKind::Exists => SchemaKind::Exists,
                    ConstraintKind::NodeKey => SchemaKind::NodeKey,
                    ConstraintKind::PropertyType(specs) => {
                        let mut sets = Vec::with_capacity(specs.len());
                        for t in &specs {
                            sets.push(match t {
                                TypeSpec::Of(p) => TypeSet::of(*p),
                                TypeSpec::ListOf(p) => TypeSet::list(*p),
                                TypeSpec::Declared(text) => {
                                    let ctx = s.ctx(&s.state());
                                    let mut tx = e.begin(Isolation::Snapshot)?;
                                    declared_type(text, &mut tx, &ctx)?
                                }
                            });
                        }
                        let set = sets.into_iter().reduce(TypeSet::or).ok_or_else(|| {
                            Error::new(
                                codes::C22N11,
                                "invalid argument: a property type constraint needs a type",
                            )
                        })?;
                        SchemaKind::Type(set)
                    }
                };
                e.create_constraint(id, kind, entity, token, &props)
                    .map_err(Error::from)
            })
        })
        .await
    }

    /// Drops index `index` of the graph at path `graph`, authorised as
    /// `DROP INDEX` on the graph, in the active transaction if there is
    /// one (FR-CAT-004).
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// 22N69 if the graph has no such index; 22N11 for an index a
    /// constraint owns; 22N51; 42NFF.
    pub async fn drop_index(&self, graph: &str, index: u64) -> Result<(), Error> {
        self.drop_schema(graph, index, true).await
    }

    /// Drops constraint `constraint`, as [`Session::drop_index`], with
    /// `DROP CONSTRAINT`.
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// 22N64 if the graph has no such constraint; 22N51; 42NFF.
    pub async fn drop_constraint(&self, graph: &str, constraint: u64) -> Result<(), Error> {
        self.drop_schema(graph, constraint, false).await
    }

    async fn drop_schema(&self, graph: &str, id: u64, index: bool) -> Result<(), Error> {
        let busy = self.inner.acquire().await?;
        let graph = graph.to_string();
        let action = if index {
            Action::DropIndex
        } else {
            Action::DropConstraint
        };
        self.request(busy, move |s, status| {
            let g = s.lookup(status, |e| {
                let (g, path, owner) = graph_of(e, &graph)?;
                s.ask(action, path, owner, status)?;
                Ok(g)
            })?;
            s.in_transaction(status, |tx| {
                let missing = || {
                    if index {
                        Error::new(codes::C22N69, "index does not exist")
                    } else {
                        Error::new(codes::C22N64, "constraint does not exist")
                    }
                };
                match tx.schema_def(g, id)? {
                    Some(d) if d.kind.is_index() == index => {}
                    _ => return Err(missing()),
                }
                if tx.drop_schema(g, id)? {
                    Ok(())
                } else {
                    Err(missing())
                }
            })
        })
        .await
    }

    /// Creates the directory at the absolute path `path`, whose parent is
    /// the root or a directory (FR-CAT-005), owned by the session's
    /// principal and authorised as `CREATE DIRECTORY`, in the active
    /// transaction if there is one (FR-CAT-004).
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// 42N11 if the name is taken; 22N51 if the parent is missing; 22N11
    /// for a parent of another kind or an invalid name; 42NFF.
    pub async fn create_directory(&self, path: &str) -> Result<u64, Error> {
        let busy = self.inner.acquire().await?;
        self.create_directory_busy(busy, path).await
    }

    async fn create_directory_busy(&self, busy: Busy, path: &str) -> Result<u64, Error> {
        let names: Vec<String> = path
            .split('/')
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .collect();
        let Some((name, parents)) = names.split_last() else {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: a directory path needs a name",
            ));
        };
        let (ps, name) = (parents.to_vec(), name.clone());
        let full = format!("/{}", names.join("/"));
        self.request(busy, move |s, status| {
            let refs: Vec<&str> = ps.iter().map(String::as_str).collect();
            s.lookup(status, |e| {
                let owner = if refs.is_empty() {
                    None
                } else {
                    let mut tx = e.begin(Isolation::Snapshot)?;
                    tx.resolve(&refs)?.map(|o| o.owner)
                };
                let owner = owner.unwrap_or_else(|| s.principal.clone());
                s.ask(Action::CreateDirectory, full, owner, status)
            })?;
            s.in_transaction(status, |tx| {
                let parent = if refs.is_empty() {
                    ROOT
                } else {
                    match tx.resolve(&refs)? {
                        Some(o) => o.id,
                        None => {
                            return Err(Error::new(
                                codes::C22N51,
                                "graph reference not found: the parent directory is missing",
                            ));
                        }
                    }
                };
                Ok(tx.create_directory(parent, &name, &s.principal)?)
            })
        })
        .await
    }
}

/// The end of a query-result export: dropped, it does what the session needs
/// however the export ended, by an error, a panic or for want of a thread.
/// Made before the export's thread is asked for.
struct ExportEnd {
    busy: Busy,
    /// The request's transaction.
    t: Arc<TxShared>,
    /// Whether it is the session's active one.
    within: bool,
    succeeded: bool,
}

impl Drop for ExportEnd {
    fn drop(&mut self) {
        let (txs, status) = (&self.busy.session.db.txs, &self.busy.status);
        if !self.succeeded
            && let Ok(mut tx) = txs.checkout(&self.t)
        {
            // As a failed statement does (TS-23): the active transaction
            // must not keep the request's writes.
            tx.fail_active();
        }
        // The transaction goes on after the renames: a stop that came during
        // them takes effect on it.
        status.resume();
        if self.within && status.reason().is_some() {
            txs.give_back(status);
        }
    }
}

/// The rows of a query-result export, pulled from its stream on a blocking
/// thread ([`Session::export`]).
struct StreamRows<'e> {
    stream: ResultStream,
    engine: &'e Engine,
    /// The session, whose principal is asked about.
    session: Arc<SessionInner>,
    /// The graphs whose elements' contents the principal may read.
    asked: BTreeSet<u64>,
}

impl crate::ops::bulk::export::Rows for StreamRows<'_> {
    fn columns(&self) -> Vec<String> {
        self.stream.columns().to_vec()
    }

    fn next_row(
        &mut self,
        contents: &mut crate::ops::bulk::export::ContentsMap,
    ) -> Result<Option<Vec<crate::types::Value>>, Error> {
        let Some(row) = threads::wait(self.stream.next())? else {
            // The commit of the request's own transaction was not the
            // export's end: a stop takes effect again.
            self.stream.shared().1.status.resume();
            return Ok(None);
        };
        // No export format has a form that reads back as one.
        if row.iter().any(exec::table::holds_reference) {
            return Err(crate::query::expr::invalid_type(
                "a graph or a binding table in an exported result",
            ));
        }
        // Between two pulls no batch holds the slot; the transaction is
        // still open, since the stream ends it only after its last batch.
        let (db, t) = self.stream.shared();
        let mut tx = db.txs.checkout(t)?;
        let s = &self.session;
        let status = t.status.clone();
        let auth = |r: &[Request]| s.db.authorise_blocking(&s.principal, r, Some(&status));
        let mut how = crate::ops::bulk::export::Reading::new(self.engine, &mut self.asked, &auth);
        crate::ops::bulk::export::read_contents(&mut how, &mut tx, &row, contents)?;
        drop(tx);
        Ok(Some(row))
    }
}

impl Session {
    /// Exports `scope` in `format` into the files `files` of `location`,
    /// which must exist (FR-IMP-001, FR-IMP-003, UC-OPS-004; TS-26): a
    /// CSV graph export names a node file and an edge file, every other
    /// export one file. Each file is written as `<name>.tmp`, synced and
    /// renamed; the export fails if a target exists and removes its files
    /// on failure. A graph or database export reads one snapshot and asks
    /// `TRAVERSE` and `READ` on each graph; a query-result export runs the
    /// request as [`Session::execute`] does and asks what it asks, and
    /// `TRAVERSE` and `READ` on the graph of each node or edge whose
    /// contents it writes. A query-result export that fails, for whatever
    /// reason once its request has started, aborts the session's active
    /// transaction, as a failed statement does.
    ///
    /// A query-result export goes on after its request has ended and its
    /// transaction, if it was the request's own, has committed, until its
    /// files are renamed: `close` waits for it, the time limit, counted from
    /// the start of the request, and [`Session::cancel`] stop it, and the
    /// session is busy.
    ///
    /// An export can be stopped until it renames its files: a stop that
    /// comes later returns `false`, and the export succeeds.
    ///
    /// Dropping the future before it completes cancels the export, as
    /// [`Session::cancel`] does, and its files are removed; the session is
    /// busy (25N03) until then.
    ///
    /// # Errors
    ///
    /// 22N11 for a format that does not cover the scope, wrong file names,
    /// a target that exists or a name the format cannot hold; 22N51 for a
    /// missing graph; 42NFF for a refusal; the request's errors; 50N00
    /// for I/O failures, a full device among them.
    pub fn export(
        &self,
        mut scope: crate::ops::bulk::ExportScope,
        format: crate::ops::bulk::Format,
        location: &std::path::Path,
        files: &[&str],
    ) -> impl Future<Output = Result<crate::ops::bulk::ExportSummary, Error>> + Send {
        let given = Given(match &mut scope {
            crate::ops::bulk::ExportScope::Query { parameters, .. } => std::mem::take(parameters),
            _ => Parameters::new(),
        });
        async move {
            self.export_given(scope, given, format, location, files)
                .await
        }
    }

    /// [`Session::export`], the parameters of a query taken out of `scope`.
    async fn export_given(
        &self,
        scope: crate::ops::bulk::ExportScope,
        parameters: Given,
        format: crate::ops::bulk::Format,
        location: &std::path::Path,
        files: &[&str],
    ) -> Result<crate::ops::bulk::ExportSummary, Error> {
        use crate::ops::bulk::{ExportScope, check_export, export};
        check_export(format, &scope, files)?;
        let (location, names) = (location.to_path_buf(), owned(files));
        match scope {
            ExportScope::Query { gql, .. } => {
                // Held until the files are renamed, past the stream's end.
                let busy = self.inner.acquire().await?;
                let within = self.inner.active().is_some();
                let status = busy.status.clone();
                let stream =
                    ResultStream::start_in(busy.clone(), &gql, parameters, None, How::default())
                        .await?;
                let end = ExportEnd {
                    t: stream.shared().1.clone(),
                    busy,
                    within,
                    succeeded: false,
                };
                // The stream pulls on other request threads, which have no
                // bound ([`super::threads`]).
                let work = blocking(move || {
                    // Whole, so that it is dropped last.
                    let mut end = end;
                    let (db, status) = (end.busy.session.db.clone(), end.busy.status.clone());
                    // The request's own transaction ends with its last row,
                    // and its time limit with it.
                    let time = if within { None } else { end.t.limits.time };
                    let left = time.map(|l| l.saturating_sub(end.t.started.elapsed()));
                    // Dropped after `rows` and `engine`, and before `end`.
                    let _awaited = db.begin_unlisted(left, true, &status)?;
                    let engine = db.engine_handle()?.with_status(status);
                    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                    let mut rows = StreamRows {
                        stream,
                        engine: &engine,
                        session: end.busy.session.clone(),
                        asked: BTreeSet::new(),
                    };
                    let r = export::query(&engine, &mut rows, format, &location, &refs);
                    end.succeeded = r.is_ok();
                    r
                });
                stoppable(&self.inner.db, &status, work).await?
            }
            scope => {
                let busy = self.inner.acquire_operation().await?;
                self.request(busy, move |s, status| {
                    s.operation("export", status, |e| {
                        let stored = match &scope {
                            ExportScope::Graph(path) => {
                                let (id, ..) = crate::ops::bulk::import::graph_at(e, path)?;
                                export::Stored::Graph(id)
                            }
                            _ => export::Stored::Database,
                        };
                        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                        export::stored(e, stored, format, &location, &refs, &|r| {
                            s.db.authorise_blocking(&s.principal, r, Some(status))
                        })
                    })
                })
                .await
            }
        }
    }

    /// Imports `request` (FR-IMP-001 to FR-IMP-005, UC-OPS-003; TS-26): by
    /// one transaction, or by the fast initial load into an empty graph; a
    /// database-scope native dump into a catalog that holds only the
    /// default schema and an empty default graph. New element identifiers
    /// are assigned; input identifiers only connect edges to nodes. The values
    /// for a graph of a closed type are adjusted to the length, scale and
    /// precision that their properties declare, as `INSERT` adjusts them, and
    /// a value that `INSERT` refuses makes its record invalid; those of a
    /// database dump are checked and not changed. Each invalid record is a line of the report file the request names;
    /// with [`crate::ops::bulk::OnInvalid::Abort`], the default, the import
    /// stops at the first and adds nothing. Asks `CREATE`, `SET LABEL` and
    /// `SET PROPERTY` on the target graph, and for a database dump the
    /// create actions of the objects it creates, the drop actions of the
    /// default objects it drops and `DROP INDEX` on a default graph it keeps.
    /// The time limit and the transaction memory limit are the session's.
    /// While it runs it is in the transaction list, and [`Session::cancel`]
    /// and [`Session::terminate_transaction`] stop it.
    ///
    /// Stopped, it fails with 25N14 and adds nothing, unless its commit has
    /// begun. A database-scope import commits the catalog, then each graph:
    /// the objects and graphs committed before the stop stay. Dropping the
    /// future before it completes cancels the import; the session is busy
    /// (25N03) until its work has stopped.
    ///
    /// # Errors
    ///
    /// 22N11 for a request that does not fit or a report file that exists;
    /// 22N51; 42NFF; the code of the invalid record that aborted the
    /// import; 22N05 for a malformed header or a damaged dump; 51N41 for a
    /// fast load into a graph that is not empty or a database import into
    /// a catalog that holds other objects; 51N72, 51N73; 50N00; 08007 if the
    /// data of the commit that failed may be stored, as for
    /// [`Transaction::commit`].
    pub async fn import(
        &self,
        request: crate::ops::bulk::ImportRequest,
    ) -> Result<crate::ops::bulk::ImportSummary, Error> {
        let busy = self.inner.acquire_operation().await?;
        let memory = self.limits().memory;
        self.request(busy, move |s, status| {
            s.storing("import", status, |e| {
                crate::ops::bulk::import::run(e, &request, &s.principal, memory, &|r| {
                    s.db.authorise_blocking(&s.principal, r, Some(status))
                })
            })
        })
        .await
    }
}

fn owned(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| (*x).to_string()).collect()
}

/// The entity and the label or edge-type token of an index or constraint,
/// created if missing; 0 for a lookup index.
fn tokens(
    e: &Engine,
    entity: Entity,
    label: &str,
    lookup: bool,
) -> Result<(crate::index::Entity, u64), Error> {
    let (ent, kind) = match entity {
        Entity::Node => (crate::index::Entity::Node, TokenKind::Label),
        Entity::Relationship => (crate::index::Entity::Edge, TokenKind::EdgeType),
    };
    if lookup {
        return Ok((ent, 0));
    }
    Ok((ent, e.token(kind, label)?))
}

fn prop_tokens(e: &Engine, props: &[String]) -> Result<Vec<u64>, Error> {
    props
        .iter()
        .map(|p| e.token(TokenKind::PropertyKey, p).map_err(Error::from))
        .collect()
}

/// What a Bolt `db` field names (FR-BOLT-007).
#[cfg(feature = "bolt")]
#[derive(Debug, Clone)]
pub(crate) struct Place {
    /// The current schema, if `db` names one.
    schema: Option<u64>,
    /// The current graph, if `db` names one.
    graph: Option<u64>,
    /// The path of the object, or of the home graph.
    pub(crate) path: String,
}

/// What the Bolt server endpoint needs of its session (TS-22 Sessions).
#[cfg(feature = "bolt")]
impl Session {
    /// A session of another principal, with the homes and limits of this one:
    /// that of an impersonated transaction (FR-BOLT-012).
    pub(crate) fn acting_as(&self, principal: String) -> Session {
        let s = &self.inner;
        let other = Session::new(
            s.db.clone(),
            principal,
            (s.home_schema, s.home_path.clone()),
            s.home_graph,
        );
        other.set_limits(self.limits());
        other
    }

    /// The object at the path `db`, or the home graph for `None`. `Ok(None)`
    /// if `db` names neither a graph nor a schema.
    ///
    /// # Errors
    ///
    /// Those of a read of the catalog.
    pub(crate) async fn place(&self, db: Option<&str>) -> Result<Option<Place>, Error> {
        let busy = self.inner.acquire().await?;
        let db = db.map(str::to_string);
        self.request(busy, move |s, status| {
            s.lookup(status, |e| {
                let mut tx = e.begin(Isolation::Snapshot)?;
                let Some(db) = db else {
                    let path = tx.path(s.home_graph)?.unwrap_or_default().join("/");
                    return Ok(Some(Place {
                        schema: None,
                        graph: None,
                        path: format!("/{path}"),
                    }));
                };
                let names: Vec<&str> = db.split('/').filter(|n| !n.is_empty()).collect();
                let found = tx.resolve(&names)?;
                let of = |kind| found.as_ref().filter(|o| o.kind == kind).map(|o| o.id);
                let (schema, graph) = (of(Kind::Schema), of(Kind::Graph));
                Ok((schema.or(graph).is_some()).then(|| Place {
                    schema,
                    graph,
                    path: format!("/{}", names.join("/")),
                }))
            })
        })
        .await
    }

    /// Makes `place` current for the next transaction, and the homes what it
    /// does not name.
    pub(crate) fn go_to(&self, place: &Place) {
        let mut st = self.inner.state();
        (st.current_schema, st.schema_path) = match place.schema {
            Some(id) => (id, place.path.as_str().into()),
            None => (self.inner.home_schema, self.inner.home_path.clone()),
        };
        st.current_graph = place.graph.unwrap_or(self.inner.home_graph);
    }

    /// Waits until the clean-up after a dropped stream has ended.
    pub(crate) async fn settled(&self) {
        drop(self.inner.acquire().await);
    }
}

/// The session's active transaction, through the API (FR-GQL-005): GQL
/// `COMMIT` and `ROLLBACK` in the session's text act on it too. Dropping
/// the handle leaves the transaction active in its session.
pub struct Transaction {
    session: Session,
    shared: Arc<TxShared>,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("id", &self.shared.id)
            .finish_non_exhaustive()
    }
}

impl Transaction {
    /// The transaction's identifier, as the transaction list shows it.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.shared.id
    }

    /// Runs `gql` in this transaction, as [`Session::execute`]. Dropping
    /// the future before it completes cancels the statement and aborts the
    /// transaction.
    ///
    /// # Errors
    ///
    /// 25N05 if this is no longer the session's active transaction; as
    /// [`Session::execute`].
    pub fn execute(
        &self,
        gql: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<ResultStream, Error>> + Send {
        let parameters = Given(parameters);
        async move {
            let (s, via) = (&self.session.inner, Some(&self.shared));
            ResultStream::start(s, gql, parameters, false, via).await
        }
    }

    /// [`Transaction::execute`], with the contents of the elements in the
    /// rows, as [`Session::execute_with_contents`].
    ///
    /// # Errors
    ///
    /// As [`Transaction::execute`] and [`ContentStream::row`].
    #[cfg_attr(
        not(any(test, feature = "bolt")),
        allow(dead_code, reason = "only the Bolt server endpoint calls it")
    )]
    pub(crate) fn execute_with_contents(
        &self,
        gql: &str,
        parameters: Parameters,
        remote: Remote,
    ) -> impl Future<Output = Result<ContentStream, Error>> + Send {
        let parameters = Given(parameters);
        async move {
            let (s, via) = (&self.session.inner, Some(&self.shared));
            ContentStream::start(s, gql, parameters, via, remote).await
        }
    }

    /// Runs the graph algorithm routine `name` in this transaction, as
    /// [`Session::run_algorithm`].
    ///
    /// Dropping the future before it completes cancels the request, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// As [`Session::run_algorithm`] and [`Transaction::execute`].
    pub fn run_algorithm(
        &self,
        name: &str,
        parameters: Parameters,
    ) -> impl Future<Output = Result<ResultStream, Error>> + Send {
        let parameters = Given(parameters);
        async move {
            let (s, via) = (&self.session.inner, Some(&self.shared));
            let (gql, params) = crate::algo::call(&s.procs, name, parameters)?;
            ResultStream::start(s, &gql, params, false, via).await
        }
    }

    /// Commits the transaction (FR-TX-001). A cancelled, terminated or
    /// timed-out transaction is aborted instead and fails with 25N14.
    ///
    /// Dropping the future once it was polled does not stop the commit,
    /// whose outcome the caller then does not learn: the session is busy
    /// (25N03) until it has ended, and a read afterwards shows whether it
    /// committed. Dropped before its first poll, it does nothing and the
    /// transaction stays active in its session.
    ///
    /// # Errors
    ///
    /// 2D000 if this is no longer the session's active transaction; 25N14;
    /// 25N05 after a failed statement; the commit's errors (25N11 for a
    /// serialization failure).
    ///
    /// 08007 if the commit failed after its record began to be written, with
    /// the failure as the cause: the transaction may be stored. Look whether
    /// the data is there before running the transaction again; after an I/O
    /// failure the database is unusable (08N09) until it is reopened. After any
    /// other error the transaction is not stored.
    pub async fn commit(self) -> Result<(), Error> {
        self.commit_at().await.map(drop)
    }

    /// [`Transaction::commit`]; returns the timestamp of the commit, or of
    /// the transaction's snapshot if it wrote nothing: what a bookmark names
    /// (TS-22 Bookmarks).
    ///
    /// # Errors
    ///
    /// As [`Transaction::commit`].
    pub(crate) async fn commit_at(self) -> Result<u64, Error> {
        let busy = self.session.inner.acquire().await?;
        self.check_active()?;
        let (s, t) = (self.session.inner.clone(), self.shared.clone());
        blocking_on(Lane::End, move || {
            let _busy = busy;
            // Also when the commit panics.
            let owned = Owned {
                session: s,
                tx: t,
                end: End::Commit,
                cursor: None,
                busy: None,
            };
            owned.session.db.txs.commit_tx(&owned.tx)
        })
        .await?
    }

    /// Rolls the transaction back.
    ///
    /// Dropping the future once it was polled does not stop the rollback;
    /// the session is busy (25N03) until it has ended. Dropped before its
    /// first poll, it does nothing and the transaction stays active in its
    /// session.
    ///
    /// # Errors
    ///
    /// 2D000 if this is no longer the session's active transaction.
    pub async fn rollback(self) -> Result<(), Error> {
        let busy = self.session.inner.acquire().await?;
        self.check_active()?;
        let (s, t) = (self.session.inner.clone(), self.shared.clone());
        blocking_on(Lane::End, move || {
            let _busy = busy;
            s.db.txs.abandon(&t);
            s.clear(&t);
        })
        .await
    }

    /// Cancels the running statement and the transaction (FR-API-009), as
    /// [`Session::cancel`].
    #[must_use]
    pub fn cancel(&self) -> bool {
        self.session
            .inner
            .db
            .txs
            .stop(&self.shared.status, Reason::Cancelled)
    }

    /// Creates a directory in this transaction (FR-CAT-005), as
    /// [`Session::create_directory`].
    ///
    /// Dropping the future before it completes cancels the request
    /// and aborts the transaction, as
    /// [`Session::execute`] describes.
    ///
    /// # Errors
    ///
    /// As [`Session::create_directory`]; 2D000 if this is no longer the
    /// session's active transaction.
    pub async fn create_directory(&self, path: &str) -> Result<u64, Error> {
        let busy = self.session.inner.acquire().await?;
        self.check_active()?;
        self.session.create_directory_busy(busy, path).await
    }

    fn check_active(&self) -> Result<(), Error> {
        match self.session.inner.active() {
            Some(a) if Arc::ptr_eq(&a, &self.shared) => Ok(()),
            _ => Err(Error::new(
                codes::C2D000,
                "invalid transaction termination: the transaction is not active",
            )),
        }
    }
}
