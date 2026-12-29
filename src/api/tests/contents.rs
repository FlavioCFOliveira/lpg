//! What the Bolt server endpoint needs of the engine (rmp #512; TS-22
//! Values, Several open results, Bookmarks): the contents of the elements in
//! a result, a result kept while others run, and the timestamps of commits.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::api::contents::{ContentStream, Row};
use crate::api::session::Remote;
use crate::ops::bulk::export::{ContentsMap, Reading, read_contents};
use crate::query::exec::Held;
use crate::test_support::r#gen::values::mixed_property_value;
use crate::test_support::{WAIT_BOUND, graph_dir, lpg_test};
use crate::types::lexical::bit_eq;
use crate::{Isolation, Limits, Transaction, TransactionOptions};

const G: &str = "/public/lpg";
const H: &str = "/public/h";

async fn begin(s: &Session, limits: Limits) -> Transaction {
    s.begin(TransactionOptions {
        limits: Some(limits),
        ..TransactionOptions::default()
    })
    .await
    .unwrap()
}

/// Labels and properties, in the order of their names.
type Node = (BTreeSet<String>, BTreeMap<String, Value>);
/// Type, source, target and properties.
type Edge = (String, u64, u64, BTreeMap<String, Value>);

fn by_name(props: &[(Arc<str>, Value)]) -> BTreeMap<String, Value> {
    let own = |(k, v): &(Arc<str>, Value)| (k.to_string(), v.clone());
    props.iter().map(own).collect()
}

fn node(row: &Row<'_>, id: u64) -> Option<Node> {
    let (labels, props) = row.node(id)?;
    Some((
        labels.iter().map(|l| l.to_string()).collect(),
        by_name(props),
    ))
}

fn edge(row: &Row<'_>, id: u64) -> Option<Edge> {
    let (ty, src, dst, _, props) = row.edge(id)?;
    Some((ty.to_string(), *src, *dst, by_name(props)))
}

fn same(a: &BTreeMap<String, Value>, b: &BTreeMap<String, Value>) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((k, v), (l, w))| k == l && bit_eq(v, w))
}

/// The elements of one graph of the model, by identifier.
#[derive(Clone, Default)]
struct Model {
    nodes: BTreeMap<u64, Node>,
    edges: BTreeMap<u64, Edge>,
}

/// Asserts that `row` shows exactly the contents that `was`, the graphs when
/// its statement ran, have for each element in it. Returns the numbers of
/// elements present and missing.
fn shows(row: &Row<'_>, was: &[Model; 2]) -> (usize, usize) {
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    for v in row.values {
        crate::ops::bulk::export::elements(v, &mut nodes, &mut edges);
    }
    let mut seen = (0, 0);
    let mut count = |present: bool| {
        if present {
            seen.0 += 1;
        } else {
            seen.1 += 1;
        }
    };
    for id in nodes {
        let want = was.iter().find_map(|m| m.nodes.get(&id));
        match (node(row, id), want) {
            (Some(g), Some(w)) => assert!(g.0 == w.0 && same(&g.1, &w.1), "{g:?}, not {w:?}"),
            (None, None) => {}
            (g, w) => panic!("node {id}: {g:?}, not {w:?}"),
        }
        count(want.is_some());
    }
    for id in edges {
        let want = was.iter().find_map(|m| m.edges.get(&id));
        match (edge(row, id), want) {
            (Some(g), Some(w)) => assert!(
                (&g.0, g.1, g.2) == (&w.0, w.1, w.2) && same(&g.3, &w.3),
                "{g:?}, not {w:?}"
            ),
            (None, None) => {}
            (g, w) => panic!("edge {id}: {g:?}, not {w:?}"),
        }
        count(want.is_some());
    }
    seen
}

fn id_of(v: &Value) -> u64 {
    match v {
        Value::Node(id) | Value::Edge(id) => *id,
        other => panic!("no element: {other:?}"),
    }
}

/// Fills graph `g` with `n` nodes and about as many edges, and returns them.
async fn fill(s: &Session, g: &str, n: i64, rng: &mut ChaCha8Rng) -> Model {
    let mut m = Model::default();
    let list = Value::List((0..n).map(Value::Int).collect::<Vec<_>>().into());
    let q = format!("USE {g} FOR i IN $l INSERT (n:A {{u: i}}) RETURN n, i");
    let mut ids = Vec::new();
    for r in rows_with(s, &q, param("l", list)).await.unwrap() {
        let id = id_of(&r[0]);
        ids.push(id);
        let props = [("u".to_string(), r[1].clone())].into();
        m.nodes.insert(id, (["A".to_string()].into(), props));
    }
    let pairs = (0..n).map(|_| {
        let ends = ["a", "b"].map(|k| (Arc::from(k), Value::Int(rng.random_range(0..n))));
        Value::Record(ends.to_vec().into())
    });
    let q = format!(
        "USE {g} FOR p IN $l MATCH (a:A), (b:A) WHERE a.u = p.a AND b.u = p.b \
         INSERT (a)-[e:R {{w: a.u}}]->(b) RETURN e, a, b, a.u"
    );
    let pairs = Value::List(pairs.take(300).collect::<Vec<_>>().into());
    for r in rows_with(s, &q, param("l", pairs)).await.unwrap() {
        let props = [("w".to_string(), r[3].clone())].into();
        let e = ("R".to_string(), id_of(&r[1]), id_of(&r[2]), props);
        m.edges.insert(id_of(&r[0]), e);
    }
    m
}

/// A result open in the transaction, and what it must give.
struct Open {
    stream: ContentStream,
    was: [Model; 2],
    left: usize,
}

impl Open {
    /// Takes up to `n` rows, checking each.
    async fn take(&mut self, n: usize, seen: &mut (usize, usize)) {
        for _ in 0..n {
            let Some(row) = self.stream.row().await.unwrap() else {
                assert_eq!(self.left, 0, "rows are missing");
                assert!(self.stream.summary().is_some());
                return;
            };
            let (a, b) = shows(&row, &self.was);
            seen.0 += a;
            seen.1 += b;
            self.left = self.left.checked_sub(1).expect("a row too many");
            self.stream.advance();
        }
    }
}

fn pick<'a, T>(rng: &mut ChaCha8Rng, m: &'a BTreeMap<u64, T>) -> (u64, &'a T) {
    let (id, x) = m.iter().nth(rng.random_range(0..m.len())).unwrap();
    (*id, x)
}

lpg_test! {
    /// Random statements in explicit transactions over two graphs, several
    /// results open at once and pulled by turns: every row shows its elements
    /// as the statement that returned it left them, with the transaction's
    /// own writes and without those of later statements, and a deleted
    /// element as missing.
    async fn every_result_shows_the_graph_as_its_statement_left_it(ctx) {
        let steps = ctx.at_least(60);
        let mut rng = ctx.stream("contents");
        let rng = &mut rng;
        let dir = ctx.temp_dir().join("db");
        std::fs::create_dir_all(&dir).unwrap();
        let db = create(&dir, &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, &format!("CREATE GRAPH {H} ANY")).await;
        // More nodes than a batch has rows, in one of the graphs.
        let mut now = [fill(&s, G, 1_300, rng).await, fill(&s, H, 40, rng).await];
        let mut stored = now.clone();
        let mut gone: Vec<Value> = Vec::new();
        let mut open: Vec<Open> = Vec::new();
        let mut tx = s.begin(TransactionOptions::default()).await.unwrap();
        let mut last = db.last_commit().unwrap();
        let mut seen = (0, 0);
        for _ in 0..steps {
            let gi = usize::from(rng.random_bool(0.4));
            let name = [G, H][gi];
            let mut p = Parameters::new();
            let (q, left) = match rng.random_range(0..12) {
                0 => ("MATCH (n) RETURN n".to_string(), now[gi].nodes.len()),
                1 => (
                    "MATCH (n) RETURN [[n], [n, n]] AS r, n.u AS u".to_string(),
                    now[gi].nodes.len(),
                ),
                2 => ("MATCH q = (a)-[e]->(b) RETURN q".to_string(), now[gi].edges.len()),
                3 => ("MATCH q = (a)<-[e]-(b) RETURN q, e".to_string(), now[gi].edges.len()),
                4 => {
                    // Elements of either graph, or of none, as parameters.
                    let g = &now[rng.random_range(0..2)];
                    let mut l = vec![
                        Value::Node(pick(rng, &g.nodes).0),
                        Value::Edge(pick(rng, &g.edges).0),
                    ];
                    if !gone.is_empty() {
                        l.push(gone[rng.random_range(0..gone.len())].clone());
                    }
                    let r = vec![(Arc::from("l"), Value::List(l.into()))];
                    p.insert("x".into(), Value::Record(r.into()));
                    ("RETURN $x AS x".to_string(), 1)
                }
                5..=7 => {
                    let v = mixed_property_value(rng);
                    let (id, _) = pick(rng, &now[gi].nodes);
                    let n = now[gi].nodes.get_mut(&id).unwrap();
                    p.insert("u".into(), n.1["u"].clone());
                    p.insert("v".into(), v.clone());
                    let k = ["x", "y"][rng.random_range(0..2)];
                    n.1.insert(k.to_string(), v);
                    n.0.insert("B".to_string());
                    (format!("MATCH (n) WHERE n.u = $u SET n.{k} = $v, n:B RETURN n"), 1)
                }
                8 => {
                    let (id, n) = pick(rng, &now[gi].nodes);
                    p.insert("u".into(), n.1["u"].clone());
                    now[gi].nodes.remove(&id);
                    gone.push(Value::Node(id));
                    now[gi].edges.retain(|e, (_, a, b, _)| {
                        let keep = *a != id && *b != id;
                        if !keep {
                            gone.push(Value::Edge(*e));
                        }
                        keep
                    });
                    ("MATCH (n) WHERE n.u = $u DETACH DELETE n RETURN n".to_string(), 1)
                }
                9 => {
                    // Both the edges deleted and their paths are returned.
                    let (_, e) = pick(rng, &now[gi].edges);
                    let (a, w) = (e.1, e.3["w"].clone());
                    p.insert("w".into(), w);
                    let hit: Vec<u64> = now[gi].edges.iter()
                        .filter(|(_, e)| e.1 == a).map(|(id, _)| *id).collect();
                    for id in &hit {
                        now[gi].edges.remove(id);
                        gone.push(Value::Edge(*id));
                    }
                    let q = "MATCH q = (a)-[e]->(b) WHERE e.w = $w DELETE e RETURN q, e";
                    (q.to_string(), hit.len())
                }
                end => {
                    for o in &mut open {
                        o.take(usize::MAX, &mut seen).await;
                        assert_eq!(o.stream.commit_timestamp(), None);
                    }
                    open.clear();
                    if end == 10 {
                        let ts = tx.commit_at().await.unwrap();
                        assert!(ts >= last && db.last_commit().unwrap() >= ts);
                        last = ts;
                        stored = now.clone();
                    } else {
                        tx.rollback().await.unwrap();
                        now = stored.clone();
                    }
                    tx = s.begin(TransactionOptions::default()).await.unwrap();
                    continue;
                }
            };
            for o in &mut open {
                o.stream.drain().await.unwrap();
            }
            let q = format!("USE {name} {q}");
            let stream = tx.execute_with_contents(&q, p, Remote::default()).await
                .unwrap_or_else(|e| panic!("{q}: {e}"));
            open.push(Open { stream, was: now.clone(), left });
            for o in &mut open {
                let n = rng.random_range(0..1_200);
                // Only the last result may still run.
                o.take(n, &mut seen).await;
            }
            if open.len() > 3 {
                open.remove(rng.random_range(0..3));
            }
        }
        for o in &mut open {
            o.take(usize::MAX, &mut seen).await;
        }
        drop(open);
        assert!(seen.0 > 0, "{seen:?}");
        tx.rollback().await.unwrap();
        drop(s);
        db.close().await.unwrap();
    }
}

/// The one row of `gql`, passed to `f`.
async fn one<T>(s: &Session, gql: &str, p: Parameters, f: impl FnOnce(Row<'_>) -> T) -> T {
    let mut st = s
        .execute_with_contents(gql, p, Remote::default())
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
    let r = f(st.row().await.unwrap().expect("a row"));
    st.advance();
    assert!(st.row().await.unwrap().is_none(), "{gql}: one row");
    r
}

/// TS-22 Deleted elements, Paths: a deleted element is told from an empty
/// one, alone and in a path; an edge of a path has its direction, a loop
/// points forward and a deleted edge does not. An auto-commit statement shows
/// its own writes.
#[test]
fn a_deleted_element_differs_from_an_empty_one() {
    both(|| async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let p = Parameters::new;
        let empty = one(&s, "INSERT (n) RETURN n", p(), |r| {
            node(&r, id_of(&r.values[0]))
        });
        assert_eq!(empty.await, Some(Node::default()));
        let q = "INSERT (n:L {a: 1}) DELETE n RETURN n";
        assert_eq!(
            one(&s, q, p(), |r| node(&r, id_of(&r.values[0]))).await,
            None
        );
        rows(
            &s,
            "INSERT (a:P {k: 1})-[:R {w: 2}]->(b:P {k: 2}), (c:C)-[:S]->(c)",
        )
        .await;
        let ids = |r: &Row<'_>| match &r.values[0] {
            Value::Path(ids) => ids.to_vec(),
            other => panic!("{other:?}"),
        };
        for (q, forward) in [
            ("MATCH p = (:P)-[:R]->(:P) RETURN p", true),
            ("MATCH p = (:P)<-[:R]-(:P) RETURN p", false),
            ("MATCH p = (:C)-[:S]->(:C) RETURN p", true),
        ] {
            one(&s, q, p(), |r| {
                let ids = ids(&r);
                let start = r.edge(ids[1]).map(|e| e.1);
                assert_eq!(start == Some(ids[0]), forward, "{q}");
                assert!(r.node(ids[0]).is_some() && r.node(ids[2]).is_some());
            })
            .await;
        }
        let q = "MATCH p = (a:P)-[e:R]->(b:P) SET b.k = 9 DELETE e RETURN p";
        one(&s, q, p(), |r| {
            let ids = ids(&r);
            assert!(r.edge(ids[1]).is_none());
            assert_eq!(node(&r, ids[2]).unwrap().1["k"], Value::Int(9));
        })
        .await;
        let q = "MATCH (n:C) DETACH DELETE n RETURN n";
        assert_eq!(
            one(&s, q, p(), |r| node(&r, id_of(&r.values[0]))).await,
            None
        );
        db.close().await.unwrap();
    });
}

/// TS-22 Authorisation, FR-AUTH-001: contents are given only if `TRAVERSE`
/// and `READ` are allowed on the graph of the element, which are asked once
/// per graph and statement. A refusal fails the statement with 42NFF and
/// aborts its transaction, explicit or auto-commit. Nothing is asked for a
/// deleted element, and [`Session::execute`] still asks nothing for one it
/// does not read.
#[test]
fn contents_need_traverse_and_read() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let db = create(d.path(), &auth).await;
        let owner = session(&db, OWNER).await;
        rows(&owner, "INSERT (:P {k: 1}), (:P {k: 2}), (:P {k: 3})").await;
        rows(&owner, &format!("CREATE GRAPH {H} ANY")).await;
        let q = format!("USE {H} INSERT (n:Q {{secret: 4}})-[e:E {{w: 5}}]->(:Q) RETURN n, e");
        let hidden = rows(&owner, &q).await.remove(0);
        let gone = rows(&owner, "INSERT (n) DELETE n RETURN n").await[0][0].clone();
        let at = |p: &str| Object::Catalog(p.to_string());
        let ask = |p: &str| [(Action::Traverse, at(p)), (Action::Read, at(p))];
        let s = session(&db, "p").await;

        // Once per graph and statement, whatever the number of rows.
        auth.clear();
        let x = Value::List(hidden.clone().into());
        let mut st = s
            .execute_with_contents(
                "MATCH (n:P) RETURN n, $x AS x",
                param("x", x.clone()),
                Remote::default(),
            )
            .await
            .unwrap();
        let opened = auth.requests().len();
        let mut n = 0;
        while let Some(r) = st.row().await.unwrap() {
            assert_eq!(
                node(&r, id_of(&hidden[0])).unwrap().1["secret"],
                Value::Int(4)
            );
            assert_eq!(edge(&r, id_of(&hidden[1])).unwrap().3["w"], Value::Int(5));
            n += 1;
            st.advance();
        }
        assert_eq!(n, 3);
        let mut asked: Vec<_> = auth.requests()[opened..]
            .iter()
            .map(|r| (r.1, r.2.clone()))
            .collect();
        asked.sort();
        let mut want = [ask(G), ask(H)].concat();
        want.sort();
        assert_eq!(asked, want);

        // Nothing for a deleted one.
        auth.clear();
        one(&s, "RETURN $x AS x", param("x", gone), |r| {
            assert_eq!(node(&r, id_of(&r.values[0])), None);
        })
        .await;
        assert_eq!(auth.requests(), []);

        for (i, action) in [Action::Traverse, Action::Read].into_iter().enumerate() {
            let p = ["r0", "r1"][i];
            auth.refuse(Some(p), action, Some(at(H)));
            let s = session(&db, p).await;
            for v in &hidden {
                let q = "INSERT (:Undone) RETURN $x AS x";
                // Auto-commit.
                let mut st = s
                    .execute_with_contents(q, param("x", v.clone()), Remote::default())
                    .await
                    .unwrap();
                assert_eq!(st.row().await.unwrap_err().code(), "42NFF");
                assert!(st.row().await.unwrap().is_none() && st.summary().is_none());
                assert_eq!(st.commit_timestamp(), None);
                // Explicit, by a pull and by a drain.
                for drains in [false, true] {
                    let tx = begin(&s, Limits::default()).await;
                    let mut st = tx
                        .execute_with_contents(q, param("x", v.clone()), Remote::default())
                        .await
                        .unwrap();
                    let e = if drains {
                        st.drain().await.unwrap_err()
                    } else {
                        st.row().await.unwrap_err()
                    };
                    assert_eq!(e.code(), "42NFF");
                    let again = tx.execute("RETURN 1 AS x", Parameters::new()).await;
                    assert_eq!(again.unwrap_err().code(), "25N05");
                    tx.commit_at().await.unwrap_err();
                }
            }
            assert_eq!(
                int(&owner, "MATCH (n:Undone) RETURN count(*) AS c").await,
                0
            );
            // Without contents the value is returned, as before.
            let r = rows_with(&s, "RETURN $x AS x", param("x", hidden[0].clone())).await;
            assert_eq!(r.unwrap(), [[hidden[0].clone()]]);
        }
        // An element that the statement itself created.
        auth.refuse(Some("r2"), Action::Read, Some(at(G)));
        let s = session(&db, "r2").await;
        assert_eq!(rows(&s, "INSERT (n) RETURN n").await.len(), 1);
        let mut st = s
            .execute_with_contents("INSERT (n) RETURN n", Parameters::new(), Remote::default())
            .await
            .unwrap();
        assert_eq!(st.row().await.unwrap_err().code(), "42NFF");
        db.close().await.unwrap();
    });
}

/// `n` nodes `:Large` with a string of `len` bytes each.
async fn big(s: &Session, n: i64, len: usize) {
    let mut p = param("s", string(&"x".repeat(len)));
    // In several commits, so that a small cap holds each.
    for from in (0..n).step_by(50) {
        let l: Vec<Value> = (from..n.min(from + 50)).map(Value::Int).collect();
        p.insert("l".into(), Value::List(l.into()));
        rows_with(s, "FOR i IN $l INSERT (:Large {i: i, s: $s})", p.clone())
            .await
            .unwrap();
    }
}

const BIG: &str = "MATCH (n:Large) RETURN n";

/// FR-API-008, FR-API-007: a cancel and a time limit that come between two
/// pulls fail the next one with 25N14 and abort the transaction, also in a
/// drain, which then leaves no row; so does a dropped drain.
#[test]
fn a_stop_between_batches_ends_the_result() {
    both(|| async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        big(&s, 3_000, 8).await;
        for (cancel, drains) in [(true, false), (true, true), (false, false), (false, true)] {
            let time = (!cancel).then(|| Duration::from_millis(300));
            let limits = Limits {
                time,
                ..Limits::default()
            };
            let tx = begin(&s, limits).await;
            tx.execute("INSERT (:Undone)", Parameters::new())
                .await
                .unwrap();
            let mut st = tx
                .execute_with_contents(BIG, Parameters::new(), Remote::default())
                .await
                .unwrap();
            assert!(st.row().await.unwrap().is_some());
            st.advance();
            if cancel {
                assert!(s.cancel());
            } else {
                let until = std::time::Instant::now() + WAIT_BOUND;
                while s.list_transactions().await.unwrap()[0].status == "Running" {
                    assert!(std::time::Instant::now() < until, "no time-out");
                    tokio::task::yield_now().await;
                }
            }
            let e = if drains {
                st.drain().await.unwrap_err()
            } else {
                loop {
                    match st.row().await {
                        Ok(r) => assert!(r.is_some(), "the result ended"),
                        Err(e) => break e,
                    }
                    st.advance();
                }
            };
            assert_eq!(e.code(), "25N14", "{cancel} {drains}: {e:?}");
            assert!(st.row().await.unwrap().is_none() && st.summary().is_none());
            assert_eq!(tx.commit_at().await.unwrap_err().code(), "25N14");
        }
        let tx = begin(&s, Limits::default()).await;
        tx.execute("INSERT (:Undone)", Parameters::new())
            .await
            .unwrap();
        let mut st = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        {
            let mut drain = std::pin::pin!(st.drain());
            std::future::poll_fn(|cx| {
                assert!(drain.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
        }
        assert_eq!(st.drain().await.unwrap_err().code(), "25N14");
        drop(st);
        assert!(tx.commit_at().await.is_err());
        assert_eq!(int(&s, "MATCH (n:Undone) RETURN count(*) AS c").await, 0);
        db.close().await.unwrap();
    });
}

/// FR-LIM-001, FR-LIM-003, FR-LIM-007: 6 MB of contents pass through a
/// transaction limited to 1 MiB row by row, and do not when they are kept:
/// 51N73, and 51N72 for the cap, with the transaction aborted and its memory
/// given back. A result that fits is charged while it is kept, and less and
/// less as its rows are taken.
#[test]
fn kept_results_are_charged_to_the_transaction() {
    both(|| async {
        let d = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let db = create_with(d.path(), &TestAuth::new(), &sink, 24 << 20).await;
        let s = session(&db, OWNER).await;
        let len = 20_000;
        big(&s, 300, len).await;
        let engine = db.engine_handle();
        let acc = engine.accountant();
        let limited = |memory| Limits {
            memory,
            ..Limits::default()
        };
        // Less than a chunk of a reservation more: the engine's own state grows
        // a little.
        let idle = acc.guarded() + (64 << 10);

        let tx = begin(&s, limited(Some(1 << 20))).await;
        let mut st = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        acc.reset_guarded_peak();
        let mut n = 0;
        while let Some(r) = st.row().await.unwrap() {
            let props = &r.node(id_of(&r.values[0])).unwrap().1;
            assert!(props.iter().any(|(_, v)| *v == string(&"x".repeat(len))));
            st.advance();
            n += 1;
        }
        assert_eq!(n, 300);
        let peak = acc.guarded_peak() - idle;
        assert!(peak <= 1 << 20, "{peak}");
        // Kept, they do not fit.
        let mut st = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        assert!(st.row().await.unwrap().is_some());
        assert_eq!(st.drain().await.unwrap_err().code(), "51N73");
        assert!(st.row().await.unwrap().is_none());
        let again = tx.execute("RETURN 1 AS x", Parameters::new()).await;
        assert_eq!(again.unwrap_err().code(), "25N05");
        assert!(acc.guarded() <= idle, "{} left of {idle}", acc.guarded());
        drop(st);
        tx.rollback().await.unwrap();

        // They fit, and a statement that needs the rest of the limit fails.
        let tx = begin(&s, limited(Some(9 << 20))).await;
        let mut st = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        for _ in 0..100 {
            assert!(st.row().await.unwrap().is_some());
            st.advance();
        }
        st.drain().await.unwrap();
        st.drain().await.unwrap();
        assert!(st.summary().is_some());
        let all = acc.guarded() - idle;
        assert!(all >= 200 * len as u64, "{all}");
        let mut second = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        assert_eq!(second.drain().await.unwrap_err().code(), "51N73");
        // The rows kept outlive the transaction.
        let mut n = 0;
        while st.row().await.unwrap().is_some() {
            st.advance();
            n += 1;
        }
        assert_eq!(n, 200);
        assert!(acc.guarded() <= idle, "{} left of {idle}", acc.guarded());
        tx.rollback().await.unwrap();

        // Beyond the cap.
        big(&s, 1_200, len).await;
        let tx = begin(&s, limited(None)).await;
        let mut st = tx
            .execute_with_contents(BIG, Parameters::new(), Remote::default())
            .await
            .unwrap();
        assert_eq!(st.drain().await.unwrap_err().code(), "51N72");
        drop(st);
        tx.rollback().await.unwrap();
        assert!(acc.guarded() <= idle, "{} left of {idle}", acc.guarded());
        assert!(acc.peak() <= acc.cap());
        db.close().await.unwrap();
    });
}

lpg_test! {
    /// The bytes charged for contents cover what they take on the heap, and
    /// are not many times more.
    fn the_charge_covers_the_contents(ctx) {
        let mut rng = ctx.stream("charge");
        let (_d, e) = crate::tx::tests::db();
        let g = crate::catalog::DEFAULT_GRAPH_ID;
        let names: Vec<u64> = (0..8)
            .map(|i| {
                let name = "p".repeat(1 + 9 * i);
                e.token(crate::catalog::TokenKind::PropertyKey, &name).unwrap()
            })
            .collect();
        let label = e.token(crate::catalog::TokenKind::Label, "Label").unwrap();
        let ty = e.token(crate::catalog::TokenKind::EdgeType, "Type").unwrap();
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let graph = tx.graph(g).unwrap();
        let mut values = Vec::new();
        for _ in 0..ctx.at_least(200) {
            let props: Vec<(u64, Value)> = names[..rng.random_range(0..=8)]
                .iter()
                .map(|k| (*k, mixed_property_value(&mut rng)))
                .collect();
            let labels = if rng.random() { vec![label] } else { vec![] };
            let a = tx.create_node(&graph, &labels, &props).unwrap();
            let b = tx.create_edge(&graph, a, a, ty, &props).unwrap();
            values.extend([Value::Node(a), Value::Edge(b)]);
        }
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut read = || {
            let (mut held, mut asked) = (Held::default(), BTreeSet::new());
            let mut into = ContentsMap::default();
            let auth = |_: &[crate::auth::Request]| Ok(());
            let mut how = Reading::new(&e, &mut asked, &auth).charged(&[], &mut held);
            read_contents(&mut how, &mut tx, &values, &mut into).unwrap();
            assert_eq!(into.nodes.len() + into.edges.len(), values.len());
            (into, held.used())
        };
        // Once before, so that the caches are full.
        read();
        let mut out = None;
        let info = allocation_counter::measure(|| out = Some(read()));
        let (used, took) = (out.as_ref().unwrap().1, info.bytes_current);
        assert!(took > 0 && used >= took as u64, "{used} charged, {took} taken");
        assert!(used <= 4 * took as u64, "{used} charged, {took} taken");
        tx.abort();
        drop(out);
        e.close().unwrap();
    }
}

/// TS-22 Bookmarks: a commit gives its timestamp, that of its snapshot if it
/// wrote nothing, whether by the API, by `COMMIT` in the text or by the end of
/// an auto-commit statement, and only then; nothing else gives one. The UUID
/// is the one the control file holds, the same after a reopen.
#[test]
fn a_commit_gives_its_timestamp_or_its_snapshot() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let db = create(d.path(), &auth).await;
        let s = session(&db, OWNER).await;
        let p = Parameters::new;
        let mut last = db.last_commit().unwrap();
        for _ in 0..3 {
            // A write without result columns, then one with a row.
            for q in ["INSERT (:T {i: 1})", "INSERT (n:T {i: 1}) RETURN n"] {
                let mut st = s.execute(q, p()).await.unwrap();
                while st.next().await.unwrap().is_some() {
                    assert_eq!(st.commit_timestamp(), None);
                }
                let ts = st.commit_timestamp().unwrap();
                assert!(ts > last, "{q}: {ts} after {last}");
                assert_eq!(ts, db.last_commit().unwrap());
                last = ts;
            }
            // Reads.
            let mut st = s.execute("MATCH (n:T) RETURN n", p()).await.unwrap();
            assert_eq!(st.commit_timestamp(), None);
            while st.next().await.unwrap().is_some() {}
            assert_eq!(st.commit_timestamp(), Some(last));
            let mut st = s
                .execute_with_contents("RETURN 1 AS x", p(), Remote::default())
                .await
                .unwrap();
            assert_eq!(st.columns(), ["x"]);
            while st.row().await.unwrap().is_some() {
                assert_eq!(st.commit_timestamp(), None);
                st.advance();
            }
            assert_eq!(st.commit_timestamp(), Some(last));
            // Explicit transactions.
            let tx = begin(&s, Limits::default()).await;
            assert_eq!(tx.commit_at().await.unwrap(), last, "an empty one");
            let tx = begin(&s, Limits::default()).await;
            let other = session(&db, "other").await;
            rows(&other, "INSERT (:T {i: 2})").await;
            let mut st = tx.execute("MATCH (n:T) RETURN n", p()).await.unwrap();
            while st.next().await.unwrap().is_some() {}
            assert_eq!(st.commit_timestamp(), None);
            assert_eq!(tx.commit_at().await.unwrap(), last, "its snapshot");
            last = db.last_commit().unwrap();
            let tx = begin(&s, Limits::default()).await;
            tx.execute("INSERT (:T {i: 3})", p()).await.unwrap();
            let ts = tx.commit_at().await.unwrap();
            assert!(ts > last && ts == db.last_commit().unwrap());
            last = ts;
            // In the text.
            let gives = async |q: &str| s.execute(q, p()).await.unwrap().commit_timestamp();
            assert_eq!(gives("START TRANSACTION").await, None);
            assert_eq!(gives("INSERT (:T {i: 4})").await, None);
            last = gives("COMMIT").await.filter(|ts| *ts > last).unwrap();
            assert_eq!(gives("START TRANSACTION").await, None);
            assert_eq!(gives("INSERT (:T {i: 5})").await, None);
            assert_eq!(gives("ROLLBACK").await, None);
            assert_eq!(db.last_commit().unwrap(), last);
        }
        let id = db.uuid().unwrap();
        let held = db.engine_handle().core().control().current().uuid;
        assert_eq!(id, held);
        drop(s);
        db.close().await.unwrap();
        assert_eq!(db.uuid().unwrap_err().code(), "08N09");
        assert_eq!(db.last_commit().unwrap_err().code(), "08N09");
        let opts = Options::new(auth.clone());
        let db = Database::open(d.path(), no_flush(), CAP, opts)
            .await
            .unwrap();
        assert_eq!(db.uuid().unwrap(), id);
        assert!(db.last_commit().unwrap() >= last);
        let d2 = graph_dir();
        let db2 = create(d2.path(), &auth).await;
        assert_ne!(db2.uuid().unwrap(), id);
        db2.close().await.unwrap();
        db.close().await.unwrap();
    });
}

lpg_test! {
    /// Sessions that commit at once: the timestamps of the writing commits
    /// are all different and increase within a session, no reading one goes
    /// back, and the published timestamp is never below one returned, so a
    /// transaction that begins next sees that commit.
    async fn concurrent_commits_give_increasing_published_timestamps(ctx) {
        let n = ctx.at_least(25);
        let dir = ctx.temp_dir().join("db");
        std::fs::create_dir_all(&dir).unwrap();
        let db = create(&dir, &TestAuth::new()).await;
        let mut tasks = Vec::new();
        for i in 0..4 {
            let mut rng = ctx.stream(&format!("session-{i}"));
            let (db, s) = (db.clone(), session(&db, OWNER).await);
            tasks.push(tokio::spawn(async move {
                let (mut last, mut wrote) = (0, Vec::new());
                for _ in 0..n {
                    let writes = rng.random_bool(0.6);
                    let q = if writes {
                        "INSERT (n:C) RETURN n"
                    } else {
                        "MATCH (n:C) RETURN count(n) AS n"
                    };
                    let ts = if rng.random() {
                        let tx = s.begin(TransactionOptions::default()).await.unwrap();
                        tx.execute_with_contents(q, Parameters::new(), Remote::default()).await.unwrap()
                            .drain().await.unwrap();
                        tx.commit_at().await.unwrap()
                    } else {
                        let mut st = s.execute_with_contents(q, Parameters::new(), Remote::default()).await.unwrap();
                        st.drain().await.unwrap();
                        st.commit_timestamp().unwrap()
                    };
                    assert!(db.last_commit().unwrap() >= ts);
                    if writes {
                        assert!(ts > last, "{ts} after {last}");
                        wrote.push(ts);
                    } else {
                        assert!(ts >= last, "{ts} after {last}");
                    }
                    last = ts;
                }
                wrote
            }));
        }
        let mut all = Vec::new();
        for t in tasks {
            all.extend(t.await.unwrap());
        }
        let distinct: BTreeSet<u64> = all.iter().copied().collect();
        assert_eq!(distinct.len(), all.len());
        let s = session(&db, OWNER).await;
        assert_eq!(int(&s, "MATCH (n:C) RETURN count(n) AS n").await, all.len() as i64);
        drop(s);
        db.close().await.unwrap();
    }
}
