//! The messages received and not yet answered, and what the two loops of a
//! connection tell each other.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, ReadBuf, ReadHalf};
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

/// The bytes that one read may take, and the most that are read ahead while
/// the queue has no room.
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
        /// The bytes did not fit the memory cap: the fields here are nulls.
        refused: Option<Error>,
        at: Instant,
    },
    /// The bytes that came could not become a message: the last thing
    /// received. What the client still sends is dropped.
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
    /// Those of `resets` that are not in the queue yet: they were seen in
    /// the bytes read ahead.
    ahead: u32,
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
            ahead: 0,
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
        if let Received::Message { bytes, refused, .. } = &r {
            s.bytes += bytes.len();
            // A refused message is cut to its tag, and is not a `RESET`.
            if s.authenticated && refused.is_none() && bytes[..] == RESET {
                if s.ahead > 0 {
                    s.ahead -= 1;
                } else {
                    s.resets += 1;
                }
            }
        }
        s.queue.push_back(r);
        s.changed = true;
    }

    /// Counts the `RESET`s of a client that is authenticated: `bytes`, which
    /// begin between two messages, are read ahead. Whether it did: they must
    /// be shown again to count for a client that authenticates later.
    fn see(&self, bytes: &[u8]) -> bool {
        let mut s = self.state();
        if !s.authenticated {
            return false;
        }
        let n = resets(bytes);
        if n > s.ahead {
            s.resets += n - s.ahead;
            s.ahead = n;
            s.changed = true;
        }
        true
    }

    /// Whether the client is authenticated, if the next message may be
    /// received now. With `alone`, the messages before it must be answered:
    /// they may change that.
    fn room(&self, alone: bool) -> Option<bool> {
        let s = self.state();
        let full = s.queue.len() >= MESSAGES || s.bytes >= BYTES;
        let waits = full || alone && (s.busy || !s.queue.is_empty());
        (!waits).then_some(s.authenticated)
    }
}

/// The message `RESET`.
const RESET: [u8; 2] = [0xB0, tag::RESET];

/// The reads after which the reader lets the others of its task run: well
/// below the 128 operations that tokio lets a task do at a time (tokio
/// 1.54.2 `src/task/coop/mod.rs` `Budget::initial`). Without it, a client that
/// sends without pause would leave nothing for the time limit and the answers.
const READS: u32 = 16;

/// The value null in PackStream.
const NULL: u8 = 0xC0;

/// The bytes received and not yet put into a message.
struct Input<'a, C> {
    from: &'a mut ReadHalf<C>,
    /// [`READ`] bytes, of which those from `at` to `end` wait.
    buffer: Vec<u8>,
    at: usize,
    end: usize,
    /// The bytes before this one were counted by [`Link::see`].
    seen: usize,
    /// The reads left before the next pause ([`READS`]).
    reads: u32,
}

impl<C: AsyncRead> Input<'_, C> {
    /// Waits for the turn of the next message ([`Link::room`]); `None` if the
    /// connection ends.
    ///
    /// It goes on reading meanwhile, as far as the buffer has room, so that
    /// the end of the connection, and a `RESET`, stop what runs also when the
    /// queue is full.
    async fn turn(&mut self, link: &Link, alone: bool) -> Option<bool> {
        poll_fn(|cx| {
            if let Some(authenticated) = link.room(alone) {
                return Poll::Ready(Some(authenticated));
            }
            loop {
                // The bytes that came with the messages before this one, too;
                // and only new ones, since each message may wait.
                if self.seen < self.end && link.see(&self.buffer[self.at..self.end]) {
                    self.seen = self.end;
                }
                if self.at > 0 {
                    self.buffer.copy_within(self.at..self.end, 0);
                    self.seen = self.seen.saturating_sub(self.at);
                    (self.at, self.end) = (0, self.end - self.at);
                }
                if self.end == READ {
                    return Poll::Pending;
                }
                if ready!(self.poll_more(cx)) == 0 {
                    return Poll::Ready(None);
                }
            }
        })
        .await
    }

    /// Reads the first bytes after those before, which are used up; false if
    /// the connection ends.
    async fn refill(&mut self) -> bool {
        (self.at, self.end, self.seen) = (0, 0, 0);
        poll_fn(|cx| self.poll_more(cx)).await > 0
    }

    /// Puts `e` in the queue, after which no message can be received, and
    /// drops what comes until the connection ends: that it does must still
    /// stop what runs.
    async fn give_up(mut self, link: &Link, e: Error) {
        link.put(Received::Broken(e));
        while self.refill().await {}
        link.lose();
    }

    /// Reads more bytes behind those that wait, and returns how many; 0 if
    /// the connection ends. The buffer has room.
    fn poll_more(&mut self, cx: &mut Context<'_>) -> Poll<usize> {
        if self.reads == 0 {
            self.reads = READS;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.reads -= 1;
        let mut free = ReadBuf::new(&mut self.buffer[self.end..]);
        let read = ready!(Pin::new(&mut *self.from).poll_read(cx, &mut free));
        let n = read.map_or(0, |()| free.filled().len());
        self.end += n;
        Poll::Ready(n)
    }
}

/// The `RESET`s in `bytes`, which begin between two messages.
fn resets(mut bytes: &[u8]) -> u32 {
    let mut chunks = Dechunker::new(READ);
    let mut n = 0;
    while let Ok((taken, true)) = chunks.advance(bytes) {
        n += u32::from(chunks.message() == RESET);
        bytes = &bytes[taken..];
    }
    n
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
    input: &mut ReadHalf<C>,
    left: &[u8],
) {
    let mut buffer = vec![0; READ];
    buffer[..left.len()].copy_from_slice(left);
    let mut input = Input {
        from: input,
        buffer,
        at: 0,
        end: left.len(),
        seen: 0,
        reads: READS,
    };
    let mut alone = true;
    let mut chunks = Dechunker::new(Limits::UNAUTHENTICATED.message);
    loop {
        let Some(authenticated) = input.turn(link, alone).await else {
            return link.lose();
        };
        alone = !authenticated;
        if authenticated {
            chunks.set_limit(Limits::AUTHENTICATED.message);
        } else {
            // It may have the buffer of a larger message, after a `LOGOFF`.
            chunks = Dechunker::new(Limits::UNAUTHENTICATED.message);
        }
        let mut charge: Option<Reservation> = None;
        loop {
            if input.at == input.end && !input.refill().await {
                return link.lose();
            }
            let new = &input.buffer[input.at..input.end];
            // What the message takes, and not what the client sent: empty
            // chunks take nothing. Before authentication the limit of a
            // message keeps it below `WHOLE`.
            let size = chunks.message().len() + new.len();
            if size > WHOLE {
                // Three times: the buffer doubles when it grows, and the
                // message is copied out of it.
                let want = 3 * size as u64;
                let have = charge.as_ref().map_or(0, Reservation::bytes);
                if want > have {
                    // A quarter more, so that few reservations are made.
                    match shared.reserve(want + want / 4 - have).await {
                        Ok(r) => match &mut charge {
                            Some(c) => c.absorb(r),
                            None => charge = Some(r),
                        },
                        Err(e) => {
                            // Its memory is not needed while the rest comes.
                            drop((chunks, charge));
                            return input.give_up(link, e).await;
                        }
                    }
                }
            }
            match chunks.advance(new) {
                Ok((taken, whole)) => {
                    input.at += taken;
                    if whole {
                        break;
                    }
                }
                Err(e) => {
                    drop((chunks, charge));
                    return input.give_up(link, e.into()).await;
                }
            }
        }
        let mut bytes = chunks.message().to_vec();
        chunks.release();
        let mut refused = None;
        if let Some(c) = &mut charge {
            c.shrink(c.bytes().saturating_sub(bytes.len() as u64));
        } else if !alone && bytes.len() > FREE {
            match shared.reserve(bytes.len() as u64).await {
                Ok(r) => charge = Some(r),
                Err(e) => {
                    // The worker needs the tag and the number of fields.
                    let fields = usize::from(bytes[0] & 0x0F);
                    bytes.truncate(2);
                    bytes.resize(2 + fields, NULL);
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
