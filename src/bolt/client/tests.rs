//! Tests of the client against a scripted server over a connection in
//! memory (rmp #513). The server is written here from
//! <https://neo4j.com/docs/bolt/current/bolt/message/> (read 2026-12-24)
//! and answers as `neo4j:2026.09.0` was recorded to (rmp #514); it shares
//! with the client only the codec, whose own tests have other sources.

use std::future::Future;
use std::num::NonZeroU32;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::*;
use crate::bolt::framing::Dechunker;
use crate::bolt::handshake::{self, MAGIC, Step};
use crate::bolt::packstream::{self as ps, Limits, Reader};
use crate::bolt::value;
use crate::error::Error;
use crate::test_support::r#gen::{bolt as generate, values};
use crate::test_support::{TestContext, lpg_test};
use crate::types::lexical::bit_eq;

// ---- The scripted server ----

fn s(v: &str) -> Value {
    Value::String(Arc::from(v))
}

fn list(all: &[Value]) -> Value {
    Value::List(all.into())
}

fn map(all: &[(&str, Value)]) -> Value {
    Value::Record(
        all.iter()
            .map(|(k, v)| (Arc::from(*k), v.clone()))
            .collect(),
    )
}

fn message(tag: u8, fields: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    ps::structure(&mut out, tag, fields.len() as u8);
    for f in fields {
        value::encode(&mut out, f, Version::new(6, 1), None, usize::MAX).expect("sent");
    }
    out
}

fn success(all: &[(&str, Value)]) -> Vec<u8> {
    message(tag::SUCCESS, &[map(all)])
}

/// The answer to `RUN` of a statement with `columns`.
fn running(columns: &[&str]) -> Vec<u8> {
    let columns: Vec<Value> = columns.iter().map(|c| s(c)).collect();
    success(&[("fields", list(&columns)), ("t_first", Value::Int(1))])
}

fn row(values: &[Value]) -> Vec<u8> {
    message(tag::RECORD, &[list(values)])
}

fn more() -> Vec<u8> {
    success(&[("has_more", Value::Bool(true))])
}

fn done(bookmark: &str) -> Vec<u8> {
    success(&[
        ("bookmark", s(bookmark)),
        ("type", s("r")),
        ("db", s("neo4j")),
    ])
}

/// A `FAILURE` as each version writes it.
fn failure(version: Version) -> Vec<u8> {
    let fields = if version < Version::new(5, 7) {
        map(&[("code", s(TRANSIENT)), ("message", s("no"))])
    } else {
        let record = map(&[("_classification", s("TRANSIENT_ERROR"))]);
        let cause = map(&[
            ("gql_status", s("50N05")),
            ("message", s("inner")),
            ("description", s("inner description")),
            ("diagnostic_record", record.clone()),
        ]);
        map(&[
            ("neo4j_code", s(TRANSIENT)),
            ("message", s("no")),
            ("gql_status", s("40001")),
            ("description", s("description")),
            ("diagnostic_record", record),
            ("cause", cause),
        ])
    };
    message(tag::FAILURE, &[fields])
}

const TRANSIENT: &str = "Neo.TransientError.Transaction.DeadlockDetected";

/// The server's end of a connection, which writes in pieces of the seed.
struct Peer {
    io: DuplexStream,
    rng: ChaCha8Rng,
    version: Version,
    dechunker: Dechunker,
    input: Vec<u8>,
}

impl Peer {
    async fn write(&mut self, bytes: &[u8]) {
        let most = [1, 13, 4096, usize::MAX][self.rng.random_range(0..4)];
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = self.rng.random_range(1..=most.min(rest.len()));
            self.io
                .write_all(&rest[..n])
                .await
                .expect("the client reads");
            rest = &rest[n..];
            if self.rng.random_bool(0.1) {
                tokio::task::yield_now().await;
            }
        }
    }

    /// Agrees on `version`, alone or through a manifest.
    async fn handshake(io: DuplexStream, rng: ChaCha8Rng, version: Version) -> Peer {
        let mut p = Peer {
            io,
            rng,
            version,
            dechunker: Dechunker::new(usize::MAX),
            input: Vec::new(),
        };
        let mut hello = [0; 20];
        p.io.read_exact(&mut hello).await.expect("the proposals");
        assert_eq!(hello[..4], MAGIC);
        // Manifest v1, then every supported version without 5.5.
        assert_eq!(
            hello[4..],
            [0, 0, 1, 0xFF, 0, 1, 1, 6, 0, 2, 8, 5, 0, 4, 4, 5]
        );
        let chosen = [0, 0, version.minor, version.major];
        if p.rng.random() {
            p.write(&[0, 0, 1, 0xFF, 2, 0, 0, 9, 9]).await;
            p.write(&chosen).await;
            p.write(&[0]).await;
            let mut choice = [0; 5];
            p.io.read_exact(&mut choice).await.expect("the choice");
            assert_eq!((&choice[..4], choice[4]), (&chosen[..], 0));
        } else {
            p.write(&chosen).await;
        }
        p
    }

    /// The handshake and the authentication.
    async fn accept(io: DuplexStream, rng: ChaCha8Rng, version: Version) -> Peer {
        let mut p = Peer::handshake(io, rng, version).await;
        p.expect(tag::HELLO).await;
        if version >= Version::new(5, 1) {
            p.expect(tag::LOGON).await;
        }
        let hints = map(&[("connection.recv_timeout_seconds", Value::Int(120))]);
        p.send(&success(&[
            ("server", s("Neo4j/2026.09.0")),
            ("connection_id", s("bolt-7")),
            ("hints", hints),
        ]))
        .await;
        if version >= Version::new(5, 1) {
            p.send(&success(&[])).await;
        }
        p
    }

    /// The next request; `None` when the client closed the connection.
    async fn request(&mut self) -> Option<(u8, Vec<Value>)> {
        loop {
            let (n, whole) = self.dechunker.advance(&self.input).expect("framed");
            self.input.drain(..n);
            if whole {
                break;
            }
            if self.io.read_buf(&mut self.input).await.expect("read") == 0 {
                return None;
            }
        }
        let bytes = self.dechunker.message();
        let mut r = Reader::new(bytes, self.version, Limits::AUTHENTICATED);
        let (tag, n) = r.message().expect("a message");
        let fields = (0..n).map(|_| r.parameter().expect("a value")).collect();
        r.finish().expect("nothing after it");
        Some((tag, fields))
    }

    async fn expect(&mut self, tag: u8) -> Vec<Value> {
        let (got, fields) = self.request().await.expect("a request");
        assert_eq!(got, tag, "{got:#04X} in place of {tag:#04X}: {fields:?}");
        fields
    }

    /// Sends `message` in chunks and pieces of the seed.
    async fn send(&mut self, message: &[u8]) {
        let mut out = Vec::new();
        generate::chunks(&mut self.rng, message, &mut out);
        self.write(&out).await;
    }

    /// `RUN` and the `PULL` after it; returns the text of the statement.
    async fn run(&mut self) -> String {
        let run = self.expect(tag::RUN).await;
        self.expect(tag::PULL).await;
        match &run[0] {
            Value::String(text) => text.to_string(),
            v => panic!("{v:?}"),
        }
    }

    async fn goodbye(&mut self) {
        self.expect(tag::GOODBYE).await;
        assert!(self.request().await.is_none(), "closed");
    }
}

/// Runs both sides to their ends; a hang fails the test.
async fn both<T, S: Send + 'static>(
    client: impl Future<Output = T>,
    server: impl Future<Output = S> + Send + 'static,
) -> (T, S) {
    let limit = Duration::from_secs(60);
    let server = tokio::spawn(server);
    let c = tokio::time::timeout(limit, client)
        .await
        .expect("the client ends");
    let s = tokio::time::timeout(limit, server)
        .await
        .expect("the server ends");
    (c, s.expect("the server's script"))
}

/// A connection whose buffers have a size of the seed.
fn pair(ctx: &mut TestContext) -> (DuplexStream, DuplexStream, ChaCha8Rng) {
    let size = [1, 7, 100, 5000, 1 << 20][ctx.next_in(0..5usize)];
    let (a, b) = duplex(size);
    (a, b, ctx.stream("server"))
}

fn fetch(n: u32) -> ClientOptions {
    ClientOptions {
        fetch_size: NonZeroU32::new(n).expect("not zero"),
        ..ClientOptions::default()
    }
}

fn auth() -> Auth {
    Auth::basic("ada", "correct horse")
}

fn none() -> Parameters {
    Parameters::new()
}

fn plain() -> TxOptions {
    TxOptions::default()
}

fn int(d: &Data) -> i64 {
    match d {
        Data::Value(Value::Int(i)) => *i,
        d => panic!("{d:?}"),
    }
}

// ---- Every operation, on every version ----

lpg_test! {
    /// Every operation of FR-BOLT-019 on every version, with each request as
    /// the specification of its version writes it.
    async fn every_operation_on_every_version(ctx) {
        for version in Version::SUPPORTED {
            let (io, peer, rng) = pair(ctx);
            let options = TxOptions {
                bookmarks: vec!["b0".to_owned(), "any text".to_owned()],
                timeout: Some(Duration::from_micros(1500)),
                metadata: Parameters::from([("app".to_owned(), s("t"))]),
                read_only: true,
                database: Some("/public/g".to_owned()),
                impersonated_user: Some("eve".to_owned()),
            };
            let extra = map(&[
                ("bookmarks", list(&[s("b0"), s("any text")])),
                ("tx_timeout", Value::Int(2)),
                ("tx_metadata", map(&[("app", s("t"))])),
                ("mode", s("r")),
                ("db", s("/public/g")),
                ("imp_user", s("eve")),
            ]);
            let server = async move {
                let mut p = Peer::handshake(peer, rng, version).await;
                let user_agent = ("user_agent", s("app/1"));
                let agent = ("bolt_agent", map(&[
                    ("product", s(concat!("lpg/", env!("CARGO_PKG_VERSION")))),
                    ("platform", s("linux")),
                    ("language", s("Rust")),
                ]));
                let logon = [
                    ("scheme", s("basic")),
                    ("principal", s("ada")),
                    ("credentials", s("correct horse")),
                ];
                let hello = p.expect(tag::HELLO).await;
                if version == Version::new(5, 0) {
                    let mut all = vec![user_agent];
                    all.extend(logon);
                    assert_eq!(hello, [map(&all)]);
                } else {
                    if version < Version::new(5, 3) {
                        assert_eq!(hello, [map(&[user_agent])]);
                    } else {
                        assert_eq!(hello, [map(&[user_agent, agent])]);
                    }
                    assert_eq!(p.expect(tag::LOGON).await, [map(&logon)]);
                }
                let hints = map(&[("connection.recv_timeout_seconds", Value::Int(120))]);
                p.send(&success(&[
                    ("server", s("Neo4j/2026.09.0")),
                    ("connection_id", s("bolt-7")),
                    ("hints", hints),
                ])).await;
                if version > Version::new(5, 0) {
                    p.send(&success(&[])).await;
                }

                // An auto-commit statement of three records, two at a time.
                let two = map(&[("n", Value::Int(2))]);
                let run = p.expect(tag::RUN).await;
                assert_eq!(run, [s("RETURN $p"), map(&[("p", Value::Int(9))]), extra.clone()]);
                assert_eq!(p.expect(tag::PULL).await, std::slice::from_ref(&two));
                p.send(&running(&["a", "b"])).await;
                p.send(&row(&[Value::Int(1), s("x")])).await;
                p.send(&row(&[Value::Int(2), s("y")])).await;
                p.send(&more()).await;
                assert_eq!(p.expect(tag::PULL).await, std::slice::from_ref(&two));
                p.send(&row(&[Value::Int(3), Value::Null])).await;
                let stats = map(&[
                    ("contains-updates", Value::Bool(true)),
                    ("nodes-created", Value::Int(4)),
                    ("relationships-deleted", Value::Int(5)),
                ]);
                p.send(&success(&[
                    ("bookmark", s("b1")),
                    ("stats", stats),
                    ("type", s("rw")),
                    ("db", s("neo4j")),
                ])).await;

                // An explicit transaction with two statements.
                assert_eq!(p.expect(tag::BEGIN).await, [extra]);
                p.send(&success(&[])).await;
                for _ in 0..2 {
                    let run = p.expect(tag::RUN).await;
                    assert_eq!(run, [s("one"), map(&[]), map(&[])]);
                    assert_eq!(p.expect(tag::PULL).await, std::slice::from_ref(&two));
                    p.send(&running(&["a"])).await;
                    p.send(&row(&[Value::Int(1)])).await;
                    p.send(&success(&[("type", s("r"))])).await;
                }
                assert_eq!(p.expect(tag::COMMIT).await, []);
                p.send(&success(&[("bookmark", s("b2"))])).await;

                assert_eq!(p.expect(tag::BEGIN).await, [map(&[])]);
                p.send(&success(&[])).await;
                assert_eq!(p.expect(tag::ROLLBACK).await, []);
                p.send(&success(&[])).await;

                assert_eq!(p.expect(tag::RESET).await, []);
                p.send(&success(&[])).await;
                p.goodbye().await;
            };
            let client = async move {
                let with = ClientOptions { user_agent: "app/1".to_owned(), ..fetch(2) };
                let mut c = Client::connect_with(io, auth(), &with).await?;
                assert_eq!(c.version(), (version.major, version.minor));
                assert_eq!(c.server(), Some("Neo4j/2026.09.0"));
                assert_eq!(c.connection_id(), Some("bolt-7"));
                assert_eq!(c.receive_timeout(), Some(Duration::from_secs(120)));
                assert_eq!(c.bookmark(), None);

                let params = Parameters::from([("p".to_owned(), Value::Int(9))]);
                let mut r = c.run("RETURN $p", &params, &options).await?;
                assert_eq!(r.fields(), [Arc::from("a"), Arc::from("b")]);
                let mut rows = Vec::new();
                while let Some(values) = r.next().await? {
                    rows.push(int(&values[0]));
                }
                assert_eq!(rows, [1, 2, 3]);
                assert_eq!(r.next().await?, None, "the end stays the end");
                let end = r.summary().await?;
                assert_eq!(end.bookmark().as_deref(), Some("b1"));
                assert_eq!(end.database().as_deref(), Some("neo4j"));
                assert_eq!(end.statement_type(), Some(StatementType::ReadWrite));
                assert_eq!(end.counters(), Counters {
                    nodes_created: 4,
                    edges_deleted: 5,
                    ..Counters::default()
                });
                assert_eq!(end.metadata().len(), 4);
                assert_eq!(c.bookmark(), Some("b1"));

                let mut tx = c.begin(&options).await?;
                for _ in 0..2 {
                    assert!(tx.run("one", &none()).await?.next().await?.is_some());
                }
                assert_eq!(tx.commit().await?.as_deref(), Some("b2"));
                c.begin(&plain()).await?.rollback().await?;
                assert_eq!(c.bookmark(), Some("b2"));
                c.reset().await?;
                c.close().await
            };
            let (c, ()) = both(client, server).await;
            c.expect("every call succeeds");
        }
    }
}

lpg_test! {
    /// What a server sends is what the application reads, and what it gives
    /// is what the server reads, whatever the pieces they arrive in.
    async fn random_values_arrive_whole_both_ways(ctx) {
        for _ in 0..ctx.at_least(30) {
            let version = generate::version(ctx.rng());
            let columns = ctx.next_in(0..4usize);
            let mut records = Vec::new();
            for _ in 0..ctx.next_in(0..12usize) {
                let mut bytes = vec![0xB1, tag::RECORD, 0x90 | columns as u8];
                let row: Vec<Data> = (0..columns)
                    .map(|_| generate::sent(ctx.rng(), &mut bytes, version, 3))
                    .collect();
                records.push((row, bytes));
            }
            let params: Parameters = (0..ctx.next_in(0..6usize))
                .map(|i| (format!("p{i}"), values::random_value(ctx.rng(), 0)))
                .collect();
            let sendable = params
                .values()
                .all(|v| value::encode(&mut Vec::new(), v, version, None, usize::MAX).is_ok());
            let batch = ctx.next_in(1..5u32);
            let (io, peer, rng) = pair(ctx);
            let messages: Vec<Vec<u8>> = records.iter().map(|(_, b)| b.clone()).collect();
            let server = async move {
                let mut p = Peer::accept(peer, rng, version).await;
                let mut got = None;
                if sendable {
                    let mut run = p.expect(tag::RUN).await;
                    got = Some(run.swap_remove(1));
                    p.expect(tag::PULL).await;
                    p.send(&running(&["a", "b", "c", "d"][..columns])).await;
                    for (i, m) in messages.iter().enumerate() {
                        if i > 0 && i % batch as usize == 0 {
                            p.send(&more()).await;
                            p.expect(tag::PULL).await;
                        }
                        p.send(m).await;
                    }
                    p.send(&done("b")).await;
                }
                p.goodbye().await;
                got
            };
            let given = params.clone();
            let client = async move {
                let mut c = Client::connect_with(io, auth(), &fetch(batch)).await?;
                let mut rows = Vec::new();
                match c.run("q", &given, &plain()).await {
                    Ok(mut r) => {
                        while let Some(row) = r.next().await? {
                            rows.push(row);
                        }
                    }
                    // A graph element, a number that Bolt lacks, or a zoned
                    // date-time of another offset: nothing was sent.
                    Err(ClientError::Request(_)) if !sendable => {}
                    Err(e) => return Err(e),
                }
                c.close().await?;
                Ok(rows)
            };
            let (rows, got) = both(client, server).await;
            let rows = rows.expect("read");
            if sendable {
                assert!(rows.iter().eq(records.iter().map(|(row, _)| row)), "{rows:?}");
                let given = message::record(&params);
                assert!(bit_eq(&got.expect("a request"), &given), "{given:?}");
            }
        }
    }
}

lpg_test! {
    /// Messages far over the size that goes to the worker pool.
    async fn large_values_arrive_whole_both_ways(ctx) {
        let (io, peer) = duplex(ctx.next_in(1000..1 << 20usize));
        let rng = ctx.stream("server");
        let version = generate::version(ctx.rng());
        let big = list(&vec![s(&"x".repeat(100_000)); 20]);
        let echo = async move {
            let mut p = Peer::accept(peer, rng, version).await;
            let run = p.expect(tag::RUN).await;
            p.expect(tag::PULL).await;
            p.send(&running(&["v"])).await;
            let Value::Record(params) = &run[1] else { panic!("{run:?}") };
            p.send(&row(&[params[0].1.clone()])).await;
            p.send(&done("b")).await;
            p.goodbye().await;
        };
        let client = async {
            let mut c = Client::connect(io, auth()).await?;
            let params = Parameters::from([("v".to_owned(), big.clone())]);
            let mut r = c.run("RETURN $v", &params, &plain()).await?;
            assert_eq!(r.next().await?, Some(vec![Data::Value(big.clone())]));
            assert_eq!(r.next().await?, None);
            c.close().await
        };
        both(client, echo).await.0.expect("echoed");
    }
}

// ---- Failures ----

fn is_failure(e: &ClientError, version: Version) {
    let f = e.failure().unwrap_or_else(|| panic!("{e:?}"));
    assert_eq!((f.code(), f.message()), (Some(TRANSIENT), "no"));
    if version < Version::new(5, 7) {
        assert_eq!((f.gql_status(), f.cause()), (None, None));
        return;
    }
    assert_eq!(f.gql_status(), Some("40001"));
    assert_eq!(f.description(), Some("description"));
    assert_eq!(f.diagnostic_record().len(), 1);
    let cause = f.cause().expect("a cause");
    assert_eq!((cause.gql_status(), cause.code()), (Some("50N05"), None));
}

lpg_test! {
    /// BR-TX-001: a failure of any request of a transaction, a transient one
    /// here, is returned, and nothing is sent again. The connection is
    /// usable at once.
    async fn a_failure_is_returned_and_nothing_runs_twice(ctx) {
        for version in Version::SUPPORTED {
            // BEGIN, RUN, PULL after a record, DISCARD, COMMIT, ROLLBACK.
            for at in 0..6 {
                let (io, peer, rng) = pair(ctx);
                let server = async move {
                    let mut p = Peer::accept(peer, rng, version).await;
                    p.expect(tag::BEGIN).await;
                    if at > 0 {
                        p.send(&success(&[])).await;
                        assert_eq!(p.run().await, "write");
                    }
                    if (2..6).contains(&at) {
                        p.send(&running(&["a"])).await;
                        p.send(&row(&[Value::Int(1)])).await;
                    }
                    if at == 3 {
                        p.send(&more()).await;
                        p.expect(tag::DISCARD).await;
                    }
                    if at > 3 {
                        p.send(&success(&[])).await;
                        p.expect(if at == 4 { tag::COMMIT } else { tag::ROLLBACK }).await;
                    }
                    p.send(&failure(version)).await;
                    if at == 1 {
                        p.send(&message(tag::IGNORED, &[])).await;
                    }
                    p.expect(tag::RESET).await;
                    p.send(&success(&[])).await;
                    // Whatever the application does with the transaction
                    // sends nothing more of it.
                    assert_eq!(p.run().await, "after");
                    p.send(&running(&[])).await;
                    p.send(&done("b")).await;
                    p.goodbye().await;
                };
                let client = async move {
                    let mut c = Client::connect(io, auth()).await?;
                    match c.begin(&plain()).await {
                        Err(e) => {
                            assert_eq!(at, 0);
                            is_failure(&e, version);
                        }
                        Ok(mut tx) => {
                            let mut failed = None;
                            match tx.run("write", &none()).await {
                                Err(e) => failed = Some((1, e)),
                                Ok(mut r) => {
                                    assert!(r.next().await?.is_some());
                                    if at == 2 {
                                        failed = Some((2, r.next().await.expect_err("fails")));
                                        assert!(matches!(r.next().await, Err(ClientError::Ended)));
                                        assert!(matches!(r.summary().await, Err(ClientError::Ended)));
                                    } else if at == 3 {
                                        failed = Some((3, r.summary().await.expect_err("fails")));
                                    } else {
                                        r.summary().await?;
                                    }
                                }
                            }
                            if let Some((n, e)) = &failed {
                                assert_eq!(at, *n);
                                is_failure(e, version);
                                let again = tx.run("again", &none()).await;
                                assert!(matches!(again, Err(ClientError::Ended)));
                            }
                            if at == 5 {
                                is_failure(&tx.rollback().await.expect_err("fails"), version);
                            } else {
                                match tx.commit().await.expect_err("not committed") {
                                    ClientError::Ended => assert!(failed.is_some()),
                                    e => {
                                        assert_eq!(at, 4);
                                        is_failure(&e, version);
                                    }
                                }
                            }
                        }
                    }
                    assert!(!c.is_closed());
                    c.run("after", &none(), &plain()).await?.summary().await?;
                    c.close().await
                };
                both(client, server).await.0.unwrap_or_else(|e| panic!("{at}: {e}"));
            }
        }
    }
}

lpg_test! {
    /// A refusal of the credentials closes the connection, on each version.
    async fn refused_credentials_are_an_error(ctx) {
        for version in Version::SUPPORTED {
            let (io, peer, rng) = pair(ctx);
            let server = async move {
                let mut p = Peer::handshake(peer, rng, version).await;
                p.expect(tag::HELLO).await;
                if version > Version::new(5, 0) {
                    p.expect(tag::LOGON).await;
                    p.send(&success(&[])).await;
                }
                p.send(&failure(version)).await;
                assert!(p.request().await.is_none(), "closed");
            };
            let (c, ()) = both(Client::connect(io, auth()), server).await;
            is_failure(&c.expect_err("refused"), version);
        }
    }
}

lpg_test! {
    /// The failure of a statement whose result was dropped is returned by
    /// the next call, whose own statement is not sent.
    async fn the_failure_of_a_dropped_result_is_not_lost(ctx) {
        let (io, peer, rng) = pair(ctx);
        let version = generate::version(ctx.rng());
        let server = async move {
            let mut p = Peer::accept(peer, rng, version).await;
            assert_eq!(p.run().await, "dropped");
            p.send(&running(&["a"])).await;
            p.send(&more()).await;
            assert_eq!(p.expect(tag::DISCARD).await, [map(&[("n", Value::Int(-1))])]);
            p.send(&failure(version)).await;
            p.expect(tag::RESET).await;
            p.send(&success(&[])).await;
            assert_eq!(p.run().await, "second");
            p.send(&running(&["a"])).await;
            p.send(&done("b")).await;
            p.goodbye().await;
        };
        let client = async move {
            let mut c = Client::connect(io, auth()).await?;
            drop(c.run("dropped", &none(), &plain()).await?);
            is_failure(&c.run("first", &none(), &plain()).await.expect_err("fails"), version);
            drop(c.run("second", &none(), &plain()).await?);
            // `close` completes the result, and its commit.
            c.close().await
        };
        both(client, server).await.0.expect("closed");
    }
}

lpg_test! {
    /// A date that lpg cannot hold costs its record and nothing else.
    async fn a_value_out_of_range_is_an_error_of_its_record(ctx) {
        let (io, peer, rng) = pair(ctx);
        let server = async move {
            let mut p = Peer::accept(peer, rng, Version::new(5, 8)).await;
            p.run().await;
            p.send(&running(&["d"])).await;
            p.send(&row(&[Value::Int(1)])).await;
            // 999 999 999 days after 1970, which Neo4j sends.
            p.send(&[0xB1, tag::RECORD, 0x91, 0xB1, 0x44, 0xCA, 0x3B, 0x9A, 0xC9, 0xFF]).await;
            p.send(&row(&[Value::Int(3)])).await;
            p.send(&done("b")).await;
            p.goodbye().await;
        };
        let client = async move {
            let mut c = Client::connect(io, auth()).await?;
            let mut r = c.run("q", &none(), &plain()).await?;
            assert_eq!(int(&r.next().await?.expect("a record")[0]), 1);
            let e = r.next().await.expect_err("out of range");
            assert!(matches!(&e, ClientError::Value(e) if e.code() == "08N06"), "{e:?}");
            assert_eq!(int(&r.next().await?.expect("a record")[0]), 3);
            assert_eq!(r.next().await?, None);
            c.close().await
        };
        both(client, server).await.0.expect("in step");
    }
}

lpg_test! {
    /// A connection that ends after `COMMIT` was sent leaves the outcome
    /// open, and the error says so.
    async fn a_commit_without_an_answer_is_unknown(ctx) {
        for garbage in [false, true] {
            let (io, peer, rng) = pair(ctx);
            let server = async move {
                let mut p = Peer::accept(peer, rng, Version::new(6, 1)).await;
                p.expect(tag::BEGIN).await;
                p.send(&success(&[])).await;
                p.expect(tag::COMMIT).await;
                if garbage {
                    p.send(&row(&[])).await;
                }
            };
            let client = async move {
                let mut c = Client::connect(io, auth()).await.expect("connected");
                let e = c.begin(&plain()).await.expect("begun").commit().await;
                (e.expect_err("no answer"), c.is_closed())
            };
            let ((e, closed), ()) = both(client, server).await;
            let ClientError::CommitUnknown(why) = e else { panic!("{e:?}") };
            assert_eq!(matches!(*why, ClientError::Protocol(_)), garbage, "{why:?}");
            assert_eq!(matches!(*why, ClientError::Io(_)), !garbage, "{why:?}");
            assert!(closed);
        }
    }
}

lpg_test! {
    /// rmp #520: a server that does not know whether a commit is stored, or
    /// that failed inside it, has not refused it: the client says that the
    /// outcome is unknown, for `COMMIT` and for a statement outside a
    /// transaction. The connection is still usable.
    async fn a_commit_that_failed_inside_the_server_is_unknown(ctx) {
        const FAILED: &str = "Neo.DatabaseError.Transaction.TransactionCommitFailed";
        const LOG: &str = "Neo.DatabaseError.Transaction.TransactionLogError";
        const OTHER: &str = "Neo.DatabaseError.General.UnknownError";
        for version in Version::SUPPORTED {
            // The status decides, or the code, the only one before 5.7.
            for (code, status) in [
                (FAILED, "08007"),
                (FAILED, "2DN05"),
                (LOG, "2DN06"),
                (OTHER, "40003"),
            ] {
                let new = version >= Version::new(5, 7);
                if code == OTHER && !new {
                    continue;
                }
                for explicit in [true, false] {
                    let (io, peer, rng) = pair(ctx);
                    let server = async move {
                        let mut p = Peer::accept(peer, rng, version).await;
                        if explicit {
                            p.expect(tag::BEGIN).await;
                            p.send(&success(&[])).await;
                            p.expect(tag::COMMIT).await;
                        } else {
                            assert_eq!(p.run().await, "write");
                            p.send(&running(&[])).await;
                        }
                        let fields = if new {
                            map(&[
                                ("neo4j_code", s(code)),
                                ("message", s("no")),
                                ("gql_status", s(status)),
                                ("description", s("description")),
                                ("diagnostic_record", map(&[])),
                            ])
                        } else {
                            map(&[("code", s(code)), ("message", s("no"))])
                        };
                        p.send(&message(tag::FAILURE, &[fields])).await;
                        p.expect(tag::RESET).await;
                        p.send(&success(&[])).await;
                        // The write is not sent again.
                        assert_eq!(p.run().await, "after");
                        p.send(&running(&[])).await;
                        p.send(&done("b")).await;
                        p.goodbye().await;
                    };
                    let client = async move {
                        let mut c = Client::connect(io, auth()).await?;
                        let r = if explicit {
                            c.begin(&plain()).await?.commit().await.map(drop)
                        } else {
                            let r = c.run("write", &none(), &plain()).await?;
                            r.summary().await.map(drop)
                        };
                        let e = r.expect_err("fails");
                        assert_eq!(e.failure().and_then(Failure::code), Some(code));
                        let ClientError::CommitUnknown(why) = e else { panic!("{e:?}") };
                        assert!(matches!(*why, ClientError::Server(_)), "{why:?}");
                        c.run("after", &none(), &plain()).await?.summary().await?;
                        c.close().await
                    };
                    both(client, server).await.0.expect("the connection is usable");
                }
            }
        }
    }
}

lpg_test! {
    /// The empty chunks that a server sends while a request runs mean
    /// nothing, wherever they are between messages.
    async fn empty_chunks_are_ignored(ctx) {
        for version in Version::SUPPORTED {
            let session = session(version, ctx.rng());
            let mut bytes = session[0].clone();
            for m in &session[1..] {
                bytes.extend([0, 0].repeat(ctx.next_in(1..5)));
                crate::bolt::framing::frame(m, &mut bytes);
            }
            bytes.extend([0, 0]);
            let (io, peer) = duplex(ctx.next_in(1..200usize));
            both(use_all(io), replay(peer, bytes)).await.0.expect("ignored");
        }
    }
}

// ---- What is dropped ----

lpg_test! {
    /// Records and transactions that are dropped, at any point of a result,
    /// leave the connection in step.
    async fn what_is_dropped_leaves_the_connection_in_step(ctx) {
        for _ in 0..ctx.at_least(20) {
            let version = generate::version(ctx.rng());
            let explicit = ctx.rng().random();
            let reset = ctx.rng().random();
            // Records read by the application, sent in the first batch, and
            // whether that ends the result.
            let sent = ctx.next_in(0..50usize);
            let read = ctx.next_in(0..=sent);
            let whole: bool = ctx.rng().random();
            let (io, peer, rng) = pair(ctx);
            let server = async move {
                let mut p = Peer::accept(peer, rng, version).await;
                if explicit {
                    p.expect(tag::BEGIN).await;
                    p.send(&success(&[])).await;
                }
                p.run().await;
                p.send(&running(&["a"])).await;
                for i in 0..sent {
                    p.send(&row(&[Value::Int(i as i64)])).await;
                }
                if whole {
                    p.send(&done("dropped")).await;
                } else {
                    p.send(&more()).await;
                }
                if explicit || reset {
                    // The application read no end, so a result is open.
                    p.expect(tag::RESET).await;
                } else if !whole {
                    p.expect(tag::DISCARD).await;
                    p.send(&done("dropped")).await;
                }
                if explicit || reset {
                    p.send(&success(&[])).await;
                }
                assert_eq!(p.run().await, "after");
                p.send(&running(&["x"])).await;
                p.send(&row(&[Value::Int(42)])).await;
                p.send(&success(&[])).await;
                p.goodbye().await;
            };
            let client = async move {
                let mut c = Client::connect(io, auth()).await?;
                if explicit {
                    let mut tx = c.begin(&plain()).await?;
                    let mut r = tx.run("q", &none()).await?;
                    for _ in 0..read {
                        r.next().await?;
                    }
                } else {
                    let mut r = c.run("q", &none(), &plain()).await?;
                    for i in 0..read {
                        assert_eq!(int(&r.next().await?.expect("a record")[0]), i as i64);
                    }
                }
                if reset {
                    c.reset().await?;
                }
                let mut r = c.run("after", &none(), &plain()).await?;
                assert_eq!(int(&r.next().await?.expect("a record")[0]), 42);
                r.summary().await?;
                // The statement that was dropped is committed.
                let kept = !explicit && !reset;
                assert_eq!(c.bookmark(), kept.then_some("dropped"));
                c.close().await
            };
            both(client, server).await.0.expect("in step");
        }
    }
}

lpg_test! {
    /// A transaction that is dropped without an open result ends with
    /// `ROLLBACK`; one with a dropped result commits after `DISCARD`.
    async fn a_dropped_transaction_is_rolled_back(ctx) {
        let (io, peer, rng) = pair(ctx);
        let server = async move {
            let mut p = Peer::accept(peer, rng, Version::new(5, 4)).await;
            p.expect(tag::BEGIN).await;
            p.send(&success(&[])).await;
            p.expect(tag::ROLLBACK).await;
            p.send(&success(&[])).await;
            p.expect(tag::BEGIN).await;
            p.send(&success(&[])).await;
            for _ in 0..2 {
                p.run().await;
                p.send(&running(&["a"])).await;
                p.send(&row(&[Value::Int(1)])).await;
                p.send(&more()).await;
                p.expect(tag::DISCARD).await;
                p.send(&success(&[])).await;
            }
            p.expect(tag::COMMIT).await;
            p.send(&success(&[("bookmark", s("b"))])).await;
            p.goodbye().await;
        };
        let client = async move {
            let mut c = Client::connect(io, auth()).await?;
            drop(c.begin(&plain()).await?);
            let mut tx = c.begin(&plain()).await?;
            drop(tx.run("one", &none()).await?);
            drop(tx.run("two", &none()).await?);
            assert_eq!(tx.commit().await?.as_deref(), Some("b"));
            c.close().await
        };
        both(client, server).await.0.expect("in step");
    }
}

/// Polls `f` once, after the server had its turns, and drops it.
async fn dropped_half_way<F: Future>(f: F) {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..3 {
        assert!(f.as_mut().poll(&mut cx).is_pending());
        tokio::task::yield_now().await;
    }
}

lpg_test! {
    /// A call that is dropped before it completes closes the connection,
    /// and the server sees that at once.
    async fn a_call_dropped_half_way_closes_the_connection(ctx) {
        // The call that is dropped: run, next, summary, begin, commit,
        // reset.
        for at in 0..6 {
            let (io, peer) = duplex(1 << 16);
            let rng = ctx.stream("server");
            let server = async move {
                let mut p = Peer::accept(peer, rng, Version::new(6, 0)).await;
                if at == 1 || at == 2 {
                    p.run().await;
                    p.send(&running(&["a"])).await;
                }
                if at == 4 {
                    p.expect(tag::BEGIN).await;
                    p.send(&success(&[])).await;
                }
                // The request that gets no answer, and the end.
                while p.request().await.is_some() {}
            };
            let client = async move {
                let mut c = Client::connect(io, auth()).await.expect("connected");
                let (n, o) = (none(), plain());
                match at {
                    0 => dropped_half_way(c.run("q", &n, &o)).await,
                    1 => {
                        let mut r = c.run("q", &n, &o).await.expect("running");
                        dropped_half_way(r.next()).await;
                        assert!(matches!(r.next().await, Err(ClientError::Closed)));
                    }
                    2 => dropped_half_way(c.run("q", &n, &o).await.expect("running").summary()).await,
                    3 => dropped_half_way(c.begin(&o)).await,
                    4 => dropped_half_way(c.begin(&o).await.expect("begun").commit()).await,
                    _ => dropped_half_way(c.reset()).await,
                }
                assert!(c.is_closed());
                assert!(matches!(c.run("q", &n, &o).await, Err(ClientError::Closed)));
                assert!(matches!(c.begin(&o).await, Err(ClientError::Closed)));
                assert!(matches!(c.reset().await, Err(ClientError::Closed)));
                // The server's end is reached while the client lives.
                c
            };
            both(client, server).await;
        }
    }
}

// ---- A server that is not to be trusted ----

/// The bytes of a server for one fixed session on `version`, message by
/// message; the first is the handshake.
fn session(version: Version, rng: &mut ChaCha8Rng) -> Vec<Vec<u8>> {
    let mut all = vec![
        vec![0, 0, version.minor, version.major],
        success(&[("server", s("S")), ("hints", map(&[]))]),
    ];
    if version > Version::new(5, 0) {
        all.push(success(&[]));
    }
    all.push(running(&["a", "b"]));
    for _ in 0..3 {
        let mut bytes = vec![0xB1, tag::RECORD, 0x92];
        for _ in 0..2 {
            generate::sent(rng, &mut bytes, version, 2);
        }
        all.push(bytes);
    }
    all.push(more());
    all.push(done("b"));
    all.push(success(&[]));
    all.push(running(&["a"]));
    all.push(row(&[Value::Int(1)]));
    all.push(success(&[]));
    all.push(success(&[("bookmark", s("c"))]));
    all
}

/// Uses a client for the session of [`session`], to its end or its error.
async fn use_all(io: DuplexStream) -> Result<(), ClientError> {
    let mut c = Client::connect(io, auth()).await?;
    let mut r = c.run("q", &none(), &plain()).await?;
    while r.next().await?.is_some() {}
    let mut tx = c.begin(&plain()).await?;
    let mut r = tx.run("q", &none()).await?;
    while r.next().await?.is_some() {}
    tx.commit().await?;
    c.close().await
}

/// A server that sends `bytes`, whatever it receives, and closes. It reads
/// meanwhile, as a server does.
async fn replay(io: DuplexStream, bytes: Vec<u8>) {
    let (mut read, mut write) = tokio::io::split(io);
    let reader = tokio::spawn(async move {
        let mut sink = Vec::new();
        let _ = read.read_to_end(&mut sink).await;
    });
    // The client may close first.
    let _ = write.write_all(&bytes).await;
    let _ = write.shutdown().await;
    reader.await.expect("read");
}

fn joined(rng: &mut ChaCha8Rng, session: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = session[0].clone();
    for m in &session[1..] {
        generate::chunks(rng, m, &mut bytes);
    }
    bytes
}

lpg_test! {
    /// A connection that ends after any byte of a session gives an error,
    /// never a panic, a hang or a success.
    async fn a_connection_cut_anywhere_is_an_error(ctx) {
        let version = generate::version(ctx.rng());
        let session = session(version, ctx.rng());
        let bytes = joined(ctx.rng(), &session);
        let whole = {
            let (io, peer) = duplex(1 << 16);
            both(use_all(io), replay(peer, bytes.clone())).await.0
        };
        whole.expect("the whole session succeeds");
        for n in 0..bytes.len() {
            let (io, peer) = duplex(1 << 16);
            let (c, ()) = both(use_all(io), replay(peer, bytes[..n].to_vec())).await;
            let e = c.expect_err("cut");
            let e = if let ClientError::CommitUnknown(e) = e { *e } else { e };
            assert!(matches!(e, ClientError::Io(_)), "{n} of {}: {e:?}", bytes.len());
        }
    }
}

lpg_test! {
    /// A damaged answer gives an error or another value, never a panic or a
    /// hang.
    async fn a_malformed_answer_is_an_error(ctx) {
        let mut errors = 0;
        let runs = ctx.at_least(300);
        for _ in 0..runs {
            let version = generate::version(ctx.rng());
            let mut session = session(version, ctx.rng());
            let at = ctx.next_in(0..session.len());
            if at == 0 {
                let byte = ctx.next_in(0..4usize);
                session[0][byte] = ctx.rng().random();
            } else {
                generate::damage(ctx.rng(), &mut session[at]);
                if session[at].is_empty() {
                    session.remove(at);
                }
            }
            let mut bytes = joined(ctx.rng(), &session);
            if ctx.rarely() {
                // Damage of the chunks themselves.
                let at = ctx.next_in(0..bytes.len());
                bytes[at] = ctx.rng().random();
            }
            let (io, peer) = duplex(1 << 16);
            let (c, ()) = both(use_all(io), replay(peer, bytes)).await;
            errors += usize::from(c.is_err());
        }
        assert!(errors > runs / 2, "{errors} of {runs}");
    }
}

lpg_test! {
    /// Answers that are valid Bolt and that the request cannot have.
    async fn an_answer_out_of_place_closes_the_connection(ctx) {
        let start = || vec![vec![0, 0, 8, 5], success(&[]), success(&[])];
        let cases: Vec<Vec<Vec<u8>>> = vec![
            // To HELLO: a record, IGNORED.
            vec![vec![0, 0, 8, 5], row(&[])],
            vec![vec![0, 0, 8, 5], message(tag::IGNORED, &[])],
            // To RUN: a record, IGNORED, no fields, fields of a wrong type,
            // metadata that is no dictionary, two fields.
            [start(), vec![row(&[])]].concat(),
            [start(), vec![message(tag::IGNORED, &[])]].concat(),
            [start(), vec![success(&[])]].concat(),
            [start(), vec![success(&[("fields", list(&[Value::Int(1)]))])]].concat(),
            [start(), vec![message(tag::SUCCESS, &[Value::Int(1)])]].concat(),
            [start(), vec![message(tag::SUCCESS, &[map(&[]), map(&[])])]].concat(),
            // To PULL: a record of one value for two columns, one that is no
            // list, IGNORED.
            [start(), vec![running(&["a", "b"]), row(&[Value::Int(1)])]].concat(),
            [start(), vec![running(&["a"]), message(tag::RECORD, &[Value::Int(1)])]].concat(),
            [start(), vec![running(&["a"]), message(tag::IGNORED, &[])]].concat(),
        ];
        // To RUN: each request, sent back.
        let requests = [
            tag::HELLO, tag::GOODBYE, tag::RESET, tag::RUN, tag::BEGIN, tag::COMMIT,
            tag::ROLLBACK, tag::DISCARD, tag::PULL, tag::TELEMETRY, tag::ROUTE, tag::LOGON,
            tag::LOGOFF,
        ];
        let echoed = requests.map(|t| [start(), vec![message(t, &[map(&[])])]].concat());
        for (i, case) in cases.iter().chain(&echoed).enumerate() {
            let bytes = joined(ctx.rng(), case);
            let (io, peer) = duplex(1 << 16);
            let (c, ()) = both(use_all(io), replay(peer, bytes)).await;
            let e = c.expect_err("refused");
            assert!(matches!(&e, ClientError::Protocol(e) if e.code() == "08N06"), "{i}: {e:?}");
        }
    }
}

lpg_test! {
    /// The handshake takes no answer that was not proposed and no more than
    /// 1 048 bytes, and a version below the minimum gets no credentials.
    async fn the_version_is_one_that_the_client_accepts(ctx) {
        let entries = |n: u16| {
            let mut m = vec![0, 0, 1, 0xFF];
            m.extend(if n < 128 { vec![n as u8] } else { vec![n as u8 | 0x80, (n >> 7) as u8] });
            m.extend([0, 0, 0, 9].repeat(usize::from(n)));
            m
        };
        let old = (5, 0);
        let cases = [
            // None, 4.4, 5.5, 6.2, a range, HTTP.
            (vec![0; 4], old, None),
            (vec![0, 0, 4, 4], old, None),
            (vec![0, 0, 5, 5], old, None),
            (vec![0, 0, 2, 6], old, None),
            (vec![0, 1, 8, 5], old, None),
            (b"HTTP".to_vec(), old, None),
            // A manifest without a supported version, and one too long.
            ([entries(200), vec![0]].concat(), old, None),
            (entries(300), old, None),
            // A number that never ends.
            ([vec![0, 0, 1, 0xFF], vec![0x80; 2000]].concat(), old, None),
            // Below the minimum.
            (vec![0, 0, 4, 5], (5, 7), Some((5, 4))),
            (vec![0, 0, 8, 5], (6, 0), Some((5, 8))),
        ];
        for (bytes, minimum_version, chosen) in cases {
            let (io, peer) = duplex(ctx.next_in(1..3000usize));
            let what = format!("{:02X?}", &bytes[..4]);
            let server = async move {
                let (mut read, mut write) = tokio::io::split(peer);
                let writer = tokio::spawn(async move { drop(write.write_all(&bytes).await) });
                let mut got = Vec::new();
                read.read_to_end(&mut got).await.expect("read");
                writer.await.expect("written");
                got
            };
            let options = ClientOptions { minimum_version, ..ClientOptions::default() };
            let (c, got) = both(Client::connect_with(io, auth(), &options), server).await;
            let e = c.expect_err("refused");
            assert!(matches!(e, ClientError::Version(v) if v == chosen), "{what}: {e:?}");
            assert!(got.len() <= 25, "only the handshake: {} bytes", got.len());
        }
    }
}

lpg_test! {
    /// Before the credentials are accepted a server can send 8 KiB.
    async fn a_large_message_before_the_authentication_is_refused(ctx) {
        for (size, fits) in [(8000, true), (9000, false)] {
            let hello = success(&[("server", s(&"x".repeat(size)))]);
            let all = [vec![0, 0, 8, 5], hello, success(&[])];
            let bytes = joined(ctx.rng(), &all);
            let (io, peer) = duplex(1 << 16);
            let (c, ()) = both(async { Client::connect(io, auth()).await.map(drop) }, replay(peer, bytes)).await;
            assert_eq!(c.is_ok(), fits, "{c:?}");
            if let Err(e) = c {
                let ClientError::Protocol(e) = e else { panic!("{e:?}") };
                assert_eq!(e.cause().map(Error::code), Some("22N56"));
            }
        }
    }
}

// ---- Requests that cannot be sent ----

lpg_test! {
    /// A request that cannot be sent is refused with nothing sent, so the
    /// connection stays as it is.
    async fn a_request_that_cannot_be_sent_changes_nothing(ctx) {
        let (io, peer, rng) = pair(ctx);
        let server = async move {
            Peer::accept(peer, rng, Version::new(5, 0)).await.goodbye().await;
        };
        let client = async move {
            let mut c = Client::connect(io, auth()).await?;
            let mut deep = Value::Null;
            for _ in 0..300 {
                deep = list(&[deep]);
            }
            let half = Value::Bytes(vec![0; 600 << 20].into());
            let twice = Value::Record([(Arc::from("a"), Value::Null), (Arc::from("a"), Value::Null)].into());
            let cases = [
                (Value::Node(1), "22N00"),
                (Value::List([Value::Path([1, 2, 3].into())].into()), "22N00"),
                (deep, "22N11"),
                (twice, "22N11"),
                // 1.2 GiB, as two references to one value.
                (list(&[half.clone(), half]), "22N11"),
            ];
            for (v, code) in cases {
                let params = Parameters::from([("p".to_owned(), v)]);
                let e = c.run("q", &params, &plain()).await.expect_err("refused");
                assert!(matches!(&e, ClientError::Request(e) if e.code() == code), "{e:?}");
                let options = TxOptions { metadata: params, ..plain() };
                let e = c.begin(&options).await.expect_err("refused");
                assert!(matches!(&e, ClientError::Request(e) if e.code() == code), "{e:?}");
            }
            let options = TxOptions { timeout: Some(Duration::MAX), ..plain() };
            let e = c.run("q", &none(), &options).await.expect_err("refused");
            assert!(matches!(&e, ClientError::Request(e) if e.code() == "22N11"), "{e:?}");
            c.close().await
        };
        both(client, server).await.0.expect("still in step");
    }
}

// ---- Memory, threads, secrets ----

/// Runs `server` on a thread of its own, so that the allocations counted on
/// this one are the client's.
fn beside<F: Future<Output = ()>>(
    server: impl FnOnce() -> F + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        rt.block_on(server());
    })
}

#[test]
fn a_long_result_is_read_in_constant_memory() {
    const ROWS: i64 = 20_000;
    let peak = |rows: i64| {
        let (io, peer) = duplex(1 << 16);
        let server = beside(move || async move {
            let rng = ChaCha8Rng::seed_from_u64(1);
            let mut p = Peer::accept(peer, rng, Version::new(5, 8)).await;
            p.run().await;
            p.send(&running(&["i", "s"])).await;
            let filler = s(&"x".repeat(1000));
            let mut out = Vec::new();
            for i in 0..rows {
                if i > 0 && i % 1000 == 0 {
                    crate::bolt::framing::frame(&more(), &mut out);
                    p.io.write_all(&out).await.expect("read");
                    out.clear();
                    p.expect(tag::PULL).await;
                }
                crate::bolt::framing::frame(&row(&[Value::Int(i), filler.clone()]), &mut out);
                if out.len() > 60_000 {
                    p.io.write_all(&out).await.expect("read");
                    out.clear();
                }
            }
            crate::bolt::framing::frame(&done("b"), &mut out);
            p.io.write_all(&out).await.expect("read");
            p.goodbye().await;
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let info = allocation_counter::measure(|| {
            rt.block_on(async {
                let mut c = Client::connect(io, auth()).await.expect("connected");
                let mut r = c.run("q", &none(), &plain()).await.expect("running");
                let mut n = 0;
                while let Some(values) = r.next().await.expect("a record") {
                    assert_eq!(int(&values[0]), n);
                    n += 1;
                }
                assert_eq!(n, rows);
                c.close().await.expect("closed");
            });
        });
        server.join().expect("the server");
        info.bytes_max
    };
    let (short, long) = (peak(100), peak(ROWS));
    assert!(
        long < short + 20_000 && long < 200_000,
        "{short}, {long} bytes"
    );
}

#[test]
fn a_large_record_is_decoded_on_the_worker_pool() {
    // A million small integers: 1 MB received, 24 MB of values.
    const N: usize = 1_000_000;
    let (io, peer) = duplex(1 << 16);
    let server = beside(move || async move {
        let rng = ChaCha8Rng::seed_from_u64(1);
        let mut p = Peer::accept(peer, rng, Version::new(5, 8)).await;
        p.run().await;
        p.send(&running(&["l"])).await;
        let mut out = Vec::new();
        crate::bolt::framing::frame(
            &row(&[Value::List(vec![Value::Int(1); N].into())]),
            &mut out,
        );
        crate::bolt::framing::frame(&done("b"), &mut out);
        p.io.write_all(&out).await.expect("read");
        p.goodbye().await;
    });
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime");
    rt.block_on(async {
        let mut c = Client::connect(io, auth()).await.expect("connected");
        let mut r = c.run("q", &none(), &plain()).await.expect("running");
        let mut read = None;
        // Each poll is one stretch of work of the caller's thread.
        let info = {
            let mut next = pin!(r.next());
            let mut most = 0;
            std::future::poll_fn(|cx| {
                let mut poll = Poll::Pending;
                let info = allocation_counter::measure(|| poll = next.as_mut().poll(cx));
                most = most.max(info.bytes_total);
                poll
            })
            .await
            .map(|values| read = values)
            .expect("a record");
            most
        };
        assert!(info < 8_000_000, "{info} bytes on the caller's thread");
        let values = read.expect("a record");
        assert!(matches!(&values[0], Data::Value(Value::List(l)) if l.len() == N));
        r.summary().await.expect("complete");
        c.close().await.expect("closed");
    });
    server.join().expect("the server");
}

#[test]
fn no_secret_is_shown() {
    let parameters = Parameters::from([("key".to_owned(), s("hunter2"))]);
    let all = [
        Auth::basic("ada", "hunter2"),
        Auth::bearer("hunter2"),
        Auth::custom("sso", "ada", "hunter2", Some("hunter2"), &parameters),
    ];
    for auth in all {
        let shown = format!("{auth:?} {auth:#?}");
        assert!(shown.contains("scheme"), "{shown}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("ada"),
            "{shown}"
        );
        // Not in the error of a request that cannot be sent either.
        let mut extra = auth.into_extra();
        extra.push(("n", Value::Node(1)));
        let e = message::with(tag::LOGON, extra, Version::new(6, 1)).expect_err("a node");
        assert!(!format!("{e:?} {e}").contains("hunter2"), "{e:?}");
    }
}

#[test]
fn the_schemes_have_the_fields_of_the_drivers() {
    // neo4j-python-driver @ 00b0ec4, `Auth` of
    // `src/neo4j/api.py`: scheme, principal, credentials, realm, parameters.
    let parameters = Parameters::from([("k".to_owned(), Value::Int(1))]);
    let expected = [
        (Auth::none(), vec![("scheme", s("none"))]),
        (
            Auth::bearer("t"),
            vec![("scheme", s("bearer")), ("credentials", s("t"))],
        ),
        (
            Auth::custom("x", "p", "c", Some("r"), &parameters),
            vec![
                ("scheme", s("x")),
                ("principal", s("p")),
                ("credentials", s("c")),
                ("realm", s("r")),
                ("parameters", map(&[("k", Value::Int(1))])),
            ],
        ),
    ];
    for (auth, fields) in expected {
        assert_eq!(auth.into_extra(), fields);
    }
}

#[test]
fn the_futures_can_be_spawned() {
    fn send<T: Send>(_: impl FnOnce(Client<DuplexStream>) -> T) {}
    send(|c| async move {
        let mut c = c;
        let mut tx = c.begin(&TxOptions::default()).await?;
        let mut r = tx.run("q", &Parameters::new()).await?;
        r.next().await?;
        r.summary().await?;
        tx.commit().await?;
        c.reset().await?;
        c.run("q", &Parameters::new(), &TxOptions::default())
            .await?
            .summary()
            .await?;
        c.close().await
    });
    send(|_| Client::connect(duplex(1).0, Auth::none()));
}

/// The server's half of the handshake code of lpg agrees with the client.
#[test]
fn the_handshake_of_the_server_half_is_understood() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime");
    rt.block_on(async {
        let (io, mut peer) = duplex(1000);
        let client = tokio::spawn(Client::connect(io, Auth::none()));
        let (mut half, mut input) = (handshake::Server::default(), Vec::new());
        let version = loop {
            let mut out = Vec::new();
            match half.advance(&input, &mut out) {
                Step::More(n) => drop(input.drain(..n)),
                Step::Agreed(_, v) => break v,
                Step::Refused => panic!("refused"),
            }
            peer.write_all(&out).await.expect("sent");
            peer.read_buf(&mut input).await.expect("read");
        };
        assert_eq!(version, Version::new(6, 1));
        drop(peer);
        let end = client.await.expect("no panic");
        assert!(matches!(end, Err(ClientError::Io(_))), "{end:?}");
    });
}
