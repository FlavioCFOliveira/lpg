//! The Bolt suite (TS-30; rmp #512): the server endpoint under the
//! workloads, oracles and faults that the Rust API is tested with, through a
//! peer in memory ([`crate::test_support::bolt`]).

use std::cell::RefCell;
use std::rc::Rc;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use crate::api::{Limits, Parameters};
use crate::bolt::packstream::Limits as Bounds;
use crate::bolt::{Server, Version, tag};
use crate::storage::fault::{Crash, Fault, Kind};
use crate::sync::Arc;
use crate::sync::atomic::AtomicU64;
use crate::test_support::bolt::{Accounts, Peer, Remote, Reply, at, map, plain, text, together};
use crate::test_support::concurrent::{Plan, plan, read_plan};
use crate::test_support::env::Suppress;
use crate::test_support::history::{Event, History, Op, elle};
use crate::test_support::model::GraphModel;
use crate::test_support::random::{Config, iteration_seed, test_seed};
use crate::test_support::runner::{Outcome, run_with};
use crate::test_support::workload::{RandomGraphWorkload, Report};
use crate::test_support::{OWNER, TestContext, lpg_test};
use crate::types::Value;
use crate::{Database, Options};

const V61: Version = Version::new(6, 1);

fn server(db: &Database) -> Server {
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

// A read or a write that fails while a client is served: a `FAILURE` or the
// whole result, never less; what was acknowledged is there after a reopen.
lpg_test! {
    async fn storage_faults_reach_the_client(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let mut db = ctx.new_database().await;
        let location = db.inner.location.clone();
        let storage = ctx.life.storages[&location].clone();
        let mut rng = ctx.stream("peers");
        let mut acknowledged = 0;
        let mut failures = 0;
        for round in 0..ctx.at_least(12) {
            let server = server(&db);
            let mut p = Peer::connect(&server, V61, OWNER, &mut rng).await;
            let kind = *ctx.pick(&[Kind::SyncData, Kind::WriteAt, Kind::ReadAt]);
            let nth = storage.count(kind) + ctx.next_in(1..=6u64);
            storage.fail_nth(kind, nth, Fault::Eio);
            let mut refused = Vec::new();
            for _ in 0..6 {
                let l = Value::List((0..50).map(Value::Int).collect());
                let l = Parameters::from([("l".to_string(), l)]);
                let gql = "FOR i IN $l INSERT (n:N {i: i, t: 'a text of some bytes'}) RETURN n";
                match p.query(gql, &l, map(&[])).await {
                    Ok(o) => {
                        assert_eq!(o.rows.len(), 50);
                        assert!(at(&o.summary, "bookmark").is_some());
                        acknowledged += 50;
                    }
                    Err(r) => {
                        failures += 1;
                        let code = r.codes();
                        assert!(!code.contains("ClientError"), "{round} {kind:?}: {code}");
                        refused.push(code);
                        p.reset().await;
                    }
                }
                match p.query("MATCH (n:N) RETURN n", &Parameters::new(), map(&[])).await {
                    Ok(o) => assert_eq!(o.rows.len(), acknowledged, "{round} {kind:?}"),
                    Err(r) => {
                        failures += 1;
                        r.failure();
                        p.reset().await;
                    }
                }
            }
            p.leave().await;
            drop(server);
            // A failed sync makes the database unusable until it is opened
            // again.
            let _ = db.close().await;
            // The one that was not reached.
            storage.clear_faults();
            storage.crash(Crash::KeepAll).expect("apply what is unsynced");
            db = ctx.open_database(&location).await;
            // A commit whose log could not be synced was refused, and the
            // log may hold it all the same: whole, and only then.
            let server = self::server(&db);
            let mut p = Peer::connect(&server, V61, OWNER, &mut rng).await;
            let stored = p.rows("MATCH (n:N) RETURN n").await.len();
            p.leave().await;
            let more = stored.checked_sub(acknowledged).expect("no commit is lost");
            assert!(
                more % 50 == 0 && more / 50 <= refused.len(),
                "{round} {kind:?}: {more} more after {refused:?}"
            );
            if more > 0 {
                eprintln!("NOTE: {round} {kind:?}: {more} more after {refused:?}");
            }
            acknowledged = stored;
        }
        eprintln!("NOTE: {failures} failures, {acknowledged} nodes");
        assert!(failures > 0 && acknowledged > 0);
        db.close().await.unwrap();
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
