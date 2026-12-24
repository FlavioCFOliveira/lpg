//! The client against a running Neo4j (NFR-VER-005, FR-BOLT-019, 020; rmp
//! #513), on every version from 5.0 to 6.1.
//!
//! The tests do nothing without `LPG_BOLT_NEO4J=host:port`, the address of a
//! Bolt connector whose user `neo4j` has the password [`PASSWORD`]; its
//! graph is DELETED. `src/bolt/client/neo4j.sh` starts such a server in a
//! container and runs them, one at a time. The statements are GQL that Neo4j
//! accepts too, except where a comment says why.

use std::future::Future;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use rand::RngExt;
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Runtime};

use super::*;
use crate::test_support::r#gen::values;
use crate::test_support::lifecycle::skip;
use crate::test_support::{TestContext, lpg_test};
use crate::types::lexical::bit_eq;

const PASSWORD: &str = "lpg-bolt-client";

fn auth() -> Auth {
    Auth::basic("neo4j", PASSWORD)
}

fn only(version: Version, fetch: u32) -> ClientOptions {
    ClientOptions {
        only: Some(version),
        fetch_size: NonZeroU32::new(fetch).expect("not zero"),
        ..ClientOptions::default()
    }
}

/// A runtime of a flavour of the seed. The framework's own has no I/O
/// driver, which a socket needs.
fn runtime(ctx: &mut TestContext) -> Runtime {
    let mut builder = if ctx.rng().random() {
        Builder::new_current_thread()
    } else {
        Builder::new_multi_thread()
    };
    builder.enable_all().build().expect("a runtime")
}

async fn tcp() -> TcpStream {
    let Ok(address) = std::env::var("LPG_BOLT_NEO4J") else {
        skip("LPG_BOLT_NEO4J is not set");
    };
    TcpStream::connect(address).await.expect("a server")
}

async fn connect(version: Version, fetch: u32) -> Client<TcpStream> {
    Client::connect_with(tcp().await, auth(), &only(version, fetch))
        .await
        .expect("connected")
}

fn none() -> Parameters {
    Parameters::new()
}

fn plain() -> TxOptions {
    TxOptions::default()
}

fn param(name: &str, v: Value) -> Parameters {
    Parameters::from([(name.to_owned(), v)])
}

fn ints(n: i64) -> Value {
    Value::List((1..=n).map(Value::Int).collect())
}

/// The records and the summary of an auto-commit statement.
async fn all(
    c: &mut Client<TcpStream>,
    text: &str,
    params: &Parameters,
) -> Result<(Vec<Vec<Data>>, Summary), ClientError> {
    let mut r = c.run(text, params, &plain()).await?;
    let mut rows = Vec::new();
    while let Some(row) = r.next().await? {
        rows.push(row);
    }
    Ok((rows, r.summary().await?))
}

/// The one integer that `text` returns.
async fn number(c: &mut Client<TcpStream>, text: &str) -> i64 {
    let (rows, _) = all(c, text, &none()).await.expect("a number");
    match &rows[0][0] {
        Data::Value(Value::Int(n)) => *n,
        d => panic!("{d:?}"),
    }
}

const COUNT: &str = "MATCH (n:N) RETURN count(*) AS c";
const WIPE: &str = "MATCH (n) DETACH DELETE n";

fn code(e: &ClientError) -> &str {
    e.failure()
        .and_then(Failure::code)
        .unwrap_or_else(|| panic!("{e:?}"))
}

lpg_test! {
    /// Every operation of FR-BOLT-019 on every version, with its effects as
    /// another connection sees them.
    fn every_operation_on_every_version(ctx) {
        runtime(ctx).block_on(async {
        let mut other = connect(Version::new(6, 1), 1000).await;
        for version in Version::SUPPORTED {
            all(&mut other, WIPE, &none()).await.expect("wiped");
            let mut c = connect(version, ctx.next_in(1..4)).await;
            assert_eq!(c.version(), (version.major, version.minor));
            println!("{version:?}: {:?} {:?}", c.server(), c.receive_timeout());
            assert!(c.server().is_some_and(|s| s.starts_with("Neo4j/")));

            // Auto-commit, read in batches.
            let text = "FOR x IN $l INSERT (n:N {i: x}) RETURN n.i AS i";
            let (rows, end) = all(&mut c, text, &param("l", ints(10))).await.expect("run");
            assert_eq!(rows.len(), 10);
            assert_eq!(end.counters(), Counters {
                nodes_created: 10,
                labels_added: 10,
                properties_set: 10,
                ..Counters::default()
            });
            assert_eq!(end.statement_type(), Some(StatementType::ReadWrite));
            assert_eq!(end.database().as_deref(), Some("neo4j"));
            let first = end.bookmark().expect("a bookmark");
            assert_eq!(c.bookmark(), Some(&*first));

            // A transaction chained with the bookmark, and its options.
            let options = TxOptions {
                bookmarks: vec![first.to_string()],
                timeout: Some(Duration::from_secs(20)),
                metadata: param("app", Value::String("lpg".into())),
                database: Some("neo4j".to_owned()),
                ..plain()
            };
            let mut tx = c.begin(&options).await.expect("begun");
            let r = tx.run("INSERT (n:N {i: 11}) RETURN n.i AS i", &none()).await;
            // Neo4j stores nothing if this is not pulled before COMMIT.
            drop(r.expect("run"));
            // Not GQL: only Neo4j has this statement.
            let show = "SHOW TRANSACTIONS YIELD metaData WHERE metaData.app = 'lpg' \
                        RETURN count(*) AS c";
            assert_eq!(number(&mut other, show).await, 1);
            assert_eq!(number(&mut other, COUNT).await, 10);
            let second = tx.commit().await.expect("committed").expect("a bookmark");
            assert_ne!(first, second);
            assert_eq!(number(&mut other, COUNT).await, 11);

            // Rollback, by call and by drop.
            for dropped in [false, true] {
                let mut tx = c.begin(&plain()).await.expect("begun");
                let r = tx.run("INSERT (:N {i: 12})", &none()).await.expect("run");
                r.summary().await.expect("complete");
                if dropped {
                    drop(tx);
                    c.reset().await.expect("reset");
                } else {
                    tx.rollback().await.expect("rolled back");
                }
                assert_eq!(number(&mut other, COUNT).await, 11);
            }

            // An auto-commit result that is dropped commits; one that is
            // reset does not.
            let insert = "FOR x IN $l INSERT (n:N {i: x}) RETURN n.i AS i";
            drop(c.run(insert, &param("l", ints(9)), &plain()).await.expect("run"));
            assert_eq!(number(&mut c, COUNT).await, 20);
            drop(c.run(insert, &param("l", ints(9)), &plain()).await.expect("run"));
            c.reset().await.expect("reset");
            assert_eq!(number(&mut c, COUNT).await, 20);

            // `close` completes the last one.
            drop(c.run(insert, &param("l", ints(9)), &plain()).await.expect("run"));
            c.close().await.expect("closed");
            assert_eq!(number(&mut other, COUNT).await, 29);
        }
        all(&mut other, WIPE, &none()).await.expect("wiped");
        other.close().await.expect("closed");
        });
    }
}

lpg_test! {
    /// Every value that both sides have, sent and received on every version.
    fn every_value_both_ways(ctx) {
        runtime(ctx).block_on(async {
        let n = ctx.at_least(150);
        for version in Version::SUPPORTED {
            let mut c = connect(version, 1000).await;
            for kind in 0..values::PROPERTY_KINDS {
                for _ in 0..n / values::PROPERTY_KINDS {
                    let v = values::property_value(ctx.rng(), kind);
                    let v = match ctx.next_in(0..4) {
                        0 => Value::List([v.clone(), Value::Null, v].into()),
                        1 => Value::Record([(Arc::from("a b"), v)].into()),
                        _ => v,
                    };
                    let got = all(&mut c, "RETURN $v AS v", &param("v", v.clone())).await;
                    let (rows, _) = got.unwrap_or_else(|e| panic!("{version:?} {v:?}: {e}"));
                    let Data::Value(back) = &rows[0][0] else { panic!("{rows:?}") };
                    assert!(bit_eq(&v, back), "{version:?}: {v:?} came back as {back:?}");
                }
            }
            c.close().await.expect("closed");
        }
        });
    }
}

lpg_test! {
    /// What only a server sends: nodes, edges, paths, deleted elements,
    /// vectors and UUIDs, as each version writes them.
    fn elements_and_the_types_lpg_lacks(ctx) {
        runtime(ctx).block_on(async {
        for version in Version::SUPPORTED {
            let mut c = connect(version, 1000).await;
            all(&mut c, WIPE, &none()).await.expect("wiped");
            let text = "INSERT (n:N&M {i: 1, l: [1, 2]})-[r:R {w: 2}]->(m:N {i: 2}) RETURN n, r, m";
            let (rows, _) = all(&mut c, text, &none()).await.expect("inserted");
            let [Data::Node(n), Data::Edge(r), Data::Node(m)] = &rows[0][..] else {
                panic!("{rows:?}")
            };
            let mut labels: Vec<&str> = n.labels.iter().map(|l| &**l).collect();
            labels.sort_unstable();
            assert_eq!(labels, ["M", "N"]);
            assert_eq!(get(&n.properties, "i"), Some(&Value::Int(1)));
            assert_eq!((&*r.kind, get(&r.properties, "w")), ("R", Some(&Value::Int(2))));
            assert_eq!(r.start, (n.id, Arc::clone(&n.element_id)));
            assert_eq!(r.end, (m.id, Arc::clone(&m.element_id)));

            for (text, forward) in [
                ("MATCH p = (:M)-[:R]->(:N) RETURN p", true),
                ("MATCH p = (:N)<-[:R]-(:M) RETURN p", false),
            ] {
                let (rows, _) = all(&mut c, text, &none()).await.expect("a path");
                let Data::Path(p) = &rows[0][0] else { panic!("{rows:?}") };
                assert_eq!((p.nodes.len(), p.steps.len()), (2, 1));
                assert_eq!(p.steps[0].forward, forward);
                assert_eq!(p.edges[0], **r, "the ends are those of the edge");
            }

            let (rows, _) = all(&mut c, "MATCH (n:M) DETACH DELETE n RETURN n", &none())
                .await
                .expect("deleted");
            let Data::Node(gone) = &rows[0][0] else { panic!("{rows:?}") };
            assert_eq!(gone.element_id, n.element_id);
            assert!(gone.labels.is_empty() && gone.properties.is_empty());

            // Not GQL: it has neither type.
            let vector = "CYPHER 25 RETURN vector([1, 2, 3], 3, INTEGER8) AS v";
            let (rows, _) = all(&mut c, vector, &none()).await.expect("a vector");
            println!("{version:?} vector: {:?}", rows[0][0]);
            if version.has_vector() {
                assert_eq!(rows[0][0], Data::Vector(crate::bolt::Vector::Int8(vec![1, 2, 3])));
            } else {
                assert!(matches!(&rows[0][0], Data::Value(Value::Record(_))), "{rows:?}");
            }
            let uuid = "CYPHER 25 RETURN uuid('681831c3-b1be-454a-8cc6-101aa8803a78') AS u";
            let (rows, _) = all(&mut c, uuid, &none()).await.expect("a UUID");
            println!("{version:?} UUID: {:?}", rows[0][0]);
            match &rows[0][0] {
                Data::Uuid(u) => {
                    assert!(version.has_uuid());
                    assert_eq!(u[..4], [0x68, 0x18, 0x31, 0xC3]);
                }
                Data::Unsupported(u) => {
                    assert_eq!(version, Version::new(6, 0));
                    assert_eq!((&*u.name, u.minimum), ("UUID", (6, 1)));
                }
                Data::Value(Value::Record(_)) => assert!(!version.has_vector()),
                d => panic!("{d:?}"),
            }
            all(&mut c, WIPE, &none()).await.expect("wiped");
            c.close().await.expect("closed");
        }
        });
    }
}

lpg_test! {
    /// Failures at every point: the code, the GQLSTATUS from 5.7, and a
    /// connection that goes on.
    fn errors_leave_the_connection_usable(ctx) {
        runtime(ctx).block_on(async {
        for version in Version::SUPPORTED {
            let mut c = connect(version, ctx.next_in(1..5)).await;
            let new = version >= Version::new(5, 7);

            let e = all(&mut c, "RETRUN 1 AS x", &none()).await.expect_err("syntax");
            assert_eq!(code(&e), "Neo.ClientError.Statement.SyntaxError");
            let f = e.failure().expect("a failure");
            println!("{version:?}: {f}");
            assert_eq!(f.gql_status(), new.then_some("42001"));
            assert_eq!(f.cause().is_some(), new);

            // After ten good records.
            let mut l: Vec<Value> = (1..=10).map(Value::Int).collect();
            l.push(Value::Int(0));
            let l = param("l", Value::List(l.into()));
            let mut r = c.run("FOR x IN $l RETURN 1 / x AS y", &l, &plain()).await.expect("run");
            for _ in 0..10 {
                assert!(r.next().await.expect("a record").is_some());
            }
            let e = r.next().await.expect_err("division by zero");
            assert_eq!(code(&e), "Neo.ClientError.Statement.ArithmeticError");
            assert_eq!(e.failure().and_then(Failure::gql_status), new.then_some("22012"));
            assert!(matches!(r.next().await, Err(ClientError::Ended)));

            // In a transaction, whose work is lost.
            all(&mut c, WIPE, &none()).await.expect("wiped");
            let mut tx = c.begin(&plain()).await.expect("begun");
            tx.run("INSERT (:N)", &none()).await.expect("run").summary().await.expect("done");
            let e = tx.run("RETURN $absent AS x", &none()).await.expect_err("no parameter");
            assert_eq!(code(&e), "Neo.ClientError.Statement.ParameterMissing");
            assert!(matches!(tx.run(COUNT, &none()).await, Err(ClientError::Ended)));
            assert!(matches!(tx.commit().await, Err(ClientError::Ended)));
            assert_eq!(number(&mut c, COUNT).await, 0);

            // Of the options: a bookmark of no form, a write in a read, a
            // database that does not exist, a time limit.
            let bad = TxOptions { bookmarks: vec!["nonsense".to_owned()], ..plain() };
            let e = c.begin(&bad).await.expect_err("a bookmark");
            assert_eq!(code(&e), "Neo.ClientError.Transaction.InvalidBookmark");
            let read = TxOptions { read_only: true, ..plain() };
            let e = match c.run("INSERT (:N)", &none(), &read).await {
                Ok(r) => r.summary().await.expect_err("a write"),
                Err(e) => e,
            };
            assert_eq!(code(&e), "Neo.ClientError.Statement.AccessMode");
            let nowhere = TxOptions { database: Some("nowhere".to_owned()), ..plain() };
            let e = c.begin(&nowhere).await.expect_err("a database");
            assert_eq!(code(&e), "Neo.ClientError.Database.DatabaseNotFound");
            all(&mut c, "FOR x IN $l INSERT (:N {i: x})", &param("l", ints(200)))
                .await
                .expect("nodes");
            let short = TxOptions { timeout: Some(Duration::from_millis(300)), ..plain() };
            let e = match c.run(LONG, &none(), &short).await {
                Ok(r) => r.summary().await.expect_err("too long"),
                Err(e) => e,
            };
            assert!(code(&e).starts_with("Neo.ClientError.Transaction."), "{e}");
            println!("{version:?}: {e}");

            assert_eq!(number(&mut c, "RETURN 1 AS x").await, 1);
            all(&mut c, WIPE, &none()).await.expect("wiped");
            c.close().await.expect("closed");
        }
        });
    }
}

/// Runs for minutes over 200 nodes.
const LONG: &str = "MATCH (a:N), (b:N), (c:N), (d:N), (e:N) \
                    WHERE a.i + b.i + c.i + d.i + e.i = -1 RETURN count(*) AS c";

lpg_test! {
    /// Wrong credentials are refused on every version, and a version the
    /// server has but the application does not want gets none.
    fn credentials_and_the_minimum_version(ctx) {
        runtime(ctx).block_on(async {
        for version in Version::SUPPORTED {
            // Before the third failure in a row Neo4j delays nothing.
            let wrong = Auth::basic("neo4j", "wrong");
            let e = Client::connect_with(tcp().await, wrong, &only(version, 1)).await;
            assert_eq!(code(&e.expect_err("refused")), "Neo.ClientError.Security.Unauthorized");
            connect(version, 1).await.close().await.expect("closed");
        }
        let options = ClientOptions { minimum_version: (6, 1), ..only(Version::new(5, 8), 1) };
        let e = Client::connect_with(tcp().await, auth(), &options).await;
        assert!(matches!(e, Err(ClientError::Version(Some((5, 8))))), "{e:?}");
        // Without a wish, the manifest gives the latest.
        let c = Client::connect(tcp().await, auth()).await.expect("connected");
        assert_eq!(c.version(), (6, 1));
        c.close().await.expect("closed");
        });
    }
}

lpg_test! {
    /// A result of many batches and a value of many chunks.
    fn large_results(ctx) {
        runtime(ctx).block_on(async {
        for version in [Version::new(5, 0), Version::new(5, 8), Version::new(6, 1)] {
            let fetch = ctx.next_in(100..5000);
            let mut c = connect(version, fetch).await;
            let l = param("l", ints(100_000));
            let mut r = c.run("FOR x IN $l RETURN x", &l, &plain()).await.expect("run");
            let mut n = 0;
            while let Some(row) = r.next().await.expect("a record") {
                n += 1;
                assert_eq!(row, [Data::Value(Value::Int(n))]);
            }
            assert_eq!(n, 100_000);
            let text: String = (0..10_000_000).map(|i| char::from(b'a' + (i % 23) as u8)).collect();
            let v = Value::String(text.into());
            let (rows, _) = all(&mut c, "RETURN $v AS v", &param("v", v.clone())).await.expect("run");
            assert!(rows[0][0] == Data::Value(v), "ten million characters");
            c.close().await.expect("closed");
        }
        });
    }
}

lpg_test! {
    /// A call that is dropped stops the statement at the server: the
    /// connection closes, and its transaction leaves the list.
    fn a_dropped_call_stops_the_statement(ctx) {
        runtime(ctx).block_on(async {
        let version = Version::SUPPORTED[ctx.next_in(0..Version::SUPPORTED.len())];
        let mut other = connect(Version::new(6, 1), 1000).await;
        all(&mut other, WIPE, &none()).await.expect("wiped");
        all(&mut other, "FOR x IN $l INSERT (:N {i: x})", &param("l", ints(200)))
            .await
            .expect("nodes");
        let mut c = connect(version, 1000).await;
        let waited = tokio::time::timeout(Duration::from_secs(2), async {
            c.run(LONG, &none(), &plain()).await?.summary().await
        })
        .await;
        assert!(waited.is_err(), "it was still running: {waited:?}");
        assert!(c.is_closed());
        let show = "SHOW TRANSACTIONS YIELD currentQuery \
                    WHERE currentQuery STARTS WITH 'MATCH (a:N), (b:N)' RETURN count(*) AS c";
        let start = Instant::now();
        while number(&mut other, show).await > 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "{version:?}: it still runs");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("{version:?}: stopped {:?} after the drop", start.elapsed());
        all(&mut other, WIPE, &none()).await.expect("wiped");
        other.close().await.expect("closed");
        });
    }
}

lpg_test! {
    /// BR-TX-001: of two transactions in a deadlock one fails, with a
    /// transient error, and its statements ran once: each node counts one
    /// increment of the survivor only.
    fn a_deadlock_is_reported_and_not_retried(ctx) {
        runtime(ctx).block_on(async {
        for version in Version::SUPPORTED {
            let mut a = connect(version, 1000).await;
            let mut b = connect(version, 1000).await;
            all(&mut a, WIPE, &none()).await.expect("wiped");
            all(&mut a, "INSERT (:N {i: 1, k: 0}), (:N {i: 2, k: 0})", &none()).await.expect("nodes");
            let first = ctx.rng().random_range(1..3);
            const ADD: &str = "MATCH (n:N) WHERE n.i = $i SET n.k = n.k + 1";
            let step = |i: i64| param("i", Value::Int(i));
            let mut ta = a.begin(&plain()).await.expect("begun");
            let mut tb = b.begin(&plain()).await.expect("begun");
            ta.run(ADD, &step(first)).await.expect("run").summary().await.expect("locked");
            tb.run(ADD, &step(3 - first)).await.expect("run").summary().await.expect("locked");
            async fn second(
                mut tx: Transaction<'_, TcpStream>,
                params: Parameters,
            ) -> Result<Option<Arc<str>>, ClientError> {
                tx.run(ADD, &params).await?.summary().await?;
                tx.commit().await
            }
            let (mut x, mut y) = (
                Box::pin(second(ta, step(3 - first))),
                Box::pin(second(tb, step(first))),
            );
            let (mut rx, mut ry) = (None, None);
            std::future::poll_fn(|cx| {
                use std::task::Poll;
                if rx.is_none() && let Poll::Ready(r) = x.as_mut().poll(cx) {
                    rx = Some(r);
                }
                if ry.is_none() && let Poll::Ready(r) = y.as_mut().poll(cx) {
                    ry = Some(r);
                }
                if rx.is_some() && ry.is_some() { Poll::Ready(()) } else { Poll::Pending }
            })
            .await;
            drop((x, y));
            let failed: Vec<ClientError> = [rx, ry].into_iter().flatten().filter_map(Result::err).collect();
            assert_eq!(failed.len(), 1, "{failed:?}");
            assert_eq!(code(&failed[0]), "Neo.TransientError.Transaction.DeadlockDetected");
            let sum = "MATCH (n:N) RETURN sum(n.k) AS s";
            assert_eq!(number(&mut a, sum).await, 2, "one transaction, once");
            assert_eq!(number(&mut b, sum).await, 2);
            all(&mut a, WIPE, &none()).await.expect("wiped");
            a.close().await.expect("closed");
            b.close().await.expect("closed");
        }
        });
    }
}
