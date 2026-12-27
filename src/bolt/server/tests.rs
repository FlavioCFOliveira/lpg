//! Tests of the server endpoint (rmp #512), over connections in memory
//! ([`crate::test_support::bolt`]).
//!
//! What a message is answered in each state is written here from the records
//! of Neo4j 2026.09.0 (`tools/bolt-drivers/records/neo4j/raw.json`, rmp
//! #514), and where a requirement of lpg decides otherwise, from it.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use rand::RngExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use super::{INLINE, Server, Settings};
use crate::api::{Limits, Parameters, TransactionOptions};
use crate::auth::Object;
use crate::bolt::packstream::Limits as Bounds;
use crate::bolt::value::Data;
use crate::bolt::{Version, tag};
use crate::obs::names::bolt as names;
use crate::obs::recording::RecordingSink;
use crate::proc::{ReadContext, ReadProcedure, Rows, Signature};
use crate::storage::error::Error as StorageError;
use crate::storage::fault::{Crash, Kind};
use crate::storage::memory::Reservation;
use crate::sync::Arc;
use crate::test_support::bolt::{
    Accounts, PASSWORD, Peer, Reply, at, map, names as keys, plain, request, text,
};
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::bolt as generate;
use crate::test_support::{OWNER, TestContext, WAIT_BOUND, lpg_test, wait_until};
use crate::types::Value;
use crate::{ConstraintKind, Database, Entity, Error, Options, Session};

const V50: Version = Version::new(5, 0);
const V54: Version = Version::new(5, 4);
const V57: Version = Version::new(5, 7);
const V58: Version = Version::new(5, 8);
const V61: Version = Version::new(6, 1);

const ADDRESS: &str = "db.example:7687";
const HOME: &str = "/public/lpg";

const INVALID: &str = "Neo.ClientError.Request.Invalid";
const FORMAT: &str = "Neo.ClientError.Request.InvalidFormat";

/// 1.6 thousand million rows: it runs until it is stopped.
const LONG: &str = "MATCH (a:P), (b:P), (c:P), (d:P) RETURN count(*) AS n";

struct Served {
    db: Database,
    auth: Arc<Accounts>,
    sink: Arc<RecordingSink>,
    server: Server,
}

/// A database whose cap is at least 64 MiB and whose reservations are not
/// refused at random, with an endpoint.
async fn serve(ctx: &mut TestContext, auth: Accounts) -> Served {
    serve_within(ctx, auth, 64 << 20).await
}

/// [`serve`] with a cap of at least `cap` bytes.
async fn serve_within(ctx: &mut TestContext, auth: Accounts, cap: u64) -> Served {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    ctx.env().cap = ctx.env().cap.max(cap);
    serve_another(ctx, auth).await
}

/// Another database with an endpoint, in the environment of the first.
async fn serve_another(ctx: &mut TestContext, auth: Accounts) -> Served {
    let auth = Arc::new(auth);
    let sink = Arc::new(RecordingSink::default());
    let mut options = Options::new(auth.clone());
    options.metrics = Some(sink.clone());
    let db = ctx.new_database_with(options).await;
    let server = Server::new(db.clone(), ADDRESS, Limits::default(), auth.clone());
    Served {
        db,
        auth,
        sink,
        server,
    }
}

impl Served {
    async fn session(&self) -> Session {
        self.db.session(OWNER, None, None).await.unwrap()
    }

    /// Runs `gql` through the Rust API and returns its rows.
    async fn direct(&self, gql: &str) -> Vec<Vec<Value>> {
        let mut rows = Vec::new();
        let mut st = self
            .session()
            .await
            .execute(gql, Parameters::new())
            .await
            .unwrap_or_else(|e| panic!("{gql}: {e}"));
        while let Some(r) = st.next().await.unwrap() {
            rows.push(r);
        }
        rows
    }

    /// Inserts `n` nodes `(:P {i: 1..=n})`.
    async fn fill(&self, n: i64) {
        let l = Value::List((1..=n).map(Value::Int).collect());
        let session = self.session().await;
        let gql = "FOR i IN $l INSERT (:P {i: i})";
        let st = session.execute(gql, Parameters::from([("l".to_string(), l)]));
        let mut st = st.await.unwrap();
        while st.next().await.unwrap().is_some() {}
    }

    /// The number of nodes.
    async fn nodes(&self) -> i64 {
        match self.direct("MATCH (n) RETURN count(*) AS n").await[0][0] {
            Value::Int(n) => n,
            ref v => panic!("{v:?}"),
        }
    }

    /// Asserts that no transaction is open.
    async fn idle(&self) {
        let open = self.session().await.list_transactions().await.unwrap();
        assert!(open.is_empty(), "{open:?}");
    }

    async fn close(self) {
        self.db.close().await.unwrap();
    }
}

fn none() -> Value {
    map(&[])
}

/// The states of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Negotiation,
    Authentication,
    Ready,
    Streaming,
    Transaction,
    /// A transaction with an open result.
    TransactionStreaming,
    Failed,
}

const STATES: [At; 7] = [
    At::Negotiation,
    At::Authentication,
    At::Ready,
    At::Streaming,
    At::Transaction,
    At::TransactionStreaming,
    At::Failed,
];

/// A connection of `version` in the state `at`, which it does not have.
async fn reach(ctx: &mut TestContext, s: &Served, version: Version, at: At) -> Peer {
    let mut p = Peer::shake(&s.server, version, ctx.rng()).await;
    if at == At::Negotiation {
        return p;
    }
    if at == At::Authentication {
        p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        return p;
    }
    p.log_on(OWNER).await.success();
    let run = [text("MATCH (n:P) RETURN n.i AS i"), none(), none()];
    match at {
        At::Streaming => {
            p.ask(tag::RUN, &run).await.success();
        }
        At::Transaction => {
            p.ask(tag::BEGIN, &[none()]).await.success();
        }
        At::TransactionStreaming => {
            p.ask(tag::BEGIN, &[none()]).await.success();
            p.ask(tag::RUN, &run).await.success();
        }
        At::Failed => {
            let bad = [text("RETURN"), none(), none()];
            p.ask(tag::RUN, &bad).await.failure();
        }
        _ => {}
    }
    p
}

/// What a message is answered.
#[derive(Debug, Clone, PartialEq)]
enum Want {
    Success,
    /// Rows, then `SUCCESS`.
    Rows,
    Ignored,
    /// `FAILURE` with these codes from 5.7, after which `RESET` succeeds.
    Fails(&'static str),
    /// `FAILURE` with these codes from 5.7, then the end.
    Closes(&'static str),
    /// The end, without an answer.
    Silent,
}

const ILLEGAL: Want = Want::Closes("Neo.ClientError.Request.Invalid 08N06>08N10");

/// The requests with valid fields, but for `GOODBYE`.
fn requests() -> Vec<(u8, Vec<Value>)> {
    let all = map(&[("n", Value::Int(-1))]);
    vec![
        (tag::HELLO, vec![map(&Peer::agent())]),
        (tag::LOGON, vec![map(&Peer::token(OWNER))]),
        (tag::LOGOFF, vec![]),
        (tag::RESET, vec![]),
        (tag::RUN, vec![text("RETURN 1 AS x"), none(), none()]),
        (tag::PULL, vec![all.clone()]),
        (tag::DISCARD, vec![all]),
        (tag::BEGIN, vec![none()]),
        (tag::COMMIT, vec![]),
        (tag::ROLLBACK, vec![]),
        (tag::ROUTE, vec![none(), Value::List([].into()), none()]),
        (tag::TELEMETRY, vec![Value::Int(0)]),
    ]
}

/// The recorded answer to a request with valid fields.
fn answer(request: u8, at: At, version: Version) -> Want {
    let since = |minor| version >= Version::new(5, minor);
    if matches!(request, tag::LOGON | tag::LOGOFF) && !since(1)
        || request == tag::TELEMETRY && !since(4)
    {
        return Want::Silent;
    }
    let open = matches!(at, At::Streaming | At::TransactionStreaming);
    let explicit = matches!(at, At::Transaction | At::TransactionStreaming);
    let known = !matches!(at, At::Negotiation | At::Authentication);
    let allowed = match request {
        tag::HELLO => at == At::Negotiation,
        tag::LOGON => at == At::Authentication,
        tag::RESET => known,
        _ if at == At::Failed => {
            return if matches!(request, tag::BEGIN | tag::LOGOFF) {
                ILLEGAL
            } else {
                Want::Ignored
            };
        }
        tag::RUN => at == At::Ready || explicit,
        tag::PULL | tag::DISCARD if open => {
            return if request == tag::PULL {
                Want::Rows
            } else {
                Want::Success
            };
        }
        // A transaction without a result.
        tag::PULL | tag::DISCARD if explicit => {
            return Want::Fails("Neo.ClientError.Request.InvalidFormat 08N06>22004");
        }
        tag::COMMIT | tag::ROLLBACK => explicit,
        tag::LOGOFF | tag::BEGIN | tag::ROUTE | tag::TELEMETRY => at == At::Ready,
        _ => false,
    };
    if allowed { Want::Success } else { ILLEGAL }
}

/// Sends `message` to `p` and checks the answer and what follows it.
async fn check(mut p: Peer, what: &str, message: &[u8], want: Want) {
    let version = p.version;
    p.send_raw(message).await;
    let codes = |reply: Reply, want: &str| {
        let got = reply.codes();
        let want = if version >= V57 {
            want
        } else {
            want.split(' ').next().unwrap()
        };
        assert_eq!(got, want, "{what}");
    };
    match want {
        Want::Success => {
            let r = p.receive().await;
            assert!(matches!(r, Some(Reply::Success(_))), "{what}: {r:?}");
        }
        Want::Rows => {
            let mut rows = 0;
            loop {
                match p.reply().await {
                    Reply::Record(_) => rows += 1,
                    Reply::Success(_) => break,
                    r => panic!("{what}: {r:?}"),
                }
            }
            assert_eq!(rows, 200, "{what}");
        }
        Want::Ignored => assert_eq!(p.receive().await, Some(Reply::Ignored), "{what}"),
        Want::Fails(want) => {
            codes(p.reply().await, want);
            p.reset().await;
            assert_eq!(p.rows("RETURN 1 AS x").await.len(), 1, "{what}");
        }
        Want::Closes(want) => {
            codes(p.reply().await, want);
            return p.closed().await;
        }
        Want::Silent => return p.closed().await,
    }
    p.leave().await;
}

// Every state and message of each version, with invalid ones (the first
// acceptance criterion of rmp #512). A drop of the connection in each state
// leaves no transaction (its fifth one): `check` leaves without a word.
lpg_test! {
    async fn bolt_answers_each_message_in_each_state(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        // Every version at least twice over the runs of the suite: two of
        // them in each.
        let mut versions = Version::SUPPORTED.to_vec();
        ctx.shuffle(&mut versions);
        let n = ctx.at_least(3);
        for version in versions.into_iter().take(n) {
            for at in STATES {
                if at == At::Authentication && version == V50 {
                    continue;
                }
                for (tag, fields) in requests() {
                    let message = request(tag, &fields, version);
                    let mut want = answer(tag, at, version);
                    if tag == tag::HELLO && at == At::Negotiation && version == V50 {
                        // It has no credentials.
                        want = Want::Closes("Neo.ClientError.Security.Unauthorized");
                    }
                    let p = reach(ctx, &s, version, at).await;
                    let what = format!("{version:?} {at:?} {tag:#x}");
                    check(p, &what, &message, want.clone()).await;
                    // Another number of fields.
                    if matches!(want, Want::Success | Want::Rows) {
                        let mut fields = fields.clone();
                        if fields.is_empty() || ctx.next_in(0..2u8) == 0 {
                            fields.push(none());
                        } else {
                            fields.pop();
                        }
                        let codes = "Neo.ClientError.Request.InvalidFormat 08N11>22N57";
                        let known = !matches!(at, At::Negotiation | At::Authentication);
                        let want = if known { Want::Fails(codes) } else { Want::Closes(codes) };
                        let p = reach(ctx, &s, version, at).await;
                        let message = request(tag, &fields, version);
                        check(p, &format!("{what} with {fields:?}"), &message, want).await;
                    }
                }
                let p = reach(ctx, &s, version, at).await;
                check(p, "GOODBYE", &[0xB0, tag::GOODBYE], Want::Silent).await;
                // Tags that no client sends.
                for tag in [tag::SUCCESS, tag::RECORD, 0x55] {
                    let p = reach(ctx, &s, version, at).await;
                    check(p, "unknown", &request(tag, &[none()], version), Want::Silent).await;
                }
                // Not a structure.
                let known = !matches!(at, At::Negotiation | At::Authentication);
                let codes = "Neo.ClientError.Request.Invalid 22G03>22N01";
                let want = match at {
                    At::Failed => Want::Ignored,
                    _ if known => Want::Fails(codes),
                    _ => Want::Closes(codes),
                };
                let p = reach(ctx, &s, version, at).await;
                check(p, &format!("{version:?} {at:?} 1"), &[0x01], want).await;
            }
        }
        s.idle().await;
        s.close().await;
    }
}

// The metadata of each version, as recorded.
lpg_test! {
    async fn bolt_metadata_of_each_version(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        for version in Version::SUPPORTED {
            let since = |minor| version >= Version::new(5, minor);
            let mut p = Peer::shake(&s.server, version, ctx.rng()).await;
            let mut hello = Peer::agent();
            if version == V50 {
                hello.extend(Peer::token(OWNER));
            }
            let m = p.ask(tag::HELLO, &[map(&hello)]).await.success();
            assert_eq!(keys(&m), ["server", "connection_id", "hints"]);
            let name = concat!("Neo4j/2026.09.0 compatible - lpg/", env!("CARGO_PKG_VERSION"));
            assert_eq!(at(&m, "server"), Some(&text(name)));
            // Twice the time between two empty chunks.
            let hints = map(&[("connection.recv_timeout_seconds", Value::Int(120))]);
            assert_eq!(at(&m, "hints"), Some(&hints));
            if since(1) {
                let m = p.ask(tag::LOGON, &[map(&Peer::token(OWNER))]).await.success();
                let want: &[(&str, Value)] = if since(8) {
                    &[("advertised_address", text(ADDRESS))]
                } else {
                    &[]
                };
                assert_eq!(m, map(want));
            }
            let db: &[&str] = if since(8) { &["db"] } else { &[] };
            let status: &[&str] = if since(6) { &["statuses"] } else { &[] };
            let params = Parameters::new();

            // An auto-commit write.
            let m = p.run("INSERT (:Q {a: 1})-[:R]->(:Q)", &params, none()).await;
            let m = m.success();
            assert_eq!(keys(&m), [&["fields", "t_first"], db].concat());
            assert_eq!(at(&m, "fields"), Some(&Value::List([].into())));
            let (rows, last) = p.pull(tag::PULL, -1).await;
            assert!(rows.is_empty());
            let m = last.success();
            assert_eq!(
                keys(&m),
                [&["bookmark", "type", "t_last", "db", "stats"], status].concat()
            );
            assert_eq!(at(&m, "type"), Some(&text("w")));
            assert_eq!(at(&m, "db"), Some(&text(HOME)));
            let int = Value::Int;
            let stats = map(&[
                ("contains-updates", Value::Bool(true)),
                ("nodes-created", int(2)),
                ("relationships-created", int(1)),
                ("properties-set", int(1)),
                ("labels-added", int(2)),
            ]);
            assert_eq!(at(&m, "stats"), Some(&stats));
            // From 5.6, with the diagnostic record of GA08 (rmp #591).
            let note = |code, description, operation, number| {
                since(6).then(|| {
                    Value::List(
                        [map(&[
                            ("gql_status", text(code)),
                            ("status_description", text(description)),
                            (
                                "diagnostic_record",
                                map(&[
                                    ("OPERATION", text(operation)),
                                    ("OPERATION_CODE", text(number)),
                                    ("CURRENT_SCHEMA", text("/public")),
                                ]),
                            ),
                        ])]
                        .into(),
                    )
                })
            };
            let omitted = note(
                "00001",
                "note: successful completion - omitted result",
                "DATA-MODIFYING STATEMENT",
                "4",
            );
            assert_eq!(at(&m, "statuses"), omitted.as_ref());

            // A catalog statement.
            p.run("CREATE GRAPH g ANY", &params, none()).await.success();
            let m = p.pull(tag::PULL, -1).await.1.success();
            assert_eq!(at(&m, "type"), Some(&text("s")));
            let stats = map(&[
                ("contains-system-updates", Value::Bool(true)),
                ("system-updates", int(1)),
            ]);
            assert_eq!(at(&m, "stats"), Some(&stats));
            p.rows("DROP GRAPH g").await;

            // In a transaction, a read, page by page.
            let m = p.ask(tag::BEGIN, &[none()]).await.success();
            assert_eq!(keys(&m), db);
            let m = p.run("MATCH (n:Q) RETURN n.a AS a", &params, none()).await;
            let m = m.success();
            assert_eq!(keys(&m), ["fields", "qid", "t_first"]);
            assert_eq!(at(&m, "fields"), Some(&Value::List([text("a")].into())));
            assert_eq!(at(&m, "qid"), Some(&int(0)));
            let (rows, last) = p.pull(tag::PULL, 1).await;
            assert_eq!(rows.len(), 1);
            assert_eq!(last.success(), map(&[("has_more", Value::Bool(true))]));
            let m = p.pull(tag::PULL, -1).await.1.success();
            assert_eq!(keys(&m), [&["type", "t_last", "db"], status].concat());
            assert_eq!(at(&m, "type"), Some(&text("r")));
            assert_eq!(
                at(&m, "statuses"),
                note("00000", "note: successful completion", "QUERY STATEMENT", "5").as_ref()
            );
            p.run("MATCH (n:None) RETURN n", &params, none()).await.success();
            let m = p.pull(tag::PULL, -1).await.1.success();
            assert_eq!(at(&m, "statuses"), note("02000", "note: no data", "QUERY STATEMENT", "5").as_ref());
            let m = p.ask(tag::COMMIT, &[]).await.success();
            assert_eq!(keys(&m), ["bookmark"]);
            p.ask(tag::BEGIN, &[none()]).await.success();
            assert_eq!(p.ask(tag::ROLLBACK, &[]).await.success(), none());
            assert_eq!(p.ask(tag::RESET, &[]).await.success(), none());

            // A failure (FR-BOLT-006).
            let m = p.run("RETURN\n 1 +", &params, none()).await.failure();
            if since(7) {
                assert_eq!(
                    keys(&m)[..5],
                    ["neo4j_code", "gql_status", "message", "description", "diagnostic_record"]
                );
                assert_eq!(at(&m, "gql_status"), Some(&text("42001")));
                let class = at(&m, "diagnostic_record._classification");
                assert_eq!(class, Some(&text("CLIENT_ERROR")));
                let line = at(&m, "diagnostic_record._position.line");
                assert_eq!(line, Some(&int(2)));
            } else {
                assert_eq!(keys(&m), ["code", "message"]);
            }
            let code = at(&m, "neo4j_code").or(at(&m, "code"));
            assert_eq!(code, Some(&text("Neo.ClientError.Statement.SyntaxError")));
            p.reset().await;

            if since(4) {
                // FR-BOLT-010.
                for v in [Value::Int(0), Value::Int(9), text("x")] {
                    assert_eq!(p.ask(tag::TELEMETRY, &[v]).await.success(), none());
                }
            }
            if since(1) {
                // FR-BOLT-014.
                assert_eq!(p.ask(tag::LOGOFF, &[]).await.success(), none());
                p.ask(tag::LOGON, &[map(&Peer::token("u2"))]).await.success();
                p.rows("RETURN 1 AS x").await;
            }
            p.send(tag::GOODBYE, &[]).await;
            p.closed().await;
        }
        // The handshake of a new driver.
        let mut p = Peer::negotiate(&s.server, ctx.rng()).await;
        assert_eq!(p.version, V61);
        let m = p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        assert_eq!(at(&m, "protocol_version"), Some(&text("6.1")));
        p.leave().await;
        s.close().await;
    }
}

// Fields with wrong values, as recorded, and the ones that are ignored.
lpg_test! {
    async fn bolt_checks_the_fields_of_messages(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let int = Value::Int;
        let list = |v: &[Value]| Value::List(v.to_vec().into());
        let typed = "08N06>08N06>22G03>22N01";
        let extras: &[(&str, Value, &str)] = &[
            ("mode", text("x"), "08N06>08N06>22N04"),
            ("mode", int(1), typed),
            ("db", int(1), typed),
            ("imp_user", int(1), typed),
            ("tx_timeout", text("1"), typed),
            ("tx_metadata", int(1), typed),
            ("notifications_minimum_severity", text("x"), "08N06>08N06>22N04"),
        ];
        let query = |extra: Value| [text("RETURN 1 AS x"), none(), extra];
        for (name, value, codes) in extras {
            let extra = map(&[(name, value.clone())]);
            let want = format!("{INVALID} {codes}");
            assert_eq!(p.ask(tag::BEGIN, std::slice::from_ref(&extra)).await.codes(), want, "{name}");
            p.reset().await;
            assert_eq!(p.ask(tag::RUN, &query(extra)).await.codes(), want, "{name}");
            p.reset().await;
        }
        for wrong in [text("x"), list(&[int(1)])] {
            let extra = map(&[("bookmarks", wrong)]);
            let r = p.ask(tag::BEGIN, std::slice::from_ref(&extra)).await.codes();
            assert_eq!(r, format!("{INVALID} 08N06>22G03>22N01"));
            p.reset().await;
            let r = p.ask(tag::RUN, &query(extra)).await.codes();
            assert_eq!(r, format!("{INVALID} {typed}"));
            p.reset().await;
        }
        for (name, value) in [
            ("mode", Value::Null),
            ("db", Value::Null),
            ("db", text("")),
            ("tx_timeout", Value::Null),
            ("tx_timeout", int(-1)),
            ("tx_timeout", int(0)),
            ("tx_timeout", int(i64::MAX)),
            ("bookmarks", list(&[])),
            ("notifications_minimum_severity", text("OFF")),
            ("a new field", int(1)),
        ] {
            let extra = map(&[(name, value)]);
            p.ask(tag::BEGIN, std::slice::from_ref(&extra)).await.success();
            p.ask(tag::ROLLBACK, &[]).await.success();
            p.ask(tag::RUN, &query(extra)).await.success();
            p.pull(tag::PULL, -1).await.1.success();
        }
        for fields in [
            [int(1), none(), none()],
            [Value::Null, none(), none()],
            [text("RETURN 1 AS x"), int(1), none()],
            [text("RETURN 1 AS x"), Value::Null, none()],
        ] {
            let r = p.ask(tag::RUN, &fields).await.codes();
            assert_eq!(r, format!("{INVALID} 08N06>22G03>22N01"));
            p.reset().await;
        }

        // The rows of PULL and DISCARD.
        for tag in [tag::PULL, tag::DISCARD] {
            for (n, codes) in [
                (int(0), "08N06>08N06>22N03"),
                (int(-2), "08N06>08N06>22N03"),
                (text("1"), typed),
                (Value::Null, "08N06>08N06>22N05>22004"),
            ] {
                p.ask(tag::RUN, &query(none())).await.success();
                let r = p.ask(tag, &[map(&[("n", n)])]).await.codes();
                assert_eq!(r, format!("{INVALID} {codes}"));
                p.reset().await;
            }
            // An auto-commit statement has one result, whatever the qid.
            p.ask(tag::RUN, &query(none())).await.success();
            p.send(tag, &[map(&[("n", int(1)), ("qid", int(7))])]).await;
            let mut r = p.reply().await;
            if tag == tag::PULL {
                assert!(matches!(r, Reply::Record(_)));
                r = p.reply().await;
            }
            assert_eq!(at(&r.success(), "type"), Some(&text("r")));
        }

        // Bytes that are no value, too deep a value, and bytes after it.
        let run = |params: &[u8], rest: &[u8]| {
            let mut m = vec![0xB3, tag::RUN, 0x81, b'x'];
            m.extend_from_slice(params);
            m.push(0xA0);
            m.extend_from_slice(rest);
            m
        };
        let deep: Vec<u8> = std::iter::repeat_n(0x91, 5_000).chain([1]).collect();
        let deep = [&[0xA1, 0x81, b'k'], &deep[..]].concat();
        for m in [run(&[0xC4], &[]), run(&deep, &[]), run(&[0xA0], &[1]), run(&[0xA5], &[])] {
            p.send_raw(&m).await;
            assert!(p.reply().await.codes().starts_with(INVALID), "{:x?}", &m[..8]);
            p.reset().await;
        }
        p.leave().await;
        s.idle().await;
        s.close().await;
    }
}

// FR-BOLT-011 and FR-BOLT-013.
lpg_test! {
    async fn bolt_authenticates_through_the_authoriser(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let refused = "Neo.ClientError.Security.Unauthorized 42NFF";
        let token = |scheme: Value, principal: Value, credentials: Value| {
            vec![("scheme", scheme), ("principal", principal), ("credentials", credentials)]
        };
        let good = [
            (token(text("basic"), text("u"), text(PASSWORD)), ("basic", "u:a secret")),
            (token(text("bearer"), Value::Null, text(PASSWORD)), ("bearer", "a secret")),
        ];
        let bad = [
            token(text("basic"), text("u"), text("wrong")),
            token(text("none"), Value::Null, Value::Null),
            token(Value::Null, text("u"), text(PASSWORD)),
            token(text("basic"), Value::Int(1), text(PASSWORD)),
            // `a:a secret` would be user `a` of another client.
            token(text("basic"), text("a:a secret"), text("")),
            vec![],
        ];
        for version in [V50, V57, V61] {
            for (t, (scheme, credentials)) in &good {
                s.auth.logins.lock().unwrap().clear();
                let mut p = Peer::shake(&s.server, version, ctx.rng()).await;
                offer(&mut p, t).await.success();
                let got = s.auth.logins.lock().unwrap().clone();
                assert_eq!(got, [(scheme.to_string(), credentials.to_string())]);
                p.rows("RETURN 1 AS x").await;
                p.leave().await;
            }
            for t in &bad {
                let mut p = Peer::shake(&s.server, version, ctx.rng()).await;
                let r = offer(&mut p, t).await;
                assert!(refused.starts_with(&r.codes()), "{t:?}");
                p.closed().await;
            }
        }
        let known = s.auth.logins.lock().unwrap().clone();
        assert!(known.iter().all(|(_, c)| c != "a:a secret:"), "{known:?}");

        // No fields at all is the scheme `none`: the Python driver sends
        // that for no authentication.
        s.auth.logins.lock().unwrap().clear();
        let mut p = Peer::shake(&s.server, V61, ctx.rng()).await;
        offer(&mut p, &[]).await.codes();
        assert_eq!(*s.auth.logins.lock().unwrap(), [("none".to_string(), String::new())]);
        // A client that is refused and stays: the endpoint takes what it
        // still sends, for a while, and then ends by itself.
        assert_eq!(p.receive().await, None);
        for _ in 0..3 {
            p.send(tag::RESET, &[]).await;
        }
        p.ends().await;

        // HELLO without its fields.
        for (fields, codes) in [
            (vec![], "08N06>22N05>22004"),
            (vec![("user_agent", Value::Int(1))], "08N06>22G03>22N01"),
            (vec![("user_agent", text("x"))], "08N06>22G03>22N01"),
        ] {
            let mut p = Peer::shake(&s.server, V61, ctx.rng()).await;
            let r = p.ask(tag::HELLO, &[map(&fields)]).await.codes();
            assert_eq!(r, format!("{INVALID} {codes}"));
            p.closed().await;
        }
        s.idle().await;
        s.close().await;
    }
}

/// Sends `HELLO`, and the credentials `token` where the version has them.
async fn offer(p: &mut Peer, token: &[(&'static str, Value)]) -> Reply {
    let mut hello = Peer::agent();
    if p.version == V50 {
        hello.extend_from_slice(token);
        return p.ask(tag::HELLO, &[map(&hello)]).await;
    }
    p.ask(tag::HELLO, &[map(&hello)]).await.success();
    p.ask(tag::LOGON, &[map(token)]).await
}

// FR-BOLT-004, FR-BOLT-005: a value sent as a parameter comes back; a graph
// element comes with its contents, and not to a principal refused `Read`.
lpg_test! {
    async fn bolt_returns_values_and_elements(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.direct("INSERT (:A&B {k: 1, s: 'x'})-[:R {w: 25e-1}]->(:C)").await;
        for version in [V50, V58, V61] {
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            let gql = "MATCH q = (n:A)-[r:R]->(m:C) RETURN n, r, q, [n, m] AS l, n.k AS k, \
                       ELEMENT_ID(n) AS i, ELEMENT_ID(r) AS j";
            let rows = p.rows(gql).await;
            let [Data::Node(n), Data::Edge(r), Data::Path(_), Data::List(l), k, i, j] = &rows[0][..]
            else {
                panic!("{rows:?}")
            };
            assert_eq!(*k, Data::Value(Value::Int(1)));
            let mut labels: Vec<&str> = n.labels.iter().map(|l| &**l).collect();
            labels.sort_unstable();
            assert_eq!(labels, ["A", "B"]);
            let mut props = n.properties.clone();
            props.sort_by(|a, b| a.0.cmp(&b.0));
            let value = |v| Data::Value(v);
            assert_eq!(props, [
                (Arc::from("k"), value(Value::Int(1))),
                (Arc::from("s"), value(text("x"))),
            ]);
            assert_eq!(*n.element_id, *n.id.to_string());
            // ELEMENT_ID (G100) names an element as the protocol does.
            assert_eq!(*i, value(text(&n.element_id)));
            assert_eq!(*j, value(text(&r.element_id)));
            assert_eq!(&*r.kind, "R");
            assert_eq!(r.properties, [(Arc::from("w"), value(Value::Float(2.5)))]);
            assert_eq!(l[0], rows[0][0]);
            assert!(matches!(&l[1], Data::Node(m) if &*m.labels[0] == "C"));

            for _ in 0..20 {
                let mut bytes = Vec::new();
                let Data::Value(v) = generate::sent(ctx.rng(), &mut bytes, V50, 3) else {
                    continue;
                };
                let params = Parameters::from([("x".to_string(), v)]);
                let r = p.run("RETURN $x AS x", &params, none()).await;
                if let Reply::Failure(m) = &r {
                    // A value outside of lpg's range.
                    assert!(!format!("{m:?}").contains("panic"), "{m:?}");
                    p.reset().await;
                    continue;
                }
                r.success();
                let (rows, last) = p.pull(tag::PULL, -1).await;
                last.success();
                assert!(crate::types::lexical::bit_eq(&plain(rows[0][0].clone()), &params["x"]));
            }
            p.leave().await;
        }
        let object = Object::Catalog(HOME.to_string());
        s.auth.refused.lock().unwrap().push(("u2".to_string(), object));
        let mut p = Peer::connect(&s.server, V61, "u2", ctx.rng()).await;
        // The row holds an element, though the statement reads nothing.
        let gql = "INSERT (n:Secret {k: 'secret'}) RETURN n";
        let r = p.query(gql, &Parameters::new(), none()).await.unwrap_err();
        assert!(!format!("{r:?}").contains("secret"));
        assert_eq!(r.codes(), "Neo.ClientError.Security.Forbidden 42NFF");
        p.reset().await;
        // Nobody receives the rows of a DISCARD.
        p.run(gql, &Parameters::new(), none()).await.success();
        assert_eq!(p.pull(tag::DISCARD, -1).await.0.len(), 0);
        p.leave().await;
        assert_eq!(s.nodes().await, 3);
        s.close().await;
    }
}

// rmp #592: a number that Bolt lacks is an `UnsupportedType` in the rows of
// 6.0 and later; before it the query fails with 22N00, and the connection goes
// on after a `RESET`.
lpg_test! {
    async fn bolt_sends_numbers_that_it_lacks_as_unsupported(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.direct("INSERT (:N {v: 1.5M})").await;
        for version in Version::SUPPORTED {
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            for (gql, name) in [
                ("RETURN 1.5M AS v", "DECIMAL"),
                ("RETURN 9223372036854775808 AS v", "INTEGER"),
                ("RETURN CAST('1E400' AS FLOAT256) AS v", "FLOAT"),
                ("MATCH (n:N) RETURN n.v AS v", "DECIMAL"),
            ] {
                let r = p.query(gql, &Parameters::new(), none()).await;
                if version >= Version::new(6, 0) {
                    let rows = r.unwrap_or_else(|r| panic!("{version:?} {gql}: {r:?}")).rows;
                    let [Data::Unsupported(u)] = &rows[0][..] else { panic!("{rows:?}") };
                    assert_eq!((&*u.name, u.minimum), (name, (255, 255)), "{gql}");
                } else {
                    let codes = r.unwrap_err().codes();
                    assert!(codes.starts_with("Neo.ClientError."), "{version:?} {gql}: {codes}");
                    // GQLSTATUS codes are in a `FAILURE` from 5.7.
                    let has_status = version >= Version::new(5, 7);
                    assert_eq!(codes.contains("22N00"), has_status, "{version:?} {gql}: {codes}");
                    p.reset().await;
                }
            }
            p.rows("RETURN 1 AS x").await;
            p.leave().await;
        }
        s.close().await;
    }
}

// rmp #580: a path passes an undirected edge from either of its ends, and an
// undirected self-loop: each step leads to the node that follows, whichever
// end is the start of the relationship that Bolt makes of the edge.
lpg_test! {
    async fn bolt_paths_pass_undirected_edges_from_each_end(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.direct("INSERT (a:A {k: 0})~[:R {k: 10}]~(b:B {k: 1}), (b)~[:R {k: 11}]~(b), \
                  (b)~[:R {k: 12}]~(:C {k: 2})").await;
        let k = |props: &[(Arc<str>, Data)]| match &props[0].1 {
            Data::Value(Value::Int(k)) => *k,
            other => panic!("{other:?}"),
        };
        for version in [V50, V58, V61] {
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            for (from, to, want) in [("A", "C", [0, 10, 1, 11, 1, 12, 2]), ("C", "A", [2, 12, 1, 11, 1, 10, 0])] {
                let gql = format!("MATCH q = (:{from})~[]~(:B)~[]~(:B)~[]~(:{to}) RETURN q");
                let rows = p.rows(&gql).await;
                let [Data::Path(q)] = &rows[0][..] else { panic!("{rows:?}") };
                let mut at = 0;
                let mut passed = vec![k(&q.nodes[0].properties)];
                for step in &q.steps {
                    let edge = &q.edges[step.edge];
                    let ends = [q.nodes[at].id, q.nodes[step.node].id];
                    let (start, end) = if step.forward { (0, 1) } else { (1, 0) };
                    assert_eq!([edge.start.0, edge.end.0], [ends[start], ends[end]], "{q:?}");
                    at = step.node;
                    passed.extend([k(&edge.properties), k(&q.nodes[at].properties)]);
                }
                assert_eq!((rows.len(), passed), (1, want.to_vec()));
            }
            p.leave().await;
        }
        s.close().await;
    }
}

// FR-BOLT-016, FR-API-008, FR-TX-004, TS-22 Several open results.
lpg_test! {
    async fn bolt_transactions(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(40).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let params = Parameters::new();
        let int = Value::Int;

        // Several results, pulled in another order, and one unknown.
        p.ask(tag::BEGIN, &[none()]).await.success();
        let gql = "MATCH (n:P) RETURN n.i AS i ORDER BY i";
        for qid in 0..3 {
            let m = p.run(gql, &params, none()).await.success();
            assert_eq!(at(&m, "qid"), Some(&int(qid)));
        }
        for (qid, n) in [(1, 15), (0, 40), (1, 25), (-1, 1), (2, -1)] {
            p.send(tag::PULL, &[map(&[("n", int(n)), ("qid", int(qid))])]).await;
            let mut rows = Vec::new();
            let last = loop {
                match p.reply().await {
                    Reply::Record(r) => rows.push(plain(r[0].clone())),
                    r => break r.success(),
                }
            };
            let from = match (qid, n) {
                (1, 25) => 16,
                (2, _) => 2,
                _ => 1,
            };
            let to = if n == -1 { 40 } else { from + n - 1 };
            assert_eq!(rows, (from..=to).map(int).collect::<Vec<_>>());
            let ended = at(&last, "has_more").is_none();
            assert_eq!(ended, to == 40, "{qid} {n}");
        }
        for qid in [1, 9] {
            let r = p.ask(tag::PULL, &[map(&[("n", int(1)), ("qid", int(qid))])]).await;
            assert_eq!(r.codes(), format!("{FORMAT} 08N06>22004"));
            assert_eq!(p.ask(tag::COMMIT, &[]).await, Reply::Ignored);
            p.reset().await;
            p.ask(tag::BEGIN, &[none()]).await.success();
        }
        p.ask(tag::ROLLBACK, &[]).await.success();

        // COMMIT stores the whole write of a statement that was not pulled,
        // whether it has rows or not.
        let write = |extra: &str| format!("FOR i IN $l INSERT (n:W {{i: i}}){extra}");
        let l = Value::List((1..=3_000).map(int).collect());
        let list = Parameters::from([("l".to_string(), l)]);
        for extra in ["", " RETURN n.i AS i"] {
            for pulled in [0, 7] {
                p.ask(tag::BEGIN, &[none()]).await.success();
                p.run(&write(extra), &list, none()).await.success();
                if pulled > 0 && !extra.is_empty() {
                    assert_eq!(p.pull(tag::PULL, pulled).await.0.len(), 7);
                }
                p.ask(tag::COMMIT, &[]).await.success();
                assert_eq!(s.nodes().await, 3040, "{extra} {pulled}");
                p.rows("MATCH (n:W) DELETE n").await;
            }
        }
        // Without COMMIT, and for an auto-commit statement without PULL,
        // nothing is stored.
        for end in [tag::ROLLBACK, tag::RESET] {
            p.ask(tag::BEGIN, &[none()]).await.success();
            p.run(&write(""), &list, none()).await.success();
            p.ask(end, &[]).await.success();
            assert_eq!(s.nodes().await, 40);
        }
        for extra in ["", " RETURN n.i AS i"] {
            p.run(&write(extra), &list, none()).await.success();
            p.reset().await;
            assert_eq!(s.nodes().await, 40, "{extra}");
        }
        // DISCARD stores it.
        p.run(&write(" RETURN n"), &list, none()).await.success();
        p.pull(tag::DISCARD, -1).await.1.success();
        assert_eq!(s.nodes().await, 3040);
        p.rows("MATCH (n:W) DELETE n").await;

        // Transactions are controlled by messages alone, sessions by none.
        for gql in [
            "START TRANSACTION",
            "COMMIT",
            "ROLLBACK",
            "SESSION SET GRAPH /public/lpg",
            "SESSION CLOSE",
        ] {
            // Twice: the second finds what the first may have cached.
            for _ in 0..2 {
                let r = p.run(gql, &params, none()).await.codes();
                assert!(r.ends_with(" 42000"), "{gql}: {r}");
                p.reset().await;
                p.ask(tag::BEGIN, &[none()]).await.success();
                p.run("INSERT (:W)", &params, none()).await.success();
                let r = p.run(gql, &params, none()).await.codes();
                assert!(r.ends_with(" 42000"), "{gql}: {r}");
                assert_eq!(p.ask(tag::COMMIT, &[]).await, Reply::Ignored);
                p.reset().await;
                assert_eq!(s.nodes().await, 40);
            }
        }

        // A read-only transaction.
        let read = map(&[("mode", text("r"))]);
        let denied = "Neo.ClientError.Statement.AccessMode 08N03>42N02";
        for gql in ["INSERT (:W)", "CREATE GRAPH g ANY"] {
            assert_eq!(p.run(gql, &params, read.clone()).await.codes(), denied);
            p.reset().await;
            p.ask(tag::BEGIN, std::slice::from_ref(&read)).await.success();
            assert_eq!(p.run(gql, &params, none()).await.codes(), denied);
            p.reset().await;
        }
        p.ask(tag::BEGIN, &[read]).await.success();
        p.run(gql, &params, none()).await.success();
        p.ask(tag::COMMIT, &[]).await.success();

        // Write skew: one of two serializable transactions fails, with a
        // code that the drivers retry.
        let mut q = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let count = "MATCH (n:Duty) RETURN count(*) AS n";
        for p in [&mut p, &mut q] {
            p.ask(tag::BEGIN, &[none()]).await.success();
            p.run(count, &params, none()).await.success();
            p.pull(tag::PULL, -1).await.1.success();
        }
        let mut failed = Vec::new();
        for p in [&mut p, &mut q] {
            p.run("INSERT (:Duty)", &params, none()).await.success();
            p.pull(tag::PULL, -1).await.1.success();
        }
        for p in [&mut p, &mut q] {
            if let r @ Reply::Failure(_) = p.ask(tag::COMMIT, &[]).await {
                failed.push(r.codes());
            }
        }
        assert_eq!(failed, ["Neo.TransientError.Transaction.Outdated 25N11"]);
        q.leave().await;

        // A commit that finds the database unusable stores nothing, so it may
        // be retried, as the next request.
        p.ask(tag::BEGIN, &[none()]).await.success();
        p.run("INSERT (:W)", &params, none()).await.success();
        p.pull(tag::PULL, -1).await.1.success();
        let engine = s.db.engine_handle();
        engine.core().health.fail(StorageError::Unusable);
        drop(engine);
        assert_eq!(
            p.ask(tag::COMMIT, &[]).await.codes(),
            "Neo.TransientError.General.DatabaseUnavailable 08N09"
        );
        p.reset().await;
        assert_eq!(
            p.ask(tag::BEGIN, &[none()]).await.codes(),
            "Neo.TransientError.General.DatabaseUnavailable 08N09"
        );
        p.leave().await;
        let _ = s.db.close().await;
    }
}

lpg_test! {
    /// rmp #520: a commit that fails while its record is made durable may be
    /// stored. The status says so from 5.7, and in every version the code is
    /// none that a driver retries.
    async fn a_commit_with_an_unknown_outcome_is_no_transient_error(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        ctx.env().cap = ctx.env().cap.max(64 << 20);
        // The next sync is the commit's, not that of a checkpoint.
        no_checkpoint_by_itself(ctx);
        for version in Version::SUPPORTED {
            for explicit in [true, false] {
                let s = serve_another(ctx, Accounts::default()).await;
                s.direct("INSERT (:W)").await;
                let engine = s.db.engine_handle();
                crate::tx::tests::pause_gc(&engine);
                drop(engine);
                let storage = ctx.life.storages[&s.db.inner.location].clone();
                let fail = || storage.fail_sync_data(storage.count(Kind::SyncData) + 1);
                let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
                let params = Parameters::new();
                let gql = "INSERT (n:W) RETURN 1 AS x";
                let last = if explicit {
                    p.ask(tag::BEGIN, &[none()]).await.success();
                    p.run(gql, &params, none()).await.success();
                    p.pull(tag::PULL, -1).await.1.success();
                    fail();
                    p.ask(tag::COMMIT, &[]).await
                } else {
                    p.run(gql, &params, none()).await.success();
                    fail();
                    p.pull(tag::PULL, -1).await.1
                };
                let code = "Neo.DatabaseError.Transaction.TransactionCommitFailed";
                let status = if version >= V57 { " 08007>50N00" } else { "" };
                assert_eq!(last.codes(), format!("{code}{status}"), "{version:?}");
                p.reset().await;
                // This statement did nothing.
                let next = p.run(gql, &params, none()).await.codes();
                let code = "Neo.TransientError.General.DatabaseUnavailable";
                assert!(next.starts_with(code), "{version:?}: {next}");
                p.leave().await;
                let _ = s.db.close().await;
                // For the check on close: what a reopen finds.
                storage.clear_faults();
                storage.crash(Crash::KeepAll).unwrap();
            }
        }
    }
}

/// What reaches the server while it makes a commit durable.
#[derive(Debug, Clone, Copy, PartialEq)]
enum During {
    Reset,
    Goodbye,
    /// The connection is lost.
    Lost,
    /// The time limit of the client.
    Timeout,
    Terminate,
}

lpg_test! {
    /// The commit's record is written and its sync is held, and then fails.
    /// Nothing that comes meanwhile stops the commit, or makes its answer one
    /// that a driver retries, which would store the data twice.
    async fn nothing_that_stops_a_statement_hides_an_unknown_outcome(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        ctx.env().cap = ctx.env().cap.max(64 << 20);
        no_checkpoint_by_itself(ctx);
        let params = Parameters::new();
        for (version, during, explicit) in every_case(&[V50, V61]) {
            let what = format!("{version:?}, {during:?}, explicit: {explicit}");
            let s = serve_another(ctx, Accounts::default()).await;
            // The tokens have commits of their own.
            s.direct("INSERT (:W {v: 0})").await;
            crate::tx::tests::pause_gc(&s.db.engine_handle());
            let location = s.db.inner.location.clone();
            let storage = ctx.life.storages[&location].clone();
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            let limit = Duration::from_secs(1);
            let extra = if during == During::Timeout {
                map(&[("tx_timeout", Value::Int(1_000))])
            } else {
                none()
            };
            let gql = "INSERT (n:W {v: 1}) RETURN 1 AS x";
            let all = [map(&[("n", Value::Int(-1))])];
            let held = if explicit {
                p.ask(tag::BEGIN, &[extra]).await.success();
                p.run(gql, &params, none()).await.success();
                p.pull(tag::PULL, -1).await.1.success();
                let held = storage.hold_sync_data();
                p.send(tag::COMMIT, &[]).await;
                held
            } else {
                p.run(gql, &params, extra).await.success();
                let held = storage.hold_sync_data();
                p.send(tag::PULL, &all).await;
                held
            };
            held.reached().await;
            let mut peer = Some(p);
            match during {
                During::Reset => peer.as_mut().unwrap().send(tag::RESET, &[]).await,
                During::Goodbye => peer.as_mut().unwrap().send(tag::GOODBYE, &[]).await,
                During::Lost => peer = None,
                During::Timeout => tokio::time::sleep(limit + limit / 4).await,
                During::Terminate => {
                    let session = s.session().await;
                    let open = session.list_transactions().await.unwrap();
                    assert_eq!(open.len(), 1, "{what}");
                    assert!(!session.terminate_transaction(open[0].id).await.unwrap(), "{what}");
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(held);
            if let Some(mut p) = peer {
                let mut last = p.receive().await;
                // The row of the statement comes before its end.
                while matches!(last, Some(Reply::Record(_))) {
                    last = p.receive().await;
                }
                match last {
                    // Nothing is said to a client that has left.
                    None => assert_eq!(during, During::Goodbye, "{what}"),
                    Some(r) => {
                        let code = "Neo.DatabaseError.Transaction.TransactionCommitFailed";
                        let status = if version >= V57 { " 08007>50N00" } else { "" };
                        assert_eq!(r.codes(), format!("{code}{status}"), "{what}");
                    }
                }
            }
            s.settled().await;
            let _ = s.db.close().await;
            storage.clear_faults();
            storage.crash(Crash::KeepAll).unwrap();
            let db = ctx.open_database(&location).await;
            let session = db.session(OWNER, None, None).await.unwrap();
            let mut rows = session
                .execute("MATCH (n:W {v: 1}) RETURN count(*) AS n", Parameters::new())
                .await
                .unwrap();
            assert_eq!(rows.next().await.unwrap(), Some(vec![Value::Int(1)]), "{what}");
            drop(rows);
            db.close().await.unwrap();
        }
    }
}

/// Each version with each [`During`], in a transaction and without.
fn every_case(versions: &[Version]) -> Vec<(Version, During, bool)> {
    use During::*;
    let mut all = Vec::new();
    for v in versions {
        for during in [Reset, Goodbye, Lost, Timeout, Terminate] {
            all.extend([true, false].map(|explicit| (*v, during, explicit)));
        }
    }
    all
}

/// Draws no checkpoint trigger that a small test reaches.
fn no_checkpoint_by_itself(ctx: &mut TestContext) {
    let t = &mut ctx.env().tuning;
    t.checkpoint_commits = 100_000;
    t.checkpoint_wal_bytes = 1 << 29;
    t.checkpoint_interval = Duration::from_secs(900);
}

lpg_test! {
    /// rmp #520, the other side: a checkpoint fails between the statement and
    /// the `COMMIT`. The commit writes nothing, so its code is one that a
    /// driver retries, and a reopen finds nothing of it.
    async fn a_commit_after_a_failed_checkpoint_stores_nothing(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        ctx.env().cap = ctx.env().cap.max(64 << 20);
        no_checkpoint_by_itself(ctx);
        for version in [V50, V61] {
            let s = serve_another(ctx, Accounts::default()).await;
            s.direct("INSERT (:W)").await;
            let location = s.db.inner.location.clone();
            let storage = ctx.life.storages[&location].clone();
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            p.ask(tag::BEGIN, &[none()]).await.success();
            p.run("INSERT (:W)", &Parameters::new(), none()).await.success();
            p.pull(tag::PULL, -1).await.1.success();
            let engine = s.db.engine_handle();
            crate::tx::tests::pause_gc(&engine);
            storage.fail_sync_data(storage.count(Kind::SyncData) + 1);
            engine.checkpoint().unwrap_err();
            drop(engine);
            let status = if version >= V57 { " 08N09" } else { "" };
            assert_eq!(
                p.ask(tag::COMMIT, &[]).await.codes(),
                format!("Neo.TransientError.General.DatabaseUnavailable{status}"),
                "{version:?}"
            );
            p.leave().await;
            let _ = s.db.close().await;
            storage.clear_faults();
            storage.crash(Crash::KeepAll).unwrap();
            let db = ctx.open_database(&location).await;
            let session = db.session(OWNER, None, None).await.unwrap();
            let mut rows = session
                .execute("MATCH (n:W) RETURN count(*) AS n", Parameters::new())
                .await
                .unwrap();
            assert_eq!(rows.next().await.unwrap(), Some(vec![Value::Int(1)]), "{version:?}");
            drop(rows);
            db.close().await.unwrap();
        }
    }
}

// FR-BOLT-007, FR-BOLT-009, FR-BOLT-012, FR-BOLT-018.
lpg_test! {
    async fn bolt_places_principals_and_routes(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.direct("CREATE SCHEMA /s").await;
        s.direct("CREATE GRAPH /s/g1 ANY").await;
        let session = s.session().await;
        for version in [V54, V61] {
            let mut p = Peer::connect(&s.server, version, OWNER, ctx.rng()).await;
            let to = |db: &str| map(&[("db", text(db))]);
            let new = version == V61;
            let shown = |m: &Value, path: &str| {
                assert_eq!(at(m, "db"), new.then(|| text(path)).as_ref());
            };
            // A graph, in a transaction and without.
            let m = p.ask(tag::BEGIN, &[to("/s/g1")]).await.success();
            shown(&m, "/s/g1");
            p.run("INSERT (:Inner)", &Parameters::new(), none()).await.success();
            let m = p.pull(tag::PULL, -1).await.1.success();
            assert_eq!(at(&m, "db"), Some(&text("/s/g1")));
            p.ask(tag::COMMIT, &[]).await.success();
            let count = "MATCH (n:Inner) RETURN count(*) AS n";
            for (db, n) in [("/s/g1", 1), ("s/g1", 1), ("", 0), (HOME, 0)] {
                let o = p.query(count, &Parameters::new(), to(db)).await.unwrap();
                assert_eq!(o.rows, [[Data::Value(Value::Int(n))]], "{db}");
            }
            // The next transaction is at home again.
            assert_eq!(p.rows(count).await, [[Data::Value(Value::Int(0))]]);
            // A schema.
            let o = p.query("CREATE GRAPH g2 ANY", &Parameters::new(), to("/s")).await;
            o.unwrap();
            let o = p.query("DROP GRAPH /s/g2", &Parameters::new(), none()).await;
            o.unwrap();
            for db in ["neo4j", "/s/none", "/none/g1"] {
                let r = p.ask(tag::BEGIN, &[to(db)]).await.codes();
                let want = "Neo.ClientError.Database.DatabaseNotFound 42001>42N00";
                assert!(want.starts_with(&r), "{r}");
                p.reset().await;
            }
            p.query("MATCH (n:Inner) DELETE n", &Parameters::new(), to("/s/g1")).await.unwrap();

            // Impersonation, and the metadata of a transaction.
            let as_u2 = map(&[
                ("imp_user", text("u2")),
                ("tx_metadata", map(&[("app", text("x"))])),
            ]);
            p.ask(tag::BEGIN, std::slice::from_ref(&as_u2)).await.success();
            let asked = s.auth.impersonations.lock().unwrap().pop();
            assert_eq!(asked, Some((OWNER.to_string(), "u2".to_string())));
            let open = session.list_transactions().await.unwrap();
            assert_eq!(open.len(), 1);
            assert_eq!(open[0].principal, "u2");
            assert_eq!(open[0].metadata.get("app"), Some(&text("x")));
            let own = "CREATE GRAPH mine ANY";
            p.run(own, &Parameters::new(), none()).await.success();
            p.ask(tag::ROLLBACK, &[]).await.success();
            p.run("RETURN 1 AS x", &Parameters::new(), as_u2).await.success();
            let open = session.list_transactions().await.unwrap();
            assert_eq!(open[0].metadata.get("app"), Some(&text("x")));
            p.pull(tag::PULL, -1).await.1.success();
            let nobody = map(&[("imp_user", text("nobody"))]);
            let r = p.ask(tag::BEGIN, &[nobody]).await.codes();
            assert!("Neo.ClientError.Security.Forbidden 42NFF".starts_with(&r), "{r}");
            p.reset().await;
            // The next one is the user's again.
            p.ask(tag::BEGIN, &[none()]).await.success();
            assert_eq!(session.list_transactions().await.unwrap()[0].principal, OWNER);
            p.ask(tag::ROLLBACK, &[]).await.success();

            // The routing table.
            for (extra, path) in [(none(), HOME), (to("/s/g1"), "/s/g1")] {
                let context = map(&[("address", text("elsewhere:1"))]);
                let fields = [context, Value::List([].into()), extra];
                let m = p.ask(tag::ROUTE, &fields).await.success();
                let one = |role| {
                    map(&[
                        ("addresses", Value::List([text(ADDRESS)].into())),
                        ("role", text(role)),
                    ])
                };
                let servers = [one("WRITE"), one("READ"), one("ROUTE")];
                let table = map(&[
                    ("ttl", Value::Int(300)),
                    ("db", text(path)),
                    ("servers", Value::List(servers.into())),
                ]);
                assert_eq!(m, map(&[("rt", table)]));
            }
            for (fields, codes) in [
                (
                    [none(), Value::List([].into()), to("none")],
                    "Neo.ClientError.Database.DatabaseNotFound 22000>22N51",
                ),
                (
                    [none(), Value::List([].into()), text("db")],
                    "Neo.ClientError.Request.Invalid 22G03>22N01",
                ),
            ] {
                let r = p.ask(tag::ROUTE, &fields).await.codes();
                assert!(codes.starts_with(&r), "{r}");
                p.reset().await;
            }
            p.leave().await;
        }
        drop(session);
        s.close().await;
    }
}

// FR-BOLT-017.
lpg_test! {
    async fn bolt_bookmarks(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let params = Parameters::new();
        let o = p.query("INSERT (:B)", &params, none()).await.unwrap();
        let first = at(&o.summary, "bookmark").unwrap().clone();
        let target = ctx.temp_dir().join("bookmark-backup");
        std::fs::create_dir(&target).unwrap();
        s.db.backup(&target).await.unwrap();
        p.ask(tag::BEGIN, &[none()]).await.success();
        p.run("INSERT (:B)", &params, none()).await.success();
        let m = p.ask(tag::COMMIT, &[]).await.success();
        let second = at(&m, "bookmark").unwrap().clone();
        assert_ne!(first, second);
        let with = |b: &Value| map(&[("bookmarks", Value::List([b.clone()].into()))]);
        let count = "MATCH (n:B) RETURN count(*) AS n";
        for b in [&first, &second] {
            let o = p.query(count, &params, with(b)).await.unwrap();
            assert_eq!(o.rows, [[Data::Value(Value::Int(2))]]);
            // One of a read names a commit that is there.
            let read = at(&o.summary, "bookmark").unwrap().clone();
            p.ask(tag::BEGIN, &[with(&read)]).await.success();
            p.ask(tag::ROLLBACK, &[]).await.success();
        }
        let Value::String(second_text) = &second else { panic!() };
        let (id, stamp) = second_text.rsplit_once(':').unwrap();
        let later = text(&format!("{id}:{}", stamp.parse::<u64>().unwrap() + 1_000_000));
        let other = text(&second_text.replacen(|c: char| c.is_ascii_hexdigit(), "x", 1));
        let unknown = "Neo.ClientError.Transaction.InvalidBookmark 08N12";
        let missing = "Neo.TransientError.Transaction.BookmarkTimeout 08N13>08N13";
        let bad = [
            (text("a text"), unknown),
            (text(""), unknown),
            (text(&format!("{id}:+1")), unknown),
            (text(&format!("{id}:01")), unknown),
            (text(&format!("{}:1", id.to_uppercase())), unknown),
            (text(&format!("{id}:99999999999999999999")), unknown),
            (other, unknown),
            (later, missing),
        ];
        for (b, codes) in &bad {
            if *b == text(&format!("{id}:1")) {
                continue;
            }
            assert_eq!(p.ask(tag::BEGIN, &[with(b)]).await.codes(), *codes, "{b:?}");
            p.reset().await;
            assert_eq!(p.run(count, &params, with(b)).await.codes(), *codes, "{b:?}");
            p.reset().await;
        }
        p.leave().await;

        // The database restored from the backup is another one (rmp #528): it
        // refuses the bookmarks of the source, also once it has made as many
        // commits as the source, and takes its own, also after a reopen.
        let mut db = ctx.restore_database(&target).await;
        assert_ne!(db.uuid().unwrap(), s.db.uuid().unwrap());
        let location = db.engine_handle().core().location.clone();
        let mut own: Option<Value> = None;
        for reopened in [false, true] {
            let server = Server::new(db.clone(), ADDRESS, Limits::default(), s.auth.clone());
            let mut p = Peer::connect(&server, V61, OWNER, ctx.rng()).await;
            if let Some(own) = &own {
                p.ask(tag::BEGIN, &[with(own)]).await.success();
                p.ask(tag::ROLLBACK, &[]).await.success();
            }
            for b in [&first, &second] {
                assert_eq!(p.ask(tag::BEGIN, &[with(b)]).await.codes(), unknown, "{b:?}");
                p.reset().await;
            }
            loop {
                let o = p.query("INSERT (:C)", &params, none()).await.unwrap();
                let mark = at(&o.summary, "bookmark").unwrap().clone();
                let Value::String(m) = &mark else { panic!() };
                let at: u64 = m.rsplit_once(':').unwrap().1.parse().unwrap();
                own = Some(mark);
                if at > stamp.parse().unwrap() {
                    break;
                }
            }
            for b in [&first, &second] {
                assert_eq!(p.ask(tag::BEGIN, &[with(b)]).await.codes(), unknown, "{b:?}");
                p.reset().await;
                assert_eq!(p.run(count, &params, with(b)).await.codes(), unknown, "{b:?}");
                p.reset().await;
            }
            let own = own.as_ref().unwrap();
            p.query(count, &params, with(own)).await.unwrap();
            p.leave().await;
            drop(server);
            db.close().await.unwrap();
            if !reopened {
                db = ctx.open_database(&location).await;
            }
        }
        s.close().await;
    }
}

// FR-BOLT-015, FR-BOLT-021, FR-API-008, FR-LIM-004: what stops a statement.
lpg_test! {
    async fn bolt_stops_statements(ctx) {
        let mut s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let params = Parameters::new();
        let running = async |s: &Served| {
            let session = s.session().await;
            loop {
                let open = session.list_transactions().await.unwrap();
                if open.iter().any(|t| t.current_query.as_deref() == Some(LONG)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let fields = [text(LONG), none(), none()];
        let all = [map(&[("n", Value::Int(-1))])];

        // RESET overtakes the statement at work and the messages queued
        // behind it.
        for explicit in [false, true] {
            if explicit {
                p.ask(tag::BEGIN, &[none()]).await.success();
                p.run("INSERT (:Lost)", &params, none()).await.success();
            }
            p.send(tag::RUN, &fields).await;
            p.send(tag::PULL, &all).await;
            running(&s).await;
            p.send(tag::RUN, &fields).await;
            p.send(tag::RESET, &[]).await;
            let mut replies = Vec::new();
            for _ in 0..4 {
                replies.push(p.reply().await);
            }
            // A `RESET` that came between RUN and PULL finds nothing at work.
            let ended = replies[..3]
                .iter()
                .position(|r| !matches!(r, Reply::Success(_)))
                .expect("the statement does not end");
            assert!(ended < 2, "{replies:?}");
            if replies[ended] != Reply::Ignored {
                assert_eq!(
                    replies[ended].clone().codes(),
                    "Neo.ClientError.Transaction.Terminated 25N14"
                );
            }
            assert!(replies[ended + 1..3].iter().all(|r| *r == Reply::Ignored));
            assert_eq!(replies[3], Reply::Success(none()));
            s.idle().await;
            assert_eq!(s.nodes().await, 200);
            // The connection goes on with the same principal.
            p.rows("RETURN 1 AS x").await;
        }
        // Of several that wait, the last RESET is answered with SUCCESS. One
        // that is answered before the next arrives is the last then.
        p.send(tag::RUN, &fields).await;
        p.send(tag::PULL, &all).await;
        running(&s).await;
        for _ in 0..3 {
            p.send(tag::RESET, &[]).await;
        }
        let mut last = Vec::new();
        for _ in 0..5 {
            last.push(p.reply().await);
        }
        let answers = [Reply::Ignored, Reply::Success(none())];
        assert!(last[2..].iter().all(|r| answers.contains(r)), "{last:?}");
        assert_eq!(last[4], answers[1]);

        // The time limit of the client.
        let soon = map(&[("tx_timeout", Value::Int(50))]);
        let timed = "Neo.ClientError.Transaction.TransactionTimedOutClientConfiguration 25N14";
        p.ask(tag::BEGIN, std::slice::from_ref(&soon)).await.success();
        let r = p.query(LONG, &params, none()).await.unwrap_err();
        assert_eq!(r.codes(), timed);
        assert_eq!(p.ask(tag::COMMIT, &[]).await, Reply::Ignored);
        p.reset().await;
        let r = p.query(LONG, &params, soon).await.unwrap_err();
        assert_eq!(r.codes(), timed);
        p.leave().await;

        // The default limits of the application; 0 lifts the time, and only
        // the time.
        let limits = Limits {
            time: Some(Duration::from_millis(50)),
            rows: Some(100),
            ..Limits::default()
        };
        s.server = Server::new(s.db.clone(), ADDRESS, limits, s.auth.clone());
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        assert_eq!(p.query(LONG, &params, none()).await.unwrap_err().codes(), timed);
        p.reset().await;
        let forever = map(&[("tx_timeout", Value::Int(0))]);
        p.ask(tag::BEGIN, &[forever]).await.success();
        tokio::time::sleep(Duration::from_millis(100)).await;
        p.run("RETURN 1 AS x", &params, none()).await.success();
        p.ask(tag::ROLLBACK, &[]).await.success();
        let many = "MATCH (n:P) RETURN n.i AS i";
        let r = p.query(many, &params, none()).await.unwrap_err();
        assert!(matches!(r, Reply::Failure(_)));
        p.leave().await;
        s.idle().await;
        s.close().await;
    }
}

// rmp #628: what stops a statement stops the parse of its text.
lpg_test! {
    async fn bolt_stops_the_parse_of_a_long_text(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        // Full of decisions, with an error at its end.
        let item = "1 IS TYPED ANY < TRUE, ";
        let long = format!("RETURN [{}1] ]", item.repeat(TEXT / item.len()));
        let params = Parameters::new();
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let started = std::time::Instant::now();
        let r = p.query(&long, &params, none()).await.unwrap_err().codes();
        let whole = started.elapsed();
        assert_eq!(r, "Neo.ClientError.Statement.SyntaxError 42001>42I06");
        p.reset().await;
        let soon = Duration::from_millis(20);
        let limit = map(&[("tx_timeout", Value::Int(20))]);
        let timed = "Neo.ClientError.Transaction.TransactionTimedOutClientConfiguration 25N14";
        let stopped = "Neo.ClientError.Transaction.Terminated 25N14";
        let mut faults = Vec::new();
        for explicit in [false, true] {
            // The time limit.
            let extra = if explicit {
                p.ask(tag::BEGIN, std::slice::from_ref(&limit)).await.success();
                none()
            } else {
                limit.clone()
            };
            let r = p.query(&long, &params, extra).await.unwrap_err().codes();
            if r != timed {
                faults.push(format!("time limit, {explicit}: {r}"));
            }
            p.reset().await;
            // RESET.
            if explicit {
                p.ask(tag::BEGIN, &[none()]).await.success();
            }
            p.send(tag::RUN, &[text(&long), none(), none()]).await;
            tokio::time::sleep(soon).await;
            p.send(tag::RESET, &[]).await;
            let r = p.reply().await.codes();
            if r != stopped {
                faults.push(format!("RESET, {explicit}: {r}"));
            }
            p.reply().await.success();
            // The end of the connection.
            let mut q = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
            if explicit {
                q.ask(tag::BEGIN, &[none()]).await.success();
            }
            q.send(tag::RUN, &[text(&long), none(), none()]).await;
            tokio::time::sleep(soon).await;
            let started = std::time::Instant::now();
            q.leave().await;
            let took = started.elapsed();
            if took > whole / 2 {
                faults.push(format!("end, {explicit}: {took:?} of {whole:?}"));
            }
        }
        // A termination: only an open transaction is listed.
        p.ask(tag::BEGIN, &[none()]).await.success();
        p.send(tag::RUN, &[text(&long), none(), none()]).await;
        tokio::time::sleep(soon).await;
        let session = s.session().await;
        let id = session.list_transactions().await.unwrap()[0].id;
        assert!(session.terminate_transaction(id).await.unwrap());
        let r = p.reply().await.codes();
        if r != stopped {
            faults.push(format!("termination: {r}"));
        }
        p.leave().await;
        assert!(faults.is_empty(), "{whole:?}: {faults:#?}");
        s.idle().await;
        s.close().await;
    }
}

/// How long that text is, in bytes.
const TEXT: usize = 1 << 20;

// The fifth acceptance criterion: a connection that ends, in any state and
// at any byte, leaves no lock, no write and no memory.
lpg_test! {
    async fn bolt_drops_leave_nothing(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        let params = Parameters::new();
        // What the caches keep of the statements below.
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        p.ask(tag::BEGIN, &[none()]).await.success();
        p.run("MATCH (n:P) SET n.i = 0 RETURN n", &params, none()).await.success();
        p.leave().await;
        for _ in 0..ctx.at_least(20) {
            let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
            let mut script = Vec::new();
            for (tag, fields) in [
                (tag::BEGIN, vec![none()]),
                (tag::RUN, vec![text("MATCH (n:P) SET n.i = 0 RETURN n"), none(), none()]),
                (tag::PULL, vec![map(&[("n", Value::Int(10))])]),
                (tag::RUN, vec![text(LONG), none(), none()]),
                (tag::PULL, vec![map(&[("n", Value::Int(-1))])]),
            ] {
                generate::chunks(ctx.rng(), &request(tag, &fields, V61), &mut script);
            }
            let cut = ctx.next_in(0..=script.len());
            p.write(&script[..cut]).await;
            if ctx.next_in(0..2u8) == 0 {
                // The bytes may be there or not.
                for _ in 0..ctx.next_in(0..50u8) {
                    tokio::task::yield_now().await;
                }
            }
            if ctx.next_in(0..3u8) == 0 {
                // The application drops the future instead.
                p.serving.abort();
                let _ = (&mut p.serving).await;
                wait_until("the roll-back", || {
                    s.db.inner.txs.transactions().is_empty()
                });
            } else {
                p.leave().await;
            }
            s.idle().await;
        }
        // Every lock is free, and nothing was stored.
        let r = s.direct("MATCH (n:P) RETURN sum(n.i) AS s").await;
        assert_eq!(r[0][0], Value::Int(20_100));
        s.direct("MATCH (n:P) SET n.i = 1").await;
        s.close().await;
    }
}

// The settings: the time to authenticate, which nothing extends, and the
// empty chunks while a request waits for a lock.
lpg_test! {
    async fn bolt_time_limits(ctx) {
        let mut s = serve(ctx, Accounts::default()).await;
        s.direct("INSERT (:L {v: 0})").await;
        let mut settings = Settings {
            authentication: Duration::from_millis(200),
            ..Settings::default()
        };
        let quick = s.server.clone().with_settings(settings.clone());
        for stage in 0..3 {
            let mut p = if stage == 0 {
                let (mut stream, theirs) = tokio::io::duplex(64);
                let served = quick.serve(theirs);
                tokio::time::timeout(Duration::from_secs(20), served).await.unwrap();
                drop(tokio::io::AsyncWriteExt::shutdown(&mut stream).await);
                continue;
            } else {
                Peer::shake(&quick, V61, ctx.rng()).await
            };
            if stage == 2 {
                p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
            }
            // Empty chunks do not extend it.
            let started = std::time::Instant::now();
            while !p.serving.is_finished() {
                assert!(started.elapsed() < Duration::from_secs(20));
                p.write(&[0, 0]).await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            p.closed().await;
        }
        // An authoriser that does not answer.
        let silent = Arc::new(Accounts { silent: true, ..Accounts::default() });
        let server = Server::new(s.db.clone(), ADDRESS, Limits::default(), silent)
            .with_settings(settings.clone());
        let mut p = Peer::shake(&server, V61, ctx.rng()).await;
        p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        p.send(tag::LOGON, &[map(&Peer::token(OWNER))]).await;
        p.closed().await;
        // Once authenticated the connection may be idle; after LOGOFF the
        // time counts again.
        let mut p = Peer::connect(&quick, V61, OWNER, ctx.rng()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        p.rows("RETURN 1 AS x").await;
        p.ask(tag::LOGOFF, &[]).await.success();
        p.closed().await;

        // While RUN waits for a lock.
        settings = Settings::default();
        settings.keep_alive = Some(Duration::from_millis(20));
        s.server = s.server.clone().with_settings(settings.clone());
        let session = s.session().await;
        let set = "MATCH (n:L) SET n.v = n.v + 1";
        let tx = session.begin(TransactionOptions::default()).await.unwrap();
        let mut st = tx.execute(set, Parameters::new()).await.unwrap();
        while st.next().await.unwrap().is_some() {}
        let mut p = Peer::shake(&s.server, V61, ctx.rng()).await;
        let m = p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        // Whole seconds, rounded up.
        assert_eq!(at(&m, "hints"), Some(&map(&[(
            "connection.recv_timeout_seconds",
            Value::Int(1),
        )])));
        p.ask(tag::LOGON, &[map(&Peer::token(OWNER))]).await.success();
        p.no_ops = 0;
        p.send(tag::RUN, &[text(set), none(), none()]).await;
        let waited = tokio::time::timeout(Duration::from_millis(400), p.receive()).await;
        assert!(waited.is_err(), "RUN did not wait: {waited:?}");
        assert!(p.no_ops >= 3, "{} empty chunks", p.no_ops);
        // RESET stops the wait.
        p.send(tag::RESET, &[]).await;
        let r = p.reply().await.codes();
        assert_eq!(r, "Neo.ClientError.Transaction.Terminated 25N14");
        assert_eq!(p.reply().await, Reply::Success(none()));
        // And so does the end of the connection.
        p.send(tag::RUN, &[text(set), none(), none()]).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        p.leave().await;
        drop(st);
        tx.rollback().await.unwrap();
        drop(session);

        // None of either, if the application wants none.
        settings.keep_alive = None;
        settings.name = "a name".to_string();
        let server = s.server.clone().with_settings(settings.clone());
        let mut p = Peer::shake(&server, V61, ctx.rng()).await;
        let m = p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        assert_eq!(keys(&m), ["server", "connection_id"]);
        assert_eq!(at(&m, "server"), Some(&text("a name")));
        p.leave().await;

        // A client that takes no answer.
        s.fill(100).await;
        settings.write = Duration::from_millis(200);
        let server = s.server.clone().with_settings(settings);
        let mut p = Peer::connect(&server, V61, OWNER, ctx.rng()).await;
        let gql = "MATCH (a:P), (b:P), (c:P) RETURN a, b, c";
        p.run(gql, &Parameters::new(), none()).await.success();
        p.send(tag::PULL, &[map(&[("n", Value::Int(-1))])]).await;
        let done = tokio::time::timeout(Duration::from_secs(20), &mut p.serving).await;
        done.expect("the server gives up").unwrap();
        s.idle().await;
        s.close().await;
    }
}

// Backpressure and memory: the queue, the output, large messages and rows.
lpg_test! {
    async fn bolt_bounds_its_memory(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        // Far more messages than the queue takes, before one answer is read.
        let mut many = Vec::new();
        for i in 0..1_000 {
            let run = [text("RETURN $i AS i"), map(&[("i", Value::Int(i))]), none()];
            generate::chunks(ctx.rng(), &request(tag::RUN, &run, V61), &mut many);
            let pull = [map(&[("n", Value::Int(-1))])];
            generate::chunks(ctx.rng(), &request(tag::PULL, &pull, V61), &mut many);
        }
        p.write(&many).await;
        for i in 0..1_000 {
            p.reply().await.success();
            assert_eq!(p.reply().await, Reply::Record(vec![Data::Value(Value::Int(i))]));
            p.reply().await.success();
        }
        // A parameter and a row larger than what is decoded and encoded on
        // the task, sent and received whole.
        for size in [INLINE - 100, INLINE + 1, 3 << 20] {
            let long = text(&"x".repeat(size));
            let list = Value::List((0..size as i64 / 16).map(Value::Int).collect());
            let value = Value::List([long, list].into());
            let params = Parameters::from([("x".to_string(), value.clone())]);
            let o = p.query("RETURN $x AS x", &params, none()).await.unwrap();
            assert!(plain(o.rows[0][0].clone()) == value, "{size}");
        }
        // A value whose memory is far above its bytes.
        let bytes = [&[0xB3, tag::RUN][..], &{
            let mut b = Vec::new();
            crate::bolt::packstream::string(&mut b, "RETURN size($x) AS n").unwrap();
            crate::bolt::packstream::map(&mut b, 1).unwrap();
            crate::bolt::packstream::string(&mut b, "x").unwrap();
            crate::bolt::packstream::list(&mut b, 100_000).unwrap();
            b.extend(std::iter::repeat_n(0x90, 100_000));
            b
        }, &[0xA0]].concat();
        p.send_raw(&bytes).await;
        p.reply().await.success();
        let rows = p.pull(tag::PULL, -1).await.0;
        assert_eq!(rows, [[Data::Value(Value::Int(100_000))]]);
        p.leave().await;
        let used = |s: &Served| s.db.engine_handle().core().accountant.used();
        let before = used(&s);

        // A value above the cap is refused, and the connection goes on.
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let cap = s.db.engine_handle().core().accountant.cap();
        let n = (cap / 8).min(Bounds::AUTHENTICATED.elements as u64 / 2) as usize;
        if n as u64 * 24 > cap {
            let mut m = vec![0xB3, tag::RUN, 0x81, b'x', 0xA1, 0x81, b'x'];
            crate::bolt::packstream::list(&mut m, n).unwrap();
            m.extend(std::iter::repeat_n(0x01, n));
            m.push(0xA0);
            p.send_raw(&m).await;
            let r = p.reply().await.codes();
            assert!(r.contains("51N72"), "{r}");
            drop(m);
            // Refused while its bytes arrived, it ends the connection.
            p.send(tag::RESET, &[]).await;
            match p.receive().await {
                Some(r) => drop(r.success()),
                None => p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await,
            }
        }
        p.rows("RETURN 1 AS x").await;
        p.leave().await;
        // What the plan cache took is all that may be left.
        assert!(used(&s) < before + (4 << 20), "{} after {before}", used(&s));

        // A message longer than what is accepted before and after
        // authentication ends the connection.
        let long = vec![0xFF; Bounds::UNAUTHENTICATED.message + 1];
        let mut p = Peer::shake(&s.server, V61, ctx.rng()).await;
        p.send_raw(&long).await;
        assert!(p.reply().await.codes().starts_with(INVALID));
        p.closed().await;
        // And after LOGOFF.
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        p.send(tag::LOGOFF, &[]).await;
        p.send_raw(&long).await;
        p.reply().await.success();
        assert!(p.reply().await.codes().starts_with(INVALID));
        p.closed().await;
        s.idle().await;
        s.close().await;
    }
}

// Malformed messages: an answer or the end, never a panic, and the
// connection of another client is not disturbed.
lpg_test! {
    async fn bolt_survives_malformed_messages(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        for _ in 0..ctx.at_least(60) {
            let version = generate::version(ctx.rng());
            let mut p = if ctx.next_in(0..4u8) == 0 {
                Peer::shake(&s.server, version, ctx.rng()).await
            } else {
                Peer::connect(&s.server, version, OWNER, ctx.rng()).await
            };
            for _ in 0..ctx.next_in(1..8u8) {
                let all = requests();
                let (tag, fields) = ctx.pick(&all).clone();
                let mut m = request(tag, &fields, version);
                if ctx.next_in(0..3u8) > 0 {
                    generate::damage(ctx.rng(), &mut m);
                }
                p.send_raw(&m).await;
            }
            p.send(tag::GOODBYE, &[]).await;
            // `closed` allows no other message: read them first.
            while p.receive().await.is_some() {}
            p.closed().await;
        }
        // Bytes that are no handshake.
        for _ in 0..ctx.at_least(20) {
            let (mut stream, theirs) = tokio::io::duplex(256);
            let bytes: Vec<u8> = (0..ctx.next_in(0..100u8)).map(|_| ctx.rng().random()).collect();
            let serving = s.server.serve(theirs);
            let writing = async move {
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, &bytes).await;
                drop(stream);
            };
            let writing = tokio::spawn(writing);
            serving.await;
            writing.await.unwrap();
        }
        s.idle().await;
        s.close().await;
    }
}

// FR-OBS-001: the category Bolt.
lpg_test! {
    async fn bolt_metrics(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let before = s.sink.snapshot();
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        p.rows("RETURN 1 AS x").await;
        p.run("RETURN", &Parameters::new(), none()).await.failure();
        p.reset().await;
        let m = s.sink.snapshot();
        assert_eq!(m.gauge(names::CONNECTIONS_IDLE), Some(1));
        assert_eq!(m.gauge(names::CONNECTIONS_RUNNING), Some(0));
        p.leave().await;
        let m = s.sink.snapshot().since(&before);
        assert_eq!(m.counter(names::CONNECTIONS_OPENED), 1);
        assert_eq!(m.counter(names::CONNECTIONS_CLOSED), 1);
        let started = m.counter(names::MESSAGES_STARTED);
        assert!(started >= 6, "{started}");
        assert_eq!(m.counter(names::MESSAGES_RECEIVED), started);
        assert_eq!(m.counter(names::MESSAGES_FAILED), 1);
        assert_eq!(m.counter(names::MESSAGES_DONE), started - 1);
        assert_eq!(s.sink.snapshot().gauge(names::CONNECTIONS_IDLE), Some(0));
        s.close().await;
    }
}

// ---- The findings of the audit of rmp #512 (A1 to A6) ----

impl Served {
    /// The bytes of the memory cap that are taken.
    fn used(&self) -> u64 {
        self.db.engine_handle().core().accountant.used()
    }

    /// Takes what is left of the memory cap.
    fn fill_cap(&self) -> Vec<Reservation> {
        let engine = self.db.engine_handle();
        let mut held = Vec::new();
        let mut n = 32 << 20;
        while n > 0 {
            match engine.core().pool.reserve(n) {
                Ok(r) => held.push(r),
                Err(_) => n /= 2,
            }
        }
        held
    }

    /// Waits until no transaction is open.
    async fn settled(&self) {
        let wait = async {
            while !self.db.inner.txs.transactions().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let done = tokio::time::timeout(WAIT_BOUND, wait).await;
        done.expect("the transactions end");
    }
}

/// What other work of the engine may take meanwhile.
const NOISE: u64 = 1 << 20;

// A1: what is stored is never told to be a failure that a driver retries,
// also when the database closes between the commit and its answer.
lpg_test! {
    async fn bolt_tells_of_every_commit(ctx) {
        let none_ = Parameters::new();
        let mut told = 0;
        for round in 0..ctx.at_least(60) {
            let dir = crate::test_support::graph_dir();
            let auth = Arc::new(Accounts::default());
            let options = || Options::new(auth.clone());
            let (path, storage) = (dir.path(), crate::test_support::no_flush);
            let db = Database::create(path, storage(), 64 << 20, OWNER, options());
            let db = db.await.unwrap();
            let server = Server::new(db.clone(), ADDRESS, Limits::default(), auth.clone());
            let mut p = Peer::connect(&server, V61, OWNER, ctx.rng()).await;
            let explicit = ctx.next_in(0..2u8) == 0;
            if explicit {
                p.ask(tag::BEGIN, &[none()]).await.success();
            }
            p.run("INSERT (:P)", &none_, none()).await.success();
            if explicit {
                p.pull(tag::PULL, -1).await.1.success();
                p.send(tag::COMMIT, &[]).await;
            } else {
                p.send(tag::PULL, &[map(&[("n", Value::Int(-1))])]).await;
            }
            for _ in 0..ctx.next_in(0..4u8) {
                tokio::task::yield_now().await;
            }
            db.close().await.unwrap();
            let answer = p.receive().await;
            p.leave().await;
            drop((server, db));

            let db = Database::open(path, storage(), 64 << 20, options()).await.unwrap();
            let session = db.session(OWNER, None, None).await.unwrap();
            let mut st = session.execute("MATCH (n:P) RETURN n", Parameters::new()).await.unwrap();
            let stored = st.next().await.unwrap().is_some();
            drop((st, session));
            db.close().await.unwrap();
            match answer {
                Some(Reply::Success(m)) => {
                    assert!(stored, "{round}: SUCCESS, and nothing is stored");
                    assert!(at(&m, "bookmark").is_some());
                    told += 1;
                }
                Some(r) => {
                    let codes = r.codes();
                    assert!(!stored || !codes.contains("Transient"), "{round}: stored, and {codes}");
                }
                None => {}
            }
        }
        eprintln!("NOTE: {told} commits told");
    }
}

// A2: empty chunks take no memory, and a client that is not authenticated
// takes nothing from the memory cap.
lpg_test! {
    async fn bolt_empty_chunks_are_free(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let zeros = vec![0; 4 << 20];
        let mut peers = Vec::new();
        for state in 0..3 {
            let mut p = if state == 0 {
                Peer::shake(&s.server, V61, ctx.rng()).await
            } else {
                Peer::connect(&s.server, V61, OWNER, ctx.rng()).await
            };
            if state == 2 {
                p.ask(tag::LOGOFF, &[]).await.success();
            }
            let before = s.used();
            p.write(&zeros).await;
            // The first bytes of a message that never ends.
            let hello = request(tag::HELLO, &[map(&[("x", text(&"y".repeat(4_000)))])], V61);
            let mut part = Vec::new();
            crate::bolt::framing::frame(&hello, &mut part);
            p.write(&part[..part.len() - 2]).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!p.serving.is_finished());
            let more = s.used().saturating_sub(before);
            assert!(more < NOISE, "{state}: {more} bytes");
            peers.push(p);
        }
        for p in peers {
            p.leave().await;
        }
        s.close().await;
    }
}

// A3: the metadata of a transaction is charged for as long as it is open.
lpg_test! {
    async fn bolt_charges_the_metadata_of_transactions(ctx) {
        const EACH: usize = 8 << 20;
        let s = serve(ctx, Accounts::default()).await;
        s.fill(20).await;
        let meta = map(&[("tx_metadata", map(&[("x", text(&"m".repeat(EACH)))]))]);
        let before = s.used();
        for explicit in [true, false] {
            let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
            if explicit {
                p.ask(tag::BEGIN, std::slice::from_ref(&meta)).await.success();
            } else {
                let gql = "MATCH (n:P) RETURN n.i AS i";
                p.run(gql, &Parameters::new(), meta.clone()).await.success();
                p.pull(tag::PULL, 1).await.1.success();
            }
            assert_eq!(s.session().await.list_transactions().await.unwrap().len(), 1);
            let more = s.used().saturating_sub(before);
            assert!(more >= EACH as u64, "{explicit}: only {more} bytes");
            p.reset().await;
            let more = s.used().saturating_sub(before);
            assert!(more < NOISE, "{explicit}: {more} bytes are left");
            p.leave().await;
        }
        s.close().await;
    }
}

/// A3: a large answer is charged while it is there, and its buffer is freed
/// with it.
#[test]
fn bolt_frees_large_answers() {
    let config = crate::test_support::random::Config::from_env().unwrap();
    let out = crate::test_support::runner::run_with(
        &std::rc::Rc::new(config),
        "bolt::server::tests::bolt_frees_large_answers",
        &[],
        // One thread, whose allocations are counted.
        Some(crate::test_support::env::Flavour::CurrentThread),
        |ctx: &mut TestContext| {
            const NAME: usize = 4 << 20;
            let rt = ctx.runtime();
            let s = rt.block_on(serve(ctx, Accounts::default()));
            let mut p = rt.block_on(Peer::connect(&s.server, V61, OWNER, ctx.rng()));
            let gql = format!("RETURN 1 AS {}", "a".repeat(NAME));
            let wrong = format!("RETURN {}", "a".repeat(NAME));
            let ask = |p: &mut Peer| {
                rt.block_on(async {
                    p.run(&gql, &Parameters::new(), none()).await.success();
                    p.reset().await;
                    p.run(&wrong, &Parameters::new(), none()).await.failure();
                    p.reset().await;
                    p.trim();
                });
            };
            // Another connection fills what the database keeps.
            let mut first = rt.block_on(Peer::connect(&s.server, V61, OWNER, ctx.rng()));
            ask(&mut first);
            rt.block_on(first.leave());
            let info = allocation_counter::measure(|| ask(&mut p));
            assert!(info.bytes_max > NAME as u64);
            assert!(
                info.bytes_current < 256 << 10,
                "{} bytes are kept",
                info.bytes_current
            );
            rt.block_on(async {
                let before = s.used();
                p.send(tag::RUN, &[text(&gql), none(), none()]).await;
                // The transaction begins when the request was read, and what
                // that took was given back. Then the text is charged, and the
                // names, twice, and the message.
                let charged = async {
                    while s.db.inner.txs.transactions().is_empty() {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    while s.used() < before + 3 * NAME as u64 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                };
                let done = tokio::time::timeout(WAIT_BOUND, charged).await;
                done.expect("the answer that waits is charged");
                p.reply().await.success();
                p.leave().await;
                s.close().await;
            });
        },
    );
    assert_eq!(out, crate::test_support::runner::Outcome::Ran);
}

// A4: a RESET, and the end of the connection, stop what runs also when the
// queue is full or a LOGOFF waits.
lpg_test! {
    async fn bolt_sees_the_end_behind_a_full_queue(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        // No empty chunk tells that the client is gone.
        let settings = Settings { keep_alive: None, ..Settings::default() };
        let server = s.server.clone().with_settings(settings);
        let all = [map(&[("n", Value::Int(-1))])];
        for behind in [1, 350, 0] {
            for resets in [0, 1, 2] {
                let mut p = Peer::connect(&server, V61, OWNER, ctx.rng()).await;
                p.ask(tag::RUN, &[text(LONG), none(), none()]).await.success();
                p.send(tag::PULL, &all).await;
                for _ in 0..behind {
                    p.send(tag::PULL, &all).await;
                }
                if behind == 0 {
                    p.send(tag::LOGOFF, &[]).await;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                assert_eq!(s.db.inner.txs.transactions().len(), 1);
                if resets == 0 {
                    p.leave().await;
                    s.settled().await;
                    continue;
                }
                for _ in 0..resets {
                    p.send(tag::RESET, &[]).await;
                }
                let r = p.reply().await.codes();
                assert_eq!(r, "Neo.ClientError.Transaction.Terminated 25N14");
                for _ in 0..behind.max(1) {
                    assert_eq!(p.reply().await, Reply::Ignored);
                }
                for _ in 1..resets {
                    // Answered before the next one came, it is the last.
                    let r = p.reply().await;
                    assert!(matches!(r, Reply::Ignored | Reply::Success(_)), "{r:?}");
                }
                p.reply().await.success();
                p.rows("RETURN 1 AS x").await;
                p.reset().await;
                p.leave().await;
            }
        }
        s.close().await;
    }
}

// A4: a `RESET` that came in one write with the messages before it stops
// what runs, behind a full queue and behind a `LOGOFF`.
lpg_test! {
    async fn bolt_sees_a_reset_that_came_with_the_requests(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        s.fill(200).await;
        let settings = Settings { keep_alive: None, ..Settings::default() };
        let server = s.server.clone().with_settings(settings);
        let logoff = Some(tag::LOGOFF);
        let cases = [(0, None), (350, None), (0, logoff), (350, logoff)];
        // With `whole`, the authentication comes in the same write.
        for (whole, (behind, last)) in cases.map(|c| (false, c)).into_iter().chain([(true, cases[2])]) {
            let mut p = if whole {
                Peer::shake(&server, V61, ctx.rng()).await
            } else {
                Peer::connect(&server, V61, OWNER, ctx.rng()).await
            };
            let mut out = Vec::new();
            let mut put = |tag, fields: &[Value]| {
                crate::bolt::framing::frame(&request(tag, fields, V61), &mut out);
            };
            let all = [map(&[("n", Value::Int(-1))])];
            if whole {
                put(tag::HELLO, &[map(&Peer::agent())]);
                put(tag::LOGON, &[map(&Peer::token(OWNER))]);
            }
            put(tag::RUN, &[text(LONG), none(), none()]);
            for _ in 0..=behind {
                put(tag::PULL, &all);
            }
            if let Some(tag) = last {
                put(tag, &[]);
            }
            put(tag::RESET, &[]);
            p.write(&out).await;
            for _ in 0..2 * usize::from(whole) {
                p.reply().await.success();
            }
            // Those before the RESET: the statement had begun, or not.
            for i in 0..2 + behind + usize::from(last.is_some()) {
                let r = p.reply().await;
                let stopped = matches!(&r, Reply::Failure(_)) && i < 2;
                let ran = matches!(&r, Reply::Success(_)) && i == 0;
                assert!(stopped || ran || r == Reply::Ignored, "{i}: {r:?}");
            }
            p.reply().await.success();
            p.rows("RETURN 1 AS x").await;
            p.leave().await;
        }
        s.close().await;
    }
}

// FR-LIM-004, N1 of the recheck: a request that the memory cap refuses fails
// with the code that a driver tries again, whatever its size.
lpg_test! {
    async fn bolt_refuses_requests_at_the_cap_as_transient(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let query = |text_: &str| vec![text(text_), none(), none()];
        let meta = map(&[("tx_metadata", map(&[("app", text("a name"))]))]);
        let cases = [
            (tag::RUN, query("RETURN 1 AS x")),
            (tag::RUN, query(&"v".repeat(1_000))),
            (tag::BEGIN, vec![meta]),
            (tag::BEGIN, vec![none()]),
        ];
        for (request, fields) in cases {
            let held = s.fill_cap();
            let r = p.ask(request, &fields).await;
            drop(held);
            let codes = r.codes();
            assert!(codes.starts_with("Neo.TransientError.") && codes.contains(" 51N72"), "{codes}");
            p.reset().await;
        }
        // The state is checked first, as for any other request.
        let held = s.fill_cap();
        let r = p.ask(tag::LOGON, &[map(&Peer::token(OWNER))]).await.codes();
        drop(held);
        assert!(r.contains("08N06>08N10"), "{r}");
        assert_eq!(p.receive().await, None);
        p.leave().await;
        s.close().await;
    }
}

// A client that leaves behind a large message that the cap refused, whose
// bytes nobody reads any more, stops what runs all the same.
lpg_test! {
    async fn bolt_sees_the_end_behind_a_refused_message(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        // A statement that asks for no memory while it runs: one that does
        // fails when it asks in the moment in which none is free.
        let calls = Arc::new(AtomicU64::new(0));
        let spin = Signature::new("t.spin", vec![], &["x"]);
        s.db.register_procedure(spin, Arc::new(Spin(calls.clone()))).unwrap();
        let settings = Settings { keep_alive: None, ..Settings::default() };
        let server = s.server.clone().with_settings(settings);
        let mut p = Peer::connect(&server, V61, OWNER, ctx.rng()).await;
        let q = "CALL t.spin() YIELD x RETURN x";
        p.ask(tag::RUN, &[text(q), none(), none()]).await.success();
        p.send(tag::PULL, &[map(&[("n", Value::Int(-1))])]).await;
        let running = async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(WAIT_BOUND, running).await.expect("the statement runs");
        let held = s.fill_cap();
        p.send(tag::RUN, &[text(&"v".repeat(3 << 20)), none(), none()]).await;
        drop(held);
        assert_eq!(s.db.inner.txs.transactions().len(), 1);
        p.leave().await;
        s.settled().await;
        s.close().await;
    }
}

/// A procedure that runs until its statement is stopped, and counts its calls.
struct Spin(Arc<AtomicU64>);

impl ReadProcedure for Spin {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        loop {
            cx.check()?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The server's side of a connection whose client, once `on`, has always sent
/// more bytes.
struct Flood {
    io: tokio::io::DuplexStream,
    on: Arc<AtomicBool>,
    byte: u8,
}

impl AsyncRead for Flood {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.on.load(Ordering::Relaxed) {
            return Pin::new(&mut self.io).poll_read(cx, buf);
        }
        // As a socket of tokio does.
        let budget = ready!(tokio::task::coop::poll_proceed(cx));
        budget.made_progress();
        let n = buf.remaining();
        buf.initialize_unfilled().fill(self.byte);
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Flood {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

// TS-22 Time limits: a client that sends without pause does not outlast the
// time it has to authenticate, nor the end of a connection that it broke.
lpg_test! {
    async fn bolt_ends_a_client_that_floods(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let settings = Settings { authentication: Duration::from_millis(300), ..Settings::default() };
        let server = s.server.clone().with_settings(settings);
        // Empty chunks; a message over the limit; many short chunks.
        for byte in [0x00, 0xFF, 0x01] {
            let on = Arc::new(AtomicBool::new(false));
            let (mut client, io) = tokio::io::duplex(1 << 10);
            let flood = Flood { io, on: on.clone(), byte };
            let served = server.clone();
            let mut serving = tokio::spawn(async move { served.serve(flood).await });
            let mut hello = vec![0x60, 0x60, 0xB0, 0x17, 0, 0, 1, 6];
            hello.extend([0; 12]);
            client.write_all(&hello).await.unwrap();
            client.read_exact(&mut [0; 4]).await.unwrap();
            on.store(true, Ordering::Relaxed);
            client.write_all(&[0]).await.unwrap();
            let ended = tokio::time::timeout(WAIT_BOUND, &mut serving).await;
            serving.abort();
            assert!(ended.is_ok(), "{byte:#x}: still served");
        }
        s.close().await;
    }
}

// A `RESET` with bytes behind it is no `RESET`, also when the cap refuses it:
// the ones that follow work.
lpg_test! {
    async fn bolt_does_not_count_a_refused_reset(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        for full in [false, true] {
            let held = if full { s.fill_cap() } else { Vec::new() };
            let mut message = vec![0xB0, tag::RESET];
            message.extend([0x01; 30]);
            p.send_raw(&message).await;
            p.receive().await.unwrap().failure();
            drop(held);
            for _ in 0..3 {
                p.ask(tag::RESET, &[]).await.success();
            }
            p.rows("RETURN 1 AS x").await;
        }
        p.leave().await;
        s.close().await;
    }
}

// A5: the fields of a large message are not read on the caller's runtime.
lpg_test! {
    async fn bolt_large_messages_do_not_hold_the_runtime(ctx) {
        const LIMIT: u64 = 15_000;
        let s = serve_within(ctx, Accounts::default(), 1 << 30).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let done = p.query("INSERT (:P)", &Parameters::new(), none()).await.unwrap();
        let mark = at(&done.summary, "bookmark").unwrap().clone();
        let many = Value::Record((0..200_000).map(|i| (Arc::from(format!("k{i}")), Value::Int(i))).collect());
        let marks = map(&[("bookmarks", Value::List(vec![mark; 200_000].into()))]);
        for (what, params, extra) in [
            ("parameters", many, none()),
            ("bookmarks", none(), marks),
        ] {
            // The least of some, since another process may take the processor.
            let mut least = u64::MAX;
            for _ in 0..5 {
                p.longest.store(0, Ordering::Relaxed);
                let run = [text("RETURN 1 AS x"), params.clone(), extra.clone()];
                p.ask(tag::RUN, &run).await.success();
                p.pull(tag::PULL, -1).await.1.success();
                least = least.min(p.longest.load(Ordering::Relaxed));
                if least < LIMIT {
                    break;
                }
            }
            eprintln!("NOTE: {what}: {least} us");
            assert!(least < LIMIT, "{what}: {least} us");
        }
        // Nor are the metadata of a transaction freed there, or the parameters
        // and the metadata of a request that fails before it starts.
        let n = 400_000;
        let many = Value::Record((0..n).map(|i| (Arc::from(format!("k{i}")), Value::Int(i))).collect());
        let meta = map(&[("tx_metadata", many.clone())]);
        let nowhere = map(&[("tx_metadata", many.clone()), ("db", text("/nowhere"))]);
        for what in ["COMMIT", "ROLLBACK", "RESET", "BEGIN refused", "RUN refused"] {
            let mut least = u64::MAX;
            for _ in 0..5 {
                match what {
                    "BEGIN refused" => {
                        p.longest.store(0, Ordering::Relaxed);
                        p.ask(tag::BEGIN, std::slice::from_ref(&nowhere)).await.failure();
                    }
                    "RUN refused" => {
                        let run = [text("RETURN 1 AS x"), many.clone(), nowhere.clone()];
                        p.longest.store(0, Ordering::Relaxed);
                        p.ask(tag::RUN, &run).await.failure();
                    }
                    end => {
                        p.ask(tag::BEGIN, std::slice::from_ref(&meta)).await.success();
                        p.longest.store(0, Ordering::Relaxed);
                        let end = match end {
                            "COMMIT" => tag::COMMIT,
                            "ROLLBACK" => tag::ROLLBACK,
                            _ => tag::RESET,
                        };
                        p.ask(end, &[]).await.success();
                    }
                }
                p.reset().await;
                least = least.min(p.longest.load(Ordering::Relaxed));
                if least < LIMIT {
                    break;
                }
            }
            eprintln!("NOTE: {what}: {least} us");
            assert!(least < LIMIT, "{what}: {least} us");
        }
        p.leave().await;
        s.close().await;
    }
}

// A6: a message without fields is answered also when nothing is left of the
// memory cap, and the connection goes on.
lpg_test! {
    async fn bolt_resets_when_the_cap_is_reached(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        for _ in 0..3 {
            p.ask(tag::BEGIN, &[none()]).await.success();
            let held = s.fill_cap();
            assert_eq!(p.ask(tag::RESET, &[]).await.success(), none());
            drop(held);
            p.ask(tag::BEGIN, &[none()]).await.success();
            let held = s.fill_cap();
            p.ask(tag::ROLLBACK, &[]).await.success();
            p.ask(tag::RESET, &[]).await.success();
            drop(held);
            p.rows("RETURN 1 AS x").await;
        }
        p.leave().await;
        s.close().await;
    }
}

// FR-BOLT-006: the causes and the positions that Neo4j 2026.09.0 sends
// (rmp #514), behind the GQLSTATUS that the specification gives.
lpg_test! {
    async fn bolt_failures_have_causes_and_positions(ctx) {
        let s = serve(ctx, Accounts::default()).await;
        let session = s.session().await;
        let unique = ConstraintKind::Unique;
        let made = session.create_constraint(HOME, unique, Entity::Node, "U", &["k"]);
        made.await.unwrap();
        s.direct("INSERT (:U {k: 1})").await;
        let mut p = Peer::connect(&s.server, V61, OWNER, ctx.rng()).await;
        let syntax = "Neo.ClientError.Statement.SyntaxError";
        let cases = [
            ("RETRUN 1 AS x", format!("{syntax} 42001>42I06"), Some(0)),
            ("RETURN \u{1}", format!("{syntax} 42001>42I06"), Some(7)),
            ("", format!("{syntax} 42001>42N45"), Some(0)),
            (" ", format!("{syntax} 42001>42N45"), Some(0)),
            ("RETURN", format!("{syntax} 42001>42N45"), Some(6)),
            ("RETURN nope AS x", format!("{syntax} 42002>42N62"), Some(7)),
            ("RETURN 1 AS a, 2 AS a", format!("{syntax} 42000>42N38"), Some(20)),
            (
                "RETURN $no AS x",
                "Neo.ClientError.Statement.ParameterMissing 42002>42N81".to_string(),
                None,
            ),
            (
                "RETURN 1 / 0 AS x",
                "Neo.ClientError.Statement.ArithmeticError 22012>22N28".to_string(),
                None,
            ),
            (
                "RETURN 1 + true AS x",
                "Neo.ClientError.Statement.TypeError 22G03>22N27".to_string(),
                None,
            ),
            (
                "INSERT (:U {k: 1})",
                "Neo.ClientError.Schema.ConstraintValidationFailed 22N79>22N80".to_string(),
                None,
            ),
            (" COMMIT", format!("{syntax} 42000"), Some(1)),
            ("SESSION SET GRAPH /public/lpg", format!("{syntax} 42000"), Some(0)),
            ("START TRANSACTION", format!("{syntax} 42000"), Some(0)),
            ("RETURN 1 AS x COMMIT", format!("{syntax} 42000"), Some(14)),
            ("  SESSION CLOSE", format!("{syntax} 42000"), Some(2)),
            ("RETURN 1 AS x SESSION CLOSE", format!("{syntax} 42000"), Some(14)),
        ];
        for (gql, codes, offset) in cases {
            // The plan cache holds the second one.
            for _ in 0..2 {
                let r = p.query(gql, &Parameters::new(), none()).await.unwrap_err();
                assert_eq!(r.clone().codes(), codes, "{gql:?}");
                let m = r.failure();
                let place = |at_: &str| at(&m, at_).cloned();
                if let Some(offset) = offset {
                    let got = place("diagnostic_record._position.offset");
                    assert_eq!(got, Some(Value::Int(offset)), "{gql:?}");
                    if codes.ends_with("42I06") {
                        let cause = place("cause.diagnostic_record._position.offset");
                        assert_eq!(cause, got, "{gql:?}");
                    }
                }
                p.reset().await;
            }
        }
        p.leave().await;
        drop(session);
        s.close().await;
    }
}
