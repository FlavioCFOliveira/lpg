//! The Bolt protocol (TS-22), compiled only with the Cargo feature `bolt`.
//!
//! [`Server`] is the server endpoint: it serves a [`Database`](crate::Database)
//! over connections that the application accepts. [`Client`] is the client
//! endpoint. Under them is the wire layer that both share:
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
use crate::gqlstatus::codes;

/// Why bytes are refused, or why a value cannot be sent. The text names
/// the rule or the type, never a value of the user (FR-OBS-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireError {
    /// Bytes that are not PackStream, or a value of the wrong type.
    Malformed(&'static str),
    /// A value of a type that this side does not accept.
    Unsupported(&'static str),
    /// A dictionary with a key twice.
    RepeatedKey,
    /// A limit passed.
    Limit(&'static str),
    /// A component outside the range of its type.
    Range(&'static str),
    /// A value to send that the negotiated version cannot carry
    /// (FR-BOLT-005).
    Unsendable(&'static str),
    /// A value to send that is over the bytes it may take.
    TooLarge,
}

impl From<WireError> for Error {
    /// 08N06 with a cause for received bytes; 22N00 or 22N56 alone for a
    /// value to send, whose statement fails: the codes of Neo4j 2026.09.0 (TS-22 Refused messages).
    fn from(e: WireError) -> Error {
        let cause = match e {
            WireError::Malformed(what) => Error::new(codes::C22G03, what),
            WireError::Unsupported(what) => {
                Error::new(codes::C22N00, format!("{what} is not accepted here"))
            }
            WireError::RepeatedKey => {
                Error::new(codes::C22N54, "a dictionary holds the same key twice")
            }
            WireError::Limit(what) => Error::new(codes::C22N56, format!("too large: {what}")),
            WireError::Range(what) => Error::new(codes::C22N11, format!("out of range: {what}")),
            WireError::Unsendable(what) => {
                return Error::new(
                    codes::C22N00,
                    format!("this version of Bolt cannot carry {what}"),
                );
            }
            WireError::TooLarge => {
                return Error::new(codes::C22N56, "a value is too large for a Bolt message");
            }
        };
        Error::new(codes::C08N06, "the Bolt message is not valid").caused_by(cause)
    }
}
