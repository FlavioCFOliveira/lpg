//! Tests of the index check's two passes (rmp #189): the fingerprint pass
//! ([`index_is_clean`]) passes exactly the indexes the exact pass
//! ([`check_index_exact`]) finds no problem in, and each corruption it
//! declines is still reported by the exact pass.

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::storage::btree::Write;
use crate::tx::Isolation;
use crate::tx::tests::{db, pause_gc};

/// Both passes over ONLINE index `id` of `e`, under the commit latch, as
/// [`check`] runs them: whether the fingerprint pass passes it, and the
/// exact pass's problems.
fn passes(e: &Engine, id: u64) -> (bool, Vec<String>) {
    let core = e.core();
    let store = core.store();
    let _latch = store.lock();
    let def = core.catalog.schema()[&id].clone();
    let elements = element_tree(core, def.graph, def.entity).unwrap().unwrap();
    let t = store.tree(def.tree).unwrap().unwrap();
    let clean = index_is_clean(&store, &def, elements, t).unwrap();
    let mut p = Vec::new();
    check_index_exact(&store, &def, elements, t, &mut |m| p.push(m)).unwrap();
    (clean, p)
}

/// The tree of index `id`.
fn tree(e: &Engine, id: u64) -> Tree {
    e.store()
        .tree(e.core().catalog.schema()[&id].tree)
        .unwrap()
        .unwrap()
}

/// Puts (`put`) or removes `key` in tree `t` below the transaction layer.
fn raw(e: &Engine, t: Tree, key: &[u8], put: bool) {
    let w = Write {
        tree: t,
        key,
        value: put.then_some(&[][..]),
        stamp: 0,
    };
    e.commit(&[w], crate::tx::commit::Ids::default()).unwrap();
}

/// The range-index key of `v` for element `el` in index `id`.
fn range_key(id: u64, v: &Value, el: u64) -> Vec<u8> {
    let mut enc = Vec::new();
    key::encode(v, &mut enc);
    [&id.to_be_bytes()[..], &enc, &el.to_be_bytes()].concat()
}

/// The live keys of tree `t`.
fn live_keys(e: &Engine, t: Tree) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    e.store()
        .scan_prefix_stamped(t, b"", |k, _, st| {
            if st.deleted == 0 {
                out.push(k.to_vec());
            }
            true
        })
        .unwrap();
    out
}

/// rmp #189 AC: a missing entry, an extra entry and an entry with a wrong
/// value each make the fingerprint pass decline, and the whole check still
/// reports each problem with its message.
#[test]
fn a_missing_an_extra_and_a_wrong_valued_entry_are_each_reported() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let n: Vec<u64> = (0..5)
        .map(|i| tx.create_node(&g, &[l], &[(p, Value::Int(i))]).unwrap())
        .collect();
    tx.commit().unwrap();
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    e.wait_index(id).unwrap();
    let t = tree(&e, id);
    assert_eq!(passes(&e, id), (true, vec![]));
    let reported = |needles: &[String]| {
        let (clean, exact) = passes(&e, id);
        assert!(!clean, "{needles:?}: the fingerprint pass passed");
        let all = e.check_integrity().unwrap();
        for n in needles {
            assert!(exact.iter().any(|x| x.contains(n)), "{n}: {exact:?}");
            assert!(all.iter().any(|x| x.contains(n)), "{n}: {all:?}");
        }
    };
    // An extra entry: element 999 999 has no record.
    let extra = range_key(id, &Value::Int(7), 999_999);
    raw(&e, t, &extra, true);
    reported(&["matches no record of element 999999".to_owned()]);
    raw(&e, t, &extra, false);
    assert_eq!(passes(&e, id), (true, vec![]));
    // A missing entry.
    let lost = range_key(id, &Value::Int(0), n[0]);
    raw(&e, t, &lost, false);
    reported(&[format!("element {} has no entry", n[0])]);
    raw(&e, t, &lost, true);
    assert_eq!(passes(&e, id), (true, vec![]));
    // An entry with a wrong value: n[1] has p = 1, its entry says 5.
    let (right, wrong) = (
        range_key(id, &Value::Int(1), n[1]),
        range_key(id, &Value::Int(5), n[1]),
    );
    raw(&e, t, &right, false);
    raw(&e, t, &wrong, true);
    reported(&[
        format!("element {} has no entry", n[1]),
        format!("matches no record of element {}", n[1]),
    ]);
}

/// The fingerprint pass agrees with the exact pass on random node and edge
/// range indexes, maintained through the graph API (deletes and property
/// changes, garbage collection paused or run), intact and after one
/// random corruption below the transaction layer.
#[test]
fn the_fingerprint_pass_agrees_with_the_exact_pass_on_random_indexes() {
    for seed in 0..12u64 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let (_d, e) = db();
        if seed % 2 == 0 {
            pause_gc(&e);
        }
        let (l, m) = (
            e.token(TokenKind::Label, "L").unwrap(),
            e.token(TokenKind::Label, "M").unwrap(),
        );
        let ty = e.token(TokenKind::EdgeType, "T").unwrap();
        let p = e.token(TokenKind::PropertyKey, "p").unwrap();
        let value = |rng: &mut ChaCha8Rng| match rng.random_range(0..4) {
            0 => None,
            1 => Some(Value::String("s".into())),
            _ => Some(Value::Int(rng.random_range(0..20))),
        };
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let mut nodes = Vec::new();
        for _ in 0..rng.random_range(2..40) {
            let label = if rng.random_bool(0.7) { l } else { m };
            let props: Vec<(u64, Value)> = value(&mut rng).map(|v| (p, v)).into_iter().collect();
            nodes.push(tx.create_node(&g, &[label], &props).unwrap());
        }
        for _ in 0..rng.random_range(1..40) {
            let (s, d) = (
                nodes[rng.random_range(0..nodes.len())],
                nodes[rng.random_range(0..nodes.len())],
            );
            let props: Vec<(u64, Value)> = value(&mut rng).map(|v| (p, v)).into_iter().collect();
            tx.create_edge(&g, s, d, ty, &props).unwrap();
        }
        tx.commit().unwrap();
        let ids = [
            e.create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
                .unwrap(),
            e.create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Edge, ty, &[p])
                .unwrap(),
        ];
        for &id in &ids {
            e.wait_index(id).unwrap();
        }
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        for &n in &nodes[1..] {
            match rng.random_range(0..4) {
                0 => {
                    tx.delete_node(&g, n, true).unwrap();
                }
                1 => tx
                    .set_property(&g, n, p, Value::Int(rng.random_range(0..20)))
                    .unwrap(),
                _ => {}
            }
        }
        tx.commit().unwrap();
        if seed % 3 == 0 {
            crate::tx::gc::pass(e.core()).unwrap();
        }
        for &id in &ids {
            assert_eq!(
                passes(&e, id),
                (true, vec![]),
                "seed {seed}: index {id} intact"
            );
        }
        // One corruption below the transaction layer.
        let id = ids[rng.random_range(0..ids.len())];
        let t = tree(&e, id);
        let live = live_keys(&e, t);
        let kind = rng.random_range(0..3);
        match kind {
            // An extra entry of a random element and value.
            0 => {
                let el = rng.random_range(0..100);
                raw(
                    &e,
                    t,
                    &range_key(id, &Value::Int(rng.random_range(0..20)), el),
                    true,
                );
            }
            // A live entry removed.
            1 if !live.is_empty() => raw(&e, t, &live[rng.random_range(0..live.len())], false),
            // A live entry's value changed.
            _ if !live.is_empty() => {
                let k = &live[rng.random_range(0..live.len())];
                let el = element_of_key(k).unwrap();
                raw(&e, t, k, false);
                raw(&e, t, &range_key(id, &Value::Int(100), el), true);
            }
            _ => {}
        }
        let (clean, exact) = passes(&e, id);
        assert_eq!(
            clean,
            exact.is_empty(),
            "seed {seed}, corruption {kind}: the passes disagree: {exact:?}"
        );
    }
}

/// rmp #221: the indexes of one element tree are judged by one element
/// scan ([`indexes_are_clean`]) exactly as each alone ([`index_is_clean`]):
/// with every index of the node tree intact, and after one of two range
/// indexes is corrupted, when only that one fails and only its problem is
/// reported.
#[test]
fn indexes_sharing_an_element_tree_are_judged_as_each_alone() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let (p, q) = (
        e.token(TokenKind::PropertyKey, "p").unwrap(),
        e.token(TokenKind::PropertyKey, "q").unwrap(),
    );
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let n: Vec<u64> = (0..6)
        .map(|i| {
            tx.create_node(
                &g,
                &[l],
                &[(p, Value::Int(i)), (q, Value::String("s".into()))],
            )
            .unwrap()
        })
        .collect();
    tx.commit().unwrap();
    let a = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    let b = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[q])
        .unwrap();
    e.wait_index(a).unwrap();
    e.wait_index(b).unwrap();
    // Every ONLINE node index (the default lookup index included), judged
    // together and one at a time.
    let judged = || {
        let core = e.core();
        let store = core.store();
        let _latch = store.lock();
        let defs: Vec<SchemaDef> = core
            .catalog
            .schema()
            .values()
            .filter(|d| d.kind.is_index() && d.state == State::Online && d.entity == Entity::Node)
            .cloned()
            .collect();
        let elements = element_tree(core, DEFAULT_GRAPH_ID, Entity::Node)
            .unwrap()
            .unwrap();
        let pairs: Vec<(&SchemaDef, Tree)> = defs
            .iter()
            .map(|d| (d, store.tree(d.tree).unwrap().unwrap()))
            .collect();
        let together = indexes_are_clean(&store, elements, &pairs).unwrap();
        let alone: Vec<bool> = pairs
            .iter()
            .map(|(d, t)| index_is_clean(&store, d, elements, *t).unwrap())
            .collect();
        assert_eq!(together, alone);
        defs.iter().map(|d| d.id).zip(together).collect::<Vec<_>>()
    };
    assert!(
        judged().len() >= 3,
        "two range indexes and the lookup index"
    );
    assert!(judged().iter().all(|(_, c)| *c));
    assert!(e.check_integrity().unwrap().is_empty());
    let lost = range_key(a, &Value::Int(0), n[0]);
    raw(&e, tree(&e, a), &lost, false);
    for (id, c) in judged() {
        assert_eq!(c, id != a, "index {id}");
    }
    // Its missing entry, and the statistic its recount gives (rmp #189),
    // both of index `a`; nothing of index `b`.
    let all = e.check_integrity().unwrap();
    let of = |id: u64| {
        let (x, y) = (format!("index {id}:"), format!("index: {id},"));
        move |m: &&String| m.contains(&x) || m.contains(&y)
    };
    assert!(
        all.iter()
            .any(|m| m.contains(&format!("element {} has no entry", n[0]))),
        "{all:?}"
    );
    assert_eq!(all.iter().filter(of(a)).count(), all.len(), "{all:?}");
    assert_eq!(all.iter().filter(of(b)).count(), 0, "{all:?}");
}
