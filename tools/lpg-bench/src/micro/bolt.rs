//! Bolt micro-benchmarks (rmp #518): the wire layer of TS-22 through
//! `lpg::bench::bolt`, and whole exchanges between `lpg::bolt::Client` and
//! `lpg::bolt::Server` over a connection in memory. Compiled with the
//! feature `bolt` of this crate, which is on by default.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `bolt.encode` | encode one value of the kind `kind:` as the server sends it | the bytes are those of the PackStream and Bolt structure specifications ([`cases`]) |
//! | `bolt.decode` | decode those bytes as the client does | the value read is the one that was encoded |
//! | `bolt.frame` | one message of `bytes:` bytes to chunks | the chunks are built apart: 2 bytes of size per chunk of at most 65 535 bytes, and the empty chunk |
//! | `bolt.dechunk` | those chunks to the message, read `read:` bytes at a time | the digest of the message |
//! | `bolt.handshake` | the handshake of a client and a server, both in memory | version 6.1, from both sides |
//! | `bolt.connect` | connect, authenticate and close (`HELLO`, `LOGON`, `GOODBYE`) | the client's version, and one connection opened and closed per operation |
//! | `bolt.exchange` | one request and its answer on an open connection: `request:reset`, the state machine alone, or `request:run`, `RETURN 1` with its record and summary | the record, and the messages that the server's metrics count |
//!
//! The kinds are `null`, `bool`, `int`, `float`, `string`, `bytes`,
//! `list`, `map`, `date`, `local_time`, `zoned_time`, `local_datetime`,
//! `zoned_datetime`, `duration`, `point`, `node`, `edge` and `path`; and two
//! that no version of Bolt carries, sent as an `UnsupportedType` (rmp #599):
//! `graph`, a graph reference, and `int256`, an integer above INT64.

use std::hint::black_box;
use std::sync::Arc;

use lpg::auth::{Action, Authenticated, Authoriser, BoxFuture, Object};
use lpg::bench::bolt::{self as wire, Dechunker, Elements};
use lpg::bolt::{Auth, Client, Data, Edge, Node, Server, TxOptions};
use lpg::{Database, Parameters, Value};
use tokio::io::DuplexStream;

use super::queries::{OWNER, open};
use super::{Bench, Cx, Done, OrFail, Params, expect_eq, fnv, wrong};
use crate::task::TaskError;

/// The kinds of value, in the order of the module documentation.
const KINDS: [&str; 20] = [
    "null",
    "bool",
    "int",
    "float",
    "string",
    "bytes",
    "list",
    "map",
    "date",
    "local_time",
    "zoned_time",
    "local_datetime",
    "zoned_datetime",
    "duration",
    "point",
    "node",
    "edge",
    "path",
    "graph",
    "int256",
];

/// The bytes of the connection in memory, each way.
const PIPE: usize = 64 << 10;

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    fn boxed(b: Result<impl Bench + 'static, String>) -> Option<Result<Box<dyn Bench>, String>> {
        Some(b.map(|b| Box::new(b) as Box<dyn Bench>))
    }
    match name {
        "bolt.encode" => boxed(Codec::new(false, p)),
        "bolt.decode" => boxed(Codec::new(true, p)),
        "bolt.frame" => boxed(Framing::new(false, p)),
        "bolt.dechunk" => boxed(Framing::new(true, p)),
        "bolt.handshake" => boxed(Ok(Handshake)),
        "bolt.connect" => boxed(Ok(Exchange::new(Request::Connect))),
        "bolt.exchange" => boxed(p.choice("request", &["reset", "run"], "run").map(|r| {
            Exchange::new(if r == "run" {
                Request::Run
            } else {
                Request::Reset
            })
        })),
        _ => None,
    }
}

/// A value, the elements it names, and the bytes that the specifications
/// give for it.
struct Case {
    value: Value,
    elements: Elements,
    bytes: Vec<u8>,
}

fn name(s: &str) -> Arc<str> {
    Arc::from(s)
}

/// The PackStream form of a string below 16 bytes: `80` + length.
fn tiny(s: &str) -> Vec<u8> {
    let n = u8::try_from(s.len()).unwrap_or(u8::MAX);
    assert!(n < 16, "a string of a test case");
    [&[0x80 | n], s.as_bytes()].concat()
}

/// The PackStream form of an INT_64: `CB` and 8 bytes, most significant
/// first.
fn int64(n: i64) -> Vec<u8> {
    [&[0xCB][..], &n.to_be_bytes()].concat()
}

/// The PackStream form of a float: `C1` and its IEEE 754 bits.
fn float64(x: f64) -> Vec<u8> {
    [&[0xC1][..], &x.to_be_bytes()].concat()
}

/// The value of `kind` with its bytes, written here from the PackStream
/// and Bolt structure specifications
/// (<https://neo4j.com/docs/bolt/current/packstream/>,
/// <https://neo4j.com/docs/bolt/current/bolt/structure-semantics/>), never
/// from the encoder's output.
fn cases(kind: &str) -> Result<Case, String> {
    use jiff::civil::{date, time};
    let jiff = |e: jiff::Error| e.to_string();
    let mut elements = Elements::default();
    // 2024-02-29T12:34:56.000000789: 19 782 days after 1970-01-01, and
    // 45 296 s after midnight.
    let (day, clock) = (date(2024, 2, 29), time(12, 34, 56, 789));
    const DAYS: i64 = 19_782;
    const CLOCK: i64 = 45_296;
    let nanos = CLOCK * 1_000_000_000 + 789;
    let text = "The quick brown fox jumps over the lazy dog";
    let (value, bytes) = match kind {
        "null" => (Value::Null, vec![0xC0]),
        "bool" => (Value::Bool(true), vec![0xC3]),
        "int" => (Value::Int(1_234_567), vec![0xCA, 0x00, 0x12, 0xD6, 0x87]),
        "float" => (Value::Float(1.1), float64(1.1)),
        // STRING_8: 43 bytes.
        "string" => (
            Value::string(text),
            [&[0xD0, 43][..], text.as_bytes()].concat(),
        ),
        // BYTES_8: 32 bytes.
        "bytes" => (
            Value::Bytes(Arc::from([7u8; 32])),
            [&[0xCC, 32][..], &[7; 32]].concat(),
        ),
        // LIST_8 of 20 small integers.
        "list" => (
            Value::List((0..20).map(Value::Int).collect()),
            [0xD4, 20].into_iter().chain(0..20).collect(),
        ),
        // A dictionary of 3 entries.
        "map" => (
            Value::Record(
                vec![
                    (name("id"), Value::Int(1)),
                    (name("name"), Value::string("lpg")),
                    (name("ok"), Value::Bool(false)),
                ]
                .into(),
            ),
            [
                &[0xA3][..],
                &tiny("id"),
                &[1],
                &tiny("name"),
                &tiny("lpg"),
                &tiny("ok"),
                &[0xC2],
            ]
            .concat(),
        ),
        // Date: tag 44, days; 19 782 is INT_16 4D46.
        "date" => (Value::Date(day), vec![0xB1, 0x44, 0xC9, 0x4D, 0x46]),
        // LocalTime: tag 74, nanoseconds of the day.
        "local_time" => (
            Value::LocalTime(clock),
            [&[0xB1, 0x74][..], &int64(nanos)].concat(),
        ),
        // Time: tag 54, nanoseconds of the day, offset; 3 600 is INT_16
        // 0E10.
        "zoned_time" => (
            lpg::bench::values::zoned_time(clock, 3_600).ok_or("no zoned time")?,
            [&[0xB2, 0x54][..], &int64(nanos), &[0xC9, 0x0E, 0x10]].concat(),
        ),
        // LocalDateTime: tag 64, seconds, nanoseconds (789 is INT_16
        // 0315). The seconds, 1 709 210 096, are INT_32.
        "local_datetime" => {
            let seconds = i32::try_from(DAYS * 86_400 + CLOCK).map_err(|e| e.to_string())?;
            (
                Value::LocalDateTime(day.to_datetime(clock)),
                [
                    &[0xB2, 0x64, 0xCA][..],
                    &seconds.to_be_bytes(),
                    &[0xC9, 0x03, 0x15],
                ]
                .concat(),
            )
        }
        // DateTime: tag 49, seconds of the UTC instant, nanoseconds,
        // offset. The local time is an hour later than the instant.
        "zoned_datetime" => {
            let seconds =
                i32::try_from(DAYS * 86_400 + CLOCK - 3_600).map_err(|e| e.to_string())?;
            let instant = jiff::Timestamp::new(i64::from(seconds), 789).map_err(jiff)?;
            let offset = jiff::tz::Offset::from_seconds(3_600).map_err(jiff)?;
            (
                lpg::bench::values::zoned_datetime(instant, offset),
                [
                    &[0xB3, 0x49, 0xCA][..],
                    &seconds.to_be_bytes(),
                    &[0xC9, 0x03, 0x15, 0xC9, 0x0E, 0x10],
                ]
                .concat(),
            )
        }
        // Duration: tag 45, months, days, seconds, nanoseconds; 14, 3,
        // 4 000 (INT_16 0FA0), 5.
        "duration" => (
            Value::Duration(Box::new(
                lpg::IsoDuration::new(14, 3, 4_000, 5).ok_or("no duration")?,
            )),
            vec![0xB4, 0x45, 14, 3, 0xC9, 0x0F, 0xA0, 5],
        ),
        // Point2D: tag 58, SRID (4 326 is INT_16 10E6), x, y.
        "point" => (
            Value::Point(Box::new(
                lpg::Point::new(lpg::Srid::Wgs84_2D, &[12.5, 55.75]).ok_or("no point")?,
            )),
            [
                &[0xB3, 0x58, 0xC9, 0x10, 0xE6][..],
                &float64(12.5),
                &float64(55.75),
            ]
            .concat(),
        ),
        // UnsupportedType: tag 3F, the type's name, the lowest version that
        // carries it (none does: lpg sends 255, INT_16 00FF, for both parts),
        // and a dictionary with a message.
        "graph" | "int256" => {
            let (value, name, message) = if kind == "graph" {
                (Value::Graph(7), "GRAPH", "a graph reference")
            } else {
                let n = Value::integer("170141183460469231731687303715884105728");
                let what = "an integer outside the 64-bit range";
                (n.ok_or("no integer")?, "INTEGER", what)
            };
            let length = u8::try_from(message.len()).map_err(|e| e.to_string())?;
            let bytes = [
                &[0xB4, 0x3F][..],
                &tiny(name),
                &[0xC9, 0x00, 0xFF, 0xC9, 0x00, 0xFF, 0xA1],
                &tiny("message"),
                &[0xD0, length],
                message.as_bytes(),
            ]
            .concat();
            (value, bytes)
        }
        "node" | "edge" | "path" => {
            let person = |id: u64, who: &str| {
                (
                    id,
                    vec![name("Person")],
                    vec![
                        (name("id"), Value::Int(id.cast_signed())),
                        (name("firstName"), Value::string(who)),
                    ],
                )
            };
            elements.nodes = vec![person(12, "Ada"), person(13, "Grace")];
            elements.edges = vec![(
                7,
                name("KNOWS"),
                12,
                13,
                vec![(name("since"), Value::Int(9))],
            )];
            // Node: tag 4E, id, labels, properties, element_id.
            let node = |id: u8, who: &str| {
                [
                    &[0xB4, 0x4E, id, 0x91][..],
                    &tiny("Person"),
                    &[0xA2],
                    &tiny("id"),
                    &[id],
                    &tiny("firstName"),
                    &tiny(who),
                    &tiny(&id.to_string()),
                ]
                .concat()
            };
            let since = [&[0xA1][..], &tiny("since"), &[9]].concat();
            match kind {
                "node" => (Value::Node(12), node(12, "Ada")),
                // Relationship: tag 52, id, start, end, type, properties,
                // and the three element ids.
                "edge" => (
                    Value::Edge(7),
                    [
                        &[0xB8, 0x52, 7, 12, 13][..],
                        &tiny("KNOWS"),
                        &since,
                        &tiny("7"),
                        &tiny("12"),
                        &tiny("13"),
                    ]
                    .concat(),
                ),
                // Path: tag 50, the nodes, the unbound relationships (tag
                // 72: id, type, properties, element_id), the indices.
                _ => (
                    Value::Path(vec![12, 7, 13].into()),
                    [
                        &[0xB3, 0x50, 0x92][..],
                        &node(12, "Ada"),
                        &node(13, "Grace"),
                        &[0x91, 0xB4, 0x72, 7],
                        &tiny("KNOWS"),
                        &since,
                        &tiny("7"),
                        &[0x92, 1, 1],
                    ]
                    .concat(),
                ),
            }
        }
        k => return Err(format!("unknown kind of value {k:?}")),
    };
    Ok(Case {
        value,
        elements,
        bytes,
    })
}

/// Whether `got` is what a client must read of `value`: the value itself,
/// or an element with its content.
fn reads_as(got: &Data, value: &Value, elements: &Elements) -> bool {
    let props = |got: &[(Arc<str>, Data)], want: &[(Arc<str>, Value)]| {
        got.len() == want.len()
            && got
                .iter()
                .zip(want)
                .all(|(g, w)| g.0 == w.0 && g.1 == Data::Value(w.1.clone()))
    };
    let node = |got: &Node, id: u64| {
        elements.nodes.iter().any(|(n, labels, p)| {
            *n == id
                && got.id == id.cast_signed()
                && *got.element_id == *id.to_string()
                && got.labels == *labels
                && props(&got.properties, p)
        })
    };
    let end = |id: u64| (id.cast_signed(), name(&id.to_string()));
    let edge = |got: &Edge, id: u64| {
        elements.edges.iter().any(|(n, kind, start, to, p)| {
            *n == id
                && got.id == id.cast_signed()
                && *got.element_id == *id.to_string()
                && got.kind == *kind
                && got.start == end(*start)
                && got.end == end(*to)
                && props(&got.properties, p)
        })
    };
    match (got, value) {
        (Data::Node(n), Value::Node(id)) => node(n, *id),
        (Data::Edge(e), Value::Edge(id)) => edge(e, *id),
        // The case's path is one edge followed forwards.
        (Data::Path(p), Value::Path(ids)) => {
            matches!(&p.nodes[..], [a, b] if node(a, ids[0]) && node(b, ids[2]))
                && matches!(&p.edges[..], [e] if edge(e, ids[1]))
                && matches!(&p.steps[..], [s] if (s.edge, s.forward, s.node) == (0, true, 1))
        }
        (Data::Unsupported(u), Value::Graph(_)) => &*u.name == "GRAPH",
        (Data::Unsupported(u), Value::Numeric(_)) => &*u.name == "INTEGER",
        (got, value) => *got == Data::Value(value.clone()),
    }
}

/// `bolt.encode` and `bolt.decode`.
struct Codec {
    decode: bool,
    kind: &'static str,
    case: Option<Case>,
    out: Vec<u8>,
}

impl Codec {
    fn new(decode: bool, p: &mut Params) -> Result<Codec, String> {
        Ok(Codec {
            decode,
            kind: p.choice("kind", &KINDS, "int")?,
            case: None,
            out: Vec::new(),
        })
    }

    fn case(&self) -> Result<&Case, TaskError> {
        self.case
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn check(&self) -> Result<(), TaskError> {
        let c = self.case()?;
        let mut out = Vec::new();
        wire::encode(&mut out, &c.value, &c.elements).or_fail("encode")?;
        expect_eq(self.kind, &out, &c.bytes)?;
        let back = wire::decode(&c.bytes).or_fail("decode")?;
        if reads_as(&back, &c.value, &c.elements) {
            Ok(())
        } else {
            Err(wrong(format!("{}: decoded {back:?}", self.kind)))
        }
    }
}

impl Bench for Codec {
    fn prepare(&mut self, _: &Cx<'_>) -> Result<String, TaskError> {
        let case = cases(self.kind).map_err(TaskError::Fatal)?;
        let text = format!(
            "{}: {} bytes, digest {:016x}",
            self.kind,
            case.bytes.len(),
            fnv(&case.bytes)
        );
        self.case = Some(case);
        self.check()?;
        Ok(text)
    }

    fn run(&mut self, _: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let mut bytes = 0u64;
        let mut out = std::mem::take(&mut self.out);
        let c = self.case()?;
        for _ in 0..batch {
            if self.decode {
                black_box(wire::decode(black_box(&c.bytes)).or_fail("decode")?);
                bytes += c.bytes.len() as u64;
            } else {
                out.clear();
                wire::encode(&mut out, black_box(&c.value), &c.elements).or_fail("encode")?;
                bytes += black_box(&out).len() as u64;
            }
        }
        self.out = out;
        Ok(Done {
            ops: batch,
            result: bytes,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        let want = batch * self.case()?.bytes.len() as u64;
        expect_eq("bytes encoded or decoded", done.result, want)?;
        self.check()
    }

    fn reusable(&self) -> bool {
        // A batch reads the case; it changes only its output buffer.
        true
    }
}

/// `bolt.frame` and `bolt.dechunk`.
struct Framing {
    dechunk: bool,
    read: usize,
    message: Vec<u8>,
    chunks: Vec<u8>,
    out: Vec<u8>,
    reader: Dechunker,
}

impl Framing {
    fn new(dechunk: bool, p: &mut Params) -> Result<Framing, String> {
        let bytes: usize = p.get("bytes", 100)?;
        // The client reads 16 KiB at once (`src/bolt/client/link.rs`).
        let read: usize = if dechunk { p.get("read", 16 << 10)? } else { 1 };
        if bytes == 0 || read == 0 {
            return Err("bytes and read must be at least 1".to_owned());
        }
        Ok(Framing {
            dechunk,
            read,
            message: (0..bytes)
                .map(|i| u8::try_from(i % 251).unwrap_or(0))
                .collect(),
            chunks: Vec::new(),
            out: Vec::new(),
            reader: Dechunker::default(),
        })
    }
}

impl Bench for Framing {
    fn prepare(&mut self, _: &Cx<'_>) -> Result<String, TaskError> {
        // Bolt, "Chunking": a chunk is its size, 2 bytes, most significant
        // first, and its bytes; an empty chunk ends the message.
        for c in self.message.chunks(0xFFFF) {
            let n = u16::try_from(c.len()).unwrap_or(0);
            self.chunks.extend(n.to_be_bytes());
            self.chunks.extend(c);
        }
        self.chunks.extend([0, 0]);
        let mut out = Vec::new();
        wire::frame(&self.message, &mut out);
        expect_eq("chunks", fnv(&out), fnv(&self.chunks))?;
        let (mut n, mut same) = (0, true);
        for part in self.chunks.chunks(self.read) {
            self.reader
                .read(part, |m| {
                    n += 1;
                    same &= m == self.message;
                })
                .or_fail("dechunk")?;
        }
        expect_eq("messages read, all equal", (n, same), (1, true))?;
        Ok(format!(
            "{} bytes in {} bytes of chunks, digest {:016x}",
            self.message.len(),
            self.chunks.len(),
            fnv(&self.chunks)
        ))
    }

    fn run(&mut self, _: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let mut bytes = 0u64;
        for _ in 0..batch {
            if self.dechunk {
                for part in black_box(&self.chunks).chunks(self.read) {
                    self.reader
                        .read(part, |m| bytes += black_box(m).len() as u64)
                        .or_fail("dechunk")?;
                }
            } else {
                self.out.clear();
                wire::frame(black_box(&self.message), &mut self.out);
                bytes += black_box(&self.out).len() as u64;
            }
        }
        Ok(Done {
            ops: batch,
            result: bytes,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        let one = if self.dechunk {
            self.message.len()
        } else {
            expect_eq("the last chunks", fnv(&self.out), fnv(&self.chunks))?;
            self.chunks.len()
        };
        expect_eq("bytes", done.result, batch * one as u64)
    }

    fn reusable(&self) -> bool {
        false
    }
}

/// `bolt.handshake`.
struct Handshake;

impl Bench for Handshake {
    fn prepare(&mut self, _: &Cx<'_>) -> Result<String, TaskError> {
        let ((major, minor), up, down) = wire::shake_hands().or_fail("handshake")?;
        expect_eq("the version", (major, minor), (6, 1))?;
        // What the client and the server sent.
        Ok(format!("{major}.{minor}, {up} and {down} bytes"))
    }

    fn run(&mut self, _: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let mut versions = 0u64;
        for _ in 0..batch {
            let ((major, minor), ..) = black_box(wire::shake_hands().or_fail("handshake")?);
            versions += u64::from(major) << 8 | u64::from(minor);
        }
        Ok(Done {
            ops: batch,
            result: versions,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq("versions", done.result, batch * (6 << 8 | 1))
    }
}

/// Accepts every client as the owner, and every action.
pub(crate) struct AnyClient(pub(crate) &'static str);

impl Authoriser for AnyClient {
    fn authenticate<'a>(
        &'a self,
        _scheme: &'a str,
        _credentials: &'a str,
    ) -> BoxFuture<'a, Option<Authenticated>> {
        let who = Authenticated {
            principal: self.0.to_owned(),
            home_schema: None,
            home_graph: None,
        };
        Box::pin(std::future::ready(Some(who)))
    }

    fn authorise<'a>(
        &'a self,
        _principal: &'a str,
        _action: Action,
        _object: &'a Object,
        _owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(crate::tasks::Allowed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Connect,
    Reset,
    Run,
}

/// `bolt.connect` and `bolt.exchange`.
struct Exchange {
    request: Request,
    client: Option<Client<DuplexStream>>,
    server: Option<Server>,
    db: Option<Database>,
    /// The counters before the batch: messages done, connections closed.
    seen: (u64, u64),
}

/// A connection to `server`, which a task of the current runtime serves.
async fn connect(server: &Server) -> Result<Client<DuplexStream>, TaskError> {
    let (a, b) = tokio::io::duplex(PIPE);
    let server = server.clone();
    tokio::spawn(async move { server.serve(b).await });
    Client::connect(a, Auth::none()).await.or_fail("connect")
}

/// Runs `RETURN 1 AS one`; the value of its one record.
async fn one(client: &mut Client<DuplexStream>) -> Result<u64, TaskError> {
    let mut r = client
        .run("RETURN 1 AS one", &Parameters::new(), &TxOptions::default())
        .await
        .or_fail("run")?;
    let mut sum = 0;
    while let Some(row) = r.next().await.or_fail("next")? {
        match row.as_slice() {
            [Data::Value(Value::Int(n))] => sum += n.cast_unsigned(),
            _ => return Err(wrong("RETURN 1 returned another row")),
        }
    }
    Ok(sum)
}

impl Exchange {
    fn new(request: Request) -> Exchange {
        Exchange {
            request,
            client: None,
            server: None,
            db: None,
            seen: (0, 0),
        }
    }

    fn counters(cx: &Cx<'_>) -> (u64, u64) {
        use lpg::obs::names::bolt::{CONNECTIONS_CLOSED, MESSAGES_DONE};
        (
            cx.env.tally.sum(MESSAGES_DONE),
            cx.env.tally.sum(CONNECTIONS_CLOSED),
        )
    }

    async fn batch(&mut self, batch: u64) -> Result<u64, TaskError> {
        let not_ready = || TaskError::Fatal("not prepared".into());
        let mut done = 0;
        match self.request {
            Request::Connect => {
                let server = self.server.as_ref().ok_or_else(not_ready)?;
                for _ in 0..batch {
                    let c = connect(server).await?;
                    done += u64::from(c.version() == (6, 1));
                    c.close().await.or_fail("close")?;
                }
            }
            Request::Reset => {
                let c = self.client.as_mut().ok_or_else(not_ready)?;
                for _ in 0..batch {
                    c.reset().await.or_fail("reset")?;
                    done += 1;
                }
            }
            Request::Run => {
                let c = self.client.as_mut().ok_or_else(not_ready)?;
                for _ in 0..batch {
                    done += one(c).await?;
                }
            }
        }
        Ok(done)
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        // The connection, then the server, which holds the database.
        drop(self.client.take());
        drop(self.server.take());
        drop(self.db.take());
    }
}

impl Bench for Exchange {
    fn publish_metrics(&self) {
        super::publish_database(self.db.as_ref());
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let (db, session) = open(cx)?;
        drop(session);
        let server = Server::new(
            db.clone(),
            "memory:7687",
            lpg::Limits::default(),
            Arc::new(AnyClient(OWNER)),
        );
        let mut client = cx.run.block_on(connect(&server))?;
        expect_eq("the version", client.version(), (6, 1))?;
        expect_eq("RETURN 1", cx.run.block_on(one(&mut client))?, 1)?;
        self.client = Some(client);
        self.server = Some(server);
        self.db = Some(db);
        Ok("version 6.1; RETURN 1 is 1".to_owned())
    }

    fn before(&mut self, cx: &Cx<'_>, _: u64) -> Result<(), TaskError> {
        self.seen = Exchange::counters(cx);
        Ok(())
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        Ok(Done {
            ops: batch,
            result: cx.run.block_on(self.batch(batch))?,
        })
    }

    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq("exchanges", done.result, batch)?;
        // HELLO and LOGON; RESET; RUN and PULL. `GOODBYE` has no answer.
        // The server counts a message, and a connection that ended, just
        // after the client has what it waits for.
        let want = match self.request {
            Request::Connect => (2 * batch, batch),
            Request::Reset => (batch, 0),
            Request::Run => (2 * batch, 0),
        };
        let since = || {
            let now = Exchange::counters(cx);
            (now.0 - self.seen.0, now.1 - self.seen.1)
        };
        for _ in 0..200 {
            if since() == want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        expect_eq("messages done and connections closed", since(), want)
    }
}
