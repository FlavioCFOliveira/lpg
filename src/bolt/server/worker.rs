//! The state machine of a connection (TS-22 Messages): it answers the
//! messages in the order in which they came.

use tokio::io::AsyncWrite;
use tokio::time::Instant;

use super::link::{Link, Received};
use super::output::{Ended, Io, Output, after};
use super::{INLINE, Running, Shared};
use crate::api::contents::ContentStream;
use crate::api::{
    Limits, Parameters, Place, Remote, Session, StatementType, Summary, Transaction,
    TransactionOptions, blocking,
};
use crate::bolt::message::{self, Ask, Bookmarks, Extra, Fault, Meta, Request, Timeout};
use crate::bolt::packstream::Limits as Bounds;
use crate::bolt::{Version, WireError, tag};
use crate::error::Error;
use crate::obs::names::bolt as names;
use crate::storage::engine::Engine;
use crate::storage::memory::Reservation;
use crate::sync::Arc;
use crate::types::Value;
use crate::types::limits::{Given, MAX_BYTES};

/// The seconds that a routing table is valid (FR-BOLT-009).
const TTL: i64 = 300;

/// The memory that decoding a message is first given: this, or
/// [`DECODED`] times its bytes. A long text takes about as much as its
/// bytes; a list of small numbers up to 48 times.
const LEAST: u64 = 16 << 10;
const DECODED: u64 = 2;

/// The memory that a result keeps until it is closed, at least: its stream
/// and its columns.
const RESULT: u64 = 4 << 10;

/// What the client may ask next. The states of a transaction with and
/// without an open result accept the same messages, as in Neo4j, and a
/// failure is apart ([`Worker::failed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Before `HELLO`.
    Negotiation,
    /// Before `LOGON`.
    Authentication,
    Ready,
    /// An auto-commit statement has an open result.
    Streaming,
    Transaction,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Negotiation => "NEGOTIATION",
            State::Authentication => "AUTHENTICATION",
            State::Ready => "READY",
            State::Streaming => "STREAMING",
            State::Transaction => "TRANSACTION",
        }
    }

    fn accepts(self, request: u8) -> bool {
        match request {
            tag::HELLO => self == State::Negotiation,
            tag::LOGON => self == State::Authentication,
            tag::LOGOFF | tag::BEGIN | tag::ROUTE | tag::TELEMETRY => self == State::Ready,
            tag::RUN => matches!(self, State::Ready | State::Transaction),
            tag::PULL | tag::DISCARD => matches!(self, State::Streaming | State::Transaction),
            tag::COMMIT | tag::ROLLBACK => self == State::Transaction,
            _ => !matches!(self, State::Negotiation | State::Authentication),
        }
    }
}

/// The result of a statement, open until its last row is given out.
struct Open {
    stream: ContentStream,
    /// The memory of the statement's parameters and, for an auto-commit
    /// statement, of the metadata of its transaction.
    charge: Option<Reservation>,
}

/// An explicit transaction.
struct Explicit {
    transaction: Transaction,
    session: Session,
    /// The path of its graph or schema, for the metadata.
    db: String,
    read_only: bool,
    /// The open results by `qid`; only the last one may still run.
    results: Vec<(i64, Open)>,
    /// The `qid` of the next result.
    next: i64,
    /// The memory of its metadata.
    charge: Option<Reservation>,
}

/// An auto-commit statement with an open result.
struct Auto {
    session: Session,
    db: String,
    open: Open,
}

/// The authenticated client.
struct Client {
    session: Session,
    /// Its home graph.
    home: Place,
    /// The text of the database's UUID, for the bookmarks: to read it later
    /// could fail, also after a commit.
    uuid: Arc<str>,
}

pub(super) struct Worker<'a, C> {
    shared: &'a Shared,
    io: Io<'a, C>,
    version: Version,
    id: u64,
    state: State,
    /// A request failed: the next ones are ignored until `RESET`.
    failed: bool,
    client: Option<Client>,
    auto: Option<Auto>,
    transaction: Option<Explicit>,
    /// The message to send.
    message: Vec<u8>,
    /// Its memory, if it is large.
    large: Option<Reservation>,
}

impl<'a, C: AsyncWrite> Worker<'a, C> {
    pub(super) fn new(
        shared: &'a Shared,
        link: &'a Link,
        out: Output<C>,
        version: Version,
        id: u64,
    ) -> Worker<'a, C> {
        Worker {
            shared,
            io: Io { link, out },
            version,
            id,
            state: State::Negotiation,
            failed: false,
            client: None,
            auto: None,
            transaction: None,
            message: Vec::new(),
            large: None,
        }
    }

    /// Answers messages until the connection ends, then rolls back what is
    /// open. `manifest` as in the handshake.
    pub(super) async fn run(mut self, manifest: bool) {
        while let Some(next) = self.next().await {
            let running = Running::new(self.shared);
            self.io.out.begin();
            let answered = self.answer(next, manifest).await;
            drop(running);
            self.io.link.done();
            if answered.is_err() {
                break;
            }
        }
        self.end().await;
        if !self.io.link.lost() {
            self.io.out.close().await;
        }
    }

    /// The next message, once the answers before it are sent if it is not
    /// there yet; `None` when the connection is lost.
    async fn next(&mut self) -> Option<Received> {
        loop {
            if self.io.link.lost() {
                return None;
            }
            if let Some(next) = self.io.link.take() {
                return Some(next);
            }
            self.io.drain(0).await.ok()?;
            let link = self.io.link;
            std::future::poll_fn(|_| {
                if link.ready() {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            })
            .await;
        }
    }

    /// Answers one message. A [`Fault`] becomes its `FAILURE` here.
    async fn answer(&mut self, next: Received, manifest: bool) -> Result<(), Ended> {
        let (bytes, charge, refused, at) = match next {
            Received::Broken(e) => {
                let fault = Fault {
                    closes: true,
                    ..e.into()
                };
                return self.fail(fault).await;
            }
            Received::Message {
                bytes,
                charge,
                refused,
                at,
            } => (bytes, charge, refused, at),
        };
        let started = Instant::now();
        let millis = |a: Instant, b: Instant| {
            u64::try_from(b.saturating_duration_since(a).as_millis()).unwrap_or(u64::MAX)
        };
        let shared = self.shared;
        shared.count(names::MESSAGES_STARTED, 1);
        shared.count(names::ACCUMULATED_QUEUE_TIME, millis(at, started));
        let answered = match self.request(bytes, charge, refused, manifest).await {
            Ok(Answer::Success(fields)) => {
                message::success(&mut self.message, self.version, fields);
                shared.count(names::MESSAGES_DONE, 1);
                self.send().await
            }
            Ok(Answer::Ignored) => {
                message::ignored(&mut self.message);
                shared.count(names::MESSAGES_DONE, 1);
                self.send().await
            }
            Err(Stop::Fault(f)) => {
                shared.count(names::MESSAGES_FAILED, 1);
                self.fail(f).await
            }
            Err(Stop::Ended) => Err(Ended),
        };
        let took = millis(started, Instant::now());
        shared.count(names::ACCUMULATED_PROCESSING_TIME, took);
        answered
    }

    /// Sends the answer in `message`, and keeps no large buffer after it.
    async fn send(&mut self) -> Result<(), Ended> {
        if self.message.len() > INLINE && self.large.is_none() {
            // A long text of an error. It is there already, and the answer is
            // sent also when the memory cap is reached.
            self.large = self.shared.try_reserve(self.message.capacity() as u64);
        }
        let sent = self.io.send(&self.message).await;
        if self.message.capacity() > INLINE {
            self.message = Vec::new();
        }
        self.large = None;
        sent
    }

    /// Answers `FAILURE`: what is open is rolled back first, so that no lock
    /// waits for the client.
    async fn fail(&mut self, fault: Fault) -> Result<(), Ended> {
        self.end().await;
        self.failed = true;
        // Before authentication nothing can follow a failure.
        let closes = fault.closes || self.client.is_none();
        // No text: it may name what the client sent.
        tracing::debug!(
            target: "lpg::bolt",
            connection = self.id,
            gqlstatus = fault.error.code(),
            closes,
            "failure"
        );
        message::failure(&mut self.message, self.version, &fault);
        self.send().await?;
        if closes { Err(Ended) } else { Ok(()) }
    }

    /// Drops the open results, rolls back the open transaction, and waits
    /// until both have released what they held.
    async fn end(&mut self) {
        // The charges end after what they stand for.
        if let Some(a) = self.auto.take() {
            let Open { stream, charge } = a.open;
            drop(stream);
            self.io.finish(a.session.settled()).await;
            drop(charge);
        }
        if let Some(t) = self.transaction.take() {
            drop(t.results);
            // It fails for one that has ended.
            let _ = self.io.finish(t.transaction.rollback()).await;
            drop(t.charge);
        }
        if self.client.is_some() {
            self.state = State::Ready;
        }
    }

    /// What a message is answered.
    async fn request(
        &mut self,
        bytes: Vec<u8>,
        charge: Option<Reservation>,
        refused: Option<Error>,
        manifest: bool,
    ) -> Result<Answer, Stop> {
        let Some((request, fields)) = message::head(&bytes, self.version) else {
            if self.failed {
                return Ok(Answer::Ignored);
            }
            return Err(Fault::no_structure().into());
        };
        let Some(want) = message::fields_of(request, self.version) else {
            // A client that speaks another protocol.
            return Err(Stop::Ended);
        };
        if request == tag::GOODBYE {
            return Err(Stop::Ended);
        }
        let link = self.io.link;
        if request != tag::RESET {
            // `RESET` overtakes the messages before it.
            if link.resetting() {
                return Ok(Answer::Ignored);
            }
            if self.failed {
                let ignored = matches!(
                    request,
                    tag::RUN
                        | tag::PULL
                        | tag::DISCARD
                        | tag::COMMIT
                        | tag::ROLLBACK
                        | tag::ROUTE
                        | tag::TELEMETRY
                );
                if ignored {
                    return Ok(Answer::Ignored);
                }
                return Err(Fault::state(request, "FAILED").into());
            }
        }
        if !self.state.accepts(request) {
            return Err(Fault::state(request, self.state.name()).into());
        }
        if fields != want {
            return Err(Fault::field_count(request, fields, want).into());
        }
        if let Some(e) = refused {
            return Err(e.into());
        }
        // A message without fields takes no memory: `RESET` must work also
        // when the cap is reached.
        let (ask, kept) = if want == 0 {
            let read = message::read(&bytes, self.version, Bounds::UNAUTHENTICATED);
            (Ask::Other(read.map_err(Fault::from)?), None)
        } else {
            self.decode(bytes).await?
        };
        drop(charge);
        let mut r = match ask {
            Ask::Begin(extra) => return self.begin(extra, kept).await,
            Ask::Run(text, parameters, extra) => {
                return self.run_query(text, parameters, extra, kept).await;
            }
            Ask::Route(db, imp_user) => return self.route(db, imp_user).await,
            Ask::Other(r) => r,
        };
        drop(kept);
        match request {
            tag::HELLO => self.hello(&mut r, manifest).await,
            tag::LOGON => {
                let map = r.map("auth")?;
                self.log_on(&map).await?;
                let mut fields = vec![];
                if self.version >= Version::new(5, 8) {
                    fields.push(("advertised_address", Value::string(&self.shared.address)));
                }
                Ok(Answer::Success(fields))
            }
            tag::LOGOFF => {
                self.client = None;
                self.state = State::Authentication;
                let limit = self.shared.settings.authentication;
                link.authenticated(Some(after(Instant::now(), limit)));
                Ok(Answer::Success(vec![]))
            }
            tag::RESET => {
                self.end().await;
                self.failed = false;
                Ok(if link.reset() {
                    Answer::Success(vec![])
                } else {
                    Answer::Ignored
                })
            }
            tag::PULL => self.portion(&mut r, false).await,
            tag::DISCARD => self.portion(&mut r, true).await,
            tag::COMMIT => self.commit().await,
            tag::ROLLBACK => {
                self.end().await;
                Ok(Answer::Success(vec![]))
            }
            // `TELEMETRY` (FR-BOLT-010).
            _ => Ok(Answer::Success(vec![])),
        }
    }

    /// Reads a message and its fields, with the memory that they take. It is
    /// reserved before a value is made: too little of it, and the message is
    /// read again with four times as much, which is at most a third more
    /// work.
    async fn decode(&mut self, bytes: Vec<u8>) -> Result<(Ask, Option<Reservation>), Stop> {
        let version = self.version;
        let Some(client) = &self.client else {
            let r = message::read(&bytes, version, Bounds::UNAUTHENTICATED);
            return Ok((Ask::Other(r.map_err(Fault::from)?), None));
        };
        let (session, uuid) = (client.session.clone(), client.uuid.clone());
        let mut most = LEAST.max(DECODED * bytes.len() as u64);
        let bytes = Arc::new(bytes);
        loop {
            most = most.min(Bounds::AUTHENTICATED.decoded);
            let mut kept = self.io.finish(self.shared.reserve(most)).await?;
            let limits = Bounds {
                decoded: most,
                ..Bounds::AUTHENTICATED
            };
            let read = if bytes.len() <= INLINE {
                message::ask(&bytes, version, limits, &uuid)
            } else {
                let (bytes, uuid) = (bytes.clone(), uuid.clone());
                let work = blocking(move || message::ask(&bytes, version, limits, &uuid));
                self.io.wait(&session, work).await?
            };
            match read {
                Ok(fields) => {
                    let (ask, held) = fields?;
                    match held.checked_sub(kept.bytes()) {
                        Some(more) if more > 0 => {
                            kept.absorb(self.io.finish(self.shared.reserve(more)).await?);
                        }
                        _ => kept.shrink(kept.bytes() - held.max(RESULT)),
                    }
                    return Ok((ask, Some(kept)));
                }
                Err(e) if message::needs_memory(e) && most < Bounds::AUTHENTICATED.decoded => {
                    most = most.saturating_mul(4);
                }
                Err(e) => return Err(Fault::from(e).into()),
            }
        }
    }

    async fn hello(&mut self, r: &mut Request, manifest: bool) -> Result<Answer, Stop> {
        let map = r.map("extra")?;
        message::hello(&map, self.version)?;
        if self.version == Version::new(5, 0) {
            self.log_on(&map).await?;
        } else {
            self.state = State::Authentication;
        }
        let mut fields = vec![
            ("server", Value::string(&self.shared.settings.name)),
            ("connection_id", Value::string(&format!("bolt-{}", self.id))),
        ];
        if let Some(every) = self.shared.settings.keep_alive {
            // In whole seconds, and never less than the time it stands for.
            let seconds = every.saturating_mul(2).as_nanos().div_ceil(1_000_000_000);
            let seconds = Value::Int(i64::try_from(seconds.max(1)).unwrap_or(i64::MAX));
            let hints = vec![("connection.recv_timeout_seconds", seconds)];
            fields.push(("hints", message::record(hints)));
        }
        if manifest {
            let v = format!("{}.{}", self.version.major, self.version.minor);
            fields.push(("protocol_version", Value::string(&v)));
        }
        Ok(Answer::Success(fields))
    }

    /// Authenticates the client and opens its session (FR-BOLT-011,
    /// FR-BOLT-013, FR-BOLT-014).
    async fn log_on(&mut self, map: &message::Map) -> Result<(), Stop> {
        let (scheme, credentials) = message::credentials(map)?;
        let asked = self.shared.auth.authenticate(&scheme, &credentials);
        let found = self.io.ask(asked).await.ok_or(Stop::Ended)?;
        let who = found.ok_or_else(Fault::unauthorized)?;
        let (schema, graph) = (who.home_schema.as_deref(), who.home_graph.as_deref());
        let opened = self.shared.db.session(&who.principal, schema, graph);
        let session = self.io.ask(opened).await.ok_or(Stop::Ended)??;
        session.set_limits(self.shared.limits);
        let home = session.place(None);
        let home = self.io.ask(home).await.ok_or(Stop::Ended)??;
        let home = home.ok_or_else(|| Fault::no_place(false))?;
        let uuid = Arc::from(self.shared.uuid()?);
        self.client = Some(Client {
            session,
            home,
            uuid,
        });
        self.state = State::Ready;
        self.io.link.authenticated(None);
        Ok(())
    }

    /// The session and the place of a new transaction: checks its
    /// bookmarks (FR-BOLT-017), impersonates (FR-BOLT-012) and resolves `db`
    /// (FR-BOLT-007).
    async fn place(
        &mut self,
        bookmarks: Bookmarks,
        imp_user: Option<&str>,
        db: Option<&str>,
        route: bool,
    ) -> Result<(Session, Place), Stop> {
        let client = self.client.as_ref().expect("the state is after LOGON");
        match bookmarks {
            Bookmarks::Upto(0) => {}
            Bookmarks::Upto(at) if at <= self.shared.db.last_commit()? => {}
            Bookmarks::Upto(_) => return Err(Fault::later_bookmark().into()),
            Bookmarks::Foreign => return Err(Fault::bookmark().into()),
        }
        let session = match imp_user {
            None => client.session.clone(),
            Some(target) => {
                let from = client.session.principal();
                let asked = self.shared.auth.impersonate(from, target);
                let found = self.io.ask(asked).await.ok_or_else(Fault::reset)?;
                let principal = found.ok_or_else(Fault::no_impersonation)?;
                client.session.acting_as(principal)
            }
        };
        let place = match db {
            None => client.home.clone(),
            Some(db) => {
                let found = self.io.wait(&session, session.place(Some(db))).await?;
                found.ok_or_else(|| Fault::no_place(route))?
            }
        };
        Ok((session, place))
    }

    /// The limits of a transaction (FR-LIM-004, FR-BOLT-021).
    fn limits(&self, timeout: Timeout) -> Limits {
        let given = self.shared.limits;
        let time = match timeout {
            Timeout::Default => given.time,
            Timeout::Never => None,
            Timeout::After(t) => Some(t),
        };
        Limits { time, ..given }
    }

    async fn begin(&mut self, extra: Extra, kept: Option<Reservation>) -> Result<Answer, Stop> {
        let Extra {
            bookmarks,
            timeout,
            metadata,
            read_only,
            db,
            imp_user,
        } = extra;
        // Many entries are freed on another thread, also after a failure.
        let mut metadata = Given(metadata);
        let placed = self.place(bookmarks, imp_user.as_deref(), db.as_deref(), false);
        let (session, place) = placed.await?;
        session.go_to(&place);
        let charge = kept.filter(|_| !metadata.is_empty());
        let options = TransactionOptions {
            limits: Some(self.limits(timeout)),
            metadata: std::mem::take(&mut metadata.0),
            // Serializable, always (FR-TX-004).
            ..TransactionOptions::default()
        };
        let transaction = self.io.wait(&session, session.begin(options)).await?;
        let mut fields = vec![];
        if self.version >= Version::new(5, 8) {
            fields.push(("db", Value::string(&place.path)));
        }
        self.transaction = Some(Explicit {
            transaction,
            session,
            db: place.path,
            read_only,
            results: Vec::new(),
            next: 0,
            charge,
        });
        self.state = State::Transaction;
        Ok(Answer::Success(fields))
    }

    async fn run_query(
        &mut self,
        text: Arc<str>,
        parameters: Parameters,
        extra: Extra,
        kept: Option<Reservation>,
    ) -> Result<Answer, Stop> {
        let started = Instant::now();
        // Many entries are freed on another thread, also after a failure.
        let mut parameters = Given(parameters);
        let mut metadata = Given(extra.metadata);
        let mut fields = Vec::with_capacity(3);
        let first = |s: Instant| ("t_first", millis_since(s));
        if let Some(t) = &mut self.transaction {
            // The session runs one statement at a time: the rows of the one
            // before this are read first (TS-22 Several open results).
            for (_, open) in &mut t.results {
                if open.stream.summary().is_none() {
                    self.io.wait(&t.session, open.stream.drain()).await?;
                }
            }
            let remote = Remote {
                read_only: t.read_only,
                ..Remote::default()
            };
            let parameters = std::mem::take(&mut parameters.0);
            let run = t
                .transaction
                .execute_with_contents(&text, parameters, remote);
            let stream = self.io.wait(&t.session, run).await?;
            let large = self.shared.reserve_names(named(&stream));
            self.large = self.io.finish(large).await?;
            fields.push(("fields", columns(&stream)));
            fields.push(("qid", Value::Int(t.next)));
            fields.push(first(started));
            let open = Open {
                stream,
                charge: kept,
            };
            t.results.push((t.next, open));
            t.next += 1;
            return Ok(Answer::Success(fields));
        }
        let Extra {
            bookmarks,
            timeout,
            metadata: _,
            read_only,
            db,
            imp_user,
        } = extra;
        let placed = self.place(bookmarks, imp_user.as_deref(), db.as_deref(), false);
        let (session, place) = placed.await?;
        session.go_to(&place);
        let remote = Remote {
            read_only,
            limits: Some(self.limits(timeout)),
            metadata: std::mem::take(&mut metadata.0),
        };
        let parameters = std::mem::take(&mut parameters.0);
        let run = session.execute_with_contents(&text, parameters, remote);
        let stream = self.io.wait(&session, run).await?;
        let db = Value::string(&place.path);
        let auto = self.auto.insert(Auto {
            session,
            db: place.path,
            open: Open {
                stream,
                charge: kept,
            },
        });
        self.state = State::Streaming;
        let large = self.shared.reserve_names(named(&auto.open.stream));
        self.large = self.io.finish(large).await?;
        fields.push(("fields", columns(&auto.open.stream)));
        fields.push(first(started));
        if self.version >= Version::new(5, 8) {
            fields.push(("db", db));
        }
        Ok(Answer::Success(fields))
    }

    /// Answers `PULL`, or `DISCARD` if `discards`.
    async fn portion(&mut self, r: &mut Request, discards: bool) -> Result<Answer, Stop> {
        let (n, qid) = r.portion()?;
        let started = Instant::now();
        // The result is taken out, so that a failure drops it.
        let (session, db, mut open, qid) = if let Some(a) = self.auto.take() {
            // Neo4j ignores the `qid` of an auto-commit statement.
            (a.session, a.db, a.open, None)
        } else {
            let t = self.transaction.as_mut().expect("the state is Transaction");
            let last = t.next - 1;
            let want = qid.unwrap_or(last);
            let Some(i) = t.results.iter().position(|(q, _)| *q == want) else {
                return Err(Fault::no_result().into());
            };
            let (qid, open) = t.results.remove(i);
            (t.session.clone(), t.db.clone(), open, Some((i, qid)))
        };
        // It ends after the statement, also if that fails.
        let charge = open.charge.take();
        let given = self.give(&session, open, n, discards).await;
        let (mut open, more) = match given {
            Ok(x) => x,
            Err(e) => {
                if qid.is_none() {
                    self.io.finish(session.settled()).await;
                    // The statement commits before its end is told.
                    return Err(self.shared.commit_failed(e));
                }
                return Err(e);
            }
        };
        if more {
            open.charge = charge;
            match qid {
                None => self.auto = Some(Auto { session, db, open }),
                Some((i, qid)) => {
                    let t = self.transaction.as_mut().expect("it was there");
                    t.results.insert(i, (qid, open));
                }
            }
            return Ok(Answer::Success(vec![("has_more", Value::Bool(true))]));
        }
        let mut fields = vec![];
        if qid.is_none() {
            self.state = State::Ready;
            if let Some(at) = open.stream.commit_timestamp() {
                fields.push(("bookmark", self.bookmark(at)));
            }
        }
        let summary = open.stream.summary().expect("the result has ended");
        fields.push((
            "type",
            Value::string(type_of(summary, open.stream.columns())),
        ));
        fields.push(("t_last", millis_since(started)));
        fields.push(("db", Value::string(&db)));
        if let Some(stats) = stats(summary) {
            fields.push(("stats", stats));
        }
        if self.version >= Version::new(5, 6) {
            let status = message::record(vec![
                ("gql_status", Value::string(summary.gqlstatus.code())),
                (
                    "status_description",
                    Value::string(described(summary.gqlstatus.code())),
                ),
            ]);
            fields.push(("statuses", Value::List([status].into())));
        }
        Ok(Answer::Success(fields))
    }

    /// Sends, or `discards`, the next `n` rows of `open`. Returns it, and
    /// whether it has more rows.
    async fn give(
        &mut self,
        session: &Session,
        mut open: Open,
        n: Option<u64>,
        discards: bool,
    ) -> Result<(Open, bool), Stop> {
        let mut left = n.unwrap_or(u64::MAX);
        if discards {
            open.stream.skip(left);
            left = 0;
        }
        while left > 0 {
            if self.io.link.stops() {
                return Err(Fault::reset().into());
            }
            let Some(row) = self.io.wait(session, open.stream.row()).await? else {
                return Ok((open, false));
            };
            match message::row(&mut self.message, &row, self.version, INLINE) {
                Ok(()) => self.io.send(&self.message).await?,
                Err(WireError::TooLarge) => open = self.give_large(session, open).await?,
                Err(e) => return Err(e.into()),
            }
            open.stream.advance();
            left -= 1;
        }
        // No contents are read for a row that nobody asked for yet.
        let more = self.io.wait(session, open.stream.more()).await?;
        Ok((open, more))
    }

    /// Sends the current row of `open`, a large one: it is written on a
    /// thread of the crate, in memory reserved before. Its size is not known
    /// before it is written, because it repeats the contents of an element
    /// at each occurrence; so it is tried with four times as much each time.
    async fn give_large(&mut self, session: &Session, mut open: Open) -> Result<Open, Stop> {
        let version = self.version;
        let mut most = 16 * INLINE as u64;
        loop {
            most = most.min(MAX_BYTES);
            let charge = self.io.finish(self.shared.reserve(most)).await?;
            let work = blocking(move || {
                let row = open.stream.current().expect("the row was read");
                let mut out = Vec::new();
                let written = message::row(&mut out, &row, version, most as usize);
                (open, written, out)
            });
            let (back, written, out) = self.io.wait(session, work).await?;
            open = back;
            match written {
                Ok(()) => {
                    self.io.send(&out).await?;
                    drop(out);
                    drop(charge);
                    return Ok(open);
                }
                Err(WireError::TooLarge) if most < MAX_BYTES => most *= 4,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Commits: the open results are first run to their ends, whose rows
    /// nobody receives, so that the whole writes of their statements are
    /// stored.
    async fn commit(&mut self) -> Result<Answer, Stop> {
        let t = self.transaction.as_mut().expect("the state is Transaction");
        for (_, open) in &mut t.results {
            open.stream.skip(u64::MAX);
            self.io.wait(&t.session, open.stream.more()).await?;
        }
        let t = self.transaction.take().expect("it was there");
        self.state = State::Ready;
        drop(t.results);
        let done = t.transaction.commit_at();
        let at = self.io.wait(&t.session, done).await;
        let at = at.map_err(|e| self.shared.commit_failed(e.into()))?;
        Ok(Answer::Success(vec![("bookmark", self.bookmark(at))]))
    }

    /// The bookmark of the commit `at`. It cannot fail: the transaction is
    /// stored, and a client that is told otherwise may run it again.
    fn bookmark(&self, at: u64) -> Value {
        let client = self.client.as_ref().expect("the state is after LOGON");
        message::bookmark(&client.uuid, at)
    }

    async fn route(
        &mut self,
        db: Option<Arc<str>>,
        imp_user: Option<Arc<str>>,
    ) -> Result<Answer, Stop> {
        let placed = self.place(Bookmarks::Upto(0), imp_user.as_deref(), db.as_deref(), true);
        let (_, place) = placed.await?;
        let server = |role| {
            let address = Value::string(&self.shared.address);
            message::record(vec![
                ("addresses", Value::List([address].into())),
                ("role", Value::string(role)),
            ])
        };
        let table = message::record(vec![
            ("ttl", Value::Int(TTL)),
            ("db", Value::string(&place.path)),
            (
                "servers",
                Value::List([server("WRITE"), server("READ"), server("ROUTE")].into()),
            ),
        ]);
        Ok(Answer::Success(vec![("rt", table)]))
    }
}

/// What a message is answered, unless it fails.
enum Answer {
    Success(Meta<'static>),
    Ignored,
}

/// Why a message has no [`Answer`].
enum Stop {
    Fault(Fault),
    Ended,
}

impl From<Fault> for Stop {
    fn from(f: Fault) -> Stop {
        Stop::Fault(f)
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Fault(e.into())
    }
}

impl From<WireError> for Stop {
    fn from(e: WireError) -> Stop {
        Stop::Fault(e.into())
    }
}

impl From<Ended> for Stop {
    fn from(_: Ended) -> Stop {
        Stop::Ended
    }
}

fn columns(stream: &ContentStream) -> Value {
    Value::List(stream.columns().iter().map(|c| Value::string(c)).collect())
}

/// The bytes of [`columns`].
fn named(stream: &ContentStream) -> usize {
    let of = |c: &String| c.len() + size_of::<Value>();
    stream.columns().iter().map(of).sum()
}

fn millis_since(at: Instant) -> Value {
    Value::Int(i64::try_from(at.elapsed().as_millis()).unwrap_or(i64::MAX))
}

/// Neo4j's type of a statement: one that writes is `rw` if it has columns,
/// and else `w`, whether it reads or not.
fn type_of(s: &Summary, columns: &[String]) -> &'static str {
    match s.statement_type {
        StatementType::Read => "r",
        StatementType::Write | StatementType::ReadWrite if columns.is_empty() => "w",
        StatementType::Write | StatementType::ReadWrite => "rw",
        StatementType::Catalog => "s",
    }
}

/// The counters above zero, under the names of Neo4j; `None` if there is
/// none.
fn stats(s: &Summary) -> Option<Value> {
    let c = &s.counters;
    if !c.contains_updates() {
        return None;
    }
    let data = [
        ("nodes-created", c.nodes_created),
        ("nodes-deleted", c.nodes_deleted),
        ("relationships-created", c.edges_created),
        ("relationships-deleted", c.edges_deleted),
        ("properties-set", c.properties_set),
        ("labels-added", c.labels_added),
        ("labels-removed", c.labels_removed),
    ];
    let int = |n: u64| Value::Int(i64::try_from(n).unwrap_or(i64::MAX));
    let mut fields = Meta::new();
    if data.iter().any(|(_, n)| *n > 0) {
        fields.push(("contains-updates", Value::Bool(true)));
    }
    fields.extend(data.iter().filter(|d| d.1 > 0).map(|&(k, n)| (k, int(n))));
    if c.catalog_updates > 0 {
        fields.push(("contains-system-updates", Value::Bool(true)));
        fields.push(("system-updates", int(c.catalog_updates)));
    }
    Some(message::record(fields))
}

/// Neo4j's text of a completion condition.
fn described(code: &str) -> &'static str {
    match code {
        "00001" => "note: successful completion - omitted result",
        "02000" => "note: no data",
        _ => "note: successful completion",
    }
}

impl Shared {
    /// What a request that may have committed fails with for `stop`.
    fn commit_failed(&self, stop: Stop) -> Stop {
        let unusable = |e: &Engine| e.core().health.is_unusable();
        match stop {
            Stop::Fault(f) if self.db.inner.with_engine(unusable).unwrap_or(true) => {
                Fault::in_doubt(f.error).into()
            }
            s => s,
        }
    }

    /// The memory of the answer to a `RUN` whose column names take `bytes`,
    /// if it is large.
    ///
    /// # Errors
    ///
    /// As [`Shared::reserve`].
    async fn reserve_names(&self, bytes: usize) -> Result<Option<Reservation>, Error> {
        if bytes <= INLINE {
            return Ok(None);
        }
        // The names, and the message, whose buffer doubles as it grows.
        self.reserve(3 * bytes as u64).await.map(Some)
    }

    /// The database's UUID, in its hyphenated lower-case form.
    fn uuid(&self) -> Result<String, Error> {
        let id = u128::from_be_bytes(self.db.uuid()?);
        let part = |shift: u32, bits: u32| (id >> shift) & ((1 << bits) - 1);
        Ok(format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            part(96, 32),
            part(80, 16),
            part(64, 16),
            part(48, 16),
            part(0, 48),
        ))
    }
}
