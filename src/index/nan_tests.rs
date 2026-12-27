//! Tests of uniqueness and NaN in the engine (rmp #450): the commit check
//! on the small and the large path, the re-apply of a large commit at open,
//! edges, node keys, composite keys and lists. The expected results are
//! those of Neo4j 2026.09.0, observed, but for node keys, which its
//! Community edition does not have. `src/api/tests/nan_unique.rs` tests the
//! statements, backup and import.

#![cfg(not(any(loom, shuttle)))]

use super::*;
use crate::catalog::DEFAULT_GRAPH_ID;
use crate::storage::fault::{Crash, FaultStorage};
use crate::sync::Arc;
use crate::sync::atomic::Ordering;
use crate::test_support::{OWNER, graph_dir};
use crate::tx::Isolation;
use crate::tx::commit::LargeCrash;
use crate::tx::tests::{CAP, db, pause_gc, reopen, tuning};

const NAN: Value = Value::Float(f64::NAN);

fn list(items: &[Value]) -> Value {
    Value::List(items.to_vec().into())
}

/// The number of nodes and edges of the default graph, after the integrity
/// check of `e`.
fn counts(e: &Engine) -> (usize, usize) {
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{p:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut count = |t| {
        let mut n = 0;
        tx.scan_prefix(t, b"", |_, _| {
            n += 1;
            true
        })
        .unwrap();
        n
    };
    let c = (count(g.nodes), count(g.edges));
    tx.commit().unwrap();
    c
}

/// Commits one node with `label` and `props` per element of `nodes`, all
/// in one transaction.
fn insert(e: &Engine, label: u64, nodes: &[Vec<(u64, Value)>]) -> Result<()> {
    let mut tx = e.begin(Isolation::Serializable)?;
    let g = tx.graph(DEFAULT_GRAPH_ID)?;
    for props in nodes {
        if let Err(x) = tx.create_node(&g, &[label], props) {
            tx.abort();
            return Err(x);
        }
    }
    tx.commit().map(drop)
}

#[track_caller]
fn refused(r: Result<()>, by: Violation) {
    assert!(
        matches!(&r, Err(Error::ConstraintViolation(v)) if *v == by),
        "expected {by:?}, got {r:?}"
    );
}

/// Under a uniqueness constraint and a node key on `(a, b)`, one NaN
/// exempts the key, in one transaction and across two; equal keys without
/// NaN are refused in both. Creation over two equal keys with a NaN is
/// refused.
#[test]
fn one_nan_exempts_a_composite_key_on_a_write_and_not_at_creation() {
    for kind in [SchemaKind::Unique, SchemaKind::NodeKey] {
        let (d, e) = db();
        let l = e.token(TokenKind::Label, "L").unwrap();
        let a = e.token(TokenKind::PropertyKey, "a").unwrap();
        let b = e.token(TokenKind::PropertyKey, "b").unwrap();
        let create = || {
            e.create_constraint(DEFAULT_GRAPH_ID, kind.clone(), Entity::Node, l, &[a, b])
                .unwrap()
        };
        let c = create();
        let one = Value::Int(1);
        let exempt = [(&one, &NAN), (&NAN, &one), (&NAN, &NAN)];
        for (x, y) in exempt {
            let n = vec![(a, x.clone()), (b, y.clone())];
            insert(&e, l, &[n.clone(), n.clone()]).unwrap();
            insert(&e, l, &[n]).unwrap();
        }
        let n = vec![(a, one.clone()), (b, one.clone())];
        refused(
            insert(&e, l, &[n.clone(), n.clone()]),
            Violation::ValueInUse,
        );
        insert(&e, l, std::slice::from_ref(&n)).unwrap();
        refused(insert(&e, l, &[n]), Violation::ValueInUse);
        assert_eq!(counts(&e), (10, 0), "{kind:?}");

        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert!(tx.drop_schema(DEFAULT_GRAPH_ID, c).unwrap());
        tx.commit().unwrap();
        let again = e.create_constraint(DEFAULT_GRAPH_ID, kind.clone(), Entity::Node, l, &[a, b]);
        refused(again.map(drop), Violation::DuplicateValues);
        drop(e);
        assert_eq!(counts(&reopen(d.path())), (10, 0), "{kind:?}");
    }
}

/// A NaN inside a list does not exempt it: a second equal list is refused,
/// in one transaction and across two, and at creation.
#[test]
fn a_nan_inside_a_list_does_not_exempt_it() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let m = e.token(TokenKind::Label, "M").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let node = |v: &Value| vec![(p, v.clone())];
    let lists = [
        list(&[NAN]),
        list(&[Value::Float(1.0), NAN]),
        list(&[NAN, Value::Float(1.0)]),
    ];
    insert(&e, m, &[node(&lists[0]), node(&lists[0])]).unwrap();
    let over = e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, m, &[p]);
    refused(over.map(drop), Violation::DuplicateValues);

    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, l, &[p])
        .unwrap();
    for v in &lists {
        refused(insert(&e, l, &[node(v), node(v)]), Violation::ValueInUse);
        insert(&e, l, &[node(v)]).unwrap();
        refused(insert(&e, l, &[node(v)]), Violation::ValueInUse);
    }
    assert_eq!(counts(&e), (5, 0));
}

/// Two edges with NaN under a uniqueness constraint, by creation and by a
/// change of the property, and a node that gains the constrained label.
#[test]
fn edges_and_added_labels_follow_the_same_rule() {
    let (d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let m = e.token(TokenKind::Label, "M").unwrap();
    let t = e.token(TokenKind::EdgeType, "T").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    for (entity, token) in [(Entity::Node, l), (Entity::Edge, t)] {
        e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, entity, token, &[p])
            .unwrap();
    }
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let x = tx.create_node(&g, &[l], &[(p, NAN)]).unwrap();
    let y = tx.create_node(&g, &[m], &[(p, NAN)]).unwrap();
    tx.create_edge(&g, x, y, t, &[(p, NAN)]).unwrap();
    let one = tx.create_edge(&g, x, y, t, &[(p, Value::Int(1))]).unwrap();
    tx.commit().unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.add_label(&g, y, l).unwrap();
    tx.create_edge(&g, y, x, t, &[(p, NAN)]).unwrap();
    let r = tx.create_edge(&g, y, x, t, &[(p, Value::Float(1.0))]);
    refused(r.map(drop), Violation::ValueInUse);
    tx.set_edge(&g, one, &[(p, NAN)]).unwrap();
    tx.commit().unwrap();
    drop(e);
    assert_eq!(counts(&reopen(d.path())), (2, 3));
}

/// The transaction of the large-path test: 300 nodes with strings of their
/// own, which start with `c`, two nodes with NaN, then `last` twice, with a
/// write-set quota that makes it spill.
fn large(e: &Engine, l: u64, p: u64, c: char, last: Option<Value>) -> Result<()> {
    crate::tx::FORCED_WS_QUOTA.with(|q| q.set(Some(50_000)));
    let nodes: Vec<_> = (0..300)
        .map(|i| Value::String(format!("{c}{i:0300}").into()))
        .chain(std::iter::repeat_n(NAN, 2))
        .chain(last.iter().cloned())
        .chain(last.iter().cloned())
        .map(|v| vec![(p, v)])
        .collect();
    let r = insert(e, l, &nodes);
    crate::tx::FORCED_WS_QUOTA.with(|q| q.set(None));
    r
}

/// A commit on the large path holds two NaN beside a committed one, and
/// refuses two equal numbers. Lost after its sync, it is applied again by
/// the next open, with both NaN, and the integrity check is clean.
#[test]
fn a_large_commit_and_its_reapply_at_open_keep_every_nan() {
    let d = graph_dir();
    let f = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
    f.skip_device_sync();
    let sink = || Arc::new(crate::obs::recording::RecordingSink::default());
    let e = Engine::create_tuned(d.path(), f.clone(), CAP, OWNER, sink(), tuning()).unwrap();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, l, &[p])
        .unwrap();
    insert(&e, l, &[vec![(p, NAN)]]).unwrap();
    let inf = Value::Float(f64::INFINITY);
    refused(large(&e, l, p, 'a', Some(inf)), Violation::ValueInUse);
    assert_eq!(counts(&e), (1, 0));

    *e.core().large_crash.lock().unwrap() = Some(LargeCrash::AfterSync);
    large(&e, l, p, 'a', None).expect_err("the injected crash of the large path");
    drop(e);
    f.crash(Crash::DropAll).unwrap();
    let e = Engine::open_tuned(d.path(), f, CAP, sink(), tuning()).unwrap();
    assert_eq!(counts(&e), (303, 0));

    // The same commit without a crash, over the three NaN.
    let commits = || e.core().large_commits.load(Ordering::Relaxed);
    let before = commits();
    large(&e, l, p, 'b', None).unwrap();
    assert_eq!(commits(), before + 1, "the commit took the large path");
    assert_eq!(counts(&e), (605, 0));
}
