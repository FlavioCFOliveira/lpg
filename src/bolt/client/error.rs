//! What a call of the client can fail with.

use std::fmt;
use std::io;

use super::message::Fields;
use crate::bolt::value::Data;
use crate::error::Error;
use crate::sync::Arc;

/// Why a call of [`Client`](super::Client) failed.
///
/// The connection is still usable after [`Server`](ClientError::Server), and
/// after a [`CommitUnknown`](ClientError::CommitUnknown) that holds one,
/// unless [`Client::is_closed`](super::Client::is_closed) says otherwise,
/// and after [`Request`](ClientError::Request), [`Value`](ClientError::Value)
/// and [`Ended`](ClientError::Ended). It is closed after every other error.
///
/// No error holds the credentials. The texts of a [`Failure`] come from the
/// server and may quote the statement or its values.
#[derive(Debug)]
#[non_exhaustive]
pub enum ClientError {
    /// The server refused the request, or the statement failed. The client
    /// has already recovered the connection with `RESET`, which ended the
    /// transaction, if there was one, without a commit.
    Server(Box<Failure>),
    /// The connection failed, or the server closed it. A statement outside
    /// an explicit transaction may have been committed.
    Io(io::Error),
    /// The server sent what is not valid Bolt, or more than the limits.
    Protocol(Error),
    /// The two sides have no version in common, or the version they agreed
    /// on, given here, is below [`ClientOptions::minimum_version`]. No
    /// credentials were sent.
    ///
    /// [`ClientOptions::minimum_version`]: super::ClientOptions::minimum_version
    Version(Option<(u8, u8)>),
    /// The request cannot be sent: nothing was sent and nothing changed.
    Request(Error),
    /// A record holds a value that lpg cannot represent, such as a date
    /// after the year 9999. Only this record is lost: the next call returns
    /// the one after it.
    Value(Error),
    /// The result or the transaction ended earlier, with an error that was
    /// returned then.
    Ended,
    /// The connection was closed earlier: by an error, by
    /// [`Client::close`](super::Client::close), or because the future of a
    /// call was dropped before it completed.
    Closed,
    /// The transaction, or the statement outside one, may or may not be
    /// committed. Either the connection failed after `COMMIT` was sent and
    /// before the answer, or the server answered, in the
    /// [`Server`](ClientError::Server) held here, that it does not know the
    /// outcome or that the commit failed inside it: GQLSTATUS 08007 or 40003,
    /// or Neo4j's code `TransactionCommitFailed` or `TransactionLogError`.
    /// Check whether the data is there before running it again.
    CommitUnknown(Box<ClientError>),
}

impl ClientError {
    /// What the server said, for [`ClientError::Server`], also inside
    /// [`ClientError::CommitUnknown`].
    #[must_use]
    pub fn failure(&self) -> Option<&Failure> {
        match self {
            ClientError::Server(f) => Some(f),
            ClientError::CommitUnknown(e) => e.failure(),
            _ => None,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Server(e) => write!(f, "the server answered {e}"),
            ClientError::Io(e) => write!(f, "the Bolt connection failed: {e}"),
            ClientError::Protocol(e) => write!(f, "the server's answer is not accepted: {e}"),
            ClientError::Version(None) => {
                f.write_str("the server and the client have no Bolt version in common")
            }
            ClientError::Version(Some((major, minor))) => write!(
                f,
                "the server chose Bolt {major}.{minor}, below the minimum version"
            ),
            ClientError::Request(e) => write!(f, "the request cannot be sent: {e}"),
            ClientError::Value(e) => write!(f, "a value of a record cannot be held: {e}"),
            ClientError::Ended => f.write_str("the result or the transaction ended with an error"),
            ClientError::Closed => f.write_str("the Bolt connection is closed"),
            ClientError::CommitUnknown(e) => {
                write!(f, "it is not known whether the transaction committed: {e}")
            }
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClientError::Server(e) => Some(e.as_ref()),
            ClientError::Io(e) => Some(e),
            ClientError::Protocol(e) | ClientError::Request(e) | ClientError::Value(e) => Some(e),
            ClientError::CommitUnknown(e) => Some(e.as_ref()),
            ClientError::Version(_) | ClientError::Ended | ClientError::Closed => None,
        }
    }
}

/// The `FAILURE` of a server.
///
/// Before Bolt 5.7 it has only [`code`](Failure::code) and
/// [`message`](Failure::message). It is not an [`Error`], whose GQLSTATUS is
/// one of those that lpg raises: a server may send any other.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub(super) code: Option<Arc<str>>,
    pub(super) gql_status: Option<Arc<str>>,
    pub(super) message: Arc<str>,
    pub(super) description: Option<Arc<str>>,
    pub(super) diagnostic_record: Fields,
    pub(super) cause: Option<Box<Failure>>,
}

impl Failure {
    /// Whether the server says that a commit may be stored although it
    /// failed. Before Bolt 5.7 only the code tells. Neo4j sends its two codes
    /// when a commit fails while its log is written, or after that.
    pub(super) fn commit_unknown(&self) -> bool {
        matches!(self.gql_status(), Some("08007" | "40003"))
            || matches!(
                self.code(),
                Some(
                    "Neo.DatabaseError.Transaction.TransactionCommitFailed"
                        | "Neo.DatabaseError.Transaction.TransactionLogError"
                )
            )
    }

    /// The code of Neo4j, such as `Neo.ClientError.Statement.SyntaxError`.
    /// A cause has none.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The GQLSTATUS, from Bolt 5.7.
    #[must_use]
    pub fn gql_status(&self) -> Option<&str> {
        self.gql_status.as_deref()
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The description of the GQLSTATUS, from Bolt 5.7.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The diagnostic record, from Bolt 5.7, as the server sent it. Neo4j
    /// gives the place of a syntax error in `_position`.
    #[must_use]
    pub fn diagnostic_record(&self) -> &[(Arc<str>, Data)] {
        &self.diagnostic_record
    }

    /// The failure that caused this one, from Bolt 5.7.
    #[must_use]
    pub fn cause(&self) -> Option<&Failure> {
        self.cause.as_deref()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for code in [&self.gql_status, &self.code].into_iter().flatten() {
            write!(f, "{code}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_deref().map(|e| e as _)
    }
}
