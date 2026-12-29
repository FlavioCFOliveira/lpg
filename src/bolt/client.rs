//! The client endpoint (TS-22 Client endpoint; FR-BOLT-002, 019, 020).
//!
//! A [`Client`] speaks Bolt over one connection that the application opened:
//! it opens no socket, does no TLS, and has no pool, no routing and no
//! timer. It never retries (BR-TX-001).
//!
//! ```no_run
//! use lpg::bolt::{Auth, Client, TxOptions};
//! use lpg::{Parameters, Value};
//!
//! # async fn example<C>(connection: C) -> Result<(), Box<dyn std::error::Error>>
//! # where C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {
//! // `connection` is, for instance, a TCP stream, best inside TLS.
//! let mut client = Client::connect(connection, Auth::basic("neo4j", "secret")).await?;
//!
//! // An explicit transaction.
//! let mut tx = client.begin(&TxOptions::default()).await?;
//! let params = Parameters::from([("name".to_owned(), Value::String("Ada".into()))]);
//! tx.run("INSERT (:Person {name: $name})", &params).await?.summary().await?;
//! let bookmark = tx.commit().await?;
//!
//! // An auto-commit statement that sees the commit before it.
//! let options = TxOptions {
//!     bookmarks: bookmark.iter().map(|b| b.to_string()).collect(),
//!     read_only: true,
//!     ..TxOptions::default()
//! };
//! let mut people = client
//!     .run("MATCH (p:Person) RETURN p.name AS name", &Parameters::new(), &options)
//!     .await?;
//! while let Some(values) = people.next().await? {
//!     println!("{:?}", values[0]);
//! }
//! client.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # What is dropped
//!
//! - **A future of this module that is dropped before it completes** closes
//!   the connection at once, and later calls fail with
//!   [`ClientError::Closed`]. The server then stops the statement. This
//!   happens when `tokio::time::timeout` or `select!` drops it; the official
//!   drivers also give the connection up when a call is cancelled. To limit
//!   the time of a statement and keep the connection, use
//!   [`TxOptions::timeout`].
//! - **[`Records`] dropped before their end** leave the rest at the server.
//!   The next call discards it before it does its own work, and so completes
//!   and commits an auto-commit statement; if that fails, that call returns
//!   the failure and does nothing else. Until then the statement is not
//!   committed. [`Client::reset`] stops it instead.
//! - **A [`Transaction`] dropped before [`commit`](Transaction::commit)** is
//!   never committed. The next call rolls it back; until then the server
//!   keeps its locks.
//!
//! # What the client trusts
//!
//! - The server is not trusted: the size, the depth and the form of all that
//!   it sends are checked. The client does not limit how long the server
//!   takes, nor how many records it sends: the application does.
//! - Two things in [`Data`] are what the server says, and cannot be checked:
//!   an element identifier has any text, and may be that of another element;
//!   the end nodes of an edge in a path come from the direction of the steps
//!   that the server gave.
//! - Without TLS, whoever is between the two sides reads the credentials,
//!   changes any message, and can make both sides agree on an older version
//!   (see [`ClientOptions::minimum_version`]).

mod error;
mod link;
mod message;
#[cfg(test)]
mod neo4j;
mod options;
#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

pub use error::{ClientError, Failure};
pub use options::{Auth, ClientOptions, TxOptions};

use self::link::{Event, Link};
use self::message::{Fields, get, get_text};
use super::Version;
use super::tag;
use super::value::Data;
use crate::api::{Counters, Parameters, StatementType};
use crate::sync::Arc;
use crate::types::Value;

/// A connection to a Bolt server, from 5.0 to 6.1 (module documentation).
pub struct Client<C> {
    /// `None` when the connection is closed or a call has it.
    link: Option<Box<Link<C>>>,
    version: Version,
    fetch: i64,
    server: Option<Arc<str>>,
    connection_id: Option<Arc<str>>,
    receive_timeout: Option<Duration>,
    bookmark: Option<Arc<str>>,
}

impl<C> fmt::Debug for Client<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("version", &self.version())
            .field("server", &self.server)
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl<C> Client<C> {
    /// The version of Bolt in use, major and minor.
    #[must_use]
    pub fn version(&self) -> (u8, u8) {
        (self.version.major, self.version.minor)
    }

    /// The name and version of the server, as it gives them.
    #[must_use]
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    /// The server's name for this connection, for its logs.
    #[must_use]
    pub fn connection_id(&self) -> Option<&str> {
        self.connection_id.as_deref()
    }

    /// The time without a single byte from the server after which the
    /// server says that the connection is lost, if it gives one. The client
    /// has no timer: an application that wants this check sets the limit on
    /// the reads of the connection it passed in.
    #[must_use]
    pub fn receive_timeout(&self) -> Option<Duration> {
        self.receive_timeout
    }

    /// The last bookmark that the server gave on this connection. It is a
    /// text without a meaning for the client.
    #[must_use]
    pub fn bookmark(&self) -> Option<&str> {
        self.bookmark.as_deref()
    }

    /// Whether the connection is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.link.is_none()
    }

    /// The connection, for one call. If the call is dropped, so is the
    /// connection.
    fn take(&mut self) -> Result<Box<Link<C>>, ClientError> {
        self.link.take().ok_or(ClientError::Closed)
    }

    /// Gives the connection back at the end of a call, unless it is broken.
    fn put(&mut self, mut link: Box<Link<C>>) {
        if let Some(b) = link.bookmark.take() {
            self.bookmark = Some(b);
        }
        if !link.broken {
            self.link = Some(link);
        }
    }

    /// The error of a call on what is not open any more.
    fn ended(&self) -> ClientError {
        if self.is_closed() {
            ClientError::Closed
        } else {
            ClientError::Ended
        }
    }
}

impl<C: AsyncRead + AsyncWrite + Unpin + Send + 'static> Client<C> {
    /// Agrees on a version over `connection` and authenticates, with the
    /// default [`ClientOptions`].
    ///
    /// There is no time limit: see the module documentation.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`]; [`ClientError::Server`] when the credentials are
    /// refused. The connection is then closed.
    pub async fn connect(connection: C, auth: Auth) -> Result<Client<C>, ClientError> {
        Client::connect_with(connection, auth, &ClientOptions::default()).await
    }

    /// [`Client::connect`] with `options`.
    ///
    /// # Errors
    ///
    /// As [`Client::connect`]; [`ClientError::Version`] when the server has
    /// no version from [`ClientOptions::minimum_version`] on.
    pub async fn connect_with(
        connection: C,
        auth: Auth,
        options: &ClientOptions,
    ) -> Result<Client<C>, ClientError> {
        let mut link = Link::open(connection, options.minimum_version, options.only()).await?;
        let version = link.version();
        let mut hello = vec![("user_agent", message::text(&options.user_agent))];
        if version >= Version::new(5, 3) {
            let agent = [
                ("product", options::PRODUCT),
                ("platform", std::env::consts::OS),
                ("language", "Rust"),
            ];
            let agent = agent.map(|(k, v)| (Arc::from(k), message::text(v)));
            hello.push(("bolt_agent", Value::Record(Arc::from(agent))));
        }
        // `LOGON` came with 5.1. The two are sent together, as the official
        // Go driver does (bolt5.go `Connect`).
        let logon = version >= Version::new(5, 1);
        if logon {
            link.ask(&message::with(tag::HELLO, hello, version)?);
            link.ask(&message::with(tag::LOGON, auth.into_extra(), version)?);
        } else {
            hello.extend(auth.into_extra());
            link.ask(&message::with(tag::HELLO, hello, version)?);
        }
        let fields = link.accepted(1 + usize::from(logon)).await?;
        let hints = match get(&fields, "hints") {
            Some(Value::Record(hints)) => &hints[..],
            _ => &[],
        };
        let receive_timeout = hints.iter().find_map(|(k, v)| match v {
            Value::Int(s) if **k == *"connection.recv_timeout_seconds" && *s > 0 => {
                Some(Duration::from_secs(s.unsigned_abs()))
            }
            _ => None,
        });
        Ok(Client {
            link: Some(Box::new(link)),
            version,
            fetch: i64::from(options.fetch_size.get()),
            server: get_text(&fields, "server"),
            connection_id: get_text(&fields, "connection_id"),
            receive_timeout,
            bookmark: None,
        })
    }

    /// Ends what an earlier call left open (module documentation).
    async fn settle(&mut self) -> Result<(), ClientError> {
        let mut link = self.take()?;
        let done = link.settle().await;
        self.put(link);
        done
    }

    /// Runs `text` in a transaction of its own, which commits when the
    /// result is read to its end or [`Records::summary`] is called.
    ///
    /// `params` gives the values of the parameters, by name without `$`.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`]. A failure of an earlier result that was dropped
    /// is returned here too; `text` was then not sent.
    pub async fn run(
        &mut self,
        text: &str,
        params: &Parameters,
        options: &TxOptions,
    ) -> Result<Records<'_, C>, ClientError> {
        let run = message::run(text, params, options.extra()?, self.version).await?;
        self.settle().await?;
        self.start(&run).await
    }

    async fn start(&mut self, run: &[u8]) -> Result<Records<'_, C>, ClientError> {
        let mut link = self.take()?;
        let fields = link.run(run, self.fetch).await;
        self.put(link);
        Ok(Records {
            client: self,
            fields: fields?,
            state: State::Open,
        })
    }

    /// Begins an explicit transaction.
    ///
    /// # Errors
    ///
    /// As [`Client::run`].
    pub async fn begin(&mut self, options: &TxOptions) -> Result<Transaction<'_, C>, ClientError> {
        let begin = message::with(tag::BEGIN, options.extra()?, self.version)?;
        self.settle().await?;
        let mut link = self.take()?;
        let done = link.begin(&begin).await;
        self.put(link);
        done?;
        Ok(Transaction { client: self })
    }

    /// Stops and rolls back what an earlier call left open: a result or a
    /// transaction that was dropped. This is `RESET`.
    ///
    /// # Errors
    ///
    /// An error closes the connection.
    pub async fn reset(&mut self) -> Result<(), ClientError> {
        let mut link = self.take()?;
        let done = link.reset().await;
        self.put(link);
        done
    }

    /// Completes a result that was dropped, as the next call would, takes
    /// leave of the server and closes the connection. A transaction that was
    /// dropped is rolled back by the server.
    ///
    /// A client that is dropped closes the connection too; the server then
    /// rolls back an auto-commit statement whose result was not read to its
    /// end.
    ///
    /// # Errors
    ///
    /// The failure of the result that was dropped, or of the connection.
    pub async fn close(mut self) -> Result<(), ClientError> {
        let mut link = self.take()?;
        let done = if link.tx {
            Ok(())
        } else {
            link.finish().await.map(drop)
        };
        if !link.broken {
            // The server may close first: all the work is complete.
            let _ = link.goodbye().await;
        }
        done
    }
}

/// An explicit transaction, from [`Client::begin`].
///
/// A failure ends it: its statements are rolled back, and every later call
/// but [`rollback`](Transaction::rollback) returns [`ClientError::Ended`].
/// The application decides whether to run it again.
#[derive(Debug)]
#[must_use = "a transaction that is dropped is rolled back"]
pub struct Transaction<'c, C> {
    client: &'c mut Client<C>,
}

impl<C: AsyncRead + AsyncWrite + Unpin + Send + 'static> Transaction<'_, C> {
    fn check(&self) -> Result<(), ClientError> {
        match &self.client.link {
            Some(link) if link.tx => Ok(()),
            _ => Err(self.client.ended()),
        }
    }

    /// Runs `text` in the transaction. One result is open at a time: what is
    /// left of the one before is discarded, but its statement is completed.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`]. A failure of the statement before, whose result
    /// was dropped, is returned here too.
    pub async fn run(
        &mut self,
        text: &str,
        params: &Parameters,
    ) -> Result<Records<'_, C>, ClientError> {
        self.check()?;
        let run = message::run(text, params, Vec::new(), self.client.version).await?;
        let mut link = self.client.take()?;
        let done = link.finish().await;
        self.client.put(link);
        done?;
        self.client.start(&run).await
    }

    /// Commits, after the statements whose results were dropped are
    /// completed. Returns the bookmark of the commit.
    ///
    /// # Errors
    ///
    /// [`ClientError::Server`] when the transaction did not commit, such as
    /// after a conflict with another one: it is not run again.
    /// [`ClientError::CommitUnknown`] when the connection failed before the
    /// answer, or the server does not know the outcome. The outcome is not
    /// known either when this future is dropped.
    pub async fn commit(self) -> Result<Option<Arc<str>>, ClientError> {
        self.check()?;
        let mut link = self.client.take()?;
        let done = link.commit().await;
        self.client.put(link);
        done
    }

    /// Rolls back. After a failure there is nothing left to do.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`]; the transaction is not committed even so.
    pub async fn rollback(self) -> Result<(), ClientError> {
        if self.check().is_err() {
            return Ok(());
        }
        let mut link = self.client.take()?;
        let done = link.rollback().await;
        self.client.put(link);
        done
    }
}

/// How far a result was read.
#[derive(Debug)]
enum State {
    Open,
    Complete(Fields),
    Failed,
}

/// The records of a statement, read one at a time.
///
/// Records are not collected: the client asks for
/// [`ClientOptions::fetch_size`] of them, and what is not read yet stays in
/// the connection, in the server, and in one buffer of 16 KiB. The memory in
/// use is that of the record being read.
#[derive(Debug)]
#[must_use = "the statement completes when its records are read or its summary is asked for"]
pub struct Records<'c, C> {
    client: &'c mut Client<C>,
    fields: Arc<[Arc<str>]>,
    state: State,
}

impl<C: AsyncRead + AsyncWrite + Unpin + Send + 'static> Records<'_, C> {
    /// The names of the columns, in the order of the values of a record.
    #[must_use]
    pub fn fields(&self) -> &[Arc<str>] {
        &self.fields
    }

    /// The values of the next record, one per column; `None` after the last
    /// one, when an auto-commit statement is committed.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`]. After [`ClientError::Value`] the next call
    /// returns the next record; after any other error the result has ended.
    pub async fn next(&mut self) -> Result<Option<Vec<Data>>, ClientError> {
        match self.state {
            State::Open => {}
            State::Complete(_) => return Ok(None),
            State::Failed => return Err(self.client.ended()),
        }
        let mut link = self.client.take()?;
        let event = link.next(self.client.fetch).await;
        let read = match event {
            Ok(Event::Record) => link.values(self.fields.len()).await.map(Some),
            Ok(Event::End(fields)) => {
                self.state = State::Complete(fields);
                Ok(None)
            }
            Ok(Event::Batch) => unreachable!("Link::next asks for the next batch"),
            Err(e) => Err(e),
        };
        self.client.put(link);
        if !matches!(read, Ok(_) | Err(ClientError::Value(_))) {
            self.state = State::Failed;
        }
        read
    }

    /// Completes the statement without its other records, which the server
    /// discards, and returns its summary.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn summary(self) -> Result<Summary, ClientError> {
        match self.state {
            State::Complete(fields) => return Ok(Summary(fields)),
            State::Failed => return Err(self.client.ended()),
            State::Open => {}
        }
        let mut link = self.client.take()?;
        let done = link.finish().await;
        self.client.put(link);
        done?.map(Summary).ok_or(ClientError::Ended)
    }
}

/// What a server said at the end of a statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary(Fields);

impl Summary {
    /// The bookmark of the commit. A statement of an explicit transaction
    /// has none: [`Transaction::commit`] returns it.
    #[must_use]
    pub fn bookmark(&self) -> Option<Arc<str>> {
        get_text(&self.0, "bookmark")
    }

    /// The write counters. A change of an index or a constraint, which
    /// Neo4j counts apart, is only in [`Summary::metadata`].
    #[must_use]
    pub fn counters(&self) -> Counters {
        let stats = match get(&self.0, "stats") {
            Some(Value::Record(stats)) => &stats[..],
            _ => &[],
        };
        let count = |name: &str| {
            let found = stats.iter().find(|(k, _)| **k == *name);
            match found {
                Some((_, Value::Int(n))) => u64::try_from(*n).unwrap_or(0),
                _ => 0,
            }
        };
        Counters {
            nodes_created: count("nodes-created"),
            nodes_deleted: count("nodes-deleted"),
            edges_created: count("relationships-created"),
            edges_deleted: count("relationships-deleted"),
            properties_set: count("properties-set"),
            labels_added: count("labels-added"),
            labels_removed: count("labels-removed"),
            catalog_updates: count("system-updates"),
        }
    }

    /// What the statement does, if the server says it.
    #[must_use]
    pub fn statement_type(&self) -> Option<StatementType> {
        match &*get_text(&self.0, "type")? {
            "r" => Some(StatementType::Read),
            "w" => Some(StatementType::Write),
            "rw" => Some(StatementType::ReadWrite),
            "s" => Some(StatementType::Catalog),
            _ => None,
        }
    }

    /// The database that ran the statement, if the server says it.
    #[must_use]
    pub fn database(&self) -> Option<Arc<str>> {
        get_text(&self.0, "db")
    }

    /// All that the server sent, by the names of the protocol: among others
    /// `statuses` from Bolt 5.6 and `notifications` before, `plan` and
    /// `profile`.
    #[must_use]
    pub fn metadata(&self) -> &[(Arc<str>, Data)] {
        &self.0
    }
}
