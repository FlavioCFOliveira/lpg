//! One connection and what is open on it.
//!
//! The states and the order of the messages are those of the official
//! drivers: neo4j-go-driver @ `3e4c961` `neo4j/internal/bolt/bolt5.go`
//! (`run`, `discardStream`, `TxCommit`, `ForceReset`) and
//! neo4j-python-driver @ `00b0ec4` `src/neo4j/_async/work/` (`result.py`,
//! `transaction.py`, `session.py`), both Apache-2.0; no code is copied.
//!
//! A [`Link`] is owned by the future of the call that uses it and given back
//! when the call ends in step with the server. So a future that is dropped
//! half-way drops the connection too, and no later call can read an answer
//! that was meant for another one.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::message::{self, Fields, LARGE, Reply};
use super::{ClientError, Failure};
use crate::bolt::framing::{self, Dechunker};
use crate::bolt::handshake::{self, MAGIC, Step};
use crate::bolt::packstream::{Limits, Reader};
use crate::bolt::value::Data;
use crate::bolt::{Version, WireError, tag};
use crate::sync::Arc;
use crate::types::Value;

/// The bytes read at once.
const INPUT: usize = 16 << 10;
/// The most bytes of the server's part of the handshake: the marker, 256
/// ranges, and two numbers of ten bytes.
const HANDSHAKE: usize = 4 + 10 + 256 * 4 + 10;
/// The most capacity of the output that is kept when it is sent.
const KEPT: usize = 64 << 10;

/// The limits until the server accepted the credentials. The causes and the
/// diagnostic record of a `FAILURE` nest more than the four levels that a
/// server accepts from a client.
const BEFORE: Limits = Limits {
    depth: 16,
    ..Limits::UNAUTHENTICATED
};

/// What is left of an open result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Batch {
    /// The answer to a `PULL` or a `DISCARD` is not read to its end.
    Coming,
    /// The server waits for the next `PULL` or `DISCARD`.
    More,
}

/// What came next of a result.
#[derive(Debug)]
pub(super) enum Event {
    /// A record, still in its bytes: [`Link::values`] reads it.
    Record,
    /// The end of a batch, with more to pull.
    Batch,
    /// The end of the result.
    End(Fields),
}

pub(super) struct Link<C> {
    io: C,
    version: Version,
    limits: Limits,
    /// Bytes received; those of `from..to` are not taken yet.
    input: Box<[u8]>,
    from: usize,
    to: usize,
    dechunker: Dechunker,
    /// Bytes to send; those before `sent` are sent.
    out: Vec<u8>,
    sent: usize,
    flushed: bool,
    /// Requests whose last answer is not read.
    unanswered: usize,
    /// An explicit transaction is open.
    pub(super) tx: bool,
    /// A result is open.
    stream: Option<Batch>,
    /// The last bookmark received and not taken by the client.
    pub(super) bookmark: Option<Arc<str>>,
    /// The connection cannot be used any more.
    pub(super) broken: bool,
}

/// Frees a message that was decoded, so that a large one is not held.
fn release(d: &mut Dechunker) {
    // `Dechunker::release` once the fixes of the wire layer are merged (rmp
    // #511, finding F3); until then the next message frees this one.
    let _ = d;
}

impl<C: AsyncRead + AsyncWrite + Unpin> Link<C> {
    /// The handshake. With `only`, no other version is proposed.
    pub(super) async fn open(
        io: C,
        minimum: (u8, u8),
        only: Option<Version>,
    ) -> Result<Link<C>, ClientError> {
        let mut link = Link {
            io,
            version: Version::new(0, 0),
            limits: BEFORE,
            input: vec![0; INPUT].into(),
            from: 0,
            to: 0,
            dechunker: Dechunker::new(BEFORE.message),
            out: Vec::new(),
            sent: 0,
            flushed: true,
            unanswered: 0,
            tx: false,
            stream: None,
            bookmark: None,
            broken: false,
        };
        let mut client = if let Some(v) = only {
            link.out.extend(MAGIC);
            link.out.extend([0, 0, v.minor, v.major]);
            link.out.extend([0; 12]);
            handshake::Client
        } else {
            handshake::Client::start(&mut link.out)
        };
        loop {
            // The choice from a manifest is appended to `out`, all of which
            // was sent when an answer to it came.
            match client.advance(&link.input[link.from..link.to], &mut link.out) {
                Step::Agreed(n, v) if only.is_none_or(|o| o == v) => {
                    if (v.major, v.minor) < minimum {
                        return Err(ClientError::Version(Some((v.major, v.minor))));
                    }
                    link.from += n;
                    link.version = v;
                    return Ok(link);
                }
                Step::More(n) if link.to - link.from < HANDSHAKE => {
                    link.from += n;
                    link.fill(HANDSHAKE).await?;
                }
                _ => {
                    // The answer that no version suits, if there is one.
                    // The outcome is the same if it cannot be sent.
                    let _ = link.flush().await;
                    return Err(ClientError::Version(None));
                }
            }
        }
    }

    pub(super) fn version(&self) -> Version {
        self.version
    }

    fn poll_out(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.sent < self.out.len() {
            match ready!(Pin::new(&mut self.io).poll_write(cx, &self.out[self.sent..]))? {
                0 => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                n => self.sent += n,
            }
            self.flushed = false;
        }
        if self.sent > 0 {
            self.out.clear();
            self.out.shrink_to(KEPT);
            self.sent = 0;
        }
        if !self.flushed {
            ready!(Pin::new(&mut self.io).poll_flush(cx))?;
            self.flushed = true;
        }
        Poll::Ready(Ok(()))
    }

    /// Sends what is to be sent.
    pub(super) async fn flush(&mut self) -> io::Result<()> {
        std::future::poll_fn(|cx| self.poll_out(cx)).await
    }

    /// Reads at least a byte into `input[..end]`, and sends meanwhile what is
    /// to be sent: neither side then waits for the other to read first.
    async fn fill(&mut self, end: usize) -> Result<(), ClientError> {
        if self.from == self.to {
            (self.from, self.to) = (0, 0);
        }
        debug_assert!(self.to < end, "there is room");
        let read = std::future::poll_fn(|cx| {
            if let Poll::Ready(Err(e)) = self.poll_out(cx) {
                return Poll::Ready(Err(e));
            }
            let mut buf = ReadBuf::new(&mut self.input[self.to..end]);
            ready!(Pin::new(&mut self.io).poll_read(cx, &mut buf))?;
            Poll::Ready(Ok(buf.filled().len()))
        })
        .await;
        let error = match read {
            Ok(0) => io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the server closed the connection",
            ),
            Ok(n) => {
                self.to += n;
                return Ok(());
            }
            Err(e) => e,
        };
        self.broken = true;
        Err(ClientError::Io(error))
    }

    /// The error of an answer that cannot be accepted.
    fn refuse(&mut self, e: WireError) -> ClientError {
        self.broken = true;
        ClientError::Protocol(e.into())
    }

    fn unexpected(&mut self) -> ClientError {
        self.refuse(WireError::Malformed(
            "an answer that the request cannot have",
        ))
    }

    /// Queues a request; the next read sends it.
    pub(super) fn ask(&mut self, message: &[u8]) {
        framing::frame(message, &mut self.out);
        self.unanswered += 1;
    }

    /// Reads the message received with `f`, a large one on the worker pool.
    async fn decode<T: Send + 'static>(
        &mut self,
        f: fn(Reader<'_>) -> Result<T, WireError>,
    ) -> Result<T, WireError> {
        let (version, limits) = (self.version, self.limits);
        let bytes = self.dechunker.message();
        if bytes.len() < LARGE {
            let read = f(Reader::new(bytes, version, limits));
            release(&mut self.dechunker);
            return read;
        }
        let mut whole = std::mem::replace(&mut self.dechunker, Dechunker::new(0));
        let read;
        (self.dechunker, read) = message::offload(move || {
            let read = f(Reader::new(whole.message(), version, limits));
            release(&mut whole);
            (whole, read)
        })
        .await;
        read
    }

    /// The next answer. That of a record leaves its bytes to
    /// [`Link::values`].
    async fn reply(&mut self) -> Result<Reply, ClientError> {
        debug_assert!(self.unanswered > 0, "nothing was asked");
        loop {
            // A call without input only frees the last message.
            let input = &self.input[self.from..self.to];
            match self.dechunker.advance(input) {
                Ok((n, whole)) => {
                    self.from += n;
                    if whole {
                        break;
                    }
                }
                Err(e) => return Err(self.refuse(e)),
            }
            self.fill(INPUT).await?;
        }
        let bytes = self.dechunker.message();
        let read = if message::is_record(bytes) {
            message::reply(Reader::new(bytes, self.version, self.limits))
        } else {
            self.unanswered -= 1;
            self.decode(message::reply).await
        };
        read.map_err(|e| self.refuse(e))
    }

    /// The values of the record that was just received.
    ///
    /// # Errors
    ///
    /// [`ClientError::Value`] when lpg cannot hold one: the connection is
    /// in step all the same, since the record was received whole.
    pub(super) async fn values(&mut self, columns: usize) -> Result<Vec<Data>, ClientError> {
        match self.decode(message::values).await {
            Ok(all) if all.len() == columns => Ok(all),
            Ok(_) => Err(self.refuse(WireError::Malformed(
                "a record with another number of values than fields",
            ))),
            Err(e @ WireError::Range(_)) => Err(ClientError::Value(e.into())),
            Err(e) => Err(self.refuse(e)),
        }
    }

    /// The answer to a request that has one.
    async fn success(&mut self) -> Result<Fields, ClientError> {
        match self.reply().await? {
            Reply::Success(fields) => Ok(fields),
            Reply::Failure(f) => Err(self.failed(f).await),
            Reply::Record | Reply::Ignored => Err(self.unexpected()),
        }
    }

    /// Recovers from `f`: the server refuses everything but `RESET` now, and
    /// may hold the locks of the transaction until then.
    async fn failed(&mut self, f: Box<Failure>) -> ClientError {
        // If this fails, the connection is broken, and `f` is still what the
        // caller must see.
        let _ = self.reset().await;
        ClientError::Server(f)
    }

    /// The answers to `HELLO` and `LOGON`, `n` requests together. After a
    /// failure the server closes the connection, and so does the client.
    ///
    /// Returns the fields of the first.
    pub(super) async fn accepted(&mut self, n: usize) -> Result<Fields, ClientError> {
        let mut first = None;
        for _ in 0..n {
            match self.reply().await? {
                Reply::Success(fields) => _ = first.get_or_insert(fields),
                Reply::Failure(f) => return Err(ClientError::Server(f)),
                Reply::Record | Reply::Ignored => return Err(self.unexpected()),
            }
        }
        self.limits = Limits::AUTHENTICATED;
        self.dechunker.set_limit(self.limits.message);
        Ok(first.unwrap_or_default())
    }

    /// `RUN` and the first `PULL`. Returns the names of the columns.
    pub(super) async fn run(
        &mut self,
        run: &[u8],
        fetch: i64,
    ) -> Result<Arc<[Arc<str>]>, ClientError> {
        self.ask(run);
        self.ask(&message::fetch(tag::PULL, fetch));
        let fields = self.success().await?;
        self.stream = Some(Batch::Coming);
        message::columns(&fields).map_err(|e| self.refuse(e))
    }

    /// What comes next of the open result.
    async fn event(&mut self) -> Result<Event, ClientError> {
        match self.reply().await? {
            Reply::Record => Ok(Event::Record),
            Reply::Success(fields) => {
                if let Some(Value::Bool(true)) = message::get(&fields, "has_more") {
                    self.stream = Some(Batch::More);
                    return Ok(Event::Batch);
                }
                self.stream = None;
                self.keep_bookmark(&fields);
                Ok(Event::End(fields))
            }
            Reply::Failure(f) => Err(self.failed(f).await),
            Reply::Ignored => Err(self.unexpected()),
        }
    }

    /// The next record of the open result, or its end; asks for the next
    /// `fetch` records when a batch ends.
    pub(super) async fn next(&mut self, fetch: i64) -> Result<Event, ClientError> {
        self.advance(tag::PULL, fetch).await
    }

    async fn advance(&mut self, tag: u8, n: i64) -> Result<Event, ClientError> {
        loop {
            match self.stream {
                None => return Err(ClientError::Ended),
                Some(Batch::Coming) => {}
                Some(Batch::More) => {
                    self.ask(&message::fetch(tag, n));
                    self.stream = Some(Batch::Coming);
                }
            }
            match self.event().await? {
                Event::Batch => {}
                e => return Ok(e),
            }
        }
    }

    /// Ends the open result, if there is one, without its other records: a
    /// statement outside a transaction commits. Returns what the server
    /// said at the end.
    pub(super) async fn finish(&mut self) -> Result<Option<Fields>, ClientError> {
        while self.stream.is_some() {
            if let Event::End(fields) = self.advance(tag::DISCARD, -1).await? {
                return Ok(Some(fields));
            }
        }
        Ok(None)
    }

    /// Ends what an earlier call left open: a transaction that was dropped
    /// is rolled back, and a result that was dropped is finished.
    pub(super) async fn settle(&mut self) -> Result<(), ClientError> {
        if self.tx {
            self.rollback().await
        } else {
            self.finish().await.map(drop)
        }
    }

    pub(super) async fn begin(&mut self, begin: &[u8]) -> Result<(), ClientError> {
        self.ask(begin);
        self.success().await?;
        self.tx = true;
        Ok(())
    }

    /// Commits. The open result is finished first: Neo4j 2026.09.0 answers
    /// `COMMIT` with success and stores nothing when a statement that writes
    /// and returns rows had no `PULL` answered (rmp #514).
    pub(super) async fn commit(&mut self) -> Result<Option<Arc<str>>, ClientError> {
        self.finish().await?;
        self.ask(&message::bare(tag::COMMIT));
        let fields = self.success().await.map_err(|e| match e {
            ClientError::Server(_) => e,
            lost => ClientError::CommitUnknown(Box::new(lost)),
        })?;
        self.tx = false;
        self.keep_bookmark(&fields);
        Ok(message::get_text(&fields, "bookmark"))
    }

    pub(super) async fn rollback(&mut self) -> Result<(), ClientError> {
        if self.stream.is_some() {
            // It would have to be read to its end before `ROLLBACK`.
            return self.reset().await;
        }
        self.ask(&message::bare(tag::ROLLBACK));
        self.success().await?;
        self.tx = false;
        Ok(())
    }

    /// Stops the running statement, ends the transaction without a commit
    /// and recovers from a failure.
    pub(super) async fn reset(&mut self) -> Result<(), ClientError> {
        self.tx = false;
        self.stream = None;
        self.ask(&message::bare(tag::RESET));
        // `RESET` overtakes the requests before it, whose answers are what
        // they had already given, IGNORED or a failure.
        while self.unanswered > 1 {
            self.reply().await?;
        }
        match self.reply().await? {
            Reply::Success(_) => Ok(()),
            Reply::Failure(f) => {
                self.broken = true;
                Err(ClientError::Server(f))
            }
            Reply::Record | Reply::Ignored => Err(self.unexpected()),
        }
    }

    /// `GOODBYE`, and the end of the output.
    pub(super) async fn goodbye(&mut self) -> io::Result<()> {
        self.ask(&message::bare(tag::GOODBYE));
        self.flush().await?;
        std::future::poll_fn(|cx| Pin::new(&mut self.io).poll_shutdown(cx)).await
    }

    fn keep_bookmark(&mut self, fields: &Fields) {
        if let Some(b) = message::get_text(fields, "bookmark") {
            self.bookmark = Some(b);
        }
    }
}
