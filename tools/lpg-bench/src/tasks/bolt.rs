//! The Bolt endpoint tasks (TS-22; TS-30 Benchmark framework, Tasks; rmp
//! #518): one statement run through `lpg::bolt::Client` and
//! `lpg::bolt::Server`, or by lpg's API in this process, chosen by the
//! property `bolt.transport`, so that `lpg-bench compare` of two values of
//! that property is the cost of the protocol.
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `OpenBolt`, `CloseBolt` | start the host and open its connections; close them and stop it | connections |
//! | `BoltSnb(IS1)` | the statement of an LDBC SNB read type in `snb.tasks.file`, with the next parameters sampled by `tasks.sample.<type>`, every row read | 1 |
//! | `BoltQuery(Category)` | the statement of that category of `bolt.tasks.file`, without parameters, every row read | rows |
//! | `BoltUpdate` | the next event of the LDBC SNB update stream, as `SnbUpdate` applies it, in one transaction | 1 |
//! | `BoltInsert` | one auto-commit statement that creates one node | 1 |
//! | `BoltSlowRead(Category[, rows=1000][, pause=5ms][, bound=8M])` | as `BoltQuery`, on a connection of its own whose reader stops for `pause` after each `rows` rows, asking for the whole result at once | rows |
//!
//! | Property | Default | Meaning |
//! |---|---|---|
//! | `bolt.transport` | `memory` | `inprocess`: lpg's API, no Bolt; `memory`: a tokio duplex pipe; `tcp`: a loopback socket with `TCP_NODELAY` |
//! | `bolt.connections` | 1 | connections (`inprocess`: sessions) that `OpenBolt` opens; a task that finds none free opens one more, inside no window |
//! | `bolt.fetch.size` | 1000 | records per `PULL`, the default of the official drivers |
//! | `bolt.buffer` | 64K | bytes the pipe of `memory` holds, each way |
//! | `bolt.tasks.file` | none | the statements of `BoltQuery` and `BoltSlowRead` |
//!
//! **Parameters of `BoltSnb`.** As `QueryMaker` selects them: of the rows
//! of `tasks.sample.<type>`, `tasks.per.category` chosen with the static
//! seed, each repeated `task.repeat.count` times in an order of the root
//! seed. They are not the official ones of `SnbOp`: most of those of IS4 to
//! IS7 name messages that the updates of the validation file create, and
//! return nothing on the loaded graph (rmp #518 FINDING).
//!
//! **Host.** The server runs on a runtime of its own, with a worker per
//! CPU, as an application would run it; the client runs on the thread of
//! the task, as the in-process statement does. Both are in this process,
//! so the CPU, allocation and heap figures hold both sides.
//!
//! **Result checks.** The first use of a statement with its parameters at
//! a data version runs it in process, in `setup` and so outside every
//! window of the task, and records its digest. Every measured run records
//! its own digest under the same key, which does not name the transport:
//! a difference fails the run, and `compare` fails when two competitors
//! differ. lpg's API returns an element as its identifier and Bolt with
//! its content, so for a result with elements that first use also runs the
//! statement over Bolt and compares every row, contents included, with
//! lpg's JSON Lines export of the same query; a measured run then checks
//! that it received as many labels and properties. A run in a sequence
//! holds the first uses of its statements in the sequence's own elapsed
//! time: run each statement once before a sequence whose time matters.
//! The writes check the counters of every statement.
//!
//! **Transport figures.** `/proc/self/io` does not count `recv` and
//! `send`, so each side's transport counts its completed reads and writes
//! and their bytes: the extras `bolt.client.*` and `bolt.server.*` of each
//! run, exact also in concurrent runs, since a run has its connection
//! alone.
//!
//! **Difference between the transports.** A result with elements over Bolt
//! includes reading their contents, which the in-process rows do not: that
//! is the endpoint's work, and its phase is reported apart
//! (`crate::attrib::phases`). The digest of the rows is computed inside
//! the window in every transport.

use std::collections::BTreeMap;
use std::io;
use std::io::BufRead as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use lpg::bolt::{Auth, Client, ClientError, ClientOptions, Data, Edge, Node, Server, TxOptions};
use lpg::{Parameters, Session, Value};
use serde_json::Value as J;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use super::{GRAPH, OWNER, database, fatal, lpg_err, parse_bytes, parse_duration, split_params};
use crate::digest::{encode_value, float_text, fmix64, matches_expected, murmur3, orders_rows};
use crate::ext::ReadCheck;
use crate::feeds::query_maker::{self, Entry, Query};
use crate::micro::AnyClient;
use crate::run::PerfRunData;
use crate::task::{
    CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskParams, TaskSpec, no_params,
};
use crate::workloads::snb::{NextEvent, OpType, Statements, UpdatePlan, update_error};

/// The statement of `BoltInsert`.
const INSERT: &str = "USE /public/lpg INSERT (:BoltNote {id: $id, text: $text})";

/// The longest wait for the server's tasks to end at `CloseBolt`.
const CLOSING: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------

/// How a statement reaches lpg (`bolt.transport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    InProcess,
    Memory,
    Tcp,
}

impl Transport {
    fn of(run: &PerfRunData) -> Result<Transport, TaskError> {
        match run.config().get_str("bolt.transport").map(str::trim) {
            None | Some("memory") => Ok(Transport::Memory),
            Some("tcp") => Ok(Transport::Tcp),
            Some("inprocess") => Ok(Transport::InProcess),
            Some(t) => Err(fatal(format!(
                "bolt.transport={t:?}: expected inprocess, memory or tcp"
            ))),
        }
    }
}

/// Completed reads and writes of one end of a connection, and their bytes:
/// reads, bytes read, writes, bytes written. A write holds the lock from
/// before the call until it is counted, so an end that has received the
/// bytes of a write never sees counts without it.
#[derive(Debug, Default)]
struct Counts(Mutex<[u64; 4]>);

impl Counts {
    fn now(&self) -> [u64; 4] {
        *lock(&self.0)
    }

    fn write(&self, call: impl FnOnce() -> Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        let mut counts = lock(&self.0);
        let r = call();
        if let Poll::Ready(Ok(n)) = &r {
            counts[2] += 1;
            counts[3] += *n as u64;
        }
        r
    }
}

/// The bytes of a connection.
enum Pipe {
    Memory(DuplexStream),
    Tcp(TcpStream),
}

/// One end of a connection, counted.
pub struct Counted {
    pipe: Pipe,
    counts: Arc<Counts>,
}

impl Counted {
    fn new(pipe: Pipe) -> (Counted, Arc<Counts>) {
        let counts = Arc::new(Counts::default());
        (
            Counted {
                pipe,
                counts: Arc::clone(&counts),
            },
            counts,
        )
    }
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = match &mut self.pipe {
            Pipe::Memory(p) => Pin::new(p).poll_read(cx, buf),
            Pipe::Tcp(p) => Pin::new(p).poll_read(cx, buf),
        };
        if let Poll::Ready(Ok(())) = &r {
            let n = (buf.filled().len() - before) as u64;
            let mut counts = lock(&self.counts.0);
            counts[0] += 1;
            counts[1] += n;
        }
        r
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Counted { pipe, counts } = self.get_mut();
        counts.write(|| match pipe {
            Pipe::Memory(p) => Pin::new(p).poll_write(cx, buf),
            Pipe::Tcp(p) => Pin::new(p).poll_write(cx, buf),
        })
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let Counted { pipe, counts } = self.get_mut();
        counts.write(|| match pipe {
            Pipe::Memory(p) => Pin::new(p).poll_write_vectored(cx, bufs),
            Pipe::Tcp(p) => Pin::new(p).poll_write_vectored(cx, bufs),
        })
    }

    fn is_write_vectored(&self) -> bool {
        match &self.pipe {
            Pipe::Memory(p) => p.is_write_vectored(),
            Pipe::Tcp(p) => p.is_write_vectored(),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.pipe {
            Pipe::Memory(p) => Pin::new(p).poll_flush(cx),
            Pipe::Tcp(p) => Pin::new(p).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.pipe {
            Pipe::Memory(p) => Pin::new(p).poll_shutdown(cx),
            Pipe::Tcp(p) => Pin::new(p).poll_shutdown(cx),
        }
    }
}

// ---------------------------------------------------------------------
// Host
// ---------------------------------------------------------------------

/// A client's connection.
struct Conn {
    client: Client<Counted>,
    /// The client's end, and the server's.
    counts: [Arc<Counts>; 2],
}

/// What a task runs its statements on.
enum Link {
    InProcess(Session),
    Bolt(Box<Conn>),
}

/// What the first use of a statement found.
#[derive(Clone)]
struct Reference {
    digest: String,
    /// The labels and properties of the elements in the result over Bolt;
    /// `None` in process, which returns no content.
    content: Option<u64>,
}

/// The endpoint of a run, between `OpenBolt` and `CloseBolt`.
pub struct Host {
    transport: Transport,
    fetch: std::num::NonZeroU32,
    buffer: usize,
    /// Dropped before the runtime, which has its tasks.
    server: Server,
    /// The listener of `tcp`. One connection is made at a time, so that
    /// each accepted end belongs to the end that connected.
    listener: tokio::sync::Mutex<Option<TcpListener>>,
    free: Mutex<Vec<Link>>,
    served: Mutex<Vec<JoinHandle<()>>>,
    references: Mutex<BTreeMap<String, Reference>>,
    /// The parameters selected for each type of `BoltSnb`.
    sampled: Mutex<BTreeMap<String, Arc<Vec<Read>>>>,
    /// The next `BoltInsert`.
    inserted: AtomicU64,
    runtime: Runtime,
}

/// Where a run keeps its [`Host`] (`crate::ext::RunExt::bolt`).
pub type Slot = Mutex<Option<Arc<Host>>>;

fn host(run: &PerfRunData) -> Result<Arc<Host>, TaskError> {
    lock(run.ext().bolt())
        .clone()
        .ok_or_else(|| fatal("no Bolt host: run OpenBolt first"))
}

/// An error of the client as a task outcome, as [`lpg_err`] has them.
fn client_err(what: &str, e: &ClientError) -> TaskError {
    let text = format!("{what}: {}", client_text(e));
    match e.failure().and_then(|f| f.gql_status()) {
        Some("51N72" | "51N73") => TaskError::Refused(text),
        Some("25N14") if text.contains("timed out") => TaskError::TimedOut(text),
        _ => TaskError::Failed(text),
    }
}

/// The code and message of a server's failure, else the client's error.
fn client_text(e: &ClientError) -> String {
    match e.failure() {
        Some(f) => format!("{} {}", f.gql_status().unwrap_or("-"), f.message()),
        None => e.to_string(),
    }
}

impl Host {
    fn open(run: &PerfRunData) -> Result<Host, TaskError> {
        let db = database(run)?;
        let cfg = run.config();
        let fetch = cfg
            .get(
                "bolt.fetch.size",
                std::num::NonZeroU32::MIN.saturating_add(999),
            )
            .map_err(|e| fatal(e.to_string()))?;
        let buffer = parse_bytes(cfg.get_str("bolt.buffer").unwrap_or("64K"))
            .and_then(|b| usize::try_from(b).map_err(|e| e.to_string()))
            .ok()
            .filter(|b| *b > 0)
            .ok_or_else(|| fatal("bolt.buffer must be a byte size of at least 1"))?;
        drop(cfg);
        let transport = Transport::of(run)?;
        let workers = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("bolt-host")
            .enable_all()
            .build()
            .map_err(|e| fatal(format!("the runtime of the Bolt host: {e}")))?;
        let listener = if transport == Transport::Tcp {
            Some(
                runtime
                    .block_on(TcpListener::bind("127.0.0.1:0"))
                    .map_err(|e| fatal(format!("listen on 127.0.0.1: {e}")))?,
            )
        } else {
            None
        };
        Ok(Host {
            transport,
            fetch,
            buffer,
            server: Server::new(
                db,
                "127.0.0.1:7687",
                lpg::Limits::default(),
                Arc::new(AnyClient(OWNER)),
            ),
            listener: tokio::sync::Mutex::new(listener),
            free: Mutex::new(Vec::new()),
            served: Mutex::new(Vec::new()),
            references: Mutex::new(BTreeMap::new()),
            sampled: Mutex::new(BTreeMap::new()),
            inserted: AtomicU64::new(0),
            runtime,
        })
    }

    /// A new link that asks for `fetch` records at a time.
    fn link(&self, run: &PerfRunData, fetch: std::num::NonZeroU32) -> Result<Link, TaskError> {
        if self.transport == Transport::InProcess {
            let db = database(run)?;
            let s = run
                .block_on(db.session(OWNER, None, None))
                .map_err(|e| lpg_err("open a session", &e))?;
            return Ok(Link::InProcess(s));
        }
        self.runtime.block_on(async {
            let failed = |e: io::Error| TaskError::Failed(format!("connect: {e}"));
            let (near, far) = {
                let listener = self.listener.lock().await;
                if let Some(l) = &*listener {
                    let at = l.local_addr().map_err(failed)?;
                    // The listener's backlog completes the connection.
                    let near = TcpStream::connect(at).await.map_err(failed)?;
                    let (far, peer) = l.accept().await.map_err(failed)?;
                    if near.local_addr().map_err(failed)? != peer {
                        return Err(TaskError::Failed(format!(
                            "connect: another process connected, from {peer}"
                        )));
                    }
                    near.set_nodelay(true).map_err(failed)?;
                    far.set_nodelay(true).map_err(failed)?;
                    (Pipe::Tcp(near), Pipe::Tcp(far))
                } else {
                    let (near, far) = tokio::io::duplex(self.buffer);
                    (Pipe::Memory(near), Pipe::Memory(far))
                }
            };
            let (near, a) = Counted::new(near);
            let (far, b) = Counted::new(far);
            let server = self.server.clone();
            let task = tokio::spawn(async move { server.serve(far).await });
            lock(&self.served).push(task);
            let options = ClientOptions {
                fetch_size: fetch,
                ..ClientOptions::default()
            };
            let client = Client::connect_with(near, Auth::none(), &options)
                .await
                .map_err(|e| client_err("connect", &e))?;
            Ok(Link::Bolt(Box::new(Conn {
                client,
                counts: [a, b],
            })))
        })
    }

    /// A free link, or a new one.
    fn take(&self, run: &PerfRunData) -> Result<Link, TaskError> {
        let free = lock(&self.free).pop();
        match free {
            Some(l) => Ok(l),
            None => self.link(run, self.fetch),
        }
    }

    /// Gives a link back, after a `RESET` when a statement failed on it; a
    /// closed one is dropped.
    fn give(&self, run: &PerfRunData, mut link: Link, failed: bool) {
        if let Link::Bolt(c) = &mut link
            && (c.client.is_closed() || (failed && run.block_on(c.client.reset()).is_err()))
        {
            return;
        }
        lock(&self.free).push(link);
    }

    /// Closes every connection and waits for the server's tasks to end.
    fn close(self) -> Result<u64, TaskError> {
        let links = std::mem::take(&mut *lock(&self.free));
        let n = links.len() as u64;
        let served = std::mem::take(&mut *lock(&self.served));
        let r = self.runtime.block_on(async {
            for l in links {
                if let Link::Bolt(c) = l {
                    c.client
                        .close()
                        .await
                        .map_err(|e| client_err("close a connection", &e))?;
                }
            }
            for t in served {
                match tokio::time::timeout(CLOSING, t).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        return Err(fatal(format!("a task of the Bolt server ended with {e}")));
                    }
                    Err(_) => {
                        return Err(fatal(format!(
                            "a connection of the Bolt server was open {} s after its client left",
                            CLOSING.as_secs()
                        )));
                    }
                }
            }
            Ok(n)
        });
        let Host {
            server, runtime, ..
        } = self;
        drop(server);
        runtime.shutdown_timeout(CLOSING);
        r
    }
}

/// Closes the run's host, if one is open: `CloseBolt`, and every task that
/// closes the database, which the server holds.
///
/// # Errors
///
/// A connection that does not close, or a task that still uses the host.
pub(super) fn close_host(run: &PerfRunData) -> Result<Option<u64>, TaskError> {
    let Some(h) = lock(run.ext().bolt()).take() else {
        return Ok(None);
    };
    Arc::try_unwrap(h)
        .map_err(|_| fatal("the Bolt host closes while a task uses it"))?
        .close()
        .map(Some)
}

// ---------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------

/// The digest of a result, of constant size: rows in order, or, for a
/// statement without `ORDER BY`, the sum of the row hashes.
struct Sum {
    ordered: bool,
    rows: u64,
    digest: u64,
    /// The labels and properties of the elements received.
    content: u64,
    row: Vec<u8>,
    /// The sum of the hashes of the rows' JSON Lines texts, when the
    /// contents are compared.
    text: Option<u64>,
}

impl Sum {
    fn new(ordered: bool) -> Sum {
        Sum {
            ordered,
            rows: 0,
            digest: 0,
            content: 0,
            row: Vec::new(),
            text: None,
        }
    }

    fn end_row(&mut self) {
        let h = murmur3(&self.row);
        self.rows += 1;
        self.digest = if self.ordered {
            fmix64(self.digest.rotate_left(29) ^ h)
        } else {
            self.digest.wrapping_add(fmix64(h))
        };
    }

    /// Adds a row of lpg's API.
    fn values(&mut self, row: &[Value]) {
        self.row.clear();
        for v in row {
            encode_value(v, &mut self.row);
        }
        self.end_row();
    }

    /// Adds a row of the Bolt client: an element counts as its identifier,
    /// which is what [`Sum::values`] has of it.
    fn data(&mut self, columns: &[Arc<str>], row: &[Data]) -> Result<(), String> {
        self.row.clear();
        for v in row {
            encode_data(v, &mut self.row, &mut self.content)?;
        }
        self.end_row();
        if let Some(t) = self.text {
            let mut m = serde_json::Map::new();
            for (c, v) in columns.iter().zip(row) {
                m.insert(c.to_string(), json_of(v)?);
            }
            self.text = Some(t.wrapping_add(text_hash(&J::Object(m))));
        }
        Ok(())
    }

    fn finish(&self) -> String {
        let kind = if self.ordered { "ordered" } else { "multiset" };
        format!("rows={} {kind} {:016x}", self.rows, self.digest)
    }
}

/// The hash of a row's JSON text, its keys sorted.
fn text_hash(row: &J) -> u64 {
    fmix64(murmur3(row.to_string().as_bytes()))
}

fn len(n: usize) -> [u8; 8] {
    (n as u64).to_le_bytes()
}

/// [`encode_value`] of the [`Value`] that lpg's API gives where the client
/// gives `d`; adds the labels and properties of its elements to `content`.
fn encode_data(d: &Data, out: &mut Vec<u8>, content: &mut u64) -> Result<(), String> {
    let node = |n: &Node| (n.labels.len() + n.properties.len()) as u64;
    match d {
        Data::Value(v) => encode_value(v, out),
        // The tags and lengths of `encode_value`'s lists and records.
        Data::List(l) => {
            out.push(15);
            out.extend(len(l.len()));
            for x in l {
                encode_data(x, out, content)?;
            }
        }
        Data::Map(m) => {
            out.push(16);
            out.extend(len(m.len()));
            for (k, x) in m {
                out.extend(len(k.len()));
                out.extend(k.as_bytes());
                encode_data(x, out, content)?;
            }
        }
        Data::Node(n) => {
            *content += node(n);
            encode_value(&Value::Node(id_of(n.id, &n.element_id)?), out);
        }
        Data::Edge(e) => {
            *content += e.properties.len() as u64;
            encode_value(&Value::Edge(id_of(e.id, &e.element_id)?), out);
        }
        Data::Path(p) => {
            *content += p.nodes.iter().map(node).sum::<u64>();
            *content += p
                .edges
                .iter()
                .map(|e| e.properties.len() as u64)
                .sum::<u64>();
            let short = || "a path without its nodes or edges".to_owned();
            let first = p.nodes.first().ok_or_else(short)?;
            let mut ids = vec![id_of(first.id, &first.element_id)?];
            for s in &p.steps {
                let e = p.edges.get(s.edge).ok_or_else(short)?;
                let n = p.nodes.get(s.node).ok_or_else(short)?;
                ids.push(id_of(e.id, &e.element_id)?);
                ids.push(id_of(n.id, &n.element_id)?);
            }
            encode_value(&Value::Path(ids.into()), out);
        }
        other => return Err(format!("a value that lpg does not have: {other:?}")),
    }
    Ok(())
}

/// The identifier of an element, given twice in its structure.
fn id_of(id: i64, element_id: &str) -> Result<u64, String> {
    let n = id.cast_unsigned();
    if element_id.parse() == Ok(n) {
        Ok(n)
    } else {
        Err(format!(
            "an element with id {id} and element_id {element_id:?}"
        ))
    }
}

/// `d` as lpg's JSON Lines export writes it in a row of a query (TS-26
/// Type annotations; lpg `src/ops/bulk/jsonl.rs` `to_json`): the scalars,
/// lists of scalars, nodes and edges.
///
/// # Errors
///
/// Another type: the statements of a benchmark whose results hold elements
/// must not return it.
fn json_of(d: &Data) -> Result<J, String> {
    let tagged = |t: &str, v: String| serde_json::json!({ "$lpg_type": t, "$value": v });
    let mut out = String::new();
    Ok(match d {
        Data::Value(v) => json_scalar(v)?,
        Data::Node(n) => {
            write_node(n, &mut out)?;
            tagged("NODE", out)
        }
        Data::Edge(e) => {
            write_edge(e, &mut out)?;
            tagged("RELATIONSHIP", out)
        }
        other => return Err(format!("no comparison of the content of {other:?}")),
    })
}

fn json_scalar(v: &Value) -> Result<J, String> {
    Ok(match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::from(*i),
        Value::Float(x) if x.is_finite() => J::from(*x),
        Value::String(s) => J::from(&**s),
        other => return Err(format!("no comparison of a column of the value {other:?}")),
    })
}

fn write_list<T>(
    items: &[T],
    out: &mut String,
    each: impl Fn(&T, &mut String) -> Result<(), String>,
) -> Result<(), String> {
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        each(x, out)?;
    }
    Ok(())
}

/// The element form of a property value (TS-21 Lexical forms).
fn write_value(v: &Value, out: &mut String) -> Result<(), String> {
    match v {
        Value::Null => out.push_str("NULL"),
        Value::Bool(b) => out.push_str(if *b { "TRUE" } else { "FALSE" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(x) => out.push_str(&float_text(*x)),
        Value::String(s) => crate::digest::quote(s, '\'', out),
        Value::List(l) => {
            out.push('[');
            write_list(l, out, write_value)?;
            out.push(']');
        }
        other => {
            return Err(format!(
                "no comparison of a property of the value {other:?}"
            ));
        }
    }
    Ok(())
}

fn write_properties(p: &[(Arc<str>, Data)], out: &mut String) -> Result<(), String> {
    out.push_str("RECORD {");
    write_list(p, out, |(k, v), out| {
        let bare = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        if k.bytes().all(bare) && !k.starts_with(|c: char| c.is_ascii_digit()) && !k.is_empty() {
            out.push_str(k);
        } else {
            crate::digest::quote(k, '`', out);
        }
        out.push_str(": ");
        match v {
            Data::Value(v) => write_value(v, out),
            other => Err(format!("a property that lpg does not have: {other:?}")),
        }
    })?;
    out.push('}');
    Ok(())
}

fn write_node(n: &Node, out: &mut String) -> Result<(), String> {
    out.push_str(&format!("RECORD {{id: {}, labels: [", n.element_id));
    write_list(&n.labels, out, |l, out| {
        crate::digest::quote(l, '\'', out);
        Ok(())
    })?;
    out.push_str("], properties: ");
    write_properties(&n.properties, out)?;
    out.push('}');
    Ok(())
}

fn write_edge(e: &Edge, out: &mut String) -> Result<(), String> {
    out.push_str(&format!("RECORD {{id: {}, type: ", e.element_id));
    crate::digest::quote(&e.kind, '\'', out);
    out.push_str(&format!(
        ", start: {}, end: {}, properties: ",
        e.start.1, e.end.1
    ));
    write_properties(&e.properties, out)?;
    out.push('}');
    Ok(())
}

// ---------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------

/// A read, its identity in the checks, and what it must return.
#[derive(Clone)]
struct Read {
    /// The type and its parameters, or the category of the task file.
    name: String,
    gql: String,
    params: Parameters,
    expected: Option<String>,
}

/// Where a slow reader stops, and what it measured there.
struct Slow {
    rows: u64,
    pause: Duration,
    /// Live heap bytes when the statement began, and the most above them
    /// at a stop.
    start: u64,
    most: u64,
    stops: u64,
}

impl Slow {
    async fn row(&mut self, rows: u64) {
        if rows.is_multiple_of(self.rows) {
            tokio::time::sleep(self.pause).await;
            self.stops += 1;
            let live = crate::probes::alloc::live_bytes();
            self.most = self.most.max(live.saturating_sub(self.start));
        }
    }
}

/// The time left to the task's deadline, if it has one.
fn time_left() -> Option<Duration> {
    super::deadline()
        .map(|d| Duration::from_nanos(d.saturating_sub(crate::probes::mono_ns()).max(1_000_000)))
}

/// Runs `q` on `link` to its last row, which `slow` delays.
async fn read(
    link: &mut Link,
    q: &Read,
    sum: &mut Sum,
    mut slow: Option<&mut Slow>,
) -> Result<(), TaskError> {
    match link {
        Link::InProcess(s) => {
            let old = s.limits();
            if let Some(left) = time_left() {
                let time = Some(old.time.map_or(left, |t| t.min(left)));
                s.set_limits(lpg::Limits { time, ..old });
            }
            let r = async {
                let mut rows = s.execute(&q.gql, q.params.clone()).await?;
                while let Some(row) = rows.next().await? {
                    sum.values(&row);
                    if let Some(p) = &mut slow {
                        p.row(sum.rows).await;
                    }
                }
                Ok(())
            }
            .await;
            s.set_limits(old);
            r.map_err(|e: lpg::Error| lpg_err(&q.name, &e))
        }
        Link::Bolt(c) => {
            let options = TxOptions {
                timeout: time_left(),
                ..TxOptions::default()
            };
            let failed = |e: ClientError| client_err(&q.name, &e);
            let mut rows = c
                .client
                .run(&q.gql, &q.params, &options)
                .await
                .map_err(failed)?;
            let columns = rows.fields().to_vec();
            while let Some(row) = rows.next().await.map_err(failed)? {
                sum.data(&columns, &row)
                    .map_err(|e| fatal(format!("wrong result: {}: {e}", q.name)))?;
                if let Some(p) = &mut slow {
                    p.row(sum.rows).await;
                }
            }
            rows.summary().await.map_err(failed)?;
            Ok(())
        }
    }
}

impl Host {
    /// What the first use of `q` at data version `v0` finds (module
    /// documentation, Result checks).
    fn reference(
        &self,
        ctx: &TaskCtx<'_>,
        link: &mut Link,
        q: &Read,
        v0: u64,
    ) -> Result<Reference, TaskError> {
        let run = ctx.run;
        let key = key_of(q, v0);
        // Held to the end: another thread with the same statement waits for
        // its result instead of running it too.
        let mut known = lock(&self.references);
        if let Some(r) = known.get(&key) {
            return Ok(r.clone());
        }
        let db = database(run)?;
        let session = run
            .block_on(db.session(OWNER, None, None))
            .map_err(|e| lpg_err("open a session", &e))?;
        let mut here = Link::InProcess(session);
        let ordered = orders_rows(&q.gql);
        let mut sum = Sum::new(ordered);
        run.block_on(read(&mut here, q, &mut sum, None))?;
        let digest = sum.finish();
        if let Some(e) = &q.expected
            && !matches_expected(&digest, e)
        {
            return Err(fatal(format!(
                "wrong result: {}: expected {e}, got {digest} in process",
                q.name
            )));
        }
        let content = if matches!(link, Link::Bolt(_)) {
            let mut sum = Sum::new(ordered);
            run.block_on(read(link, q, &mut sum, None))?;
            if sum.content > 0 {
                let Link::InProcess(session) = &here else {
                    unreachable!("made above")
                };
                let mut again = Sum::new(ordered);
                again.text = Some(0);
                run.block_on(read(link, q, &mut again, None))?;
                let (rows, text) = export_hash(run, session, q)?;
                if (again.rows, again.text) != (rows, Some(text)) {
                    return Err(fatal(format!(
                        "wrong result: {}: the elements over Bolt are not those of lpg's export: \
                         {} rows with the sum of hashes {:016x}, and {rows} rows with {text:016x}",
                        q.name,
                        again.rows,
                        again.text.unwrap_or(0)
                    )));
                }
            }
            Some(sum.content)
        } else {
            None
        };
        let r = Reference { digest, content };
        if run.ext().stable_since(v0) {
            ctx.check(&key, &r.digest)?;
            known.insert(key, r.clone());
        }
        Ok(r)
    }
}

/// The rows of lpg's JSON Lines export of `q`, and the sum of the hashes
/// of their texts.
fn export_hash(run: &PerfRunData, s: &Session, q: &Read) -> Result<(u64, u64), TaskError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = super::ingest::inputs_dir(run)?.join(format!(
        "bolt-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| fatal(format!("create {}: {e}", dir.display())))?;
    let scope = lpg::ExportScope::Query {
        gql: q.gql.clone(),
        parameters: q.params.clone(),
    };
    let r = run
        .block_on(s.export(scope, lpg::Format::JsonLines, &dir, &["rows.jsonl"]))
        .map_err(|e| lpg_err(&format!("export {}", q.name), &e))
        .and_then(|_| {
            let bad = |e: &dyn std::fmt::Display| fatal(format!("the export of {}: {e}", q.name));
            let f = std::fs::File::open(dir.join("rows.jsonl")).map_err(|e| bad(&e))?;
            let (mut rows, mut sum) = (0, 0u64);
            for l in io::BufReader::new(f).lines() {
                let l = l.map_err(|e| bad(&e))?;
                let row: J = serde_json::from_str(&l).map_err(|e| bad(&e))?;
                rows += 1;
                sum = sum.wrapping_add(text_hash(&row));
            }
            Ok((rows, sum))
        });
    let _ = std::fs::remove_dir_all(&dir);
    r
}

fn key_of(q: &Read, v0: u64) -> String {
    format!("bolt | {} | {} {:?} | data v{v0}", q.name, q.gql, q.params)
}

/// The statement of `category` in the task file that `property` names.
fn entry_of(run: &PerfRunData, property: &str, category: &str) -> Result<Entry, TaskError> {
    let file = run
        .config()
        .get_str(property)
        .map(str::to_owned)
        .ok_or_else(|| fatal(format!("the property {property} is not set")))?;
    let path = run.base_dir().join(file);
    let bad = |e: String| fatal(format!("{}: {e}", path.display()));
    let text = std::fs::read_to_string(&path).map_err(|e| bad(e.to_string()))?;
    query_maker::parse_tasks(&text)
        .map_err(bad)?
        .into_iter()
        .find(|e| e.category == category)
        .ok_or_else(|| bad(format!("no category {category}")))
}

/// The reads of one type of `BoltSnb`, and the position in their order.
struct Sampled {
    reads: Arc<Vec<Read>>,
    order: Vec<usize>,
    pos: usize,
    forever: bool,
}

impl Sampled {
    fn new(ctx: &TaskCtx<'_>, ty: &str) -> Result<Sampled, TaskError> {
        let run = ctx.run;
        let host = host(run)?;
        let mut known = lock(&host.sampled);
        let reads = if let Some(r) = known.get(ty) {
            Arc::clone(r)
        } else {
            let property = format!("tasks.sample.{ty}");
            let query = run
                .config()
                .get_str(&property)
                .map(str::to_owned)
                .ok_or_else(|| fatal(format!("the property {property} is not set")))?;
            let entry = entry_of(run, "snb.tasks.file", ty)?;
            let all = query_maker::sample(run, &query)
                .map_err(fatal)?
                .into_iter()
                .map(|params| Query {
                    category: ty.to_owned(),
                    gql: entry.gql.clone(),
                    params,
                    line: entry.line,
                    expected: None,
                })
                .collect();
            let n = super::prop_usize(run, "tasks.per.category")?;
            let reads: Vec<Read> = query_maker::select(all, n, run.static_seed()?)
                .into_iter()
                .map(|q| Read {
                    name: format!("{ty} {:?}", q.params),
                    gql: q.gql,
                    params: q.params,
                    expected: None,
                })
                .collect();
            if reads.is_empty() {
                return Err(fatal(format!("{property} returned no row")));
            }
            let reads = Arc::new(reads);
            known.insert(ty.to_owned(), Arc::clone(&reads));
            reads
        };
        let bad = |e: crate::config::ConfigError| fatal(e.to_string());
        let cfg = run.config();
        let repeat = cfg.get("task.repeat.count", 20).map_err(bad)?;
        let forever = cfg.get("source.forever", true).map_err(bad)?;
        let seed = crate::seeds::stream_seed(run.seed(), "tasks/run");
        Ok(Sampled {
            order: query_maker::order(reads.len(), repeat, seed),
            reads,
            pos: 0,
            forever,
        })
    }

    fn next(&mut self) -> Result<Read, TaskError> {
        if self.pos >= self.order.len() {
            if !self.forever || self.order.is_empty() {
                return Err(TaskError::NoMoreData);
            }
            self.pos = 0;
        }
        self.pos += 1;
        Ok(self.reads[self.order[self.pos - 1]].clone())
    }
}

/// Where the statements of a task come from.
enum Source {
    Snb(OpType, Option<Sampled>),
    File(String, Option<Read>),
}

impl Source {
    fn next(&mut self, ctx: &TaskCtx<'_>) -> Result<Read, TaskError> {
        match self {
            Source::Snb(ty, sampled) => match sampled {
                Some(s) => s.next(),
                None => sampled.insert(Sampled::new(ctx, &ty.code())?).next(),
            },
            Source::File(category, read) => {
                if let Some(q) = read {
                    return Ok(q.clone());
                }
                let entry = entry_of(ctx.run, "bolt.tasks.file", category)?;
                let expected =
                    query_maker::Expectations::new(ctx.run).of(&entry, &Parameters::new())?;
                Ok(read
                    .insert(Read {
                        name: entry.category,
                        gql: entry.gql,
                        params: Parameters::new(),
                        expected,
                    })
                    .clone())
            }
        }
    }

    fn category(&self) -> String {
        match self {
            Source::Snb(ty, _) => ty.code(),
            Source::File(c, _) => c.clone(),
        }
    }

    fn fresh(&self) -> Source {
        match self {
            Source::Snb(ty, _) => Source::Snb(*ty, None),
            Source::File(c, _) => Source::File(c.clone(), None),
        }
    }
}

/// The options of `BoltSlowRead`.
#[derive(Clone, Copy)]
struct SlowSpec {
    rows: u64,
    pause: Duration,
    bound: u64,
}

/// A read prepared in `setup`.
struct Prepared {
    link: Link,
    read: Read,
    reference: Reference,
    v0: u64,
}

/// `BoltSnb`, `BoltQuery` and `BoltSlowRead`.
struct ReadTask {
    name: &'static str,
    source: Source,
    slow: Option<SlowSpec>,
    next: Option<Prepared>,
    /// The link after the run, and whether its statement failed.
    back: Option<(Link, bool)>,
}

/// Records what crossed `link` since `before`; the bytes the client
/// received.
fn record_transport(ctx: &TaskCtx<'_>, link: &Link, before: [[u64; 4]; 2]) -> u64 {
    const NAMES: [[&str; 4]; 2] = [
        [
            "bolt.client.reads",
            "bolt.client.read_bytes",
            "bolt.client.writes",
            "bolt.client.write_bytes",
        ],
        [
            "bolt.server.reads",
            "bolt.server.read_bytes",
            "bolt.server.writes",
            "bolt.server.write_bytes",
        ],
    ];
    let now = transport_counts(link);
    for ((names, now), before) in NAMES.iter().zip(&now).zip(&before) {
        for ((name, now), before) in names.iter().zip(now).zip(before) {
            #[allow(clippy::cast_precision_loss)]
            if matches!(link, Link::Bolt(_)) {
                crate::ext::record(ctx, name, (now - before) as f64);
            }
        }
    }
    now[0][1] - before[0][1]
}

fn transport_counts(link: &Link) -> [[u64; 4]; 2] {
    match link {
        Link::InProcess(_) => [[0; 4]; 2],
        Link::Bolt(c) => [c.counts[0].now(), c.counts[1].now()],
    }
}

impl ReadTask {
    fn checked(
        &self,
        ctx: &TaskCtx<'_>,
        p: &Prepared,
        sum: &Sum,
        slow: Option<&Slow>,
        before: [[u64; 4]; 2],
    ) -> Result<(), TaskError> {
        let ext = ctx.run.ext();
        let received = record_transport(ctx, &p.link, before);
        if ext.stable_since(p.v0) {
            ctx.check(&key_of(&p.read, p.v0), &sum.finish())?;
            if p.reference.content.is_some_and(|c| c != sum.content) {
                return Err(fatal(format!(
                    "wrong result: {}: {} labels and properties received, {:?} in the checked run",
                    p.read.name, sum.content, p.reference.content
                )));
            }
            ext.count_read(self.name, ReadCheck::Checked);
        } else {
            crate::ext::record(ctx, "unchecked", 1.0);
            ext.count_read(self.name, ReadCheck::SkippedWrite);
        }
        let (Some(s), Some(spec)) = (slow, self.slow) else {
            return Ok(());
        };
        #[allow(clippy::cast_precision_loss)]
        {
            crate::ext::record(ctx, "bolt.slow.live_bytes", s.most as f64);
            crate::ext::record(ctx, "bolt.slow.stops", s.stops as f64);
        }
        if s.stops == 0 || (received < 4 * spec.bound && matches!(p.link, Link::Bolt(_))) {
            return Err(fatal(format!(
                "BoltSlowRead: the result is too small to show a bound of {} bytes: {received} \
                 bytes received, {} stops",
                spec.bound, s.stops
            )));
        }
        if s.most > spec.bound {
            return Err(fatal(format!(
                "BoltSlowRead: {} live heap bytes above the start while the reader was slow, the \
                 bound is {}",
                s.most, spec.bound
            )));
        }
        Ok(())
    }
}

impl PerfTask for ReadTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let run = ctx.run;
        let host = host(run)?;
        let read = self.source.next(ctx)?;
        ctx.set_label(&self.source.category(), &read.name);
        let v0 = run.ext().data_version();
        let mut link = host.take(run)?;
        let reference = host.reference(ctx, &mut link, &read, v0)?;
        if self.slow.is_some() {
            host.give(run, link, false);
            // One `PULL` for the whole result: only the transport and the
            // server's limits hold it back.
            link = host.link(run, std::num::NonZeroU32::MAX)?;
        }
        self.next = Some(Prepared {
            link,
            read,
            reference,
            v0,
        });
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let mut p = self.next.take().ok_or_else(|| fatal("setup did not run"))?;
        let before = transport_counts(&p.link);
        let mut sum = Sum::new(orders_rows(&p.read.gql));
        let mut slow = self.slow.map(|s| Slow {
            rows: s.rows,
            pause: s.pause,
            start: crate::probes::alloc::live_bytes(),
            most: 0,
            stops: 0,
        });
        let r = ctx
            .run
            .block_on(read(&mut p.link, &p.read, &mut sum, slow.as_mut()));
        let r = r.and_then(|()| self.checked(ctx, &p, &sum, slow.as_ref(), before));
        self.back = Some((p.link, r.is_err()));
        r?;
        Ok(match self.source {
            Source::Snb(..) => 1,
            Source::File(..) => sum.rows,
        })
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if let Some((link, failed)) = self.back.take() {
            // A slow reader's own connection asks for other batches.
            if self.slow.is_none() {
                host(ctx.run)?.give(ctx.run, link, failed);
            }
        }
        self.next = None;
        Ok(())
    }

    fn check_items(&self) -> Vec<CheckItem> {
        let item = |property, category, params| {
            vec![CheckItem::TaskFile {
                property,
                default: None,
                file: None,
                category: Some(category),
                params,
            }]
        };
        match &self.source {
            Source::Snb(ty, _) => item("snb.tasks.file", ty.code(), TaskParams::QueryMaker),
            Source::File(c, _) => item("bolt.tasks.file", c.clone(), TaskParams::Unbound),
        }
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(ReadTask {
            name: self.name,
            source: self.source.fresh(),
            slow: self.slow,
            next: None,
            back: None,
        })
    }
}

/// A transaction over Bolt that runs the statements of an update.
struct BoltTransaction<'c>(lpg::bolt::Transaction<'c, Counted>);

impl Statements for BoltTransaction<'_> {
    async fn run(&mut self, gql: &str, p: &Parameters) -> Result<(u64, lpg::Counters), String> {
        let text = |e: ClientError| client_text(&e);
        let mut records = self.0.run(gql, p).await.map_err(text)?;
        let mut rows = 0;
        while records.next().await.map_err(text)?.is_some() {
            rows += 1;
        }
        Ok((rows, records.summary().await.map_err(text)?.counters()))
    }
}

/// A write prepared in `setup`.
enum Write {
    Update(NextEvent),
    Insert(Parameters),
}

/// `BoltUpdate` and `BoltInsert`.
struct WriteTask {
    insert: bool,
    next: Option<(Link, Write)>,
    back: Option<(Link, bool)>,
}

impl WriteTask {
    async fn update(link: &mut Link, plan: &UpdatePlan<'_>, what: &str) -> Result<(), TaskError> {
        match link {
            Link::InProcess(s) => {
                let failed = |e: lpg::Error| lpg_err(what, &e);
                let mut tx = s
                    .begin(lpg::TransactionOptions::default())
                    .await
                    .map_err(failed)?;
                if let Err(e) = plan.run(&mut tx).await {
                    let _ = tx.rollback().await;
                    return Err(update_error(what, &e));
                }
                tx.commit().await.map_err(failed)
            }
            Link::Bolt(c) => {
                let failed = |e: ClientError| client_err(what, &e);
                let tx = c
                    .client
                    .begin(&TxOptions::default())
                    .await
                    .map_err(failed)?;
                let mut tx = BoltTransaction(tx);
                if let Err(e) = plan.run(&mut tx).await {
                    let _ = tx.0.rollback().await;
                    return Err(update_error(what, &e));
                }
                tx.0.commit().await.map_err(failed)?;
                Ok(())
            }
        }
    }

    async fn insert(link: &mut Link, params: Parameters) -> Result<(), TaskError> {
        let counters = match link {
            Link::InProcess(s) => {
                let failed = |e: lpg::Error| lpg_err("BoltInsert", &e);
                let mut r = s.execute(INSERT, params).await.map_err(failed)?;
                while r.next().await.map_err(failed)?.is_some() {}
                r.summary().map(|s| s.counters).unwrap_or_default()
            }
            Link::Bolt(c) => {
                let failed = |e: ClientError| client_err("BoltInsert", &e);
                let mut r = c
                    .client
                    .run(INSERT, &params, &TxOptions::default())
                    .await
                    .map_err(failed)?;
                while r.next().await.map_err(failed)?.is_some() {}
                r.summary().await.map_err(failed)?.counters()
            }
        };
        let got = (
            counters.nodes_created,
            counters.properties_set,
            counters.edges_created,
        );
        if got != (1, 2, 0) {
            return Err(fatal(format!(
                "wrong result: BoltInsert: (nodes, properties, edges) written {got:?}, expected \
                 (1, 2, 0)"
            )));
        }
        Ok(())
    }
}

impl PerfTask for WriteTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let run = ctx.run;
        let host = host(run)?;
        let write = if self.insert {
            let id = host.inserted.fetch_add(1, Ordering::Relaxed);
            // 100 bytes of text that differ in each node.
            let text = format!("{id:0100}");
            Write::Insert(Parameters::from([
                ("id".to_owned(), Value::Int(id.cast_signed())),
                ("text".to_owned(), Value::string(&text)),
            ]))
        } else {
            let e = NextEvent::take(run)?;
            let code = e.event().0.code();
            ctx.set_label(&code, &code);
            Write::Update(e)
        };
        self.next = Some((host.take(run)?, write));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (mut link, write) = self.next.take().ok_or_else(|| fatal("setup did not run"))?;
        let before = transport_counts(&link);
        let run = ctx.run;
        let r = {
            let _write = run.ext().write_guard();
            match write {
                Write::Insert(p) => run.block_on(WriteTask::insert(&mut link, p)),
                Write::Update(e) => {
                    let (ty, op) = e.event();
                    let what = e.what();
                    UpdatePlan::new(&e.gql, *ty, op, &what)
                        .and_then(|plan| run.block_on(WriteTask::update(&mut link, &plan, &what)))
                }
            }
        };
        record_transport(ctx, &link, before);
        self.back = Some((link, r.is_err()));
        r.map(|()| 1)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if let Some((link, failed)) = self.back.take() {
            host(ctx.run)?.give(ctx.run, link, failed);
        }
        self.next = None;
        Ok(())
    }

    fn check_items(&self) -> Vec<CheckItem> {
        if self.insert {
            vec![CheckItem::Gql {
                what: "INSERT".to_owned(),
                text: INSERT.to_owned(),
                bind: true,
            }]
        } else {
            crate::workloads::snb::snb_check_items()
        }
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(WriteTask {
            insert: self.insert,
            next: None,
            back: None,
        })
    }
}

#[derive(Clone)]
struct OpenBolt;

impl PerfTask for OpenBolt {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        if lock(run.ext().bolt()).is_some() {
            return Err(fatal("OpenBolt: a Bolt host is already open"));
        }
        let n: u64 = run
            .config()
            .get("bolt.connections", 1)
            .map_err(|e| fatal(e.to_string()))?;
        let host = Host::open(run)?;
        for _ in 0..n {
            let l = host.link(run, host.fetch)?;
            lock(&host.free).push(l);
        }
        *lock(run.ext().bolt()) = Some(Arc::new(host));
        Ok(n)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct CloseBolt;

impl PerfTask for CloseBolt {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        close_host(ctx.run)?.ok_or_else(|| fatal("CloseBolt: no Bolt host"))
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// The one category of a task's parameters, and the named ones.
fn category(s: &TaskSpec) -> Result<(String, BTreeMap<String, String>), String> {
    let (mut pos, named) = split_params(s.params.as_deref());
    match (pos.pop(), pos.is_empty()) {
        (Some(c), true) => Ok((c, named)),
        _ => Err("needs one category".to_owned()),
    }
}

/// Registers the Bolt tasks.
pub fn register(r: &mut Registry) {
    fn boxed(t: impl PerfTask + 'static) -> Box<dyn PerfTask> {
        Box::new(t)
    }
    fn reads(name: &'static str, source: Source, slow: Option<SlowSpec>) -> Box<dyn PerfTask> {
        boxed(ReadTask {
            name,
            source,
            slow,
            next: None,
            back: None,
        })
    }
    fn unnamed(named: &BTreeMap<String, String>) -> Result<(), String> {
        match named.keys().next() {
            None => Ok(()),
            Some(k) => Err(format!("unknown parameter {k}")),
        }
    }
    r.register("OpenBolt", |s: &TaskSpec| {
        no_params(s).map(|()| boxed(OpenBolt))
    });
    r.register("CloseBolt", |s: &TaskSpec| {
        no_params(s).map(|()| boxed(CloseBolt))
    });
    r.register("BoltSnb", |s: &TaskSpec| {
        let (c, named) = category(s)?;
        unnamed(&named)?;
        let ty = OpType::parse(&c)
            .filter(|t| t.translated_read())
            .ok_or_else(|| format!("{c:?} is not a translated LDBC SNB read"))?;
        Ok(reads("BoltSnb", Source::Snb(ty, None), None))
    });
    r.register("BoltQuery", |s: &TaskSpec| {
        let (c, named) = category(s)?;
        unnamed(&named)?;
        Ok(reads("BoltQuery", Source::File(c, None), None))
    });
    r.register("BoltSlowRead", |s: &TaskSpec| {
        let (c, mut named) = category(s)?;
        let rows = named.remove("rows").unwrap_or_else(|| "1000".to_owned());
        let rows = rows
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("rows={rows:?}: expected a number of at least 1"))?;
        let pause = parse_duration(named.remove("pause").as_deref().unwrap_or("5ms"))?;
        let bound = parse_bytes(named.remove("bound").as_deref().unwrap_or("8M"))?;
        unnamed(&named)?;
        let slow = SlowSpec { rows, pause, bound };
        Ok(reads("BoltSlowRead", Source::File(c, None), Some(slow)))
    });
    for (name, insert) in [("BoltUpdate", false), ("BoltInsert", true)] {
        r.register(name, move |s: &TaskSpec| {
            no_params(s)?;
            Ok(boxed(WriteTask {
                insert,
                next: None,
                back: None,
            }))
        });
    }
}

const _: () = assert!(
    matches!(GRAPH.as_bytes(), b"/public/lpg"),
    "INSERT names GRAPH"
);
