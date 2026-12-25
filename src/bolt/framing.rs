//! Messages as chunks (TS-22): each chunk is a length of two bytes, big
//! endian, and that many bytes; an empty chunk ends the message. An empty
//! chunk before a message is a no-op, which keeps a connection alive.
//! (<https://neo4j.com/docs/bolt/current/bolt/message/>, "Chunking", read
//! 2026-12-24.)

use std::fmt;

use super::WireError;

/// The most bytes of one chunk.
pub(crate) const MAX_CHUNK: usize = 0xFFFF;

/// A message buffer keeps at most this capacity between messages, so that
/// one large message does not hold its memory while a connection is idle.
const KEPT: usize = MAX_CHUNK;

/// Appends `message` to `out` as chunks, with the empty chunk that ends
/// it. An empty message would be a no-op, so there is none.
pub(crate) fn frame(message: &[u8], out: &mut Vec<u8>) {
    debug_assert!(!message.is_empty(), "a message is a structure");
    for chunk in message.chunks(MAX_CHUNK) {
        out.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
        out.extend_from_slice(chunk);
    }
    no_op(out);
}

/// Appends an empty chunk: the end of a message, or a no-op between two.
pub(crate) fn no_op(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0, 0]);
}

/// Where a [`Dechunker`] is in its input.
#[derive(Debug, Clone, Copy)]
enum At {
    /// Before a chunk.
    Head,
    /// After the first byte of a length.
    HalfHead(u8),
    /// This many bytes, at least one, before the end of a chunk.
    Chunk(usize),
    /// After the end of a message.
    End,
    /// After a message over the limit: the position of the next message is
    /// not known any more.
    Failed,
}

/// Puts messages together from chunks, which may arrive in any pieces.
pub(crate) struct Dechunker {
    message: Vec<u8>,
    at: At,
    limit: usize,
}

/// The state without the bytes, which may be credentials.
impl fmt::Debug for Dechunker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dechunker")
            .field("message", &format_args!("{} bytes", self.message.len()))
            .field("at", &self.at)
            .field("limit", &self.limit)
            .finish()
    }
}

impl Dechunker {
    /// A dechunker that refuses a message of more than `limit` bytes.
    pub(crate) fn new(limit: usize) -> Dechunker {
        Dechunker {
            message: Vec::new(),
            at: At::Head,
            limit,
        }
    }

    /// Sets the limit of the messages from now on, after authentication.
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
    }

    /// Takes bytes from the start of `input`, up to the end of a message.
    /// Returns how many it took, and whether [`Dechunker::message`] is now
    /// a whole message; without one it took all of them. The next call
    /// starts the next message.
    ///
    /// Memory grows only with the bytes received, never with an announced
    /// length.
    ///
    /// # Errors
    ///
    /// [`WireError::Limit`] as soon as the length of a chunk takes the
    /// message past the limit, and on every later call.
    pub(crate) fn advance(&mut self, input: &[u8]) -> Result<(usize, bool), WireError> {
        const TOO_LARGE: WireError = WireError::Limit("the message");
        self.release();
        let mut rest = input;
        loop {
            match self.at {
                At::Head => {
                    let Some((&b, r)) = rest.split_first() else {
                        break;
                    };
                    (self.at, rest) = (At::HalfHead(b), r);
                }
                At::HalfHead(high) => {
                    let Some((&low, r)) = rest.split_first() else {
                        break;
                    };
                    rest = r;
                    let n = usize::from(u16::from_be_bytes([high, low]));
                    if n > 0 {
                        if n > self.limit.saturating_sub(self.message.len()) {
                            self.at = At::Failed;
                            self.message = Vec::new();
                            return Err(TOO_LARGE);
                        }
                        self.at = At::Chunk(n);
                    } else if self.message.is_empty() {
                        self.at = At::Head;
                    } else {
                        self.at = At::End;
                        return Ok((input.len() - rest.len(), true));
                    }
                }
                At::Chunk(left) => {
                    if rest.is_empty() {
                        break;
                    }
                    let (now, r) = rest.split_at(left.min(rest.len()));
                    self.message.extend_from_slice(now);
                    rest = r;
                    self.at = match left - now.len() {
                        0 => At::Head,
                        left => At::Chunk(left),
                    };
                }
                At::End => unreachable!("left at the start of the call"),
                At::Failed => return Err(TOO_LARGE),
            }
        }
        Ok((input.len(), false))
    }

    /// Frees the message that [`Dechunker::advance`] completed, but for a
    /// small buffer. The endpoint calls it once the message is decoded, so
    /// that a large one is not held while its statement runs or the
    /// connection is idle. It does nothing inside a message.
    pub(crate) fn release(&mut self) {
        if matches!(self.at, At::End) {
            self.message.clear();
            self.message.shrink_to(KEPT);
            self.at = At::Head;
        }
    }

    /// The message that [`Dechunker::advance`] completed, empty after
    /// [`Dechunker::release`].
    pub(crate) fn message(&self) -> &[u8] {
        &self.message
    }
}
