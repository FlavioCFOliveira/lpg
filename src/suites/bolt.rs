//! The Bolt suite (TS-30; rmp #512): the server endpoint under the
//! workloads, oracles and faults that the Rust API is tested with, through a
//! peer in memory ([`crate::test_support::bolt`]).

use std::cell::RefCell;
use std::io;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};

use crate::api::{Limits, Parameters, Session, StatementType, TransactionOptions};
use crate::bolt::packstream::Limits as Bounds;
use crate::bolt::{
    Auth, Client, ClientError, ClientOptions, Data, Server, Settings, TxOptions, Version, tag,
};
use crate::error::Error;
use crate::storage::fault::{Crash, Fault, Kind};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::test_support::bolt::{
    Accounts, PASSWORD, Peer, Remote, Reply, map, plain, text, together,
};
use crate::test_support::concurrent::{Plan, plan, read_plan};
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::values::random_value;
use crate::test_support::history::{Event, History, Op, elle};
use crate::test_support::model::GraphModel;
use crate::test_support::random::{Config, iteration_seed, test_seed};
use crate::test_support::runner::{Outcome, run_with};
use crate::test_support::workload::{RandomGraphWorkload, Report};
use crate::test_support::{OWNER, TestContext, WAIT_BOUND, lpg_test};
use crate::types::Value;
use crate::{Database, Options};

const V61: Version = Version::new(6, 1);

pub(super) fn server(db: &Database) -> Server {
    let auth = Arc::new(Accounts::default());
    Server::new(db.clone(), "test:7687", Limits::default(), auth)
}

/// The seeds of [`one_workload_through_the_api_and_through_bolt`], times
/// `LPG_TEST_MULTIPLIER`.
const SEEDS: u32 = 4;

/// The seventh acceptance criterion: the same steps, checked against the
/// same model after each, through the Rust API and through Bolt, give the
/// same outcomes and the same graphs.
#[test]
fn one_workload_through_the_api_and_through_bolt() {
    const PATH: &str = "suites::bolt::one_workload_through_the_api_and_through_bolt";
    let mut config = Config::from_env().unwrap();
    let test = config
        .test_override
        .unwrap_or_else(|| test_seed(config.root, PATH));
    let pairs = config.iters.max(SEEDS * config.multiplier);
    // The two runs of a seed are two iterations, each with its own checks at
    // the end.
    config.iters = 2 * pairs;
    let run = RefCell::new(0);
    let first: RefCell<Option<(Report, GraphModel)>> = RefCell::new(None);
    let committed = RefCell::new(0);
    let out = run_with(&Rc::new(config), PATH, &[], None, |ctx| {
        let i = run.replace_with(|i| *i + 1);
        ctx.fixed_seed(iteration_seed(test, i / 2));
        let w = RandomGraphWorkload {
            steps: 80,
            plant: None,
            bolt_values: true,
        };
        let (report, graphs) = w.run_over(ctx, !i.is_multiple_of(2));
        if i.is_multiple_of(2) {
            *committed.borrow_mut() += report.committed;
            *first.borrow_mut() = Some((report, graphs));
            return;
        }
        let (want, of_api) = first.take().expect("the run through the Rust API");
        assert_eq!(report, want);
        assert_eq!(of_api.diff(&graphs), None);
    });
    assert_eq!(out, Outcome::Ran);
    assert!(committed.into_inner() > 0);
}

/// Runs `p` over `peer`; whether it committed. Its reads are filled in.
async fn transact(peer: &Remote, p: &mut Plan) -> bool {
    let of = |key: &u64| Value::Int(i64::try_from(*key).expect("a small key"));
    let params = |key: &u64, v: Option<Value>| {
        let mut p = Parameters::from([("k".to_string(), of(key))]);
        p.extend(v.map(|v| ("v".to_string(), v)));
        p
    };
    const LIST: &str = "MATCH (n:E {uid: $k}) RETURN n.L AS x";
    const REGISTER: &str = "MATCH ()-[e:R {uid: $k}]->() RETURN e.V AS x";
    let one = async |gql: &str, p: Parameters| peer.rows(gql, &p).await.map(|mut r| r.remove(0));
    if peer.control(tag::BEGIN).await.is_err() {
        return false;
    }
    let ints = |v: &Value| match v {
        Value::Null => Vec::new(),
        Value::List(l) => l
            .iter()
            .map(|x| match x {
                Value::Int(i) => *i,
                x => panic!("{x:?} in a list"),
            })
            .collect(),
        v => panic!("list {v:?}"),
    };
    for op in &mut p.ops {
        let done = match op {
            Op::Append { key, value } => match one(LIST, params(key, None)).await {
                Ok(r) => {
                    let mut l = ints(&r[0]);
                    l.push(*value);
                    let l = Value::List(l.into_iter().map(Value::Int).collect());
                    let set = "MATCH (n:E {uid: $k}) SET n.L = $v";
                    peer.rows(set, &params(key, Some(l))).await.map(drop)
                }
                Err(e) => Err(e),
            },
            Op::ReadList { key, result } => one(LIST, params(key, None))
                .await
                .map(|r| *result = Some(ints(&r[0]))),
            Op::Write { key, value } => {
                let set = "MATCH ()-[e:R {uid: $k}]->() SET e.V = $v";
                let p = params(key, Some(Value::Int(*value)));
                peer.rows(set, &p).await.map(drop)
            }
            Op::Read { key, result } => one(REGISTER, params(key, None)).await.map(|r| {
                *result = Some(match r[0] {
                    Value::Null => None,
                    Value::Int(i) => Some(i),
                    ref v => panic!("register {v:?}"),
                });
            }),
        };
        if done.is_err() {
            // `RESET` has rolled it back.
            return false;
        }
        tokio::task::yield_now().await;
    }
    let end = if p.rollback {
        tag::ROLLBACK
    } else {
        tag::COMMIT
    };
    peer.control(end).await.is_ok() && !p.rollback
}

// The history of concurrent connections is serializable (Elle).
lpg_test! {
    async fn a_concurrent_history_is_serializable(ctx) {
        const KEYS: u64 = 4;
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let server = server(&db);
        let mut rng = ctx.stream("peers");
        let mut p = Peer::connect(&server, V61, OWNER, &mut rng).await;
        p.rows("INSERT (:Hub)").await;
        for k in 0..KEYS {
            let gql = format!("MATCH (h:Hub) INSERT (h)-[:R {{uid: {k}}}]->(:E {{uid: {k}}})");
            p.rows(&gql).await;
        }
        p.leave().await;
        let next = AtomicU64::new(1);
        let histories = [History::default(), History::default()];
        let txs = ctx.at_least(25);
        let one = async |process: usize, mut rng: ChaCha8Rng| {
            let peer = Remote::new(Peer::connect(&server, V61, OWNER, &mut rng).await);
            let mut committed = 0;
            for _ in 0..txs {
                let list = rng.random_bool(0.5);
                let mut p = if process == 0 {
                    read_plan(&mut rng, list, KEYS)
                } else {
                    plan(&mut rng, list, KEYS, &next)
                };
                let h = &histories[usize::from(list)];
                h.record(Event::Invoke, process, p.ops.clone());
                let ok = transact(&peer, &mut p).await;
                h.record(if ok { Event::Ok } else { Event::Fail }, process, p.ops);
                committed += usize::from(ok);
            }
            peer.leave().await;
            committed
        };
        let peers = (0..4).map(|i| one(i, ChaCha8Rng::from_rng(&mut rng))).collect();
        let committed: usize = together(peers).await.into_iter().sum();
        assert!(committed > txs, "only {committed} transactions committed");
        for (model, h) in [("rw-register", &histories[0]), ("list-append", &histories[1])] {
            let name = format!("bolt-{model}-{}", ctx.seed_text().replace(':', "-"));
            let v = elle(&name, &h.to_edn(), model, "serializable");
            assert!(v.valid, "{model}: {:?}\n{}", v.anomalies, v.output);
        }
        drop(server);
        db.close().await.unwrap();
    }
}

/// Who sends the statements of [`storage_faults_reach_the_client`].
enum Caller {
    Bolt(Box<Peer>),
    Rust(Session),
}

impl Caller {
    /// Runs `gql` with `l`: its rows, or its codes if it failed.
    async fn ask(&mut self, gql: &str, l: i64) -> Result<usize, String> {
        let l = Value::List((0..l).map(Value::Int).collect());
        let l = Parameters::from([("l".to_string(), l)]);
        match self {
            Caller::Bolt(p) => match p.query(gql, &l, map(&[])).await {
                Ok(o) => Ok(o.rows.len()),
                Err(r) => {
                    p.reset().await;
                    Err(r.codes())
                }
            },
            Caller::Rust(s) => {
                let rows = async {
                    let mut rows = s.execute(gql, l).await?;
                    let mut n = 0;
                    while rows.next().await?.is_some() {
                        n += 1;
                    }
                    Ok::<_, Error>(n)
                };
                rows.await.map_err(|e| e.code().to_string())
            }
        }
    }
}

/// A read, a write or a sync that fails while statements run, through Bolt
/// or through the Rust API alone. A refused statement wrote nothing, with
/// one exception: a large commit that failed after its commit point, the
/// sync of its records (TS-16 Large path, L4), which the next open applies.
/// Its error, as that of any commit that failed while its record was written,
/// says that the outcome is unknown (rmp #520).
async fn storage_faults(ctx: &mut TestContext, bolt: bool) {
    const ROWS: usize = 50;
    const UNKNOWN: &str = "08007";
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let mut db = ctx.new_database().await;
    let location = db.inner.location.clone();
    let storage = ctx.life.storages[&location].clone();
    let mut rng = ctx.stream("peers");
    let mut stored = 0;
    let mut failures = 0;
    let mut reappeared = 0;
    let mut unknown = 0;
    for round in 0..ctx.at_least(12) {
        let server = server(&db);
        let mut c = if bolt {
            Caller::Bolt(Box::new(Peer::connect(&server, V61, OWNER, &mut rng).await))
        } else {
            Caller::Rust(db.session(OWNER, None, None).await.unwrap())
        };
        // A device without space refuses a reservation, and the database
        // stays usable (FR-REC-007).
        let (kind, fault, most) = *ctx.pick(&[
            (Kind::SyncData, Fault::Eio, 6),
            (Kind::WriteAt, Fault::Eio, 6),
            (Kind::ReadAt, Fault::Eio, 6),
            (Kind::WriteAt, Fault::NoSpace, 6),
            // A file rarely grows.
            (Kind::Reserve, Fault::NoSpace, 1),
        ]);
        let nth = storage.count(kind) + ctx.next_in(1..=most);
        storage.fail_nth(kind, nth, fault);
        let engine = db.engine_handle();
        let mut refused = Vec::new();
        let mut durable = false;
        for _ in 0..6 {
            let gql = "FOR i IN $l INSERT (n:N {i: i, t: 'a text of some bytes'}) RETURN n";
            match c.ask(gql, ROWS as i64).await {
                Ok(n) => {
                    assert_eq!(n, ROWS);
                    stored += ROWS;
                }
                Err(codes) => {
                    failures += 1;
                    let core = engine.core();
                    // A large commit is on stable storage before its pages
                    // are changed, and published after (TS-16).
                    let logged = core.wal.progress.durable_point().1.commit_ts;
                    if !durable && logged > core.wal.published() {
                        durable = true;
                        assert!(core.health.is_unusable(), "{round} {kind:?}: {codes}");
                        assert!(codes.contains(UNKNOWN), "{round} {kind:?}: {codes}");
                    }
                    if codes.contains(UNKNOWN) {
                        unknown += 1;
                        assert!(core.health.is_unusable(), "{round} {kind:?}: {codes}");
                        // No code that a driver retries: it would write twice.
                        let class = "Neo.DatabaseError.Transaction.TransactionCommitFailed ";
                        assert!(!bolt || codes.starts_with(class), "{codes}");
                    }
                    refused.push(codes);
                }
            }
            match c.ask("MATCH (n:N) RETURN n", 0).await {
                Ok(n) => assert_eq!(n, stored, "{round} {kind:?}: {refused:?}"),
                Err(_) => failures += 1,
            }
        }
        if let Caller::Bolt(p) = c {
            p.leave().await;
        }
        drop(server);
        drop(engine);
        let _ = db.close().await;
        storage.clear_faults();
        storage
            .crash(Crash::KeepAll)
            .expect("apply what is unsynced");
        db = ctx.open_database(&location).await;
        let session = db.session(OWNER, None, None).await.unwrap();
        let n = Caller::Rust(session)
            .ask("MATCH (n:N) RETURN n", 0)
            .await
            .unwrap();
        // Exactly the refused commit whose records were synced is there. A
        // failed write or sync leaves nothing in this storage.
        let want = stored + if durable { ROWS } else { 0 };
        assert_eq!(n, want, "{round} {kind:?}: {refused:?}");
        reappeared += usize::from(durable);
        stored = n;
    }
    assert!(failures > 0 && stored > 0);
    eprintln!("NOTE: {failures} failures, {unknown} unknown outcomes, {reappeared} of them stored");
    db.close().await.unwrap();
}

lpg_test! {
    async fn storage_faults_reach_the_client(ctx) {
        storage_faults(ctx, true).await;
    }
}

lpg_test! {
    async fn storage_faults_reach_the_rust_caller(ctx) {
        storage_faults(ctx, false).await;
    }
}

/// What the endpoint keeps for a client that sends and does not read is
/// bounded, whatever it sends: the queue, one message being received, and the
/// output. Measured on the task of the connection, which holds all of them.
#[test]
fn a_flood_does_not_grow_the_heap() {
    let config = Config::from_env().unwrap();
    let out = run_with(
        &Rc::new(config),
        "suites::bolt::a_flood_does_not_grow_the_heap",
        &[],
        Some(crate::test_support::env::Flavour::CurrentThread),
        |ctx: &mut TestContext| {
            ctx.env()
                .suppress(Suppress::Cranky)
                .suppress(Suppress::ExtremeCap);
            ctx.env().cap = ctx.env().cap.max(64 << 20);
            let rt = ctx.runtime();
            let auth = Arc::new(Accounts::default());
            let db = rt.block_on(ctx.new_database_with(Options::new(auth)));
            let server = server(&db);
            let mut rng = ctx.stream("peers");
            let peer = rt.block_on(Peer::connect(&server, V61, OWNER, &mut rng));
            let mut peer = Some(peer);
            // 64 MB of requests, whose answers nobody reads.
            let long = text(&"x".repeat(100 << 10));
            let run = [text("RETURN $x AS x"), map(&[("x", long)]), map(&[])];
            let mut flood = Vec::new();
            for (tag, fields) in [
                (tag::RUN, &run[..]),
                (tag::PULL, &[map(&[("n", Value::Int(-1))])]),
            ] {
                let m = crate::test_support::bolt::request(tag, fields, V61);
                crate::bolt::framing::frame(&m, &mut flood);
            }
            let info = allocation_counter::measure(|| {
                rt.block_on(async {
                    let p = peer.as_mut().expect("a peer");
                    let sent = p.flood(&flood, 640).await;
                    assert!(sent < 64 << 20, "the server took all of it");
                    eprintln!("NOTE: {sent} bytes taken");
                });
            });
            let bound = 6 << 20;
            assert!(info.bytes_max < bound, "{} bytes", info.bytes_max);
            rt.block_on(async {
                peer.take().expect("a peer").leave().await;
                let open = db.session(OWNER, None, None).await.unwrap();
                assert!(open.list_transactions().await.unwrap().is_empty());
                db.close().await.unwrap();
            });
        },
    );
    assert_eq!(out, Outcome::Ran);
}

// Many clients under a small memory cap: each statement gives its whole
// result or fails with the GQLSTATUS of the cap, and all is given back.
lpg_test! {
    async fn clients_share_the_memory_cap(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        ctx.env().cap = 24 << 20;
        let db = ctx.new_database().await;
        let server = server(&db);
        let mut rng = ctx.stream("peers");
        let one = async |mut rng: ChaCha8Rng| {
            let mut p = Peer::connect(&server, V61, OWNER, &mut rng).await;
            let mut refused = 0;
            for _ in 0..4 {
                let n = rng.random_range(1..=24usize) * (64 << 10);
                assert!(n < Bounds::AUTHENTICATED.message);
                let value = text(&"y".repeat(n));
                let params = Parameters::from([("x".to_string(), value.clone())]);
                let gql = "RETURN $x AS a, $x AS b";
                match p.query(gql, &params, map(&[])).await {
                    Ok(o) => {
                        assert!(o.rows[0].iter().all(|v| plain(v.clone()) == value));
                    }
                    Err(r) => {
                        refused += 1;
                        let codes = r.codes();
                        assert!(codes.contains("51N7"), "{codes}");
                        // Refused while its bytes arrived, a message ends
                        // the connection; else `RESET` repairs it.
                        p.send(tag::RESET, &[]).await;
                        match p.receive().await {
                            Some(r) => drop(r.success()),
                            None => {
                                p = Peer::connect(&server, V61, OWNER, &mut rng).await;
                            }
                        }
                    }
                }
            }
            let last = p.ask(tag::RESET, &[]).await;
            assert!(matches!(last, Reply::Success(_)));
            p.leave().await;
            refused
        };
        let peers = (0..6).map(|_| one(ChaCha8Rng::from_rng(&mut rng))).collect();
        let r = together(peers).await;
        eprintln!("NOTE: refused {r:?}");
        let core = db.engine_handle().core_arc();
        assert!(core.accountant.used() <= core.accountant.cap());
        drop((core, server));
        db.close().await.unwrap();
    }
}

/// A connection in memory that counts the bytes that the client receives.
pub(super) struct Counted {
    stream: DuplexStream,
    received: Arc<AtomicU64>,
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let done = Pin::new(&mut self.stream).poll_read(cx, buf);
        let n = (buf.filled().len() - before) as u64;
        self.received.fetch_add(n, Ordering::Relaxed);
        done
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// The client endpoint, connected to `server`, with results fetched seven
/// records at a time.
async fn connect(
    server: &Server,
    version: Version,
    auth: Auth,
) -> (Result<Client<Counted>, ClientError>, Arc<AtomicU64>) {
    let (ours, theirs) = tokio::io::duplex(1 << 12);
    let server = server.clone();
    tokio::spawn(async move { server.serve(theirs).await });
    let received = Arc::new(AtomicU64::new(0));
    let options = ClientOptions {
        fetch_size: NonZeroU32::new(7).unwrap(),
        only: Some(version),
        ..ClientOptions::default()
    };
    let io = Counted {
        stream: ours,
        received: received.clone(),
    };
    (Client::connect_with(io, auth, &options).await, received)
}

pub(super) async fn client(server: &Server, version: Version) -> Client<Counted> {
    let auth = Auth::basic(OWNER, PASSWORD);
    connect(server, version, auth).await.0.expect("connected")
}

/// Runs `gql` and reads all of it.
pub(super) async fn rows(
    c: &mut Client<Counted>,
    gql: &str,
    params: &Parameters,
    options: &TxOptions,
) -> Result<Vec<Vec<Data>>, ClientError> {
    let mut records = c.run(gql, params, options).await?;
    let mut rows = Vec::new();
    while let Some(r) = records.next().await? {
        rows.push(r);
    }
    Ok(rows)
}

/// The number of nodes with `label`.
async fn nodes(c: &mut Client<Counted>, label: &str) -> i64 {
    let gql = format!("MATCH (n:{label}) RETURN count(*) AS n");
    let rows = rows(c, &gql, &Parameters::new(), &TxOptions::default()).await;
    let Data::Value(Value::Int(n)) = rows.unwrap()[0][0] else {
        panic!("no count");
    };
    n
}

/// The code of a request that the server refused, and its GQLSTATUS from
/// 5.7.
fn refused(e: ClientError, version: Version) -> String {
    let f = e.failure().unwrap_or_else(|| panic!("{e:?}"));
    assert_eq!(f.gql_status().is_some(), version >= Version::new(5, 7));
    f.code().expect("a code").to_string()
}

/// Waits until `n` transactions are open.
async fn open_transactions(db: &Database, n: usize) {
    let session = db.session(OWNER, None, None).await.unwrap();
    let wait = async {
        while session.list_transactions().await.unwrap().len() != n {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let done = tokio::time::timeout(WAIT_BOUND, wait).await;
    done.unwrap_or_else(|_| panic!("not {n} open transactions"));
}

// The two endpoints against each other, on each version (rmp #513): every
// operation of the client, values both ways, results of several PULLs, and
// bookmarks between connections.
lpg_test! {
    async fn the_client_works_with_the_server(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let server = server(&db);
        let none = Parameters::new();
        let plainly = TxOptions::default();
        for version in Version::SUPPORTED {
            let label = format!("V{}_{}", version.major, version.minor);
            let wrong = Auth::basic(OWNER, "wrong");
            let e = connect(&server, version, wrong).await.0.unwrap_err();
            assert_eq!(refused(e, version), "Neo.ClientError.Security.Unauthorized");

            let mut c = client(&server, version).await;
            assert_eq!(c.version(), (version.major, version.minor));
            assert_eq!(c.server(), Some(&*Settings::default().name));
            assert!(c.connection_id().is_some());
            assert_eq!(c.receive_timeout(), Some(Duration::from_secs(120)));

            // A result of several PULLs, whose statement writes.
            let list = Value::List((0..50).map(Value::Int).collect());
            let list = Parameters::from([("l".to_string(), list)]);
            let gql = format!("FOR i IN $l INSERT (n:{label} {{i: i}}) RETURN n, i");
            let mut records = c.run(&gql, &list, &plainly).await.unwrap();
            assert_eq!(records.fields(), [Arc::from("n"), Arc::from("i")]);
            for i in 0..50 {
                let row = records.next().await.unwrap().expect("a record");
                let Data::Node(n) = &row[0] else { panic!("{row:?}") };
                assert_eq!(n.labels, [Arc::from(&*label)]);
                assert_eq!(n.properties, [(Arc::from("i"), Data::Value(Value::Int(i)))]);
                assert_eq!(row[1], Data::Value(Value::Int(i)));
            }
            assert_eq!(records.next().await.unwrap(), None);
            let s = records.summary().await.unwrap();
            assert_eq!(s.statement_type(), Some(StatementType::ReadWrite));
            assert_eq!(s.counters().nodes_created, 50);
            assert!(s.database().is_some());
            assert_eq!(s.bookmark().as_deref(), c.bookmark());

            // The rest of a result discarded.
            let mut records = c.run(&gql, &list, &plainly).await.unwrap();
            records.next().await.unwrap().expect("a record");
            assert_eq!(records.summary().await.unwrap().counters().nodes_created, 50);
            assert_eq!(nodes(&mut c, &label).await, 100);

            // Values both ways.
            let mut rng = ctx.stream("values");
            for _ in 0..30 {
                let v = random_value(&mut rng, 3);
                let params = Parameters::from([("x".to_string(), v.clone())]);
                match rows(&mut c, "RETURN $x AS x", &params, &plainly).await {
                    // As text: a NaN is not equal to itself.
                    Ok(r) => assert_eq!(
                        format!("{r:?}"),
                        format!("{:?}", [[Data::Value(v)]]),
                        "{version:?}"
                    ),
                    // What this version does not carry is not sent.
                    Err(ClientError::Request(_)) => {}
                    Err(e) => panic!("{version:?} {v:?}: {e:?}"),
                }
            }

            // Transactions: two statements and a commit, whose bookmark
            // another connection gives; a roll-back; one that is dropped.
            let one = format!("INSERT (:{label})");
            let mut t = c.begin(&plainly).await.unwrap();
            for _ in 0..2 {
                t.run(&one, &none).await.unwrap().summary().await.unwrap();
            }
            let mark = t.commit().await.unwrap().expect("a bookmark");
            assert_eq!(c.bookmark(), Some(&*mark));
            let mut d = client(&server, version).await;
            let after = TxOptions { bookmarks: vec![mark.to_string()], ..TxOptions::default() };
            let gql = format!("MATCH (n:{label}) RETURN n");
            assert_eq!(rows(&mut d, &gql, &none, &after).await.unwrap().len(), 102);
            let bad = TxOptions { bookmarks: vec!["none".into()], ..TxOptions::default() };
            let e = rows(&mut d, "RETURN 1 AS x", &none, &bad).await.unwrap_err();
            assert_eq!(refused(e, version), "Neo.ClientError.Transaction.InvalidBookmark");
            d.close().await.unwrap();
            let mut t = c.begin(&plainly).await.unwrap();
            t.run(&one, &none).await.unwrap().summary().await.unwrap();
            t.rollback().await.unwrap();
            let mut t = c.begin(&plainly).await.unwrap();
            t.run(&one, &none).await.unwrap().summary().await.unwrap();
            drop(t);
            assert_eq!(nodes(&mut c, &label).await, 102);

            // The options of a transaction.
            let read = TxOptions { read_only: true, ..TxOptions::default() };
            let e = rows(&mut c, &one, &none, &read).await.unwrap_err();
            assert_eq!(refused(e, version), "Neo.ClientError.Statement.AccessMode");
            let place = |d: &str| TxOptions { database: Some(d.into()), ..TxOptions::default() };
            rows(&mut c, "RETURN 1 AS x", &none, &place("/public/lpg")).await.unwrap();
            let e = rows(&mut c, "RETURN 1 AS x", &none, &place("/no")).await.unwrap_err();
            assert_eq!(refused(e, version), "Neo.ClientError.Database.DatabaseNotFound");

            // RESET while a statement that writes has records left: it is
            // rolled back.
            let gql = format!("FOR i IN $l INSERT (n:{label}) RETURN n");
            let mut records = c.run(&gql, &list, &plainly).await.unwrap();
            records.next().await.unwrap().expect("a record");
            drop(records);
            c.reset().await.unwrap();
            assert_eq!(nodes(&mut c, &label).await, 102);
            c.close().await.unwrap();
        }
        open_transactions(&db, 0).await;
        drop(server);
        db.close().await.unwrap();
    }
}

// Transactions that the server refuses, on each version (rmp #513): the
// client reports it once, with a code that says that it may be run again,
// and does not run it again itself.
lpg_test! {
    async fn the_client_runs_a_refused_transaction_once(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let server = server(&db);
        let none = Parameters::new();
        let plainly = TxOptions::default();
        for version in Version::SUPPORTED {
            let label = format!("V{}_{}", version.major, version.minor);
            let mut a = client(&server, version).await;
            let mut b = client(&server, version).await;
            for k in 0..2 {
                let gql = format!("INSERT (:K{label} {{k: {k}, v: 0}})");
                rows(&mut a, &gql, &none, &plainly).await.unwrap();
            }
            let count = format!("MATCH (n:{label}) RETURN count(*) AS n");
            let one = format!("INSERT (:{label})");

            // Write skew: the second commit fails.
            let mut s = a.begin(&plainly).await.unwrap();
            let mut t = b.begin(&plainly).await.unwrap();
            for t in [&mut s, &mut t] {
                t.run(&count, &none).await.unwrap().summary().await.unwrap();
            }
            for t in [&mut s, &mut t] {
                t.run(&one, &none).await.unwrap().summary().await.unwrap();
            }
            s.commit().await.unwrap();
            let e = t.commit().await.unwrap_err();
            assert_eq!(refused(e, version), "Neo.TransientError.Transaction.Outdated");
            assert_eq!(nodes(&mut b, &label).await, 1);

            // A deadlock: the one that closes the cycle fails, and the
            // other goes on.
            let set = |k| format!("MATCH (n:K{label} {{k: {k}}}) SET n.v = n.v + 1");
            let mut s = a.begin(&plainly).await.unwrap();
            let mut t = b.begin(&plainly).await.unwrap();
            s.run(&set(0), &none).await.unwrap().summary().await.unwrap();
            t.run(&set(1), &none).await.unwrap().summary().await.unwrap();
            let ends = async |mut t: crate::bolt::Transaction<'_, Counted>, k: i64| {
                let run = async {
                    t.run(&set(k), &none).await?.summary().await?;
                    Ok(())
                };
                match run.await {
                    Ok(()) => t.commit().await.map(drop),
                    Err(e) => Err(e),
                }
            };
            let done = together(vec![ends(s, 1), ends(t, 0)]).await;
            let mut failed: Vec<_> = done.into_iter().filter_map(Result::err).collect();
            assert_eq!(failed.len(), 1, "{failed:?}");
            let code = refused(failed.remove(0), version);
            assert_eq!(code, "Neo.TransientError.Transaction.DeadlockDetected");
            // Once each, by the one that committed.
            let gql = format!("MATCH (n:K{label}) RETURN n.v AS v");
            let v = rows(&mut a, &gql, &none, &plainly).await.unwrap();
            assert_eq!(v, [[Data::Value(Value::Int(1))], [Data::Value(Value::Int(1))]]);
            a.close().await.unwrap();
            b.close().await.unwrap();
        }
        open_transactions(&db, 0).await;
        drop(server);
        db.close().await.unwrap();
    }
}

// A statement that waits, on each version (rmp #513): empty chunks keep the
// client waiting; a call that is dropped ends the connection and the
// statement.
lpg_test! {
    async fn the_client_waits_and_gives_up(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let settings = Settings {
            keep_alive: Some(Duration::from_millis(10)),
            ..Settings::default()
        };
        let server = server(&db).with_settings(settings);
        let none = Parameters::new();
        let plainly = TxOptions::default();
        let holder = db.session(OWNER, None, None).await.unwrap();
        let set = "MATCH (n:L) SET n.v = n.v + 1";
        let mut c = client(&server, Version::new(6, 1)).await;
        rows(&mut c, "INSERT (:L {v: 0})", &none, &plainly).await.unwrap();
        let mut v = 0;
        for version in Version::SUPPORTED {
            for drops in [false, true] {
                let tx = holder.begin(TransactionOptions::default()).await.unwrap();
                let mut st = tx.execute(set, Parameters::new()).await.unwrap();
                while st.next().await.unwrap().is_some() {}
                drop(st);
                let mut held = Some(tx);
                let auth = Auth::basic(OWNER, PASSWORD);
                let (waiting, received) = connect(&server, version, auth).await;
                let mut waiting = waiting.unwrap();
                assert_eq!(waiting.receive_timeout(), Some(Duration::from_secs(1)));
                let before = received.load(Ordering::Relaxed);
                {
                    let run = async {
                        waiting.run(set, &none, &plainly).await?.summary().await
                    };
                    let mut run = std::pin::pin!(run);
                    // Four empty chunks, and nothing else.
                    let chunks = async {
                        while received.load(Ordering::Relaxed) < before + 8 {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    };
                    let mut chunks = std::pin::pin!(chunks);
                    std::future::poll_fn(|cx| {
                        assert!(run.as_mut().poll(cx).is_pending(), "it did not wait");
                        chunks.as_mut().poll(cx)
                    })
                    .await;
                    if !drops {
                        held.take().unwrap().rollback().await.unwrap();
                        assert_eq!(run.await.unwrap().counters().properties_set, 1);
                        v += 1;
                    }
                }
                assert_eq!(waiting.is_closed(), drops);
                if drops {
                    // Its statement ends while the lock is still held.
                    open_transactions(&db, 1).await;
                    held.take().unwrap().rollback().await.unwrap();
                    let e = waiting.reset().await.unwrap_err();
                    assert!(matches!(e, ClientError::Closed), "{e:?}");
                }
            }
            let now = rows(&mut c, "MATCH (n:L) RETURN n.v AS v", &none, &plainly).await;
            assert_eq!(now.unwrap(), [[Data::Value(Value::Int(v))]]);
        }
        c.close().await.unwrap();
        open_transactions(&db, 0).await;
        drop((server, holder));
        db.close().await.unwrap();
    }
}

// A RESET, or a connection that ends, while a transaction commits: the
// commit is kept whole or not at all, SUCCESS says that it is kept, and a
// failure that it is not, with a code that no driver retries.
lpg_test! {
    async fn stops_during_a_commit_are_told_the_truth(ctx) {
        const ROWS: i64 = 300;
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let server = server(&db);
        let mut rng = ctx.stream("peers");
        let mut watch = Peer::connect(&server, V61, OWNER, &mut rng).await;
        let l = Value::List((0..ROWS).map(Value::Int).collect());
        let l = Parameters::from([("l".to_string(), l)]);
        let gql = "FOR i IN $l INSERT (:N {i: i, t: 'a text of some bytes'})";
        let all = map(&[("n", Value::Int(-1))]);
        let mut stored = 0;
        let mut tally = [0; 4];
        for round in 0..ctx.at_least(40) {
            let mut p = Peer::connect(&server, V61, OWNER, &mut rng).await;
            let explicit = ctx.next_in(0..2u8) == 0;
            if explicit {
                p.ask(tag::BEGIN, &[map(&[])]).await.success();
            }
            p.run(gql, &l, map(&[])).await.success();
            if explicit {
                p.pull(tag::PULL, -1).await.1.success();
                p.send(tag::COMMIT, &[]).await;
            } else {
                p.send(tag::PULL, std::slice::from_ref(&all)).await;
            }
            // The commit runs on another thread: it may not have begun, be at
            // work, or have ended.
            if ctx.next_in(0..4u8) > 0 {
                let wait = ctx.next_in(0..4_000u64);
                tokio::time::sleep(Duration::from_micros(wait)).await;
            }
            let kept = if ctx.next_in(0..2u8) == 0 {
                p.send(tag::RESET, &[]).await;
                let r = p.reply().await;
                p.reply().await.success();
                let kept = matches!(r, Reply::Success(_));
                if !kept && r != Reply::Ignored {
                    let codes = r.codes();
                    assert_eq!(codes, "Neo.ClientError.Transaction.Terminated 25N14", "{round}");
                }
                p.leave().await;
                Some(kept)
            } else {
                p.leave().await;
                None
            };
            open_transactions(&db, 0).await;
            let rows = watch.query("MATCH (n:N) RETURN n", &Parameters::new(), map(&[])).await;
            let n = rows.expect("the rows").rows.len() as i64;
            assert!(n == stored || n == stored + ROWS, "{round}: {n} after {stored}");
            let now = n > stored;
            assert!(kept.is_none_or(|k| k == now), "{round}: told {kept:?}, stored {now}");
            tally[usize::from(kept.is_none()) * 2 + usize::from(now)] += 1;
            stored = n;
        }
        eprintln!("NOTE: RESET discarded, kept, end discarded, kept: {tally:?}");
        watch.leave().await;
        drop(server);
        db.close().await.unwrap();
    }
}
