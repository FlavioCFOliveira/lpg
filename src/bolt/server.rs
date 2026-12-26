//! The server endpoint (TS-22; FR-BOLT-001; rmp #512).
//!
//! [`Server::serve`] runs one connection, in the task of its caller:
//!
//! - [`link`]: the bytes received become messages in a bounded queue. This
//!   part goes on while a statement runs, so that it sees a `RESET`, and
//!   the end of the connection, at once.
//! - [`worker`]: the state machine. It answers the messages in order.
//! - [`output`]: the answers, in a bounded buffer.
//!
//! The two loops are futures that [`Server::serve`] polls in turn: no task is
//! started, so dropping its future drops all that the connection holds. A loop
//! that changes what the other waits for says so ([`link::Link`]), and `serve`
//! polls again; between them no waker is needed.
//!
//! Neo4j has the same split, a network thread that decodes and counts the
//! interrupts and a worker thread that runs the state machine
//! (`community/bolt/src/main/java/org/neo4j/bolt/protocol/common/connector/connection/AtomicSchedulingConnection.java`
//! @ `60ecacb`, GPL, studied only). What each message is answered was
//! measured on it (rmp #514).

mod link;
mod output;
#[cfg(test)]
mod statuses;
#[cfg(test)]
mod tests;
mod worker;

use std::future::poll_fn;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadHalf};
use tokio::time::{Instant, sleep_until, timeout_at};

use self::link::Link;
use self::output::Output;
use self::worker::Worker;
use super::Version;
use super::handshake::{self, Step};
use crate::api::{Database, Limits, blocking};
use crate::auth::Authoriser;
use crate::error::Error;
use crate::obs::names::bolt as names;
use crate::storage::memory::Reservation;
use crate::sync::Arc;

/// The most bytes received and not yet taken of a handshake: 20 for the
/// proposals and, after them, 14 for the choice from the manifest.
const HANDSHAKE: usize = 64;

/// How long the endpoint reads, and drops, what a client still sends after
/// the last answer.
const LINGER: Duration = Duration::from_secs(1);

/// A message of more bytes, received or sent, is decoded or encoded on a
/// thread of the crate, not on one of the caller's runtime.
const INLINE: usize = 64 << 10;

/// What the name of a [`Server`] begins with by default: the release of
/// Neo4j whose behaviour the endpoint follows.
const COMPATIBLE: &str = "Neo4j/2026.09.0 compatible - lpg/";

/// The name of a [`Server`] and the time limits of its connections. The
/// default limits are those of Neo4j (`BoltConnector.java` and `BoltConnectorInternalSettings.java` @
/// `60ecacb`).
///
/// The limits do not bound a statement: [`Limits::time`] does, in the default
/// limits of the server, and the client's `tx_timeout`. A connection that is
/// authenticated may stay idle for as long as it wants; the application can
/// drop the future of [`Server::serve`] to end it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Settings {
    /// The name that `HELLO` gives the client. By default
    /// `Neo4j/2026.09.0 compatible - lpg/` and the version of the crate.
    ///
    /// The official Java driver refuses a server whose name does not begin
    /// with `Neo4j/`; the other official drivers take any name.
    pub name: String,
    /// The time from the start of [`Server::serve`] to the end of the
    /// authentication, whatever the client sends meanwhile; and from a
    /// `LOGOFF` to the end of the next one. The connection is then closed.
    /// 30 seconds by default
    /// (`server.bolt.unauth_connection_timeout`).
    pub authentication: Duration,
    /// While a request runs and nothing is sent, the server sends an empty
    /// chunk each time this passes, so that the client can tell a long
    /// request from a lost connection: `HELLO` tells it to wait for twice
    /// as long (`connection.recv_timeout_seconds`). `None` sends neither.
    /// 1 minute by default (`server.bolt.connection_keep_alive`, and its 2
    /// probes).
    pub keep_alive: Option<Duration>,
    /// The time that a client may take no byte of an answer: the
    /// connection is then closed. 15 minutes by default
    /// (`server.bolt.connection_outbound_buffer_throttle_max_duration`).
    pub write: Duration,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            name: format!("{COMPATIBLE}{}", env!("CARGO_PKG_VERSION")),
            authentication: Duration::from_secs(30),
            keep_alive: Some(Duration::from_secs(60)),
            write: Duration::from_secs(15 * 60),
        }
    }
}

/// A Bolt server endpoint on a [`Database`] (Cargo feature `bolt`).
///
/// It speaks Bolt 5.0 to 5.4, 5.6 to 5.8, 6.0 and 6.1, and runs GQL, over
/// connections that the application accepts: the crate opens no socket and
/// does no TLS. Each connection has one session, whose principal
/// [`Authoriser::authenticate`] decides. Every transaction is serializable.
///
/// ```no_run
/// use std::sync::Arc;
///
/// # async fn run(
/// #     database: lpg::Database,
/// #     authoriser: Arc<dyn lpg::auth::Authoriser>,
/// # ) -> std::io::Result<()> {
/// let server = lpg::bolt::Server::new(
///     database,
///     // The address that drivers connect to, which `ROUTE` returns.
///     "db.example:7687",
///     lpg::Limits::default(),
///     authoriser,
/// );
/// let listener = tokio::net::TcpListener::bind("127.0.0.1:7687").await?;
/// loop {
///     let (stream, _) = listener.accept().await?;
///     stream.set_nodelay(true)?;
///     let server = server.clone();
///     tokio::spawn(async move { server.serve(stream).await });
/// }
/// # }
/// ```
///
/// # Responsibilities of the application
///
/// * It bounds the number of connections: the endpoint accepts each one it
///   is given.
/// * Credentials cross the connection as the client sent them: use TLS
///   unless the network is trusted.
/// * It keeps the clones of a server only as long as the database is to be
///   used: each holds a [`Database`] handle.
#[derive(Clone)]
pub struct Server {
    shared: Arc<Shared>,
}

/// What the connections of a server share.
struct Shared {
    db: Database,
    address: String,
    limits: Limits,
    auth: Arc<dyn Authoriser>,
    settings: Settings,
    /// Connections so far: their identifiers.
    opened: AtomicU64,
    /// Connections open, and those with a request at work.
    open: AtomicU64,
    running: AtomicU64,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("address", &self.shared.address)
            .field("limits", &self.shared.limits)
            .field("settings", &self.shared.settings)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// An endpoint on `database`, with the default [`Settings`].
    ///
    /// `advertised_address` is what `ROUTE` returns to drivers, `host:port`
    /// (FR-BOLT-009). `default_limits` bound each transaction (FR-LIM-004);
    /// a client's `tx_timeout` replaces their time. `authoriser`
    /// authenticates the clients and decides impersonation; the actions of
    /// their statements are asked of the authoriser of the database, which is
    /// usually the same.
    #[must_use]
    pub fn new(
        database: Database,
        advertised_address: impl Into<String>,
        default_limits: Limits,
        authoriser: Arc<dyn Authoriser>,
    ) -> Server {
        Server {
            shared: Arc::new(Shared {
                db: database,
                address: advertised_address.into(),
                limits: default_limits,
                auth: authoriser,
                settings: Settings::default(),
                opened: AtomicU64::new(0),
                open: AtomicU64::new(0),
                running: AtomicU64::new(0),
            }),
        }
    }

    /// The same endpoint with `settings`, for the connections served by the
    /// returned value and its clones.
    #[must_use]
    pub fn with_settings(self, settings: Settings) -> Server {
        let s = &self.shared;
        Server {
            shared: Arc::new(Shared {
                db: s.db.clone(),
                address: s.address.clone(),
                limits: s.limits,
                auth: s.auth.clone(),
                settings,
                opened: AtomicU64::new(0),
                open: AtomicU64::new(0),
                running: AtomicU64::new(0),
            }),
        }
    }

    /// Serves `connection` until the client says `GOODBYE` or leaves, breaks
    /// the protocol, fails to authenticate, or passes a time limit of the
    /// [`Settings`]. The open transaction is then rolled back, and its locks
    /// and memory are free when the future completes. Why a connection ended
    /// is told by a `tracing` event of target `lpg::bolt`, not to the caller,
    /// who has nothing left to do.
    ///
    /// Dropping the future closes the connection and rolls back its
    /// transaction, unless its commit has begun. It does not wait for that.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime with its time driver enabled
    /// (`tokio::runtime::Builder::enable_time`). A panic of the authoriser
    /// passes to the caller and ends the connection.
    pub async fn serve<C>(&self, connection: C)
    where
        C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let open = Open::new(&self.shared);
        let deadline = output::after(Instant::now(), self.shared.settings.authentication);
        let (mut input, output) = tokio::io::split(connection);
        let mut out = Output::new(output, self.shared.clone());
        let shaken = timeout_at(deadline, shake_hands(&mut input, &mut out)).await;
        let Ok(Some(agreed)) = shaken else {
            tracing::debug!(target: "lpg::bolt", connection = open.id, "no handshake");
            return;
        };
        if self
            .converse(&mut input, out, agreed, deadline, open.id)
            .await
        {
            // What is open was released. The client may still be sending: to
            // close now would reset the connection, and the client could
            // lose the answer that says why it ends.
            let mut rest = [0; HANDSHAKE];
            let _ = timeout_at(Instant::now() + LINGER, async {
                while matches!(input.read(&mut rest).await, Ok(1..)) {}
            })
            .await;
        }
    }

    /// Answers the messages of a connection. Returns whether the endpoint
    /// ended it and the client may not know yet.
    async fn converse<C>(
        &self,
        input: &mut ReadHalf<C>,
        out: Output<C>,
        agreed: Agreed,
        deadline: Instant,
        id: u64,
    ) -> bool
    where
        C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let link = Link::new(deadline);
        let mut reader = pin!(link::receive(&self.shared, &link, input, &agreed.left));
        let worker = Worker::new(&self.shared, &link, out, agreed.version, id);
        let mut worker = pin!(worker.run(agreed.manifest));
        let mut timer = pin!(sleep_until(deadline));
        let mut reading = true;
        poll_fn(|cx| {
            loop {
                reading = reading && reader.as_mut().poll(cx).is_pending();
                if worker.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(!link.lost());
                }
                if let Some(at) = link.deadline() {
                    if timer.deadline() != at {
                        timer.as_mut().reset(at);
                    }
                    if timer.as_mut().poll(cx).is_ready() {
                        tracing::info!(
                            target: "lpg::bolt",
                            connection = id,
                            "not authenticated in time"
                        );
                        return Poll::Ready(false);
                    }
                }
                if !link.changed() {
                    return Poll::Pending;
                }
            }
        })
        .await
    }
}

/// What a handshake decided.
struct Agreed {
    version: Version,
    /// The client chose the version from the manifest.
    manifest: bool,
    /// The bytes received after the handshake.
    left: Vec<u8>,
}

/// The handshake; `None` if the peers have no version in common, or the
/// client left.
async fn shake_hands<C: AsyncRead + AsyncWrite>(
    input: &mut ReadHalf<C>,
    out: &mut Output<C>,
) -> Option<Agreed> {
    let mut server = handshake::Server::default();
    let mut bytes = [0; HANDSHAKE];
    let mut n = 0;
    let mut manifest = false;
    loop {
        match server.advance(&bytes[..n], out.buffer()) {
            Step::Agreed(taken, version) => {
                out.drain(0).await.ok()?;
                return Some(Agreed {
                    version,
                    manifest,
                    left: bytes[taken..n].to_vec(),
                });
            }
            Step::Refused => {
                out.close().await;
                return None;
            }
            Step::More(0) => {
                out.drain(0).await.ok()?;
                let more = input.read(&mut bytes[n..]).await.ok()?;
                if more == 0 {
                    return None;
                }
                n += more;
            }
            Step::More(taken) => {
                manifest = true;
                bytes.copy_within(taken..n, 0);
                n -= taken;
            }
        }
    }
}

impl Shared {
    /// Reserves `bytes` of the database's memory cap.
    ///
    /// # Errors
    ///
    /// 51N72 if they do not fit; 08N09 after the database's `close`.
    async fn reserve(&self, bytes: u64) -> Result<Reservation, Error> {
        let db = &self.db.inner;
        if let Some(r) = db.with_engine(|e| e.core().accountant.try_reserve(bytes))? {
            return Ok(r);
        }
        // The pool may write pages to free their memory.
        let db = db.clone();
        blocking(move || db.with_engine(|e| e.core().pool.reserve(bytes)))
            .await??
            .map_err(Error::from)
    }

    /// Reserves `bytes` if they are free now.
    fn try_reserve(&self, bytes: u64) -> Option<Reservation> {
        let db = &self.db.inner;
        db.with_engine(|e| e.core().accountant.try_reserve(bytes))
            .ok()
            .flatten()
    }

    fn count(&self, name: &'static str, n: u64) {
        self.db.inner.sink.counter(name, n);
    }

    /// Reports the connections at work and idle.
    fn gauges(&self) {
        let sink = &self.db.inner.sink;
        let running = self.running.load(Ordering::Relaxed);
        let idle = self.open.load(Ordering::Relaxed).saturating_sub(running);
        sink.gauge(names::CONNECTIONS_RUNNING, running);
        sink.gauge(names::CONNECTIONS_IDLE, idle);
    }
}

/// An open connection, counted until it is dropped.
struct Open<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Open<'_> {
    fn new(shared: &Shared) -> Open<'_> {
        let id = shared.opened.fetch_add(1, Ordering::Relaxed);
        shared.open.fetch_add(1, Ordering::Relaxed);
        shared.count(names::CONNECTIONS_OPENED, 1);
        shared.gauges();
        tracing::debug!(target: "lpg::bolt", connection = id, "opened");
        Open { shared, id }
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.shared.open.fetch_sub(1, Ordering::Relaxed);
        self.shared.count(names::CONNECTIONS_CLOSED, 1);
        self.shared.gauges();
        tracing::debug!(target: "lpg::bolt", connection = self.id, "closed");
    }
}

/// A request at work, counted until it is dropped.
struct Running<'a>(&'a Shared);

impl Running<'_> {
    fn new(shared: &Shared) -> Running<'_> {
        shared.running.fetch_add(1, Ordering::Relaxed);
        shared.gauges();
        Running(shared)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::Relaxed);
        self.0.gauges();
    }
}
