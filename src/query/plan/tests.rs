//! Tests of the planner (rmp #44): EXPLAIN, index seeks on ONLINE
//! indexes, equal results with and without each index kind, join order,
//! and estimates from the statistics.

use std::sync::{Arc, Mutex, mpsc};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::join::{self, Graph as JoinGraph};
use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::index::build::{Hook, Phase};
use crate::query::exec::tests::support::{rows, rows_in, session};
use crate::query::exec::{Params, explain};
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::{Point, Srid, Value};

fn plan_of(e: &Engine, text: &str, params: &Params) -> Description {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let d =
        explain(text, &mut tx, &session(), params).unwrap_or_else(|err| panic!("{text}: {err}"));
    tx.commit().unwrap();
    d
}

/// Every node of a description, pre-order.
fn nodes(d: &Description) -> Vec<&Description> {
    let mut out = vec![d];
    for c in &d.children {
        out.extend(nodes(c));
    }
    out
}

fn has(d: &Description, name: &str) -> bool {
    nodes(d).iter().any(|n| n.name == name)
}

fn index(e: &Engine, kind: SchemaKind, label: &str, props: &[&str]) -> u64 {
    let l = e.token(TokenKind::Label, label).unwrap();
    let ps: Vec<u64> = props
        .iter()
        .map(|p| e.token(TokenKind::PropertyKey, p).unwrap())
        .collect();
    let token = if kind == SchemaKind::Lookup { 0 } else { l };
    let id = e
        .create_index(DEFAULT_GRAPH_ID, kind, Entity::Node, token, &ps)
        .unwrap();
    e.wait_index(id).unwrap();
    id
}

/// FR-OBS-005: EXPLAIN of a statement that inserts a node returns a plan,
/// and no node exists afterwards.
#[test]
fn explain_of_an_insert_returns_a_plan_and_inserts_nothing() {
    let (_d, e) = db();
    let d = plan_of(&e, "INSERT (:N {p: 1})", &Params::new());
    assert_eq!(d.name, "EmptyResult");
    assert!(has(&d, "Create"), "{d:#?}");
    assert!(d.profile.is_none());
    assert_eq!(
        rows(&e, "MATCH (n) RETURN count(*) AS c"),
        vec![vec![Value::Int(0)]]
    );
}

/// FR-IDX-001: an indexed equality and an indexed range use `IndexSeek` on
/// an ONLINE index, and not on a POPULATING one.
#[test]
fn equality_and_range_use_an_online_index_and_not_a_populating_one() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:P {age: 1, k: 1}), (:P {age: 5, k: 5}), (:P {age: 41, k: 41}), (:P {age: 50, k: 50})",
    );
    let id = index(&e, SchemaKind::Range, "P", &["age"]);
    let eq = plan_of(
        &e,
        "MATCH (n:P) WHERE n.age = 5 RETURN n.k AS k",
        &Params::new(),
    );
    let seek = nodes(&eq)
        .into_iter()
        .find(|n| n.name == "NodeIndexSeek")
        .expect("a seek");
    assert!(
        seek.details.contains(&format!("index #{id}")),
        "{}",
        seek.details
    );
    let range = plan_of(
        &e,
        "MATCH (n:P) WHERE n.age > 40 RETURN n.k AS k",
        &Params::new(),
    );
    assert!(has(&range, "NodeIndexSeekByRange"), "{range:#?}");
    assert_eq!(
        rows(&e, "MATCH (n:P) WHERE n.age = 5 RETURN n.k AS k"),
        vec![vec![Value::Int(5)]]
    );
    let mut r = rows(&e, "MATCH (n:P) WHERE n.age > 40 RETURN n.k AS k");
    r.sort_by(|a, b| crate::types::total_cmp(&a[0], &b[0]));
    assert_eq!(r, vec![vec![Value::Int(41)], vec![Value::Int(50)]]);
    // A second index, held POPULATING by the build's pause hook.
    let (reached_tx, reached) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel::<()>();
    let resume_rx = Mutex::new(resume_rx);
    let hook: Hook = Arc::new(move |p| {
        if p == Phase::BeforeOnline {
            let _ = reached_tx.send(());
            let _ = resume_rx.lock().unwrap().recv();
        }
    });
    *e.core().builds.hook.lock().unwrap() = Some(hook);
    let l = e.token(TokenKind::Label, "P").unwrap();
    let k = e.token(TokenKind::PropertyKey, "k").unwrap();
    let pop = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[k])
        .unwrap();
    reached
        .recv_timeout(crate::test_support::WAIT_BOUND)
        .expect("the build pauses before ONLINE");
    let d = plan_of(
        &e,
        "MATCH (n:P) WHERE n.k = 5 RETURN n.age AS a",
        &Params::new(),
    );
    assert!(
        !has(&d, "NodeIndexSeek") && !has(&d, "NodeIndexSeekByRange"),
        "{d:#?}"
    );
    assert_eq!(
        rows(&e, "MATCH (n:P) WHERE n.k = 5 RETURN n.age AS a"),
        vec![vec![Value::Int(5)]]
    );
    resume.send(()).unwrap();
    e.wait_index(pop).unwrap();
    *e.core().builds.hook.lock().unwrap() = None;
    let d = plan_of(
        &e,
        "MATCH (n:P) WHERE n.k = 5 RETURN n.age AS a",
        &Params::new(),
    );
    let seek = nodes(&d)
        .into_iter()
        .find(|n| n.name == "NodeIndexSeek")
        .expect("a seek");
    assert!(
        seek.details.contains(&format!("index #{pop}")),
        "{}",
        seek.details
    );
}

fn sorted(mut r: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    r.sort_by(|a, b| {
        for (x, y) in a.iter().zip(b) {
            let o = crate::types::total_cmp(x, y);
            if o.is_ne() {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });
    r
}

fn point(x: i64, y: i64) -> Value {
    Value::Point(Box::new(
        Point::new(Srid::Cartesian2D, &[x as f64, y as f64]).unwrap(),
    ))
}

/// rmp #478: a composite index has no entry for an element without one of
/// its properties, so an equality on the first ones alone does not use it,
/// and the rows are those found without the index.
#[test]
fn a_composite_index_loses_no_element_without_a_later_property() {
    let (_dir, e) = db();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let insert = "INSERT (:A {x: 1}), (:A {x: 1, y: 2}), (:A {y: 2}), (:A {x: 1, y: 3})";
    rows_in(&mut tx, insert, &Params::new()).unwrap();
    tx.commit().unwrap();
    let id = index(&e, SchemaKind::Range, "A", &["x", "y"]);
    for (q, n, seeks) in [
        ("MATCH (n:A) WHERE n.x = 1 RETURN n", 3, false),
        ("MATCH (n:A {x: 1}) RETURN n", 3, false),
        ("MATCH (n:A) WHERE n.x = 1 AND n.y > 2 RETURN n", 1, true),
        ("MATCH (n:A {x: 1, y: 2}) RETURN n", 1, true),
        ("MATCH (n:A) WHERE n.y = 2 RETURN n", 2, false),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert_eq!(rows_in(&mut tx, q, &Params::new()).unwrap().len(), n, "{q}");
        tx.commit().unwrap();
        let d = plan_of(&e, q, &Params::new());
        let used = nodes(&d)
            .into_iter()
            .any(|o| o.details.contains(&format!("index #{id}")));
        assert_eq!(used, seeks, "{q}: {d:#?}");
    }
}

lpg_test! {
    /// For seeded graphs and queries, results with and without each of the
    /// five index kinds of FR-IDX-001 (single-property, composite, lookup,
    /// range, point) are equal, and each kind's query uses its index.
    fn results_are_equal_with_and_without_each_index_kind(ctx) {
        let mut rng = ctx.stream("rng");
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut text = String::from("INSERT ");
        for i in 0..60 {
            let label = if rng.random_range(0..3) == 0 {
                "B"
            } else {
                "A"
            };
            let x = match rng.random_range(0..10) {
                0 => "NULL".to_string(),
                1 => format!("{}e0", rng.random_range(0..5)),
                _ => rng.random_range(0..5).to_string(),
            };
            let (px, py) = (rng.random_range(0..3), rng.random_range(0..3));
            if i > 0 {
                text.push_str(", ");
            }
            text.push_str(&format!(
                "(n{i}:{label} {{x: {x}, y: {}, loc: $p{px}{py}}})",
                rng.random_range(0..20)
            ));
        }
        for i in 0..40 {
            let (a, b) = (rng.random_range(0..60), rng.random_range(0..60));
            text.push_str(&format!(", (n{a})-[:T {{w: {i}}}]->(n{b})"));
        }
        let mut params = Params::new();
        for px in 0..3 {
            for py in 0..3 {
                params.insert(format!("p{px}{py}"), point(px, py));
            }
        }
        rows_in(&mut tx, &text, &params).unwrap();
        tx.commit().unwrap();
        // The queries, each with the operator its index kind should give.
        let queries: Vec<(&str, &str)> = vec![
            ("MATCH (n:A) WHERE n.x = $v RETURN n", "single"),
            ("MATCH (n:A {x: $v, y: $w}) RETURN n", "composite"),
            ("MATCH (n:B) RETURN n", "lookup"),
            (
                "MATCH (n:A) WHERE n.y > $lo AND n.y <= $hi RETURN n",
                "range",
            ),
            ("MATCH (n:A) WHERE n.loc = $pt RETURN n", "point"),
            (
                "MATCH (n:A)-[t:T]->(m) WHERE n.x = $v RETURN n, t.w AS w, m",
                "single",
            ),
            (
                "MATCH (n:A)-[t:T]->(m:A) WHERE n.x >= $v AND m.y < $hi RETURN t",
                "-",
            ),
        ];
        let mut cases = Vec::new();
        for _ in 0..6 {
            let mut p = Params::new();
            p.insert("v".into(), Value::Int(rng.random_range(0..5)));
            p.insert("w".into(), Value::Int(rng.random_range(0..20)));
            let lo = rng.random_range(0..20);
            p.insert("lo".into(), Value::Int(lo));
            p.insert("hi".into(), Value::Int(lo + rng.random_range(0..8)));
            p.insert(
                "pt".into(),
                point(rng.random_range(0..3), rng.random_range(0..3)),
            );
            cases.push(p);
        }
        let run_all = |e: &Engine| -> Vec<Vec<Vec<Value>>> {
            let mut out = Vec::new();
            for (q, _) in &queries {
                for p in &cases {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let mut p = p.clone();
                    p.retain(|k, _| q.contains(&format!("${k}")));
                    out.push(sorted(
                        rows_in(&mut tx, q, &p).unwrap_or_else(|err| panic!("{q}: {err}")),
                    ));
                    tx.commit().unwrap();
                }
            }
            out
        };
        let base = run_all(&e);
        assert!(base.iter().any(|r| !r.is_empty()));
        let kinds: [(&str, SchemaKind, &str, &[&str], &str); 5] = [
            ("single", SchemaKind::Range, "A", &["x"], "NodeIndexSeek"),
            (
                "composite",
                SchemaKind::Range,
                "A",
                &["x", "y"],
                "NodeIndexSeek",
            ),
            ("lookup", SchemaKind::Lookup, "B", &[], "NodeByLabelScan"),
            (
                "range",
                SchemaKind::Range,
                "A",
                &["y"],
                "NodeIndexSeekByRange",
            ),
            ("point", SchemaKind::Point, "A", &["loc"], "NodeIndexSeek"),
        ];
        for (name, kind, label, props, op) in kinds {
            let id = index(&e, kind.clone(), label, props);
            assert_eq!(run_all(&e), base, "results with the {name} index");
            let (q, _) = queries.iter().find(|(_, k)| *k == name).unwrap();
            let mut p = cases[0].clone();
            p.retain(|k, _| q.contains(&format!("${k}")));
            let d = plan_of(&e, q, &p);
            let used = nodes(&d).into_iter().any(|n| {
                n.name == op
                    && (kind == SchemaKind::Lookup || n.details.contains(&format!("index #{id}")))
            });
            assert!(used, "{name}: {d:#?}");
        }
    }
}

/// Random connected components of `k` edges.
fn component(rng: &mut ChaCha8Rng, k: usize) -> JoinGraph {
    let n = rng.random_range(2..=k + 1);
    let mut edges = Vec::new();
    // A random tree over the n nodes, then extra edges up to k.
    for v in 1..n {
        let u = rng.random_range(0..v);
        edges.push((u, v, rng.random_range(1..100) as f64 / 1000.0));
    }
    while edges.len() < k {
        let (a, b) = (rng.random_range(0..n), rng.random_range(0..n));
        edges.push((a, b, rng.random_range(1..100) as f64 / 1000.0));
    }
    edges.truncate(k.max(n - 1));
    JoinGraph {
        nodes: (0..n).map(|_| rng.random_range(1..10_000) as f64).collect(),
        bound: vec![false; n],
        edges,
    }
}

/// Every order's cost: each start and each permutation of the edges.
fn brute_min(g: &JoinGraph) -> f64 {
    fn perms(
        rest: &mut Vec<usize>,
        cur: &mut Vec<usize>,
        g: &JoinGraph,
        start: usize,
        best: &mut f64,
    ) {
        if rest.is_empty() {
            if let Some(c) = g.cost_of(start, cur) {
                *best = best.min(c);
            }
            return;
        }
        for i in 0..rest.len() {
            let e = rest.remove(i);
            cur.push(e);
            perms(rest, cur, g, start, best);
            cur.pop();
            rest.insert(i, e);
        }
    }
    let mut best = f64::INFINITY;
    for start in 0..g.nodes.len() {
        perms(
            &mut (0..g.edges.len()).collect(),
            &mut Vec::new(),
            g,
            start,
            &mut best,
        );
    }
    best
}

lpg_test! {
    /// TS-20: for 2 to 7 expansions the chosen order has the minimum cost of
    /// every order; at 8 the greedy path is taken.
    fn join_order_is_exact_up_to_seven_expansions_and_greedy_at_eight(ctx) {
        // The counter is process-wide: the plans of this run are counted
        // from its value at the start, so that iterations
        // (`LPG_TEST_ITERS`) in one process see only their own.
        let greedy = || join::GREEDY_PLANS.load(std::sync::atomic::Ordering::Relaxed);
        let start = greedy();
        let mut rng = ctx.stream("rng");
        for k in 2..=7 {
            for _ in 0..4 {
                let g = component(&mut rng, k);
                assert_eq!(g.edges.len(), k);
                let o = join::order(&g).expect("a connected component");
                assert_eq!(o.steps.len(), k);
                let want = brute_min(&g);
                assert!(
                    (o.cost - want).abs() <= want * 1e-9,
                    "k = {k}: chosen {} vs minimum {want}",
                    o.cost
                );
                let edges: Vec<usize> = o.steps.iter().map(|s| s.edge).collect();
                assert_eq!(g.cost_of(o.start, &edges), Some(o.cost));
            }
        }
        assert_eq!(greedy() - start, 0);
        let g = component(&mut rng, 8);
        let o = join::order(&g).expect("a connected component");
        assert_eq!(o.steps.len(), 8);
        assert_eq!(greedy() - start, 1);
        // Through the planner: a pattern of 8 expansions.
        let (_d, e) = db();
        let d = plan_of(
            &e,
            "MATCH (a)-[]->(b)-[]->(c)-[]->(d)-[]->(e)-[]->(f)-[]->(g)-[]->(h)-[]->(i) RETURN a",
            &Params::new(),
        );
        assert_eq!(
            nodes(&d)
                .iter()
                .filter(|n| n.name.starts_with("Expand"))
                .count(),
            8
        );
        assert_eq!(greedy() - start, 2);
    }
}

/// Estimates read the statistics: after inserting 1 000 `L` nodes, the
/// `LabelScan` estimate is 1 000.
#[test]
fn the_label_scan_estimate_reads_the_statistics() {
    let (_d, e) = db();
    index(&e, SchemaKind::Lookup, "L", &[]);
    let mut text = String::from("INSERT (:L)");
    for _ in 1..1000 {
        text.push_str(", (:L)");
    }
    rows(&e, &text);
    let d = plan_of(&e, "MATCH (n:L) RETURN n", &Params::new());
    let scan = nodes(&d)
        .into_iter()
        .find(|n| n.name == "NodeByLabelScan")
        .expect("a label scan");
    assert_eq!(scan.estimated_rows, 1000.0);
    let all = plan_of(&e, "MATCH (n) WHERE n.p = 1 RETURN n", &Params::new());
    assert!(has(&all, "AllNodesScan"));
}

/// The leftmost leaf of a plan description: the operator a left-deep
/// plan starts from.
fn first_leaf(d: &Description) -> &Description {
    match d.children.first() {
        Some(c) => first_leaf(c),
        None => d,
    }
}

lpg_test! {
    /// rmp #143: with an ONLINE range index on `Message(id)`, an equality on
    /// `m.id` starts the pattern with the index seek on `m`, whether the far
    /// end has a label or not, although `Person` has fewer nodes than 1 % of
    /// `Message`; PROFILE reads entries in proportion to the matched
    /// messages, not to the `Person` count; the rows equal the creators the
    /// generator drew.
    fn an_indexed_equality_starts_the_pattern_before_a_label_scan_of_the_far_end(ctx) {
        let mut rng = ctx.stream("rng");
        let (_d, e) = db();
        let persons = rng.random_range(5..10_usize);
        // More than 100 messages per person: 1 % of `Message` (the default
        // equality selectivity) is more nodes than `Person` holds.
        let messages = persons * 150;
        let message = e.token(TokenKind::Label, "Message").unwrap();
        let person = e.token(TokenKind::Label, "Person").unwrap();
        let id = e.token(TokenKind::PropertyKey, "id").unwrap();
        let creator = e.token(TokenKind::EdgeType, "HAS_CREATOR").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let ps: Vec<u64> = (0..persons)
            .map(|j| {
                tx.create_node(&g, &[person], &[(id, Value::Int(1_000_000 + j as i64))])
                    .unwrap()
            })
            .collect();
        let mut creators = Vec::with_capacity(messages);
        for i in 0..messages {
            let m = tx
                .create_node(&g, &[message], &[(id, Value::Int(i as i64))])
                .unwrap();
            let j = rng.random_range(0..persons);
            tx.create_edge(&g, m, ps[j], creator, &[]).unwrap();
            creators.push(1_000_000 + j as i64);
        }
        tx.commit().unwrap();
        // Built after the load: its distinct-key count is exact.
        let ix = index(&e, SchemaKind::Range, "Message", &["id"]);
        let queries = [
            "MATCH (m:Message {id: $id})-[:HAS_CREATOR]->(p:Person) RETURN p.id AS pid",
            "MATCH (m:Message {id: $id})-[:HAS_CREATOR]->(p) RETURN p.id AS pid",
            "MATCH (m:Message)-[:HAS_CREATOR]->(p:Person) WHERE m.id = $id RETURN p.id AS pid",
        ];
        for q in queries {
            let mut params = Params::new();
            params.insert("id".into(), Value::Int(0));
            let d = plan_of(&e, q, &params);
            let leaf = first_leaf(&d);
            assert_eq!(leaf.name, "NodeIndexSeek", "{q}: {d:#?}");
            assert!(leaf.details.contains(&format!("index #{ix}")), "{q}: {d:#?}");
            assert_eq!(leaf.identifiers, vec!["m".to_string()], "{q}: {d:#?}");
            assert!(!has(&d, "NodeByLabelScan"), "{q}: {d:#?}");
            // Present ids and one no message has.
            let mut ids: Vec<i64> = (0..4)
                .map(|_| rng.random_range(0..messages) as i64)
                .collect();
            ids.push(messages as i64 + 7);
            for want_id in ids {
                let mut params = Params::new();
                params.insert("id".into(), Value::Int(want_id));
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let mut c = crate::query::exec::profile(q, &mut tx, &session(), &params).unwrap();
                let got = crate::query::exec::collect(&mut c, &mut tx).unwrap();
                let want: Vec<Vec<Value>> = usize::try_from(want_id)
                    .ok()
                    .and_then(|i| creators.get(i))
                    .map(|&p| vec![Value::Int(p)])
                    .into_iter()
                    .collect();
                assert_eq!(got, want, "{q} with id {want_id}");
                let prof = c.profile().unwrap();
                let entries: u64 = nodes(&prof)
                    .iter()
                    .map(|n| n.profile.unwrap().entries_read)
                    .sum();
                // Per matched message: its index entry, its record, its
                // adjacency entry, the creator's record (label check and
                // projection): a constant, against `persons + messages`
                // entries for a plan that starts at `Person`.
                let matched = want.len() as u64;
                println!("{q} with id {want_id}: {matched} matched, {entries} entries read");
                assert!(
                    entries <= 8 * (matched + 1),
                    "{q} with id {want_id}: {entries} entries read: {prof:#?}"
                );
                tx.commit().unwrap();
            }
        }
    }
}

lpg_test! {
    /// rmp #527: an indexed equality with a slot bound before the pattern (a
    /// `FOR` item, a value of an earlier `MATCH`) starts the pattern with the
    /// seek, as one with a parameter does: in a cycle of `KNOWS` and
    /// `STUDY_AT` through `University`, the label with the fewest nodes, the
    /// entries read do not grow with the graph, and the rows equal those of
    /// one statement per person.
    fn an_indexed_equality_with_a_bound_value_starts_the_pattern(ctx) {
        let mut rng = ctx.stream("rng");
        let (_d, e) = db();
        let persons = rng.random_range(300..400_usize);
        let universities = persons / 10;
        let person = e.token(TokenKind::Label, "Person").unwrap();
        let university = e.token(TokenKind::Label, "University").unwrap();
        let id = e.token(TokenKind::PropertyKey, "id").unwrap();
        let knows = e.token(TokenKind::EdgeType, "KNOWS").unwrap();
        let study = e.token(TokenKind::EdgeType, "STUDY_AT").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let us: Vec<u64> = (0..universities)
            .map(|_| tx.create_node(&g, &[university], &[]).unwrap())
            .collect();
        let ps: Vec<u64> = (0..persons)
            .map(|i| tx.create_node(&g, &[person], &[(id, Value::Int(i as i64))]).unwrap())
            .collect();
        for (i, &p) in ps.iter().enumerate() {
            // Persons i and i + 1 of each pair share a university.
            tx.create_edge(&g, p, us[i / 2 % universities], study, &[]).unwrap();
            for d in [1, 2 + rng.random_range(0..5_usize)] {
                tx.create_edge(&g, p, ps[(i + d) % persons], knows, &[]).unwrap();
            }
        }
        tx.commit().unwrap();
        index(&e, SchemaKind::Range, "Person", &["id"]);
        let cycle = "(a)-[:KNOWS]-(b:Person), (a)-[:STUDY_AT]->(:University)<-[:STUDY_AT]-(b) \
                     RETURN a.id AS x, b.id AS y";
        let ids: Vec<i64> = (0..4).map(|_| rng.random_range(0..persons) as i64).collect();
        let run = |q: &str, name: &str, v: Value| {
            let mut params = Params::new();
            params.insert(name.into(), v);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = crate::query::exec::profile(q, &mut tx, &session(), &params).unwrap();
            let got = crate::query::exec::collect(&mut c, &mut tx).unwrap();
            tx.commit().unwrap();
            (got, c.profile().unwrap())
        };
        let one = format!("MATCH (a:Person {{id: $id}}), {cycle}");
        let mut want = Vec::new();
        for &i in &ids {
            want.extend(run(&one, "id", Value::Int(i)).0);
        }
        assert!(!want.is_empty(), "each person knows one of the same university");
        let list = Value::List(ids.iter().map(|&i| Value::Int(i)).collect::<Vec<_>>().into());
        for q in [
            format!("FOR x IN $ids MATCH (a:Person {{id: x}}), {cycle}"),
            format!("FOR x IN $ids MATCH (a:Person) WHERE x = a.id MATCH {cycle}"),
            format!("FOR x IN $ids MATCH (c:Person {{id: x}}) MATCH (a:Person {{id: c.id}}), {cycle}"),
        ] {
            let (got, d) = run(&q, "ids", list.clone());
            assert_eq!(sorted(got), sorted(want.clone()), "{q}");
            assert!(has(&d, "NodeIndexSeek"), "{q}: {d:#?}");
            assert!(!has(&d, "NodeByLabelScan"), "{q}: {d:#?}");
            let entries: u64 = nodes(&d).iter().map(|n| n.profile.unwrap().entries_read).sum();
            // A plan from `University` reads every person for each item.
            assert!(entries < (persons * ids.len()) as u64, "{q}: {entries} entries: {d:#?}");
        }
    }
}

/// rmp #171: planning a `MATCH` of p node patterns, each with a label and
/// a key equality, examines a number of predicates linear in p: four times
/// the patterns cost about four times the visits (a scan of every
/// predicate per pattern would cost sixteen).
#[test]
fn planning_visits_predicates_linearly_in_the_patterns() {
    let (_d, e) = db();
    rows(&e, "INSERT (:V {id: 0})");
    let visits = |p: usize| {
        let mut text = String::from("MATCH ");
        let mut params = Params::new();
        for i in 0..p {
            if i > 0 {
                text.push_str(", ");
            }
            text.push_str(&format!("(n{i}:V {{id: $p{i}}})"));
            params.insert(format!("p{i}"), Value::Int(i as i64));
        }
        text.push_str(" RETURN n0");
        spy::PREDICATE_VISITS.with(|c| c.set(0));
        plan_of(&e, &text, &params);
        spy::PREDICATE_VISITS.with(std::cell::Cell::get)
    };
    let (v16, v64, v256) = (visits(16), visits(64), visits(256));
    assert!(v16 > 0);
    for (small, big) in [(v16, v64), (v64, v256)] {
        assert!(
            (big as f64) <= 4.5 * small as f64,
            "visits {v16} / {v64} / {v256} for 16 / 64 / 256 patterns"
        );
    }
}

/// The details of the filters of `d` and their pre-order positions.
fn filters(d: &Description) -> Vec<(usize, &str)> {
    nodes(d)
        .into_iter()
        .enumerate()
        .filter(|(_, n)| n.name == "Filter")
        .map(|(i, n)| (i, n.details.as_str()))
        .collect()
}

/// rmp #187: in the IC3 `EXISTS` shape (both ends bound outside, a
/// message expanded from one end and checked against the other), the
/// `Expand(Into)` check runs before the label and property filters that
/// read the message's record; the results are those of the same match
/// without `EXISTS`.
#[test]
fn an_into_check_runs_before_the_filters_that_read_a_record() {
    let (_d, e) = db();
    index(&e, SchemaKind::Lookup, "P", &[]);
    let mut text =
        String::from("INSERT (f:P {pid: 0}), (g:P {pid: 1}), (x:C {name: 'x'}), (y:C {name: 'y'})");
    for i in 0..40 {
        let (who, place) = (
            if i % 2 == 0 { "f" } else { "g" },
            if i % 5 == 0 { "x" } else { "y" },
        );
        text.push_str(&format!(
            ", (:M {{d: {}}})-[:HAS_CREATOR]->({who}), (:M {{d: {i}}})-[:HAS_CREATOR]->({who})",
            i % 7
        ));
        text.push_str(&format!(
            ", (m{i}:M {{d: {}}})-[:HAS_CREATOR]->({who}), (m{i})-[:IS_LOCATED_IN]->({place})",
            i % 9
        ));
    }
    rows(&e, &text);
    let q = "MATCH (f:P), (c:C {name: 'x'}) \
             WHERE EXISTS { MATCH (m:M)-[:HAS_CREATOR]->(f), (m)-[:IS_LOCATED_IN]->(c) WHERE m.d >= 1 AND m.d < 5 } \
             RETURN f.pid AS f";
    let d = plan_of(&e, q, &Params::new());
    let sub = nodes(&d)
        .into_iter()
        .find(|n| n.name == "SubPlan")
        .expect("a subplan");
    let all = nodes(sub);
    let into = all
        .iter()
        .position(|n| n.name == "Expand(Into)")
        .unwrap_or_else(|| panic!("an Expand(Into): {d:#?}"));
    let readers: Vec<(usize, &str)> = filters(sub)
        .into_iter()
        .filter(|(_, x)| x.contains("Labels(") || x.contains("Prop("))
        .collect();
    // Consecutive filters are one operator, its predicates joined by AND.
    let predicates: usize = readers
        .iter()
        .map(|(_, x)| x.matches("Labels(").count() + x.matches("Prop(").count())
        .sum();
    assert!(predicates >= 3, "{d:#?}");
    // Pre-order from the subplan's root: a smaller position is above.
    for (i, x) in &readers {
        assert!(*i < into, "{x} below the Expand(Into): {d:#?}");
    }
    let got = sorted(rows(&e, q));
    let want = sorted(rows(
        &e,
        "MATCH (m:M)-[:HAS_CREATOR]->(f:P), (m)-[:IS_LOCATED_IN]->(c:C {name: 'x'}) \
         WHERE m.d >= 1 AND m.d < 5 RETURN DISTINCT f.pid AS f",
    ));
    assert_eq!(got, want);
    assert!(!got.is_empty());
}

/// rmp #188: a label scan of `L` leaves no `Filter Labels(L)` above it; a
/// second label still filters; a disjunction stays unless the scanned
/// label satisfies it; the results equal those of the same match without
/// the lookup index (an `AllNodesScan` and every label filter).
#[test]
fn a_label_scan_drops_the_label_filters_it_implies() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:L {v: 1}), (:L&K {v: 2}), (:L&J {v: 3}), (:K {v: 4}), (:L&K&J {v: 5})",
    );
    let cases = [
        ("MATCH (n:L) RETURN n.v AS v", vec![]),
        ("MATCH (n:L&K) RETURN n.v AS v", vec!["K"]),
        ("MATCH (n:L&(L|K)) RETURN n.v AS v", vec![]),
        ("MATCH (n:L&(K|J)) RETURN n.v AS v", vec!["Or("]),
    ];
    let without: Vec<Vec<Vec<Value>>> = cases.iter().map(|(q, _)| sorted(rows(&e, q))).collect();
    index(&e, SchemaKind::Lookup, "L", &[]);
    for ((q, kept), want) in cases.iter().zip(&without) {
        let d = plan_of(&e, q, &Params::new());
        let scan = nodes(&d)
            .into_iter()
            .find(|n| n.name == "NodeByLabelScan")
            .unwrap_or_else(|| panic!("{q}: a label scan: {d:#?}"));
        let scanned = if scan
            .details
            .ends_with(&format!("#{}", e.token(TokenKind::Label, "L").unwrap()))
        {
            "L"
        } else {
            "K"
        };
        let labels: Vec<&str> = filters(&d)
            .into_iter()
            .map(|(_, x)| x)
            .filter(|x| x.contains("Labels("))
            .collect();
        let scanned_name = format!("name: \"{scanned}\"");
        assert!(
            labels
                .iter()
                .all(|x| x.contains("Or(") || !x.contains(&scanned_name)),
            "{q}: a filter on the scanned label {scanned}: {d:#?}"
        );
        if kept.is_empty() {
            assert!(labels.is_empty(), "{q}: {d:#?}");
        } else if scanned == "L" {
            assert_eq!(labels.len(), 1, "{q}: {d:#?}");
            assert!(kept.iter().all(|k| labels[0].contains(k)), "{q}: {d:#?}");
        }
        assert_eq!(&sorted(rows(&e, q)), want, "{q}");
    }
}

/// rmp #382: a subquery under both plans of the body of a quantified step is
/// planned and described once, so 25 of them inside each other take a plan
/// of a few hundred operators, not 2^25.
#[test]
fn subqueries_nested_in_quantified_bodies_are_described_once() {
    let (_d, e) = db();
    let mut text = "RETURN 1 AS x".to_string();
    for i in 0..25 {
        text =
            format!("MATCH (a{i})-[k{i}:K WHERE EXISTS {{ {text} }}]->{{0,1}}(b{i}) RETURN 1 AS x");
    }
    let d = plan_of(&e, &text, &Params::new());
    let all = nodes(&d);
    let mut subplans: Vec<&str> = all
        .iter()
        .filter(|n| n.name == SUBPLAN)
        .map(|n| n.details.as_str())
        .collect();
    subplans.sort_unstable();
    subplans.dedup();
    assert_eq!(subplans.len(), 25);
    assert_eq!(all.iter().filter(|n| n.name == SUBPLAN).count(), 25);
}

/// rmp #386: planning checks the status of its request at every clause and
/// every component of a pattern, and ends at the check that finds it
/// stopped.
#[test]
fn planning_stops_with_the_request() {
    let (_d, e) = db();
    for text in [
        "LET a = 1 ".to_string() + &"FILTER a = 1 ".repeat(100) + "RETURN a",
        "MATCH (a)".to_string() + &", ()".repeat(100) + " RETURN a",
    ] {
        let status = Arc::new(crate::tx::status::Status::new(e.core().mvcc.locks.clone()));
        let e = e.share().with_status(status);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        spy::CHECKS.set(0);
        explain(&text, &mut tx, &session(), &Params::new()).unwrap();
        assert!(spy::CHECKS.get() >= 100, "{} checks", spy::CHECKS.get());
        spy::CHECKS.set(0);
        spy::STOP_AT.set(Some(50));
        let r = explain(&text, &mut tx, &session(), &Params::new());
        spy::STOP_AT.set(None);
        assert_eq!(r.unwrap_err().code(), "25N14");
        assert_eq!(spy::CHECKS.get(), 50);
    }
}

/// The components that planning `text` orders, with their orders.
fn ordered(e: &Engine, text: &str) -> Vec<(JoinGraph, join::Order)> {
    spy::ORDERED.take();
    plan_of(e, text, &Params::new());
    spy::ORDERED.take()
}

lpg_test! {
    /// rmp #669: for a variable that an earlier part bound, the estimates and
    /// the join order of a pattern are those of the same pattern with the
    /// known labels written again. Generated graphs and patterns: the variable
    /// comes from each kind of part that can bind it or tell its labels, and
    /// goes through zero to two projections.
    fn a_bound_variable_keeps_its_labels_in_the_estimates(ctx) {
        const LABELS: [&str; 4] = ["A", "B", "C", "D"];
        let mut rng = ctx.stream("rng");
        let mut told = 0;
        for _ in 0..4 {
            let (_d, e) = db();
            // Labels of different sizes, some nodes with two.
            for (i, l) in LABELS.iter().enumerate() {
                let n = rng.random_range(1..=6) * (1 << (2 * i));
                let other = LABELS[rng.random_range(0..4)];
                let list = (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
                rows(&e, &format!("FOR i IN [{list}] INSERT (:{l} {{i: i}})"));
                rows(&e, &format!("MATCH (n:{l}) WHERE MOD(n.i, 3) = 0 SET n:{other}"));
            }
            for t in ["R", "S"] {
                for _ in 0..3 {
                    let (x, y) = (LABELS[rng.random_range(0..4)], LABELS[rng.random_range(0..4)]);
                    let k = rng.random_range(2..6);
                    let edge = if rng.random_bool(0.3) { format!("~[:{t}]~") } else { format!("-[:{t}]->") };
                    rows(&e, &format!(
                        "MATCH (a:{x}), (b:{y}) WHERE MOD(a.i + b.i, {k}) = 0 AND a.i < 20 AND b.i < 20 INSERT (a){edge}(b)"
                    ));
                }
            }
            for _ in 0..60 {
                // The labels of `x` and `y`, one or two each.
                let labels: Vec<Vec<&str>> = (0..2)
                    .map(|_| {
                        let mut l = vec![LABELS[rng.random_range(0..4)]];
                        let more = LABELS[rng.random_range(0..4)];
                        if rng.random_bool(0.4) && more != l[0] {
                            l.push(more);
                        }
                        l
                    })
                    .collect();
                let (x, y) = (labels[0].join("&"), labels[1].join("&"));
                let first = match rng.random_range(0..7) {
                    0 => format!("MATCH (x:{x})-[:R]->(y:{y}) RETURN x, y"),
                    1 => format!("MATCH (x:{x}) OPTIONAL MATCH (x)-[:S]-(y:{y}) RETURN x, y"),
                    2 => format!("MATCH (x), (y:{y}) FILTER x IS LABELED {x} AND x.i > 0 RETURN x, y"),
                    3 => format!("MATCH (x:{x}), (y:{y}) RETURN x, y, COUNT(*) AS c GROUP BY x, y"),
                    4 => format!("MATCH (x:{x}) CALL (x) {{ MATCH (y:{y}) RETURN y }} RETURN DISTINCT x, y"),
                    5 => format!("MATCH (x:{x}) INSERT (y:{y})<-[:R]-(x) RETURN x, y"),
                    _ => format!("MATCH (x:{x}), (y:{y}) RETURN x, y UNION ALL MATCH (x:{x})-[:R]-(y:{y}) RETURN x, y"),
                };
                let (mut a, mut b) = ("x", "y");
                let mut text = first;
                for (p, q) in [("p", "q"), ("v", "w")].into_iter().take(rng.random_range(0..3)) {
                    text += &format!(" NEXT RETURN {a} AS {p}, {b} AS {q}");
                    (a, b) = (p, q);
                }
                // Known labels written again, in any order, or not.
                let again = |rng: &mut ChaCha8Rng, v: &str, l: &[&str]| {
                    let mut l = l.to_vec();
                    if rng.random_bool(0.5) {
                        l.reverse();
                    }
                    format!("({v}:{})", l.join("&"))
                };
                let (la, lb) = (again(&mut rng, a, &labels[0]), again(&mut rng, b, &labels[1]));
                let own = LABELS[rng.random_range(0..4)];
                let edge = |rng: &mut ChaCha8Rng| {
                    let t = ["", ":R", ":S"][rng.random_range(0..3)];
                    let (l, r) = [("-", "->"), ("<-", "-"), ("-", "-"), ("~", "~")][rng.random_range(0..4)];
                    format!("{l}[{t}]{r}")
                };
                let (e1, e2, e3) = (edge(&mut rng), edge(&mut rng), edge(&mut rng));
                let shape = rng.random_range(0..4);
                let pattern = |a: &str, b: &str| match shape {
                    0 => format!("MATCH {a}{e1}(m:{own}){e2}{b}"),
                    1 => format!("MATCH {a}{e1}(m){e2}(n:{own}){e3}{b}"),
                    2 => format!("MATCH {a}{e1}{b}{e2}(m:{own}){e3}{a}"),
                    _ => format!("MATCH {a} WHERE EXISTS {{ MATCH {a}{e1}(m:{own}){e2}{b} }}"),
                };
                let plain = format!("{text} NEXT {} RETURN COUNT(*) AS c", pattern(&format!("({a})"), &format!("({b})")));
                let written = format!("{text} NEXT {} RETURN COUNT(*) AS c", pattern(&la, &lb));
                let got = ordered(&e, &plain);
                assert_eq!(got, ordered(&e, &written), "{plain}\n{written}");
                // The labels change the estimates of most of these patterns.
                let any = |l: &str| format!("({l})");
                let bare = format!(
                    "MATCH (x), (y) RETURN x AS {a}, y AS {b} NEXT {} RETURN COUNT(*) AS c",
                    pattern(&any(a), &any(b))
                );
                told += usize::from(ordered(&e, &bare).last() != got.last());
            }
        }
        assert!(told > 100, "the labels told something about {told} patterns");
    }
}

/// rmp #669: the labels known are no filter: a node that lost its label in an
/// earlier part, and a NULL of an `OPTIONAL MATCH`, are handled as before.
#[test]
fn a_known_label_adds_and_drops_no_filter() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A {i: 1})-[:R]->(:B {i: 2}), (:A {i: 3})");
    let after =
        "MATCH (x:A) REMOVE x:A RETURN x NEXT MATCH (x)-[:R]->(y) RETURN x.i AS i, y.i AS j";
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(
        rows_in(&mut tx, after, &Params::new()).unwrap(),
        [[Value::Int(1), Value::Int(2)]]
    );
    tx.abort();
    let again = after.replace("MATCH (x)-", "MATCH (x:A)-");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(rows_in(&mut tx, &again, &Params::new()).unwrap().is_empty());
    tx.abort();
    let null = "MATCH (x:A) OPTIONAL MATCH (x)-[:R]->(y:B) RETURN x, y \
                NEXT MATCH (y)<-[:R]-(z) RETURN z.i AS i";
    assert_eq!(rows(&e, null), [[Value::Int(1)]]);
}
