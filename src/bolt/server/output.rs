//! The answers on their way to the client.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt, WriteHalf};
use tokio::time::{Instant, Sleep, sleep_until};

use super::{INLINE, Shared};
use crate::api::Session;
use crate::bolt::framing::{self, MAX_CHUNK};
use crate::bolt::server::link::Link;
use crate::storage::memory::Reservation;
use crate::sync::Arc;

/// The most bytes that wait to be sent, but for one chunk: Neo4j's high
/// mark of its outbound buffer
/// (`server.bolt.connection_outbound_buffer_throttle_high_watermark`,
/// `BoltConnectorInternalSettings.java` @ `60ecacb`). At that mark the
/// answers wait until at most [`LOW`] bytes are left.
const HIGH: usize = 512 << 10;
const LOW: usize = 128 << 10;

/// The most bytes that `Output::buffer` holds above [`INLINE`]: those that
/// wait, those sent and not yet dropped, and the message or chunk that is
/// added before the next wait, with its lengths. Its capacity is this too,
/// so what is reserved is what it takes.
const ROOM: usize = HIGH + LOW + INLINE + 16;

/// The least time between two empty chunks.
const LEAST: Duration = Duration::from_millis(1);

/// `limit` after `at`; 30 years at most, which is never.
pub(super) fn after(at: Instant, limit: Duration) -> Instant {
    at + limit.min(Duration::from_secs(30 * 365 * 86_400))
}

/// The connection ends: it is lost, or the last answer was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ended;

/// The writing half of a connection.
pub(super) struct Output<C> {
    to: WriteHalf<C>,
    shared: Arc<Shared>,
    buffer: Vec<u8>,
    /// The bytes of `buffer` sent.
    sent: usize,
    flushed: bool,
    /// When bytes were last sent, or began to wait.
    last: Instant,
    timer: Pin<Box<Sleep>>,
    /// [`ROOM`] bytes of the memory cap, while `buffer` may have more than
    /// [`INLINE`].
    charge: Option<Reservation>,
}

impl<C: AsyncWrite> Output<C> {
    pub(super) fn new(to: WriteHalf<C>, shared: Arc<Shared>) -> Output<C> {
        let now = Instant::now();
        Output {
            to,
            shared,
            buffer: Vec::new(),
            sent: 0,
            flushed: true,
            last: now,
            timer: Box::pin(sleep_until(now)),
            charge: None,
        }
    }

    /// Where bytes to send are appended, before a [`Output::drain`].
    pub(super) fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.buffer
    }

    fn waiting(&self) -> usize {
        self.buffer.len() - self.sent
    }

    /// Sends what the connection takes. `Ready` when nothing waits.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.waiting() > 0 {
            let to = Pin::new(&mut self.to);
            let n = ready!(to.poll_write(cx, &self.buffer[self.sent..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.sent += n;
            self.last = Instant::now();
            self.flushed = false;
            if self.sent >= LOW {
                self.buffer.drain(..self.sent);
                self.sent = 0;
            }
        }
        self.buffer.clear();
        self.sent = 0;
        if self.buffer.capacity() > INLINE {
            self.buffer = Vec::new();
            self.charge = None;
        }
        if !self.flushed {
            ready!(Pin::new(&mut self.to).poll_flush(cx))?;
            self.flushed = true;
        }
        Poll::Ready(Ok(()))
    }

    /// Whether `limit` after the last byte sent has passed; else the task is
    /// woken then.
    fn poll_since(&mut self, limit: Duration, cx: &mut Context<'_>) -> bool {
        let at = after(self.last, limit);
        if self.timer.deadline() != at {
            self.timer.as_mut().reset(at);
        }
        self.timer.as_mut().poll(cx).is_ready()
    }

    /// The time without a byte sent counts from now.
    pub(super) fn begin(&mut self) {
        self.last = Instant::now();
    }

    /// Waits until at most `most` bytes wait to be sent.
    ///
    /// # Errors
    ///
    /// [`Ended`] if the connection is lost, or takes nothing for the time
    /// that the settings give.
    pub(super) async fn drain(&mut self, most: usize) -> Result<(), Ended> {
        self.begin();
        let limit = self.shared.settings.write;
        poll_fn(|cx| match self.poll_send(cx) {
            Poll::Ready(r) => Poll::Ready(r.map_err(|_| Ended)),
            Poll::Pending if self.waiting() > 0 && self.waiting() <= most => Poll::Ready(Ok(())),
            Poll::Pending if self.poll_since(limit, cx) => {
                tracing::info!(target: "lpg::bolt", "a client takes no answer");
                Poll::Ready(Err(Ended))
            }
            Poll::Pending => Poll::Pending,
        })
        .await
    }

    /// Sends what waits and ends the connection.
    pub(super) async fn close(&mut self) {
        if self.drain(0).await.is_ok() {
            let limit = self.shared.settings.write;
            let _ = tokio::time::timeout(limit, self.to.shutdown()).await;
        }
    }
}

/// The output, with what makes a wait end early.
pub(super) struct Io<'a, C> {
    pub(super) link: &'a Link,
    pub(super) out: Output<C>,
}

impl<C: AsyncWrite> Io<'_, C> {
    /// [`Output::drain`], which also ends when the connection is lost.
    pub(super) async fn drain(&mut self, most: usize) -> Result<(), Ended> {
        let link = self.link;
        let mut drained = pin!(self.out.drain(most));
        poll_fn(|cx| {
            if link.lost() {
                return Poll::Ready(Err(Ended));
            }
            let done = std::task::ready!(drained.as_mut().poll(cx));
            if done.is_err() {
                link.lose();
            }
            Poll::Ready(done)
        })
        .await
    }

    /// Queues `message`, and waits while too much waits to be sent.
    ///
    /// # Errors
    ///
    /// As [`Output::drain`].
    pub(super) async fn send(&mut self, message: &[u8]) -> Result<(), Ended> {
        if message.len() <= INLINE {
            framing::frame(message, &mut self.out.buffer);
            return self.keep_room().await;
        }
        for chunk in message.chunks(MAX_CHUNK) {
            let n = chunk.len() as u16;
            self.out.buffer.extend_from_slice(&n.to_be_bytes());
            self.out.buffer.extend_from_slice(chunk);
            self.keep_room().await?;
        }
        framing::no_op(&mut self.out.buffer);
        Ok(())
    }

    async fn keep_room(&mut self) -> Result<(), Ended> {
        let out = &mut self.out;
        if out.waiting() <= INLINE {
            return Ok(());
        }
        if out.charge.is_none() {
            out.charge = out.shared.try_reserve(ROOM as u64);
            if out.charge.is_some() {
                let more = ROOM.saturating_sub(out.buffer.len());
                out.buffer.reserve_exact(more);
            }
        }
        if out.charge.is_none() {
            // No memory to let answers wait: they do not.
            return self.drain(0).await;
        }
        debug_assert!(out.buffer.capacity() <= ROOM, "more than is reserved");
        if out.waiting() > HIGH {
            return self.drain(LOW).await;
        }
        Ok(())
    }

    /// Awaits `work`, which a request of `session` does, while the answers
    /// before it are sent. When the client sends `RESET` or leaves, the
    /// request is cancelled, and its outcome is awaited.
    ///
    /// The check comes after `work` was polled: a request that had not begun
    /// when the `RESET` came has then begun, so none escapes.
    pub(super) async fn wait<T>(&mut self, session: &Session, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        let mut stopped = false;
        poll_fn(|cx| {
            if let Poll::Ready(r) = work.as_mut().poll(cx) {
                return Poll::Ready(r);
            }
            self.idle(cx);
            if !stopped && self.link.stops() {
                stopped = session.cancel();
            }
            Poll::Pending
        })
        .await
    }

    /// Awaits `work`, which nothing may cut short, such as a roll-back,
    /// while the answers before it are sent and the client is kept waiting.
    pub(super) async fn finish<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        poll_fn(|cx| {
            let done = work.as_mut().poll(cx);
            if done.is_pending() {
                self.idle(cx);
            }
            done
        })
        .await
    }

    /// Awaits `work` of the application; `None` when the client sends
    /// `RESET` or leaves, and `work` is dropped.
    pub(super) async fn ask<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = pin!(work);
        poll_fn(|cx| {
            if let Poll::Ready(r) = work.as_mut().poll(cx) {
                return Poll::Ready(Some(r));
            }
            self.idle(cx);
            if self.link.stops() {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await
    }

    /// Sends what waits, and an empty chunk when nothing was sent for long.
    /// Only between two messages: a message is queued whole.
    fn idle(&mut self, cx: &mut Context<'_>) {
        let every = self.out.shared.settings.keep_alive;
        loop {
            match self.out.poll_send(cx) {
                Poll::Ready(Err(_)) => return self.link.lose(),
                Poll::Ready(Ok(())) => {}
                Poll::Pending => return,
            }
            let Some(every) = every else {
                return;
            };
            if !self.out.poll_since(every.max(LEAST), cx) {
                return;
            }
            framing::no_op(&mut self.out.buffer);
        }
    }
}
