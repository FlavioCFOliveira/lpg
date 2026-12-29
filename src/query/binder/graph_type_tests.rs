//! The normal form of graph types (IV003; rmp #575): its text re-creates the
//! type.

use std::collections::BTreeSet;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::type_tests::{random_type, type_of};
use crate::catalog::Definition;
use crate::query::exec::tests::support::rows;
use crate::query::graph_type::{EdgeType, GraphType, NodeType};
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::tests::db;
use crate::types::value_type::ValueType;

/// Regular identifiers, reserved words and names that must be delimited.
const NAMES: [&str; 10] = [
    "a",
    "B",
    "Person",
    "MATCH",
    "node",
    "\u{e9}",
    "x y",
    "1st",
    "q\"u`o'te\\",
    "=>",
];

fn name(rng: &mut ChaCha8Rng) -> String {
    NAMES[rng.random_range(0..NAMES.len())].to_owned()
}

fn names(rng: &mut ChaCha8Rng, most: usize) -> BTreeSet<String> {
    (0..rng.random_range(0..=most)).map(|_| name(rng)).collect()
}

/// Property types that `types` holds, under names sorted.
fn props(rng: &mut ChaCha8Rng, types: &[ValueType]) -> Vec<(String, ValueType)> {
    let of = |n, rng: &mut ChaCha8Rng| (n, types[rng.random_range(0..types.len())].clone());
    names(rng, 2).into_iter().map(|n| of(n, rng)).collect()
}

/// A graph type; most are valid.
fn drawn(rng: &mut ChaCha8Rng, types: &[ValueType]) -> GraphType {
    let own = |rng: &mut ChaCha8Rng| rng.random_bool(0.3).then(|| name(rng));
    let mut g = GraphType::default();
    for _ in 0..rng.random_range(1..5) {
        let mut key = names(rng, 2);
        let mut labels = &key | &names(rng, 1);
        if key.is_empty() {
            labels = BTreeSet::new();
        }
        let name = own(rng);
        if let (Some(n), true) = (&name, key.is_empty()) {
            // The name of a type without labels is its key label.
            key.insert(n.clone());
            labels.insert(n.clone());
        }
        g.nodes.push(NodeType {
            name,
            key,
            labels,
            props: props(rng, types),
        });
    }
    for _ in 0..rng.random_range(0..5) {
        let label = name(rng);
        let mut implied = names(rng, 1);
        implied.remove(&label);
        g.edges.push(EdgeType {
            name: own(rng),
            label,
            implied,
            directed: rng.random(),
            src: rng.random_range(0..g.nodes.len()),
            dst: rng.random_range(0..g.nodes.len()),
            props: props(rng, types),
        });
    }
    g
}

fn stored(e: &Engine, name: &str) -> GraphType {
    let objects = e.core().catalog.objects();
    let o = objects.values().find(|o| o.name == name).expect("the type");
    match &o.definition {
        Definition::GraphType(b) => GraphType::decode(b).expect("a graph type"),
        d => panic!("{d:?}"),
    }
}

lpg_test! {
    /// The text of the normal form of a drawn graph type makes that normal form,
    /// whatever the order of its element types was.
    fn the_text_of_a_graph_type_recreates_it(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("graph types");
        let mut types = Vec::new();
        while types.len() < 200 {
            let t = type_of(&e, &random_type(&mut rng, 0));
            if t.is_property_type() {
                types.push(t);
            }
        }
        let mut made = 0;
        while made < 300 {
            let g = drawn(&mut rng, &types);
            if g.broken_rule().is_some() {
                continue;
            }
            let want = g.normal();
            let text = want.to_string();
            rows(&e, &format!("CREATE GRAPH TYPE /public/t {text}"));
            assert_eq!(stored(&e, "t"), want, "{text}");
            rows(&e, "DROP GRAPH TYPE /public/t");
            let mut turned = g.clone();
            turned.nodes.reverse();
            turned.edges.reverse();
            let last = g.nodes.len() - 1;
            for x in &mut turned.edges {
                (x.src, x.dst) = (last - x.src, last - x.dst);
                if !x.directed {
                    std::mem::swap(&mut x.src, &mut x.dst);
                }
            }
            assert_eq!(turned.normal(), want, "{text}");
            made += 1;
        }
    }
}
