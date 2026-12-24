//! The wire layer of the Bolt endpoints (TS-22; rmp #518): one value
//! encoded and decoded, messages to and from chunks, and the version
//! handshake. Compiled only with both features `bench` and `bolt`. The
//! endpoints themselves are measured through their public API,
//! [`crate::bolt::Server`] and [`crate::bolt::Client`].
//!
//! Every function uses the latest version of Bolt that the crate speaks
//! and the limits of an authenticated connection.

use crate::bolt::packstream::{Limits, Reader};
use crate::bolt::value::{self, Contents, EdgeContent, NodeContent};
use crate::bolt::{Data, Version, WireError, framing, handshake};
use crate::sync::Arc;
use crate::types::Value;

/// Why the wire layer refused bytes or a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

impl From<WireError> for Refused {
    fn from(e: WireError) -> Refused {
        Refused(format!("{e:?}"))
    }
}

/// Properties, by name.
pub type Properties = Vec<(Arc<str>, Value)>;

/// The contents of the elements that a value to encode names, which the
/// server reads from the statement's snapshot.
#[derive(Debug, Clone, Default)]
pub struct Elements {
    /// Nodes: identifier, labels, properties.
    pub nodes: Vec<(u64, Vec<Arc<str>>, Properties)>,
    /// Edges: identifier, type, start, end, properties.
    pub edges: Vec<(u64, Arc<str>, u64, u64, Properties)>,
}

impl Contents for Elements {
    fn node(&self, id: u64) -> Option<NodeContent<'_>> {
        let (_, labels, properties) = self.nodes.iter().find(|n| n.0 == id)?;
        Some(NodeContent { labels, properties })
    }

    fn edge(&self, id: u64) -> Option<EdgeContent<'_>> {
        let (_, kind, start, end, properties) = self.edges.iter().find(|e| e.0 == id)?;
        Some(EdgeContent {
            kind,
            start: *start,
            end: *end,
            properties,
        })
    }
}

fn latest() -> Version {
    Version::SUPPORTED[Version::SUPPORTED.len() - 1]
}

/// Appends the PackStream form of `v`, as in a record that the server
/// sends.
///
/// # Errors
///
/// [`Refused`] for a value that the version cannot carry.
pub fn encode(out: &mut Vec<u8>, v: &Value, elements: &Elements) -> Result<(), Refused> {
    Ok(value::encode(out, v, latest(), Some(elements), usize::MAX)?)
}

/// The value that `bytes` hold, as the client reads it from a record.
///
/// # Errors
///
/// [`Refused`] for bytes that are not one value.
pub fn decode(bytes: &[u8]) -> Result<Data, Refused> {
    let mut r = Reader::new(bytes, latest(), Limits::AUTHENTICATED);
    let v = r.data()?;
    r.finish()?;
    Ok(v)
}

/// Appends `message` to `out` as chunks.
pub fn frame(message: &[u8], out: &mut Vec<u8>) {
    framing::frame(message, out);
}

/// The reader of messages from chunks.
#[derive(Debug)]
pub struct Dechunker(framing::Dechunker);

impl Default for Dechunker {
    fn default() -> Dechunker {
        Dechunker(framing::Dechunker::new(Limits::AUTHENTICATED.message))
    }
}

impl Dechunker {
    /// Takes all of `input` and calls `each` with every message that ends
    /// in it.
    ///
    /// # Errors
    ///
    /// [`Refused`] for a message over the limit.
    pub fn read(&mut self, mut input: &[u8], mut each: impl FnMut(&[u8])) -> Result<(), Refused> {
        while !input.is_empty() {
            let (n, whole) = self.0.advance(input)?;
            input = &input[n..];
            if whole {
                each(self.0.message());
            }
        }
        Ok(())
    }
}

/// Runs the handshake of a client and a server of this crate in memory;
/// returns the version agreed, and the bytes the client and the server
/// sent.
///
/// # Errors
///
/// [`Refused`] when they agree on no version, or on two.
pub fn shake_hands() -> Result<((u8, u8), usize, usize), Refused> {
    use handshake::Step;
    let refused = || Refused("no version agreed".to_owned());
    let (mut up, mut down) = (Vec::new(), Vec::new());
    let mut client = handshake::Client::start(&mut up);
    let mut server = handshake::Server::default();
    let (mut taken_up, mut taken_down) = (0, 0);
    let (mut a, mut b) = (None, None);
    // The client proposes, the server offers, the client chooses.
    for _ in 0..4 {
        if b.is_none() {
            match server.advance(&up[taken_up..], &mut down) {
                Step::More(n) => taken_up += n,
                Step::Agreed(n, v) => {
                    taken_up += n;
                    b = Some(v);
                }
                Step::Refused => return Err(refused()),
            }
        }
        if a.is_none() {
            match client.advance(&down[taken_down..], &mut up) {
                Step::More(n) => taken_down += n,
                Step::Agreed(n, v) => {
                    taken_down += n;
                    a = Some(v);
                }
                Step::Refused => return Err(refused()),
            }
        }
        if let (Some(a), Some(b)) = (a, b) {
            if a != b || taken_up != up.len() || taken_down != down.len() {
                return Err(refused());
            }
            return Ok(((a.major, a.minor), up.len(), down.len()));
        }
    }
    Err(refused())
}
