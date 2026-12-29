//! Indexes, statistics and counts against the data (TS-30 Data boundaries;
//! rmp #469).
//!
//! **After random work** ([`agree`]). Writers and a schema changer run at
//! once: inserts, changes of values and labels, deletes, transactions
//! rolled back, indexes and constraints created and dropped, checkpoints;
//! some runs end in a crash at a random storage call and a recovery. Then
//! every index, every statistic and every count is compared with what a
//! scan of the elements gives, computed here and not by the integrity
//! check, which must find nothing.
//!
//! **The check itself** ([`plants`]). An intact database gets one
//! inconsistency of each kind, written below the transaction layer, and the
//! integrity check must report it: a missing, an extra and a wrong entry
//! in every tree of the graph, a wrong count, a dangling edge, an edge
//! known to one end only, an identifier used twice or not yet given out, a
//! row of a later commit, and a broken constraint. PostgreSQL tests
//! `amcheck` so: `contrib/amcheck/t/001_verify_heapam.pl` and
//! `src/bin/pg_amcheck/t/004_verify_heapam.pl` damage chosen fields of
//! tuples and expect a message for each, `t/005_opclass_damage.pl` makes an
//! index disagree with its table (@ `9d8a5ab`). Studied only.

use std::collections::{BTreeMap, BTreeSet};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::api::ConstraintKind;
use crate::catalog::stats::{Delta, StatKey};
use crate::catalog::{
    CATALOG_TREE, DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, Kind, ROOT, TokenKind, name_key, reverse_key,
};
use crate::index::{SchemaDef, SchemaKind, State, element_of_key, prefix_of, schema_key};
use crate::storage::btree::{Tree, Write};
use crate::storage::engine::Engine;
use crate::storage::fault::Crash;
use crate::storage::graph::{
    EdgeEnds, IN, OUT, UND, decode_edge, element_key, encode_edge, encode_edge_of,
};
use crate::sync::Arc;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::NullSink;
use crate::test_support::model::{DEFAULT_GRAPH_PATH, DbState, EdgeRow};
use crate::test_support::{OWNER, TestContext, lpg_test, wait_until};
use crate::tx::commit::Ids;
use crate::types::{Value, record};
use crate::{Database, Entity, IndexKind, Options, Parameters, Session};

const CAP: u64 = 24 << 20;
const LABELS: [&str; 3] = ["A", "B", "C"];
const TYPES: [&str; 2] = ["S", "T"];
/// The `uid`s the writers use: few, so that they meet.
const UIDS: i64 = 60;

/// A value of `p`: few, so that they repeat, with equal ones of two types.
fn value(rng: &mut ChaCha8Rng) -> Value {
    match rng.random_range(0..10) {
        k @ 0..=4 => Value::Int(k),
        5 => Value::Float(1.0),
        6 => Value::Float(2.5),
        7 => Value::Float(-0.0),
        8 => Value::Float(f64::NAN),
        _ => Value::Null,
    }
}

async fn rows(
    s: &Session,
    gql: &str,
    p: &[(&str, Value)],
) -> Result<Vec<Vec<Value>>, crate::Error> {
    let p: Parameters = p
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let mut st = s.execute(gql, p).await?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await? {
        out.push(r);
    }
    Ok(out)
}

/// One statement of a writer.
fn statement(rng: &mut ChaCha8Rng) -> (String, Vec<(&'static str, Value)>) {
    let l = LABELS[rng.random_range(0..LABELS.len())];
    let m = LABELS[rng.random_range(0..LABELS.len())];
    let t = TYPES[rng.random_range(0..TYPES.len())];
    let uid = |rng: &mut ChaCha8Rng| Value::Int(rng.random_range(0..UIDS));
    let p = vec![("u", uid(rng)), ("w", uid(rng)), ("v", value(rng))];
    let gql = match rng.random_range(0..20) {
        0..=2 => format!("INSERT (:{l} {{uid: $u, p: $v}})"),
        3 if l != m => format!("INSERT (:{l}&{m} {{uid: $u, p: $v}})"),
        3 | 4 => "MATCH (n) WHERE n.uid = $u SET n.p = $v".to_owned(),
        5 => format!("MATCH (n:{l}) WHERE n.uid = $u SET n.p = $v, n.uid = $w"),
        6 => "MATCH (n) WHERE n.uid = $u REMOVE n.p".to_owned(),
        7 => format!("MATCH (n) WHERE n.uid = $u SET n:{l}"),
        8 => format!("MATCH (n:{l}) WHERE n.uid = $u REMOVE n:{l}"),
        9 => "MATCH (n) WHERE n.uid = $u DETACH DELETE n".to_owned(),
        10 => format!("MATCH (n:{l}) WHERE n.p = $v DETACH DELETE n"),
        11 | 12 => format!(
            "MATCH (a:{l}), (b:{m}) WHERE a.uid = $u AND b.uid = $w INSERT (a)-[:{t} {{p: $v}}]->(b)"
        ),
        13 => format!("MATCH (a)-[e:{t}]->() WHERE a.uid = $u SET e.p = $v"),
        14 => format!("MATCH (a)-[e:{t}]->() WHERE a.uid = $u DELETE e"),
        // Undirected edges, self-loops among them, beside directed ones of the
        // same types.
        15 | 16 => format!(
            "MATCH (a:{l}), (b:{m}) WHERE a.uid = $u AND b.uid = $w INSERT (a)~[:{t} {{p: $v}}]~(b)"
        ),
        17 => format!("MATCH (a)~[e:{t}]~() WHERE a.uid = $u SET e.p = $v"),
        18 => format!(
            "MATCH (a)~[e:{t}]~(b) WHERE a.uid = $u AND (b.uid < $w OR b.uid = $u) DELETE e"
        ),
        // A hub, which gets entries in the degree tree.
        _ if rng.random() => {
            format!("FOR i IN $many MATCH (a:{l}) WHERE a.uid = $u INSERT (a)~[:{t}]~(:{m})")
        }
        _ => format!("FOR i IN $many MATCH (a:{l}) WHERE a.uid = $u INSERT (a)-[:{t}]->(a)"),
    };
    let mut p: Vec<_> = p
        .into_iter()
        .filter(|(k, _)| gql.contains(&format!("${k}")))
        .collect();
    if gql.contains("$many") {
        p.push((
            "many",
            Value::List((0..150).map(Value::Int).collect::<Vec<_>>().into()),
        ));
    }
    (gql, p)
}

/// A writer: `steps` statements, some in transactions, some of them rolled
/// back. A statement may be refused: by a conflict, a constraint, or after
/// the crash. Gives how many succeeded.
async fn writer(db: Arc<Database>, mut rng: ChaCha8Rng, steps: usize) -> usize {
    let Ok(s) = db.session(OWNER, None, None).await else {
        return 0;
    };
    let mut done = 0;
    for _ in 0..steps {
        let tx = rng.random_range(0..3) == 0;
        if tx
            && s.execute("START TRANSACTION", Parameters::new())
                .await
                .is_err()
        {
            continue;
        }
        let mut ok = true;
        for _ in 0..if tx { rng.random_range(1..5) } else { 1 } {
            let (gql, p) = statement(&mut rng);
            let r = rows(&s, &gql, &p).await;
            if let Err(e) = &r {
                assert!(!e.code().starts_with("42"), "{gql}: {e}");
            }
            ok &= r.is_ok();
            done += usize::from(r.is_ok());
        }
        if tx {
            let end = if ok && rng.random_range(0..4) != 0 {
                "COMMIT"
            } else {
                "ROLLBACK"
            };
            let _ = s.execute(end, Parameters::new()).await;
        }
    }
    done
}

/// Creates and drops indexes and constraints while the writers run.
async fn changer(db: Arc<Database>, mut rng: ChaCha8Rng, steps: usize) {
    let Ok(s) = db.session(OWNER, None, None).await else {
        return;
    };
    let mut made: Vec<(u64, bool)> = Vec::new();
    for _ in 0..steps {
        let l = LABELS[rng.random_range(0..LABELS.len())];
        let t = TYPES[rng.random_range(0..TYPES.len())];
        let g = DEFAULT_GRAPH_PATH;
        match rng.random_range(0..9) {
            0 | 1 => {
                let r = s
                    .create_index(g, IndexKind::Range, Entity::Node, l, &["p"])
                    .await;
                made.extend(r.ok().map(|id| (id, true)));
            }
            2 => {
                let r = s
                    .create_index(g, IndexKind::Range, Entity::Node, l, &["uid", "p"])
                    .await;
                made.extend(r.ok().map(|id| (id, true)));
            }
            3 => {
                let r = s
                    .create_index(g, IndexKind::Range, Entity::Relationship, t, &["p"])
                    .await;
                made.extend(r.ok().map(|id| (id, true)));
            }
            4 | 5 => {
                let kind = if rng.random() {
                    ConstraintKind::Unique
                } else {
                    ConstraintKind::Exists
                };
                let r = s
                    .create_constraint(g, kind, Entity::Node, l, &["uid"])
                    .await;
                made.extend(r.ok().map(|id| (id, false)));
            }
            6 => {
                let e = db.engine_handle();
                let _ = crate::api::blocking(move || e.checkpoint()).await;
            }
            _ if made.is_empty() => {}
            _ => {
                let (id, index) = made.swap_remove(rng.random_range(0..made.len()));
                let _ = if index {
                    s.drop_index(g, id).await
                } else {
                    s.drop_constraint(g, id).await
                };
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(rng.random_range(0..4))).await;
    }
}

/// `v` as a number, `None` for null and NaN, which equal nothing.
fn number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Int(i)) => Some(*i as f64),
        Some(Value::Float(x)) if !x.is_nan() => Some(*x),
        _ => None,
    }
}

fn prop<'a>(p: &'a [(String, Value)], k: &str) -> Option<&'a Value> {
    p.iter().find(|x| x.0 == k).map(|x| &x.1)
}

/// The exact statistics that the elements of `st` give, of the default
/// graph: [`StatKey::Nodes`], [`StatKey::Edges`] and the entries of each
/// ONLINE index.
fn statistics(e: &Engine, st: &DbState) -> BTreeMap<StatKey, u64> {
    let (nodes, edges) = &st.graphs[DEFAULT_GRAPH_PATH];
    let graph = DEFAULT_GRAPH_ID;
    let id = |k, n: &str| e.token_id(k, n).expect("a name in use has a token");
    let mut out: BTreeMap<StatKey, u64> = BTreeMap::new();
    let mut of = BTreeMap::new();
    for n in nodes {
        for l in &n.1 {
            let label = id(TokenKind::Label, l);
            *out.entry(StatKey::Nodes { graph, label }).or_default() += 1;
        }
        of.insert(n.0, &n.1);
    }
    for x in edges {
        let ty = id(TokenKind::EdgeType, &x.3);
        // An undirected self-loop has one entry (TS-06).
        let ends = match x.5 {
            true => vec![(x.1, OUT), (x.2, IN)],
            false if x.1 == x.2 => vec![(x.1, UND)],
            false => vec![(x.1, UND), (x.2, UND)],
        };
        for (end, dir) in ends {
            for l in of[&end] {
                let label = id(TokenKind::Label, l);
                *out.entry(StatKey::Edges {
                    graph,
                    label,
                    ty,
                    dir,
                })
                .or_default() += 1;
            }
        }
    }
    let defs: Vec<_> = e.core().catalog.schema().values().cloned().collect();
    for d in defs
        .iter()
        .filter(|d| d.kind.is_index() && d.state == State::Online)
    {
        let node = d.entity == crate::index::Entity::Node;
        let has = |props: &[(String, Value)]| {
            // A composite index holds the elements with every property.
            d.props.iter().all(|k| {
                let (_, k) = e.token_name(*k).expect("a key has a name");
                prop(props, &k).is_some()
            })
        };
        let n: usize = match (&d.kind, node) {
            (SchemaKind::Lookup, true) => nodes.iter().map(|n| n.1.len()).sum(),
            (SchemaKind::Lookup, false) => edges.len(),
            (_, true) => nodes
                .iter()
                .filter(|n| n.1.iter().any(|l| id(TokenKind::Label, l) == d.token) && has(&n.2))
                .count(),
            (_, false) => edges
                .iter()
                .filter(|x| id(TokenKind::EdgeType, &x.3) == d.token && has(&x.4))
                .count(),
        };
        if n > 0 {
            out.insert(
                StatKey::Index {
                    graph,
                    index: d.id,
                    distinct: false,
                },
                n as u64,
            );
        }
    }
    out
}

/// Compares every index, statistic, constraint and count of `db` with its
/// elements. Gives the number of questions that an index answered.
async fn agree(db: &Database, what: &str) -> usize {
    let e = db.engine_handle();
    let problems = e.check_integrity().expect("the check");
    assert!(problems.is_empty(), "{what}: {problems:?}");
    let st = DbState::read(&e).expect("the state");
    let stats = e.core().catalog.stats().exact();
    assert_eq!(stats, statistics(&e, &st), "{what}: the statistics");
    let (nodes, edges) = &st.graphs[DEFAULT_GRAPH_PATH];
    let ids: BTreeSet<u64> = nodes
        .iter()
        .map(|n| n.0)
        .chain(edges.iter().map(|x| x.0))
        .collect();
    assert_eq!(
        ids.len(),
        nodes.len() + edges.len(),
        "{what}: an identifier is there twice"
    );
    let s = db.session(OWNER, None, None).await.expect("a session");
    // What each constraint says of the elements.
    let defs: Vec<_> = e.core().catalog.schema().values().cloned().collect();
    for d in defs.iter().filter(|d| !d.kind.is_index()) {
        let (_, l) = e.token_name(d.token).expect("a label has a name");
        let uids: Vec<_> = nodes
            .iter()
            .filter(|n| n.1.contains(&l))
            .map(|n| number(prop(&n.2, "uid")))
            .collect();
        if d.kind == SchemaKind::Exists {
            assert!(
                uids.iter().all(Option::is_some),
                "{what}: a {l} without uid"
            );
        } else {
            let mut some: Vec<_> = uids.into_iter().flatten().collect();
            some.sort_by(f64::total_cmp);
            assert!(
                some.windows(2).all(|w| w[0] < w[1]),
                "{what}: {l}.uid repeats: {some:?}"
            );
        }
    }
    let mut used = 0;
    let mut ask = async |gql: String, p: &[(&str, Value)], mut want: Vec<Vec<Option<f64>>>| {
        let params = p
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        let plan = format!("{:?}", s.explain(&gql, params).await.expect("a plan"));
        used += usize::from(plan.contains("Seek"));
        let got = rows(&s, &gql, p)
            .await
            .unwrap_or_else(|e| panic!("{what}: {gql}: {e}"));
        let mut got: Vec<Vec<Option<f64>>> = got
            .iter()
            .map(|r| r.iter().map(|v| number(Some(v))).collect())
            .collect();
        let by = |a: &Vec<Option<f64>>, b: &Vec<Option<f64>>| {
            a.partial_cmp(b).expect("no NaN among them")
        };
        got.sort_by(by);
        want.sort_by(by);
        assert_eq!(got, want, "{what}: {gql} {p:?}");
    };
    let count = |n: usize| vec![vec![Some(n as f64)]];
    ask(
        "MATCH (n) RETURN COUNT(*) AS c".into(),
        &[],
        count(nodes.len()),
    )
    .await;
    ask(
        "MATCH ()-[e]->() RETURN COUNT(*) AS c".into(),
        &[],
        count(edges.iter().filter(|x| x.5).count()),
    )
    .await;
    let uid: BTreeMap<u64, Option<f64>> = nodes
        .iter()
        .map(|n| (n.0, number(prop(&n.2, "uid"))))
        .collect();
    for l in LABELS {
        let with: Vec<_> = nodes
            .iter()
            .filter(|n| n.1.iter().any(|x| x == l))
            .collect();
        ask(
            format!("MATCH (n:{l}) RETURN COUNT(*) AS c"),
            &[],
            count(with.len()),
        )
        .await;
        for v in [
            Value::Int(0),
            Value::Int(1),
            Value::Float(2.5),
            Value::Int(4),
            Value::Float(f64::NAN),
        ] {
            let x = number(Some(&v));
            let rows = |f: &dyn Fn(f64, f64) -> bool| -> Vec<Vec<Option<f64>>> {
                with.iter()
                    .filter(
                        |n| matches!((number(prop(&n.2, "p")), x), (Some(a), Some(b)) if f(a, b)),
                    )
                    .map(|n| vec![uid[&n.0]])
                    .collect()
            };
            for (op, want) in [
                ("=", rows(&|a, b| a == b)),
                ("<", rows(&|a, b| a < b)),
                (">=", rows(&|a, b| a >= b)),
            ] {
                let gql = format!("MATCH (n:{l}) WHERE n.p {op} $v RETURN n.uid AS u");
                ask(gql, &[("v", v.clone())], want).await;
            }
        }
        for u in (0..UIDS).step_by(7) {
            let want = with
                .iter()
                .filter(|n| uid[&n.0] == Some(u as f64))
                .map(|n| vec![uid[&n.0]])
                .collect();
            let gql = format!("MATCH (n:{l}) WHERE n.uid = $u RETURN n.uid AS u");
            ask(gql, &[("u", Value::Int(u))], want).await;
        }
    }
    for t in TYPES {
        let (of, und): (Vec<_>, Vec<_>) = edges.iter().filter(|x| x.3 == t).partition(|x| x.5);
        let ends = |x: &&EdgeRow| vec![uid[&x.1], uid[&x.2]];
        ask(
            format!("MATCH ()-[e:{t}]->() RETURN COUNT(*) AS c"),
            &[],
            count(of.len()),
        )
        .await;
        for arrow in [
            format!("MATCH (a)-[e:{t}]->(b) RETURN a.uid AS a, b.uid AS b"),
            format!("MATCH (b)<-[e:{t}]-(a) RETURN a.uid AS a, b.uid AS b"),
        ] {
            ask(arrow, &[], of.iter().map(ends).collect()).await;
        }
        let want = of
            .iter()
            .filter(|x| number(prop(&x.4, "p")) == Some(1.0))
            .map(ends)
            .collect();
        let gql = format!("MATCH (a)-[e:{t}]->(b) WHERE e.p = $v RETURN a.uid AS a, b.uid AS b");
        ask(gql, &[("v", Value::Int(1))], want).await;
        // An undirected edge is found once from each end, a self-loop once.
        let both = |xs: &[&EdgeRow]| -> Vec<Vec<Option<f64>>> {
            let turned = xs.iter().filter(|x| x.1 != x.2);
            let turned = turned.map(|x| vec![uid[&x.2], uid[&x.1]]);
            xs.iter().map(ends).chain(turned).collect()
        };
        let gql = format!("MATCH ()~[e:{t}]~() RETURN COUNT(*) AS c");
        ask(gql, &[], count(both(&und).len())).await;
        let gql = format!("MATCH (a)~[e:{t}]~(b) RETURN a.uid AS a, b.uid AS b");
        ask(gql, &[], both(&und)).await;
        let some: Vec<_> = (und.iter().copied())
            .filter(|x| number(prop(&x.4, "p")) == Some(1.0))
            .collect();
        let gql = format!("MATCH (a)~[e:{t}]~(b) WHERE e.p = $v RETURN a.uid AS a, b.uid AS b");
        ask(gql, &[("v", Value::Int(1))], both(&some)).await;
        for u in (0..UIDS).step_by(7) {
            let mut want = both(&und);
            want.retain(|r| r[0] == Some(u as f64));
            let gql =
                format!("MATCH (a)~[e:{t}]~(b) WHERE a.uid = $u RETURN a.uid AS a, b.uid AS b");
            ask(gql, &[("u", Value::Int(u))], want).await;
        }
    }
    used
}

/// Waits until every index is built and its count is published, which
/// follows its state.
fn online(e: &Engine) {
    wait_until("the indexes are ONLINE", || {
        let schema = e.core().catalog.schema();
        schema.values().all(|d| d.state == State::Online)
    });
    // The commit that sets the state publishes the count under the commit
    // latch.
    drop(e.store().lock());
}

/// One database: random work of several writers, perhaps a crash, then the
/// comparison; twice, the second time on the recovered files.
fn churn(ctx: &mut TestContext, round: usize) -> (usize, usize) {
    let mut rng = ctx.stream(&format!("agree-{round}"));
    let steps = rng.random_range(30..120);
    let storage = ctx.new_storage();
    let (dirs, _) = super::suite_dirs();
    let dir = tempfile::tempdir_in(&dirs[0].1).expect("a directory");
    let tuning = ctx.env().tuning.tuning();
    let sink = || Arc::new(NullSink);
    let options = || Options::new(Arc::new(AllowAll));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");
    let e = Engine::create_tuned(dir.path(), storage.clone(), CAP, OWNER, sink(), tuning);
    let mut db = Arc::new(Database::wrap(e.expect("create"), options()));
    let (mut done, mut used) = (0, 0);
    for half in 0..2 {
        let crash = rng.random_range(0..3) != 0;
        if crash {
            storage.crash_after(rng.random_range(40..2_500));
        }
        let streams: Vec<ChaCha8Rng> = (0..5)
            .map(|w| ctx.stream(&format!("agree-{round}-{half}-{w}")))
            .collect();
        rt.block_on(async {
            let mut tasks = tokio::task::JoinSet::new();
            for (w, rng) in streams.into_iter().enumerate() {
                let db = db.clone();
                tasks.spawn(async move {
                    if w == 0 {
                        changer(db, rng, steps / 2).await;
                        0
                    } else {
                        writer(db, rng, steps).await
                    }
                });
            }
            while let Some(r) = tasks.join_next().await {
                done += r.expect("a writer");
            }
        });
        let what = format!("round {round}.{half} (crash {crash})");
        let old = Arc::into_inner(db).expect("the writers have ended");
        if crash {
            // What the process held is gone; the files keep what the crash
            // left.
            drop(old);
            let mode = match rng.random_range(0..4) {
                0 => Crash::DropAll,
                1 => Crash::KeepAll,
                2 => Crash::KeepRandom { seed: rng.random() },
                _ => Crash::Tear { seed: rng.random() },
            };
            storage.crash(mode).expect("crash");
            storage.clear_faults();
        } else {
            // A build that ends between two reads of the comparison would
            // look like a missing count.
            online(&old.engine_handle());
            used += rt.block_on(agree(&old, &what));
            rt.block_on(old.close()).expect("close");
        }
        let e = Engine::open_tuned(dir.path(), storage.clone(), CAP, sink(), tuning)
            .unwrap_or_else(|e| panic!("{what}: open: {e}"));
        // An index that was being built goes on after the open.
        online(&e);
        db = Arc::new(Database::wrap(e, options()));
        used += rt.block_on(agree(&db, &format!("{what}, opened again")));
    }
    let db = Arc::into_inner(db).expect("no other handle");
    rt.block_on(db.close()).expect("close");
    (done, used)
}

lpg_test! {
    /// After concurrent writes, aborts, schema changes and crashes, each
    /// index, statistic, constraint and count agrees with the elements.
    fn indexes_and_counts_agree_with_a_scan_after_random_work(ctx) {
        let n = ctx.at_least(3);
        let n = if ctx.config.nightly { n * 40 } else { n };
        let (mut done, mut used) = (0, 0);
        for round in 0..n {
            let (d, u) = churn(ctx, round);
            done += d;
            used += u;
        }
        eprintln!("NOTE: {n} rounds, {done} statements done, {used} answers from an index");
        assert!(done > 40 * n, "only {done} statements succeeded in {n} rounds");
        assert!(used > 10 * n, "only {used} answers came from an index");
    }
}

/// A write below the transaction layer.
struct Put {
    tree: Tree,
    key: Vec<u8>,
    value: Option<Vec<u8>>,
    stamp: u64,
}

fn put(tree: Tree, key: &[u8], value: &[u8]) -> Put {
    Put {
        tree,
        key: key.to_vec(),
        value: Some(value.to_vec()),
        stamp: 0,
    }
}

fn remove(tree: Tree, key: &[u8]) -> Put {
    Put {
        tree,
        key: key.to_vec(),
        value: None,
        stamp: 0,
    }
}

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// The live entries of `tree`.
fn entries(e: &Engine, tree: Tree) -> Entries {
    let mut out = Vec::new();
    e.store()
        .scan_prefix_stamped(tree, b"", |k, v, st| {
            if st.deleted == 0 {
                out.push((k.to_vec(), v.to_vec()));
            }
            true
        })
        .expect("scan a tree");
    out
}

/// The inconsistencies of a graph, each a name and its writes. `tag` says
/// what a message about it must contain, when it says so by a word of its
/// own.
fn plants(e: &Engine, rng: &mut ChaCha8Rng) -> Vec<(String, Vec<Put>, &'static str)> {
    let (g, now) = {
        let mut tx = e
            .begin(crate::tx::Isolation::Snapshot)
            .expect("a transaction");
        let g = tx.graph(DEFAULT_GRAPH_ID).expect("the graph");
        let snapshot = tx.snapshot();
        tx.abort();
        (g, snapshot)
    };
    let tree = |id| e.store().tree(id).expect("a tree").expect("a tree");
    let mut trees = vec![
        ("nodes".to_owned(), g.nodes),
        ("edges".to_owned(), g.edges),
        ("adjacency".to_owned(), g.adj),
        ("degrees".to_owned(), tree(g.degree)),
    ];
    let defs: Vec<_> = e.core().catalog.schema().values().cloned().collect();
    for d in defs.iter().filter(|d| d.kind.is_index()) {
        trees.push((
            format!("index {} {:?} {:?}", d.id, d.kind, d.entity),
            tree(d.tree),
        ));
    }
    let mut out: Vec<(String, Vec<Put>, &'static str)> = Vec::new();
    for (name, t) in &trees {
        let mut all = entries(e, *t);
        if name == "degrees" {
            // A count of 0 says what its absence says (TS-12).
            all.retain(|x| x.1[..8] != [0; 8]);
        }
        assert!(all.len() > 1, "{name} holds {} entries", all.len());
        for _ in 0..2 {
            let (k, v) = all[rng.random_range(0..all.len())].clone();
            out.push((format!("{name}: a missing entry"), vec![remove(*t, &k)], ""));
            // The same entry under another element or key.
            let mut other = k.clone();
            let at = other.len() - 1 - rng.random_range(0..other.len().min(8));
            other[at] ^= 1 << rng.random_range(0..7);
            if all.iter().any(|x| x.0 == other) {
                continue;
            }
            out.push((
                format!("{name}: an extra entry"),
                vec![put(*t, &other, &v)],
                "",
            ));
            let moved = vec![remove(*t, &k), put(*t, &other, &v)];
            out.push((format!("{name}: an entry with a wrong key"), moved, ""));
        }
    }
    let nodes = entries(e, g.nodes);
    // The undirected edges between two nodes, and the directed ones.
    let (edges, joined): (Entries, Entries) = {
        let ends = |v: &[u8]| decode_edge(v).expect("an edge record");
        let all = entries(e, g.edges);
        let (d, u): (Entries, Entries) = all.into_iter().partition(|x| ends(&x.1).directed);
        let joined = u.into_iter().filter(|x| ends(&x.1).src != ends(&x.1).dst);
        (d, joined.collect())
    };
    let id_of = |k: &[u8]| u64::from_be_bytes(k.try_into().expect("an element key"));
    // A node with no label and no property is in no other tree, so that
    // only its identifier is wrong.
    let mut bare = Vec::new();
    record::encode(&[], &[], &mut bare).expect("a record");
    let (edge_key, edge_value) = &edges[rng.random_range(0..edges.len())];
    let next = e.core().ids.current().next_element_id;
    out.push((
        "a node with the identifier of an edge".into(),
        vec![put(g.nodes, edge_key, &bare)],
        "",
    ));
    for ahead in [0, 5] {
        let key = element_key(next + ahead);
        out.push((
            format!("a node with an identifier not given out yet (+{ahead})"),
            vec![put(g.nodes, &key, &bare)],
            "",
        ));
    }
    let free = (1..next)
        .find(|i| {
            let k = element_key(*i);
            !nodes.iter().chain(&edges).any(|x| x.0 == k)
        })
        .expect("an identifier of a deleted element");
    let later = Put {
        stamp: now + 1_000,
        ..put(g.nodes, &element_key(free), &bare)
    };
    out.push(("a node of a later commit".into(), vec![later], ""));
    // Edges.
    let x = decode_edge(edge_value).expect("an edge record");
    out.push((
        "a dangling edge: its source has no record".into(),
        vec![remove(g.nodes, &element_key(x.src))],
        "endpoint",
    ));
    for dir in [OUT, IN] {
        let adj = entries(e, g.adj);
        let k = adj
            .iter()
            .map(|a| &a.0)
            .find(|k| k[8] == dir && k.ends_with(&edge_key[..]))
            .expect("the adjacency entry of the edge");
        out.push((
            format!("an edge known to one end (no {dir})"),
            vec![remove(g.adj, k)],
            "adjacency",
        ));
    }
    // The two entries of an undirected edge, one at each end.
    let (u_key, u_value) = &joined[rng.random_range(0..joined.len())];
    let u = decode_edge(u_value).expect("an edge record");
    let adj = entries(e, g.adj);
    for end in [u.src, u.dst] {
        let (k, v) = (adj.iter())
            .find(|a| a.0[..8] == end.to_be_bytes() && a.0[8] == UND && a.0.ends_with(&u_key[..]))
            .expect("the adjacency entry of the undirected edge");
        out.push((
            format!("an undirected edge that node {end} does not know"),
            vec![remove(g.adj, k)],
            "adjacency",
        ));
        for dir in [OUT, IN] {
            let mut other = k.clone();
            other[8] = dir;
            out.push((
                format!("an undirected edge with an entry of direction {dir} too"),
                vec![put(g.adj, &other, v)],
                "",
            ));
            out.push((
                format!("an undirected edge with an entry of direction {dir} instead"),
                vec![remove(g.adj, k), put(g.adj, &other, v)],
                "",
            ));
        }
    }
    let as_directed = encode_edge(u.src, u.dst, u.ty, &u.props).expect("an edge record");
    out.push((
        "the record of an undirected edge without its mark".into(),
        vec![put(g.edges, u_key, &as_directed)],
        "",
    ));
    let ends = EdgeEnds::undirected(x.src, x.dst, x.ty);
    let as_undirected = encode_edge_of(&ends, &x.props).expect("an edge record");
    out.push((
        "the record of a directed edge with the mark of an undirected one".into(),
        vec![put(g.edges, edge_key, &as_undirected)],
        "",
    ));
    let mut turned = u_value.clone();
    turned[..8].copy_from_slice(&u_value[8..16]);
    turned[8..16].copy_from_slice(&u_value[..8]);
    out.push((
        "an undirected edge whose ends are not in order".into(),
        vec![put(g.edges, u_key, &turned)],
        "",
    ));
    let to = nodes
        .iter()
        .map(|n| id_of(&n.0))
        // Neither end, or the record with another source could be the same.
        .find(|n| *n != x.src && *n != x.dst)
        .expect("another node");
    for (what, src, dst, ty) in [
        ("target", x.src, to, x.ty),
        ("source", to, x.dst, x.ty),
        ("type", x.src, x.dst, x.ty + 1_000),
    ] {
        let v = encode_edge(src, dst, ty, &x.props).expect("an edge record");
        out.push((
            format!("an edge record with another {what}"),
            vec![put(g.edges, edge_key, &v)],
            "",
        ));
    }
    // Node records against the indexes.
    let label = e.token_id(TokenKind::Label, "A").expect("a label");
    let key = e.token_id(TokenKind::PropertyKey, "uid").expect("a key");
    let of_a = nodes.iter().filter_map(|(k, v)| {
        let (labels, props) = record::decode(v)?;
        labels.contains(&label).then_some((k, labels, props))
    });
    let of_a: Vec<_> = of_a.filter(|n| n.2.iter().any(|p| p.0 == key)).collect();
    let (nk, labels, props) = &of_a[rng.random_range(0..of_a.len())];
    let encode = |labels: &[u64], props: &[(u64, Value)]| {
        let mut v = Vec::new();
        record::encode(labels, props, &mut v).expect("a record");
        v
    };
    let changed = |to: Value| -> Vec<(u64, Value)> {
        props
            .iter()
            .map(|p| {
                if p.0 == key {
                    (key, to.clone())
                } else {
                    p.clone()
                }
            })
            .collect()
    };
    let other = encode(labels, &changed(Value::Int(999_999)));
    out.push((
        "a node record with another indexed value".into(),
        vec![put(g.nodes, nk, &other)],
        "",
    ));
    let without: Vec<u64> = labels.iter().copied().filter(|l| *l != label).collect();
    out.push((
        "a node record without a label that the indexes hold".into(),
        vec![put(g.nodes, nk, &encode(&without, props))],
        "",
    ));
    let mut unknown = labels.clone();
    unknown.push(1 << 40);
    out.push((
        "a node record with a label that no name has".into(),
        vec![put(g.nodes, nk, &encode(&unknown, props))],
        "",
    ));
    let mut unknown = props.clone();
    unknown.push((1 << 40, Value::Int(1)));
    out.push((
        "a node record with a property key that no name has".into(),
        vec![put(g.nodes, nk, &encode(labels, &unknown))],
        "",
    ));
    out.push((
        "a malformed node record".into(),
        vec![put(g.nodes, nk, &[0xff; 5])],
        "",
    ));
    // The unique constraint on `A.uid`, broken with the index in step: the
    // node takes the value of another, in its record and in every index.
    let twin = of_a.iter().find(|n| n.0 != *nk).expect("a second node");
    let taken = twin
        .2
        .iter()
        .find(|p| p.0 == key)
        .expect("its uid")
        .1
        .clone();
    let mut writes = vec![put(g.nodes, nk, &encode(labels, &changed(taken)))];
    for d in defs
        .iter()
        .filter(|d| d.kind.is_index() && d.props == [key] && d.token == label)
    {
        let t = tree(d.tree);
        let all = entries(e, t);
        let entry = |id: &[u8]| {
            all.iter()
                .find(|x| element_of_key(&x.0) == Some(id_of(id)))
                .expect("an index entry")
                .clone()
        };
        let (mine, theirs) = (entry(nk), entry(twin.0));
        writes.push(remove(t, &mine.0));
        writes.push(put(t, &[prefix_of(&theirs.0), nk].concat(), &mine.1));
    }
    out.push(("two nodes with one unique value".into(), writes, ""));
    out.extend(catalog_plants(e, rng));
    out
}

/// The inconsistencies of the catalog tree (rmp #490).
fn catalog_plants(e: &Engine, rng: &mut ChaCha8Rng) -> Vec<(String, Vec<Put>, &'static str)> {
    let t = e
        .store()
        .tree(CATALOG_TREE)
        .expect("a tree")
        .expect("the catalog tree");
    let all = entries(e, t);
    let mut out: Vec<(String, Vec<Put>, &'static str)> = Vec::new();
    // Objects: kind (1), identifier (8) in the value of the name entry;
    // parent (8), name in that of the reverse entry.
    let of = |kind: u8| all.iter().filter(move |x| x.0[0] == kind);
    for (k, v) in of(1) {
        let name = String::from_utf8_lossy(&k[9..k.len() - 2]).into_owned();
        let mut other = v.clone();
        other[1 + rng.random_range(0..8)] ^= 1 << rng.random_range(0..8);
        let what = format!("object {name}: another identifier in its name entry");
        out.push((what, vec![put(t, k, &other)], ""));
        for (what, at) in [("parent", 8), ("name", 9)] {
            let mut other = k.clone();
            other[at] ^= 1;
            let what = format!("object {name}: another {what} in its name entry");
            out.push((what, vec![remove(t, k), put(t, &other, v)], ""));
        }
    }
    for (k, v) in of(2) {
        let id = k[8];
        let what = format!("object {id}: no reverse entry");
        out.push((what, vec![remove(t, k)], "reverse"));
        for (what, at) in [("parent", 0), ("name", 8)] {
            let mut other = v.clone();
            other[at] ^= 1;
            let what = format!("object {id}: another {what} in its reverse entry");
            out.push((what, vec![put(t, k, &other)], "reverse"));
        }
    }
    let next = e.core().ids.current().next_catalog_id;
    let object = |parent: u64, id: u64| {
        let mut v = vec![Kind::Schema as u8];
        v.extend_from_slice(&id.to_le_bytes());
        v.extend_from_slice(b"\x01o");
        let mut r = parent.to_le_bytes().to_vec();
        r.extend_from_slice(b"new");
        vec![
            put(t, &name_key(parent, "new"), &v),
            put(t, &reverse_key(id), &r),
        ]
    };
    out.push((
        "an object with an identifier not given out yet".into(),
        object(ROOT, next),
        "next identifier",
    ));
    out.push((
        "a schema in a graph".into(),
        object(DEFAULT_GRAPH_ID, next),
        "cannot lie in",
    ));
    // Tokens: one entry of a random token.
    for (kind, name) in [(3, "name"), (4, "identifier")] {
        let of: Vec<_> = of(kind).collect();
        let (k, v) = of[rng.random_range(0..of.len())];
        out.push((
            format!("a token without its {name} entry"),
            vec![remove(t, k)],
            "",
        ));
        let mut other = v.clone();
        let at = if kind == 3 { 0 } else { v.len() - 1 };
        other[at] ^= 1;
        out.push((
            format!("a token with another value in its {name} entry"),
            vec![put(t, k, &other)],
            "token",
        ));
    }
    // Definitions.
    let defs: Vec<_> = e.core().catalog.schema().values().cloned().collect();
    for d in defs {
        let key = schema_key(d.graph, d.id);
        let mut change = |what: &str, to: SchemaDef, word| {
            let what = format!("definition {} {:?}: {what}", d.id, d.kind);
            out.push((what, vec![put(t, &key, &to.encode())], word));
        };
        change(
            "another link",
            SchemaDef {
                link: d.link ^ 1,
                ..d.clone()
            },
            "link",
        );
        if d.tree != 0 {
            change(
                "the tree of a graph",
                SchemaDef {
                    tree: CATALOG_TREE,
                    ..d.clone()
                },
                "also that of",
            );
        }
        if let Some(&p) = d.props.first() {
            change(
                "the token of a key",
                SchemaDef {
                    token: p,
                    ..d.clone()
                },
                "names",
            );
        }
        let moved = vec![
            remove(t, &key),
            put(t, &schema_key(DEFAULT_SCHEMA_ID, d.id), &d.encode()),
        ];
        let what = format!("definition {} {:?}: a schema as its graph", d.id, d.kind);
        out.push((what, moved, "its graph"));
    }
    out
}

fn apply(e: &Engine, puts: &[Put]) {
    let w: Vec<Write> = puts
        .iter()
        .map(|p| Write {
            tree: p.tree,
            key: &p.key,
            value: p.value.as_deref(),
            stamp: p.stamp,
        })
        .collect();
    e.commit(&w, Ids::default())
        .expect("write below the transaction layer");
    if puts.iter().any(|p| p.tree.id() == CATALOG_TREE) {
        crate::catalog::reload(e.core()).expect("read the catalog again");
    }
}

lpg_test! {
    /// The integrity check reports each kind of inconsistency, planted
    /// alone in an intact database, and nothing once it is undone.
    fn the_check_reports_each_planted_inconsistency(ctx) {
        let mut rng = ctx.stream("plants");
        let rounds = if ctx.config.nightly { 30 } else { 1 };
        for round in 0..rounds {
            let (_d, e) = crate::tx::tests::db();
            let db = Database::wrap(e, Options::new(Arc::new(AllowAll)));
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
            rt.block_on(async {
                let s = db.session(OWNER, None, None).await.expect("a session");
                let g = DEFAULT_GRAPH_PATH;
                for u in 0..40 {
                    let p = [("u", Value::Int(u)), ("v", Value::Int(rng.random_range(0..5)))];
                    let l = ["A", "A&B", "B"][rng.random_range(0..3)];
                    let gql = format!("INSERT (:{l} {{uid: $u, p: $v}})");
                    rows(&s, &gql, &p).await.expect("insert");
                }
                s.create_index(g, IndexKind::Range, Entity::Node, "A", &["p"]).await.expect("an index");
                s.create_index(g, IndexKind::Range, Entity::Relationship, "S", &["p"]).await.expect("an index");
                s.create_constraint(g, ConstraintKind::Unique, Entity::Node, "A", &["uid"])
                    .await
                    .expect("a constraint");
                for _ in 0..60 {
                    let (a, b) = (rng.random_range(0..40), rng.random_range(0..40));
                    let p = [("a", Value::Int(a)), ("b", Value::Int(b)), ("v", Value::Int(a % 4))];
                    let t = TYPES[rng.random_range(0..2)];
                    let edge = if rng.random() { "-[:{t}]->" } else { "~[:{t}]~" };
                    let edge = edge.replace("{t}", &format!("{t} {{p: $v}}"));
                    let gql = format!("MATCH (a), (b) WHERE a.uid = $a AND b.uid = $b INSERT (a){edge}(b)");
                    rows(&s, &gql, &p).await.expect("insert an edge");
                }
                // Hubs, for the degree tree, and one node gone.
                let many = Value::List((0..300).map(Value::Int).collect::<Vec<_>>().into());
                for u in [3, 4] {
                    let gql = format!("FOR i IN $m MATCH (a) WHERE a.uid = {u} INSERT (a)-[:T]->(a)");
                    rows(&s, &gql, &[("m", many.clone())]).await.expect("insert a hub");
                }
                let gql = "FOR i IN $m MATCH (a) WHERE a.uid = 5 INSERT (a)~[:T]~(a)";
                rows(&s, gql, &[("m", many)]).await.expect("insert an undirected hub");
                rows(&s, "MATCH (a) WHERE a.uid = 7 DETACH DELETE a", &[]).await.expect("delete");
            });
            let e = db.engine_handle();
            wait_until("the indexes are ONLINE", || {
                e.core().catalog.schema().values().all(|d| d.state == State::Online)
            });
            // Every entry frozen and no deleted one left, so that a planted
            // write is the only change.
            crate::tx::gc::pass(e.core()).expect("a garbage collection");
            let clean = || e.check_integrity().expect("the check");
            assert_eq!(clean(), Vec::<String>::new());
            let mut missed = Vec::new();
            for (what, puts, word) in plants(&e, &mut rng) {
                let undo: Vec<Put> = puts
                    .iter()
                    .map(|p| {
                        let was = entries(&e, p.tree).into_iter().find(|x| x.0 == p.key);
                        Put { tree: p.tree, key: p.key.clone(), value: was.map(|x| x.1), stamp: 0 }
                    })
                    .collect();
                apply(&e, &puts);
                let r = e.check_integrity();
                match r {
                    Ok(p) if p.is_empty() => missed.push(what.clone()),
                    Ok(p) if !p.iter().any(|m| m.contains(word)) => {
                        missed.push(format!("{what}: no `{word}` in {p:?}"));
                    }
                    Ok(_) => {}
                    // It names the damage, but the check must go on.
                    Err(e) => missed.push(format!("{what}: the check fails: {e}")),
                }
                apply(&e, &undo);
                assert_eq!(clean(), Vec::<String>::new(), "after undoing: {what}");
            }
            // A wrong count of each kind, up and down.
            let counts: Vec<StatKey> = e.core().catalog.stats().exact().into_keys().collect();
            for k in counts {
                for d in [1, -1] {
                    let mut change = Delta::default();
                    change.add(k, d);
                    let mut back = Delta::default();
                    back.add(k, -d);
                    e.core().catalog.stats().apply(&change);
                    if clean().is_empty() {
                        missed.push(format!("{k:?} wrong by {d}"));
                    }
                    e.core().catalog.stats().apply(&back);
                }
            }
            assert_eq!(clean(), Vec::<String>::new());
            assert!(missed.is_empty(), "round {round}: the check misses {}:\n{}", missed.len(), missed.join("\n"));
        }
    }
}
