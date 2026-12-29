//! The Bolt protocol (TS-22), compiled only with the Cargo feature `bolt`.
//!
//! [`Server`] is the server endpoint: it serves a [`Database`](crate::Database)
//! over connections that the application accepts. [`Client`] is the client
//! endpoint.
//!
//! # Neo4j drivers
//!
//! The official drivers for Python, Go, Java, JavaScript and .NET work with
//! [`Server`], with the schemes `bolt` and `neo4j`; the tests compare their
//! results with those of Neo4j 2026.09.0. What differs:
//!
//! - **Statements are GQL**, not Cypher: `INSERT`, not `CREATE`. Transactions
//!   are controlled with the methods of the driver; `START TRANSACTION`,
//!   `COMMIT`, `ROLLBACK` and the `SESSION` statements fail with 42000.
//! - **Java:** `Driver.verifyAuthentication` fails even with the right
//!   credentials, because it runs a Cypher statement on Neo4j's database
//!   `system`. Use `verifyConnectivity`, which checks them too.
//! - **Database names** are paths of the catalog, such as `/public/lpg`, the
//!   default graph, and are case-sensitive.
//! - **Routing:** the routing table holds only the address that the application
//!   gave to [`Server::new`]. It must be one that the clients can reach.
//! - **Transactions are serializable:** two that conflict do not both commit.
//!   The one that fails has a transient error, which the transaction functions
//!   of the drivers try again.
//! - **A commit that fails while it is written** has the GQLSTATUS 08007 from
//!   Bolt 5.7, and in every version the code
//!   `Neo.DatabaseError.Transaction.TransactionCommitFailed`, which no driver
//!   retries. It may be stored: check after the database is open again.
//! - **`COMMIT` with a result that was not read** stores the whole write. Neo4j
//!   can drop the rest of it.
//! - **Bookmarks** of another database, or of a commit that does not exist, are
//!   refused at once. A database restored from a backup is another database
//!   than its source.
//! - **An undirected edge** is a `Relationship`, which always has a start and
//!   an end node: they are its two ends in the order in which lpg stores them,
//!   and mean no direction. The message does not say that the edge is
//!   undirected.
//! - **Vectors and UUIDs** are refused as parameters. Dates end with the year
//!   9999.
//! - **Not sent:** notifications.
//!
//! # Layers
//!
//! Under the endpoints is the wire layer that both share:
//!
//! - `handshake`: the magic bytes, the version proposals and the
//!   manifest, for both roles, and `Version`;
//! - `framing`: messages to and from chunks;
//! - `packstream`: the PackStream markers, read and written;
//! - `value`: [`Value`](crate::Value) to PackStream structures and back,
//!   and `value::Data`, which also holds what only a server sends.
//!
//! The wire layer touches no socket and no runtime: every part takes a byte
//! slice and appends to a buffer of the caller. Bytes from a peer are
//! hostile: a length is compared with the bytes that are left before
//! anything is allocated, and `packstream::Limits` bounds the rest.

mod client;
pub(crate) mod framing;
pub(crate) mod handshake;
mod message;
pub(crate) mod packstream;
mod server;
pub(crate) mod tag;
pub(crate) mod value;

#[cfg(test)]
mod tests;

pub use client::{
    Auth, Client, ClientError, ClientOptions, Failure, Records, Summary, Transaction, TxOptions,
};
pub(crate) use handshake::Version;
pub use server::{Server, Settings};
pub use value::{Data, Edge, Node, Path, PathStep, Unsupported, Vector};

use crate::error::Error;
use crate::gqlstatus::{GqlStatus, codes};

/// Why bytes are refused, or why a value cannot be sent. The text names
/// the rule or the type, never a value of the user (FR-OBS-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireError {
    /// Bytes that are not PackStream.
    Malformed(&'static str),
    /// A value of the wrong type, a reserved marker among them.
    Type(&'static str),
    /// A structure with a wrong number of fields.
    Fields,
    /// A value of a type that this side does not accept.
    Unsupported(&'static str),
    /// A dictionary with a key twice.
    RepeatedKey,
    /// A limit passed.
    Limit(&'static str),
    /// A component outside the range of its type.
    Range(Component),
    /// A value to send that the negotiated version cannot carry
    /// (FR-BOLT-005).
    Unsendable(&'static str),
    /// A value to send that is over the bytes it may take.
    TooLarge,
}

/// The component of a value that is out of range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Component {
    Date,
    Time,
    Offset,
    Zone,
    Duration,
    Srid,
    /// Another number of coordinates than the reference system has.
    Dimensions,
    /// A coordinate that is not a finite number.
    Coordinates,
    Latitude,
}

/// An error whose causes are the later `links`.
fn chain(links: &[(GqlStatus, &str)]) -> Error {
    let mut links = links.iter().rev().map(|(s, m)| Error::new(*s, *m));
    let last = links.next().expect("at least one link");
    links.fold(last, |cause, e| e.caused_by(cause))
}

const PROTOCOL: (GqlStatus, &str) = (codes::C08N06, "the Bolt message is not valid");
const FIELD: (GqlStatus, &str) = (codes::C08N06, "a field of the Bolt message is not valid");

impl From<WireError> for Error {
    /// The codes and the causes of Neo4j 2026.09.0 for the same bytes (TS-22
    /// Refused messages; rmp #514).
    fn from(e: WireError) -> Error {
        const TYPE: &str = "invalid value type";
        match e {
            WireError::Malformed(what) => chain(&[PROTOCOL, (codes::C22G03, what)]),
            WireError::Type(what) => {
                chain(&[PROTOCOL, (codes::C22G03, TYPE), (codes::C22N01, what)])
            }
            WireError::Fields => {
                let what = "a structure with a wrong number of fields";
                chain(&[
                    PROTOCOL,
                    (codes::C08N11, "request error"),
                    (codes::C22N57, what),
                ])
            }
            WireError::Unsupported(what) => chain(&[
                PROTOCOL,
                (codes::C22N00, &format!("{what} is not accepted here")),
                (codes::C22N97, "unexpected structure"),
            ]),
            WireError::RepeatedKey => chain(&[
                PROTOCOL,
                (codes::C22N54, "a dictionary holds the same key twice"),
            ]),
            WireError::Limit(what) => {
                chain(&[PROTOCOL, (codes::C22N56, &format!("too large: {what}"))])
            }
            WireError::Range(c) => out_of_range(c),
            WireError::Unsendable(what) => Error::new(
                codes::C22N00,
                format!("this version of Bolt cannot carry {what}"),
            ),
            WireError::TooLarge => {
                Error::new(codes::C22N56, "a value is too large for a Bolt message")
            }
        }
    }
}

fn out_of_range(c: Component) -> Error {
    const POINT: (GqlStatus, &str) = (codes::C22N24, "the coordinates make no point");
    const DATA: (GqlStatus, &str) = (codes::C22000, "data exception");
    match c {
        // lpg's own limit (TS-21): Neo4j accepts these dates.
        Component::Date => chain(&[
            PROTOCOL,
            (codes::C22N11, "a date outside the years -9999 to 9999"),
        ]),
        Component::Time => chain(&[
            (codes::C22007, "invalid time"),
            (codes::C22N11, "a time outside the day"),
        ]),
        Component::Duration => chain(&[
            (codes::C22015, "interval field overflow"),
            (codes::C22N28, "a duration out of range"),
        ]),
        Component::Offset => chain(&[
            PROTOCOL,
            FIELD,
            (codes::C22N15, "an offset from UTC out of range"),
        ]),
        Component::Zone => chain(&[PROTOCOL, FIELD, (codes::C22NB5, "an unknown time zone")]),
        Component::Srid => chain(&[PROTOCOL, FIELD, DATA, (codes::C22N21, "an unknown SRID")]),
        Component::Dimensions => chain(&[
            PROTOCOL,
            FIELD,
            POINT,
            (
                codes::C22N20,
                "another number of coordinates than the SRID has",
            ),
        ]),
        Component::Coordinates => chain(&[
            PROTOCOL,
            FIELD,
            POINT,
            DATA,
            (codes::C22N24, "a coordinate that is not a finite number"),
        ]),
        Component::Latitude => chain(&[
            PROTOCOL,
            FIELD,
            POINT,
            DATA,
            (codes::C22N23, "a latitude outside -90 to 90"),
        ]),
    }
}
