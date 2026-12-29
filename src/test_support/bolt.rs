//! A Bolt peer in memory (TS-30 Test framework; rmp #512): a client that
//! sends raw messages to a [`Server`](crate::bolt::Server) over a
//! `tokio::io::duplex`, and reads what it answers.
//!
//! From its seeded stream it draws the size of the pipe, the chunks of each
//! message and the pieces in which the bytes are written, so the server
//! meets every division of the stream. It cuts the stream where a test says.
//!
//! The requests are encoded with `src/bolt/packstream.rs` and
//! `src/bolt/value.rs`, whose bytes `src/bolt/tests.rs` checks against other
//! sources, and the raw records of `tools/bolt-drivers` against Neo4j.

use std::cell::RefCell;
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::Instant;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::task::JoinHandle;

use super::r#gen::bolt as generate;
use super::{OWNER, WAIT_BOUND};
use crate::api::{Database, Limits, Parameters};
use crate::auth::{Action, Authenticated, Authoriser, BoxFuture, Object};
use crate::bolt::framing::Dechunker;
use crate::bolt::handshake::{Client, Step};
use crate::bolt::packstream::{self as ps, Limits as Bounds, Reader};
use crate::bolt::value::{self, Data};
use crate::bolt::{Server, Version, tag};
use crate::error::Error;
use crate::gqlstatus::GqlStatus;
use crate::sync::Arc;
use crate::types::Value;

/// The password of every user that [`Accounts`] knows.
pub(crate) const PASSWORD: &str = "a secret";

/// An authoriser that knows some users, and records what it is asked. All
/// may do everything, but for what `refused` names.
#[derive(Default)]
pub(crate) struct Accounts {
    /// Every scheme and credentials received.
    pub(crate) logins: Mutex<Vec<(String, String)>>,
    /// Every principal that asked to impersonate another, and which.
    pub(crate) impersonations: Mutex<Vec<(String, String)>>,
    /// The principals whose `Read` of this name is refused.
    pub(crate) refused: Mutex<Vec<(String, Object)>>,
    /// Never answers.
    pub(crate) silent: bool,
    /// The home graph of every user.
    pub(crate) home: Option<String>,
}

impl Authoriser for Accounts {
    fn authenticate<'a>(
        &'a self,
        scheme: &'a str,
        credentials: &'a str,
    ) -> BoxFuture<'a, Option<Authenticated>> {
        let asked = (scheme.to_string(), credentials.to_string());
        self.logins.lock().unwrap().push(asked);
        let known = match (scheme, credentials.split_once(':')) {
            ("basic", Some((user, PASSWORD))) => Some(user.to_string()),
            ("bearer", None) if credentials == PASSWORD => Some(OWNER.to_string()),
            _ => None,
        };
        Box::pin(async move {
            if self.silent {
                std::future::pending::<()>().await;
            }
            known.map(|principal| Authenticated {
                principal,
                home_schema: None,
                home_graph: self.home.clone(),
            })
        })
    }

    fn impersonate<'a>(
        &'a self,
        principal: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        let asked = (principal.to_string(), target.to_string());
        self.impersonations.lock().unwrap().push(asked);
        Box::pin(async move { (target != "nobody").then(|| target.to_string()) })
    }

    fn authorise<'a>(
        &'a self,
        principal: &'a str,
        action: Action,
        object: &'a Object,
        _: &'a str,
    ) -> BoxFuture<'a, bool> {
        let refused = self.refused.lock().unwrap();
        let no =
            action == Action::Read && refused.iter().any(|(p, o)| p == principal && o == object);
        Box::pin(async move { !no })
    }
}

/// A dictionary.
pub(crate) fn map(fields: &[(&str, Value)]) -> Value {
    Value::Record(
        fields
            .iter()
            .map(|(k, v)| (Arc::from(*k), v.clone()))
            .collect(),
    )
}

pub(crate) fn text(s: &str) -> Value {
    Value::string(s)
}

/// The field of dictionary `m` at the end of `path`, whose names a `.`
/// separates.
pub(crate) fn at<'a>(m: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(m, |m, name| {
        let Value::Record(r) = m else { return None };
        r.iter().find(|(k, _)| &**k == name).map(|(_, v)| v)
    })
}

/// The names in dictionary `m`, in order.
pub(crate) fn names(m: &Value) -> Vec<&str> {
    let Value::Record(r) = m else {
        panic!("{m:?} is no dictionary")
    };
    r.iter().map(|(k, _)| &**k).collect()
}

/// What the server answers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    Success(Value),
    Failure(Value),
    Ignored,
    Record(Vec<Data>),
}

impl Reply {
    /// The metadata of a `SUCCESS`.
    ///
    /// # Panics
    ///
    /// If it is another message.
    #[track_caller]
    pub(crate) fn success(self) -> Value {
        match self {
            Reply::Success(m) => m,
            r => panic!("{r:?} instead of SUCCESS"),
        }
    }

    /// The metadata of a `FAILURE`.
    ///
    /// # Panics
    ///
    /// If it is another message.
    #[track_caller]
    pub(crate) fn failure(self) -> Value {
        match self {
            Reply::Failure(m) => m,
            r => panic!("{r:?} instead of FAILURE"),
        }
    }

    /// The code of a `FAILURE`, and from 5.7 its GQLSTATUS and those of its
    /// causes, with `>` between them.
    #[track_caller]
    pub(crate) fn codes(self) -> String {
        let m = self.failure();
        let code = at(&m, "neo4j_code").or(at(&m, "code"));
        let Some(Value::String(code)) = code else {
            panic!("{m:?} has no code")
        };
        let mut codes = code.to_string();
        let mut link = Some(&m);
        while let Some(m) = link {
            if let Some(Value::String(s)) = at(m, "gql_status") {
                codes.push_str(if codes == **code { " " } else { ">" });
                codes.push_str(s);
            }
            link = at(m, "cause");
        }
        codes
    }
}

/// A message `tag` with `fields`.
pub(crate) fn request(tag: u8, fields: &[Value], version: Version) -> Vec<u8> {
    let mut out = Vec::new();
    ps::structure(&mut out, tag, fields.len() as u8);
    for f in fields {
        value::encode(&mut out, f, version, None, usize::MAX)
            .expect("a value that the version has");
    }
    out
}

/// The outcome of a statement: its columns, its rows, and the last metadata.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Outcome {
    pub(crate) rows: Vec<Vec<Data>>,
    pub(crate) summary: Value,
}

pub(crate) struct Peer {
    stream: DuplexStream,
    pub(crate) version: Version,
    rng: ChaCha8Rng,
    /// Bytes received and not yet read.
    input: Vec<u8>,
    chunks: Dechunker,
    /// The empty chunks received between messages.
    pub(crate) no_ops: usize,
    /// [`Server::serve`].
    pub(crate) serving: JoinHandle<()>,
    /// The longest poll of the endpoint's future, in microseconds.
    pub(crate) longest: Arc<AtomicU64>,
}

/// Serves `connection`, and keeps the time of the longest poll in `longest`.
async fn serve_timed(server: Server, connection: DuplexStream, longest: Arc<AtomicU64>) {
    let mut serving = pin!(server.serve(connection));
    poll_fn(|cx| {
        let started = Instant::now();
        let r = serving.as_mut().poll(cx);
        let took = started.elapsed().as_micros() as u64;
        longest.fetch_max(took, Ordering::Relaxed);
        r
    })
    .await;
}

impl Peer {
    /// Connects to `server`, agrees on `version` and sends nothing else.
    /// The choices are drawn from `rng`.
    pub(crate) async fn shake(server: &Server, version: Version, rng: &mut ChaCha8Rng) -> Peer {
        let mut rng = ChaCha8Rng::from_rng(rng);
        let size = *[64, 1 << 10, 64 << 10]
            .get(rng.random_range(0..3usize))
            .expect("one of three");
        let (stream, theirs) = tokio::io::duplex(size);
        let server = server.clone();
        let longest = Arc::new(AtomicU64::new(0));
        let mut peer = Peer {
            stream,
            version,
            rng,
            input: Vec::new(),
            chunks: Dechunker::new(Bounds::AUTHENTICATED.message),
            no_ops: 0,
            serving: tokio::spawn(serve_timed(server, theirs, longest.clone())),
            longest,
        };
        // One proposal: the client of `src/bolt/handshake.rs` would take the
        // latest version.
        let mut hello = vec![0x60, 0x60, 0xB0, 0x17, 0, 0, version.minor, version.major];
        hello.extend_from_slice(&[0; 12]);
        peer.write(&hello).await;
        while peer.input.len() < 4 {
            assert!(peer.more().await, "no answer to the handshake");
        }
        assert_eq!(peer.input[..4], [0, 0, version.minor, version.major]);
        peer.input.drain(..4);
        peer
    }

    /// Connects to `server` as a new driver does, by the manifest.
    pub(crate) async fn negotiate(server: &Server, rng: &mut ChaCha8Rng) -> Peer {
        let (stream, theirs) = tokio::io::duplex(1 << 10);
        let server = server.clone();
        let longest = Arc::new(AtomicU64::new(0));
        let mut peer = Peer {
            stream,
            version: Version::new(6, 1),
            rng: ChaCha8Rng::from_rng(rng),
            input: Vec::new(),
            chunks: Dechunker::new(Bounds::AUTHENTICATED.message),
            no_ops: 0,
            serving: tokio::spawn(serve_timed(server, theirs, longest.clone())),
            longest,
        };
        let mut out = Vec::new();
        let mut client = Client::start(&mut out);
        loop {
            peer.write(&out).await;
            out.clear();
            match client.advance(&peer.input, &mut out) {
                Step::Agreed(taken, version) => {
                    peer.input.drain(..taken);
                    peer.version = version;
                    peer.write(&out).await;
                    return peer;
                }
                Step::More(taken) => {
                    peer.input.drain(..taken);
                    if taken == 0 {
                        assert!(peer.more().await, "no answer to the handshake");
                    }
                }
                Step::Refused => panic!("the server refused every version"),
            }
        }
    }

    /// Connects and authenticates `user`.
    pub(crate) async fn connect(
        server: &Server,
        version: Version,
        user: &str,
        rng: &mut ChaCha8Rng,
    ) -> Peer {
        let mut p = Peer::shake(server, version, rng).await;
        p.log_on(user).await.success();
        p
    }

    /// What `HELLO` holds, without credentials.
    pub(crate) fn agent() -> Vec<(&'static str, Value)> {
        vec![
            ("user_agent", text("lpg-test/1")),
            ("bolt_agent", map(&[("product", text("lpg-test/1"))])),
        ]
    }

    /// The credentials of `user`.
    pub(crate) fn token(user: &str) -> Vec<(&'static str, Value)> {
        vec![
            ("scheme", text("basic")),
            ("principal", text(user)),
            ("credentials", text(PASSWORD)),
        ]
    }

    /// `HELLO`, and `LOGON` for the versions that have it. Returns the
    /// answer to the last.
    pub(crate) async fn log_on(&mut self, user: &str) -> Reply {
        let mut hello = Peer::agent();
        if self.version == Version::new(5, 0) {
            hello.extend(Peer::token(user));
            return self.ask(tag::HELLO, &[map(&hello)]).await;
        }
        self.ask(tag::HELLO, &[map(&hello)]).await.success();
        self.ask(tag::LOGON, &[map(&Peer::token(user))]).await
    }

    /// Writes `bytes` in pieces.
    ///
    /// # Panics
    ///
    /// If the server takes none for [`WAIT_BOUND`]. An error of the pipe is
    /// ignored: the server may have closed the connection.
    pub(crate) async fn write(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = if self.rng.random_bool(0.5) {
                rest.len()
            } else {
                self.rng.random_range(1..=rest.len().min(4_096))
            };
            // The server may itself wait for this peer to read.
            let (stream, input) = (&mut self.stream, &mut self.input);
            let moved = poll_fn(|cx| {
                if let Poll::Ready(r) = Pin::new(&mut *stream).poll_write(cx, &rest[..n]) {
                    return Poll::Ready(r);
                }
                let mut some = [0; 1024];
                let mut some = ReadBuf::new(&mut some);
                match Pin::new(&mut *stream).poll_read(cx, &mut some) {
                    Poll::Ready(Ok(())) if !some.filled().is_empty() => {
                        input.extend_from_slice(some.filled());
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    Poll::Ready(_) => Poll::Ready(Ok(0)),
                    Poll::Pending => Poll::Pending,
                }
            });
            let moved = tokio::time::timeout(WAIT_BOUND, moved).await;
            match moved.expect("the server takes bytes") {
                Ok(n) if n > 0 => rest = &rest[n..],
                _ => return,
            }
            if self.rng.random_bool(0.2) {
                tokio::task::yield_now().await;
            }
        }
    }

    /// Writes `bytes` up to `times` times and reads nothing, until the server
    /// takes no more for half a second. Returns how many bytes it took.
    pub(crate) async fn flood(&mut self, bytes: &[u8], times: usize) -> usize {
        let mut taken = 0;
        for _ in 0..times {
            let mut rest = bytes;
            while !rest.is_empty() {
                let write = self.stream.write(rest);
                match tokio::time::timeout(std::time::Duration::from_millis(500), write).await {
                    Ok(Ok(n)) => {
                        taken += n;
                        rest = &rest[n..];
                    }
                    _ => return taken,
                }
            }
        }
        taken
    }

    /// Sends a message.
    pub(crate) async fn send(&mut self, tag: u8, fields: &[Value]) {
        let message = request(tag, fields, self.version);
        self.send_raw(&message).await;
    }

    /// Sends `message` in chunks.
    pub(crate) async fn send_raw(&mut self, message: &[u8]) {
        let mut out = Vec::new();
        generate::chunks(&mut self.rng, message, &mut out);
        self.write(&out).await;
    }

    /// Reads more bytes; whether there were any.
    async fn more(&mut self) -> bool {
        let read = self.stream.read_buf(&mut self.input);
        let read = tokio::time::timeout(WAIT_BOUND, read).await;
        matches!(read.expect("the server answers"), Ok(1..))
    }

    /// The next message, `None` when the server closed the connection.
    pub(crate) async fn receive(&mut self) -> Option<Reply> {
        // A no-op is an end of a message without a chunk.
        loop {
            if self.input.len() < 2 {
                if !self.more().await {
                    assert!(self.input.is_empty(), "cut in a message");
                    return None;
                }
            } else if self.input[..2] == [0, 0] {
                self.input.drain(..2);
                self.no_ops += 1;
            } else {
                break;
            }
        }
        loop {
            let (taken, whole) = self.chunks.advance(&self.input).expect("chunks");
            self.input.drain(..taken);
            if whole {
                break;
            }
            assert!(self.more().await, "cut in a message");
        }
        let mut r = Reader::new(self.chunks.message(), self.version, Bounds::AUTHENTICATED);
        let (tag, fields) = r.message().expect("a message");
        let mut field = || match r.data().expect("a value") {
            Data::Value(v) => v,
            d => panic!("{d:?} in metadata"),
        };
        let reply = match (tag, fields) {
            (tag::SUCCESS, 1) => Reply::Success(field()),
            (tag::FAILURE, 1) => Reply::Failure(field()),
            (tag::IGNORED, 0) => Reply::Ignored,
            (tag::RECORD, 1) => Reply::Record(match r.data().expect("a value") {
                Data::Value(Value::List(l)) => l.iter().cloned().map(Data::Value).collect(),
                Data::List(l) => l,
                d => panic!("{d:?} is no record"),
            }),
            m => panic!("an unknown message {m:x?}"),
        };
        r.finish().expect("nothing after the message");
        Some(reply)
    }

    /// The next message.
    ///
    /// # Panics
    ///
    /// If the server closed the connection.
    pub(crate) async fn reply(&mut self) -> Reply {
        self.receive().await.expect("an answer, not the end")
    }

    /// Asserts that the server closes the connection without another
    /// message, and that [`Server::serve`] returns.
    pub(crate) async fn closed(mut self) {
        assert_eq!(self.receive().await, None);
        // Else the server reads for a while what may still come.
        drop(self.stream);
        let done = tokio::time::timeout(WAIT_BOUND, self.serving).await;
        done.expect("serve returns").expect("serve does not panic");
    }

    /// Waits until [`Server::serve`] returns, with the connection open.
    pub(crate) async fn ends(self) {
        let done = tokio::time::timeout(WAIT_BOUND, self.serving).await;
        done.expect("serve returns").expect("serve does not panic");
        drop(self.stream);
    }

    /// Frees the buffers of this side.
    pub(crate) fn trim(&mut self) {
        self.input = Vec::new();
        self.chunks = Dechunker::new(Bounds::AUTHENTICATED.message);
    }

    /// Closes the connection and waits for [`Server::serve`].
    pub(crate) async fn leave(self) {
        drop(self.stream);
        let done = tokio::time::timeout(WAIT_BOUND, self.serving).await;
        done.expect("serve returns").expect("serve does not panic");
    }

    /// Sends a message and returns the answer.
    pub(crate) async fn ask(&mut self, tag: u8, fields: &[Value]) -> Reply {
        self.send(tag, fields).await;
        self.reply().await
    }

    /// Sends `RUN` and returns the answer.
    pub(crate) async fn run(&mut self, gql: &str, params: &Parameters, extra: Value) -> Reply {
        let params = Value::Record(
            params
                .iter()
                .map(|(k, v)| (Arc::from(k.as_str()), v.clone()))
                .collect(),
        );
        self.ask(tag::RUN, &[text(gql), params, extra]).await
    }

    /// `PULL` or `DISCARD` of `n` rows of the last result: the rows, and
    /// the message after them.
    pub(crate) async fn pull(&mut self, tag: u8, n: i64) -> (Vec<Vec<Data>>, Reply) {
        self.send(tag, &[map(&[("n", Value::Int(n))])]).await;
        let mut rows = Vec::new();
        loop {
            match self.reply().await {
                Reply::Record(r) => rows.push(r),
                r => return (rows, r),
            }
        }
    }

    /// Runs `gql` and pulls all its rows, a few at a time.
    ///
    /// # Errors
    ///
    /// The `FAILURE`; the server then waits for `RESET`.
    pub(crate) async fn query(
        &mut self,
        gql: &str,
        params: &Parameters,
        extra: Value,
    ) -> Result<Outcome, Reply> {
        match self.query_to_end(gql, params, extra).await {
            (rows, Reply::Success(summary)) => Ok(Outcome { rows, summary }),
            (_, r) => Err(r),
        }
    }

    /// As [`Peer::query`]: the rows, those before a failure too, and the last
    /// message.
    pub(crate) async fn query_to_end(
        &mut self,
        gql: &str,
        params: &Parameters,
        extra: Value,
    ) -> (Vec<Vec<Data>>, Reply) {
        let mut rows = Vec::new();
        match self.run(gql, params, extra).await {
            Reply::Success(_) => {}
            r => return (rows, r),
        }
        loop {
            let n = if self.rng.random_bool(0.5) {
                -1
            } else {
                self.rng.random_range(1..=5)
            };
            let (some, last) = self.pull(tag::PULL, n).await;
            rows.extend(some);
            match last {
                Reply::Success(m) if at(&m, "has_more") == Some(&Value::Bool(true)) => {}
                r => return (rows, r),
            }
        }
    }

    /// [`Peer::query`] without parameters, which must succeed.
    pub(crate) async fn rows(&mut self, gql: &str) -> Vec<Vec<Data>> {
        let r = self.query(gql, &Parameters::new(), map(&[])).await;
        r.unwrap_or_else(|r| panic!("{gql}: {r:?}")).rows
    }

    /// `RESET`, which must succeed.
    pub(crate) async fn reset(&mut self) {
        self.ask(tag::RESET, &[]).await.success();
    }
}

/// What a query returns through the Rust API for the value `d`: an element
/// is its identifier.
pub(crate) fn plain(d: Data) -> Value {
    let id = |i: i64| u64::try_from(i).expect("an identifier");
    match d {
        Data::Value(v) => v,
        Data::List(l) => Value::List(l.into_iter().map(plain).collect()),
        Data::Map(m) => Value::Record(m.into_iter().map(|(k, d)| (k, plain(d))).collect()),
        Data::Node(n) => Value::Node(id(n.id)),
        Data::Edge(e) => Value::Edge(id(e.id)),
        Data::Path(p) => {
            let mut ids = vec![id(p.nodes[0].id)];
            for s in &p.steps {
                ids.extend([id(p.edges[s.edge].id), id(p.nodes[s.node].id)]);
            }
            Value::Path(ids.into())
        }
        d => panic!("the workloads return no {d:?}"),
    }
}

/// A peer that runs statements where a session of the Rust API would: each
/// failure is repaired with `RESET` (rmp #512, one workload through both).
#[derive(Clone)]
pub(crate) struct Remote(Rc<RefCell<Option<Peer>>>);

impl Remote {
    pub(crate) fn new(peer: Peer) -> Remote {
        Remote(Rc::new(RefCell::new(Some(peer))))
    }

    /// Connects to an endpoint on `db`, with a version that has the
    /// GQLSTATUS of errors and every value of lpg.
    pub(crate) async fn to(db: &Database, rng: &mut ChaCha8Rng) -> Remote {
        let auth = Arc::new(Accounts::default());
        let server = Server::new(db.clone(), "test:7687", Limits::default(), auth);
        let version = Version::new(6, rng.random_range(0..=1));
        Remote::new(Peer::connect(&server, version, OWNER, rng).await)
    }

    fn peer(&self) -> Peer {
        self.0.borrow_mut().take().expect("one request at a time")
    }

    /// Runs `gql` and returns its rows, or the error of its `FAILURE`.
    pub(crate) async fn rows(
        &self,
        gql: &str,
        params: &Parameters,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let (rows, end) = self.rows_to_end(gql, params).await;
        end.map(|()| rows)
    }

    /// As [`Remote::rows`], with the rows that came before the error.
    pub(crate) async fn rows_to_end(
        &self,
        gql: &str,
        params: &Parameters,
    ) -> (Vec<Vec<Value>>, Result<(), Error>) {
        let mut p = self.peer();
        let (rows, last) = p.query_to_end(gql, params, map(&[])).await;
        let end = match last {
            Reply::Success(_) => Ok(()),
            r => {
                let e = error(&r.failure());
                p.reset().await;
                Err(e)
            }
        };
        *self.0.borrow_mut() = Some(p);
        let rows = rows.into_iter();
        let rows = rows.map(|r| r.into_iter().map(plain).collect()).collect();
        (rows, end)
    }

    /// Whether a request was dropped before its end: the connection is then
    /// lost.
    pub(crate) fn lost(&self) -> bool {
        self.0.borrow().is_none()
    }

    /// `BEGIN`, `COMMIT` or `ROLLBACK`.
    pub(crate) async fn control(&self, tag: u8) -> Result<Value, Error> {
        let mut p = self.peer();
        let extra = [map(&[])];
        let fields = if tag == tag::BEGIN { &extra[..] } else { &[] };
        let r = match p.ask(tag, fields).await {
            Reply::Failure(m) => {
                p.reset().await;
                Err(error(&m))
            }
            r => Ok(r.success()),
        };
        *self.0.borrow_mut() = Some(p);
        r
    }

    /// Closes the connection.
    pub(crate) async fn leave(&self) {
        self.peer().leave().await;
    }
}

/// The error that a `FAILURE` from 5.7 describes.
pub(crate) fn error(failure: &Value) -> Error {
    let of = |name| match at(failure, name) {
        Some(Value::String(s)) => s.clone(),
        x => panic!("{name}: {x:?}"),
    };
    let status = GqlStatus::from_code(&of("gql_status")).expect("a known GQLSTATUS");
    Error::new(status, &*of("message"))
}

/// Awaits `all` of them at once, on this task.
pub(crate) async fn together<F: Future>(all: Vec<F>) -> Vec<F::Output> {
    let mut all: Vec<_> = all.into_iter().map(|f| (Box::pin(f), None)).collect();
    poll_fn(|cx| {
        for (f, done) in &mut all {
            if done.is_none()
                && let Poll::Ready(r) = f.as_mut().poll(cx)
            {
                *done = Some(r);
            }
        }
        if all.iter().all(|(_, done)| done.is_some()) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    all.into_iter().filter_map(|(_, done)| done).collect()
}
