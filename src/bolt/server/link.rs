//! The messages received and not yet answered, and what the two loops of a
//! connection tell each other.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;

use tokio::io::{AsyncRead, AsyncReadExt, ReadHalf};
use tokio::time::Instant;

use super::Shared;
use crate::bolt::framing::Dechunker;
use crate::bolt::packstream::Limits;
use crate::bolt::tag;
use crate::error::Error;
use crate::obs::names::bolt as names;
use crate::storage::memory::Reservation;

/// The most messages that wait: Neo4j's
/// `server.bolt.connection_inbound_queue` high mark
/// (`BoltConnectorInternalSettings.java` @ `60ecacb`).
const MESSAGES: usize = 300;

/// No message is received while the ones that wait have this many bytes.
const BYTES: usize = 1 << 20;

/// The bytes that one read may take.
const READ: usize = 8 << 10;

/// A message of at most this many bytes is charged once it is whole, and a
/// larger one while its bytes arrive.
const WHOLE: usize = 64 << 10;

/// The messages without a value, such as `RESET`, which must always be
/// answered, are not charged.
const FREE: usize = 16;

/// What waits for the worker.
pub(super) enum Received {
    Message {
        bytes: Vec<u8>,
        /// What the bytes are charged to, but for a few of them.
        charge: Option<Reservation>,
        /// The bytes did not fit the memory cap: only the first two are here.
        refused: Option<Error>,
        at: Instant,
    },
    /// The bytes that came could not become a message: the last thing
    /// received.
    Broken(Error),
}

struct State {
    queue: VecDeque<Received>,
    /// The bytes of the messages in `queue`.
    bytes: usize,
    /// The worker is at work on a message.
    busy: bool,
    /// The `RESET`s received and not yet answered.
    resets: u32,
    /// The client is authenticated.
    authenticated: bool,
    /// When the client must be authenticated.
    deadline: Instant,
    /// The connection is lost.
    gone: bool,
    /// Something changed that a loop may wait for.
    changed: bool,
}

/// What the loops of a connection share. A loop that waits returns
/// `Pending` without a waker: the task that polls both of them polls them
/// again while [`Link::changed`] says so. The mutex is never contended; it
/// makes the future of the connection `Send`.
pub(super) struct Link(Mutex<State>);

impl Link {
    pub(super) fn new(deadline: Instant) -> Link {
        Link(Mutex::new(State {
            queue: VecDeque::new(),
            bytes: 0,
            busy: false,
            resets: 0,
            authenticated: false,
            deadline,
            gone: false,
            changed: false,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether something changed since the last call.
    pub(super) fn changed(&self) -> bool {
        std::mem::take(&mut self.state().changed)
    }

    /// When the client must be authenticated, unless it is.
    pub(super) fn deadline(&self) -> Option<Instant> {
        let s = self.state();
        (!s.authenticated).then_some(s.deadline)
    }

    /// The client is authenticated, or, by `LOGOFF`, has until `deadline`.
    pub(super) fn authenticated(&self, deadline: Option<Instant>) {
        let mut s = self.state();
        s.authenticated = deadline.is_none();
        s.deadline = deadline.unwrap_or(s.deadline);
        s.changed = true;
    }

    /// The connection is lost.
    pub(super) fn lose(&self) {
        let mut s = self.state();
        s.gone = true;
        s.changed = true;
    }

    pub(super) fn lost(&self) -> bool {
        self.state().gone
    }

    /// Whether what runs must stop: a `RESET` came, or the connection is
    /// lost.
    pub(super) fn stops(&self) -> bool {
        let s = self.state();
        s.gone || s.resets > 0
    }

    /// Whether a `RESET` waits.
    pub(super) fn resetting(&self) -> bool {
        self.state().resets > 0
    }

    /// Counts a `RESET` as answered; whether it was the last one.
    pub(super) fn reset(&self) -> bool {
        let mut s = self.state();
        s.resets = s.resets.saturating_sub(1);
        s.resets == 0
    }

    /// The next message, if one waits.
    pub(super) fn take(&self) -> Option<Received> {
        let mut s = self.state();
        let next = s.queue.pop_front()?;
        if let Received::Message { bytes, .. } = &next {
            s.bytes -= bytes.len();
        }
        s.busy = true;
        s.changed = true;
        Some(next)
    }

    /// The message taken last is answered.
    pub(super) fn done(&self) {
        let mut s = self.state();
        s.busy = false;
        s.changed = true;
    }

    /// Whether a message waits, or none will come.
    pub(super) fn ready(&self) -> bool {
        let s = self.state();
        s.gone || !s.queue.is_empty()
    }

    fn put(&self, r: Received) {
        let mut s = self.state();
        if let Received::Message { bytes, .. } = &r {
            s.bytes += bytes.len();
            if s.authenticated && bytes[..] == [0xB0, tag::RESET] {
                s.resets += 1;
            }
        }
        s.queue.push_back(r);
        s.changed = true;
    }

    /// Waits until the next message may be received, and returns whether
    /// the client is authenticated. With `alone`, the messages before it
    /// must be answered: they may change that.
    async fn room(&self, alone: bool) -> bool {
        poll_fn(|_| {
            let s = self.state();
            let full = s.queue.len() >= MESSAGES || s.bytes >= BYTES;
            if full || alone && (s.busy || !s.queue.is_empty()) {
                Poll::Pending
            } else {
                Poll::Ready(s.authenticated)
            }
        })
        .await
    }
}

/// Puts the messages of `input` in the queue of `link`, until the
/// connection ends or breaks a limit. `left` was received before.
///
/// Before the client is authenticated, and after a `LOGOFF`, a message is
/// read only once the one before it was answered. The limits of the bytes
/// that follow then never depend on how fast it is answered, and nothing is
/// queued for a client that is not known.
pub(super) async fn receive<C: AsyncRead>(
    shared: &Shared,
    link: &Link,
    mut input: ReadHalf<C>,
    left: &[u8],
) {
    let mut buffer = vec![0; READ];
    buffer[..left.len()].copy_from_slice(left);
    let (mut at, mut end) = (0, left.len());
    let mut alone = true;
    loop {
        let limits = if link.room(alone).await {
            alone = false;
            Limits::AUTHENTICATED
        } else {
            alone = true;
            Limits::UNAUTHENTICATED
        };
        // A new one for each large message gives its buffer back.
        let mut chunks = Dechunker::new(limits.message);
        let mut size = 0;
        let mut charge: Option<Reservation> = None;
        loop {
            if at == end {
                match input.read(&mut buffer).await {
                    Ok(n) if n > 0 => (at, end) = (0, n),
                    _ => return link.lose(),
                }
            }
            size += end - at;
            if size > WHOLE {
                // Three times: the buffer doubles when it grows, and the
                // message is copied out of it.
                let want = 3 * size as u64;
                let have = charge.as_ref().map_or(0, Reservation::bytes);
                if want > have {
                    // As much again, so that few reservations are made.
                    match shared.reserve(want.max(2 * have) - have).await {
                        Ok(r) => match &mut charge {
                            Some(c) => c.absorb(r),
                            None => charge = Some(r),
                        },
                        Err(e) => return link.put(Received::Broken(e)),
                    }
                }
            }
            match chunks.advance(&buffer[at..end]) {
                Ok((taken, whole)) => {
                    at += taken;
                    if whole {
                        break;
                    }
                }
                Err(e) => return link.put(Received::Broken(e.into())),
            }
        }
        let mut bytes = chunks.message().to_vec();
        drop(chunks);
        let mut refused = None;
        if let Some(c) = &mut charge {
            c.shrink(c.bytes().saturating_sub(bytes.len() as u64));
        } else if !alone && bytes.len() > FREE {
            match shared.reserve(bytes.len() as u64).await {
                Ok(r) => charge = Some(r),
                Err(e) => {
                    bytes.truncate(2);
                    refused = Some(e);
                }
            }
        }
        alone |= bytes.get(1) == Some(&tag::LOGOFF);
        shared.count(names::MESSAGES_RECEIVED, 1);
        let received = Instant::now();
        link.put(Received::Message {
            bytes,
            charge,
            refused,
            at: received,
        });
    }
}
