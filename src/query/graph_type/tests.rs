//! The framework-driven test of closed graph types (rmp #112 coverage
//! matrix): seeded closed graph types and seeded inserts, against a model
//! of the matching rules stated in the module documentation (TS-17
//! "Closed graph types", FR-GQL-004).

use std::collections::BTreeSet;

use crate::query::exec::Params;
use crate::query::exec::tests::support::rows_in;
use crate::storage::engine::Engine;
use crate::test_support::env::Suppress;
use crate::test_support::{TestContext, lpg_test};
use crate::tx::Isolation;
use crate::types::Value;

const LABELS: [&str; 3] = ["A", "B", "C"];
const EDGE_LABELS: [&str; 3] = ["E", "F", "G"];

/// The property types of the test and a literal of each: `INT`,
/// `STRING`, `BOOL`. `FLOAT` is left out: an approximate numeric literal
/// such as `1.5` is a feature outside the supported set (42001).
const KINDS: [(&str, &str); 3] = [("INT", "7"), ("STRING", "'s'"), ("BOOL", "true")];

/// A model element type: its labels and its properties with their kind
/// (an index into [`KINDS`]).
#[derive(Debug, Clone)]
struct ElementType {
    labels: BTreeSet<&'static str>,
    props: Vec<(&'static str, usize)>,
}

/// A model edge type: its label, source and target node types.
#[derive(Debug, Clone)]
struct EdgeType {
    label: &'static str,
    src: usize,
    dst: usize,
    props: Vec<(&'static str, usize)>,
}

/// An element to insert: labels and properties, as for a type.
type Element = ElementType;

fn props_text(props: &[(&str, usize)], value: bool) -> String {
    if props.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = props
        .iter()
        .map(|(k, i)| {
            if value {
                format!("{k}: {}", KINDS[*i].1)
            } else {
                format!("{k} {}", KINDS[*i].0)
            }
        })
        .collect();
    format!(" {{{}}}", parts.join(", "))
}

fn labels_text(labels: &BTreeSet<&str>) -> String {
    if labels.is_empty() {
        String::new()
    } else {
        format!(":{}", labels.iter().copied().collect::<Vec<_>>().join("&"))
    }
}

/// A seeded subset of `keys`, each with a seeded kind.
fn props(ctx: &mut TestContext, keys: &[&'static str]) -> Vec<(&'static str, usize)> {
    let mut out = Vec::new();
    for k in keys {
        if ctx.next_in(0..2u8) == 0 {
            out.push((*k, ctx.next_in(0..KINDS.len())));
        }
    }
    out
}

fn labels(ctx: &mut TestContext, min: usize) -> BTreeSet<&'static str> {
    loop {
        let set: BTreeSet<&'static str> = LABELS
            .iter()
            .copied()
            .filter(|_| ctx.next_in(0..2u8) == 0)
            .collect();
        if set.len() >= min {
            return set;
        }
    }
}

/// The documented rule for properties: each is declared, with a type that
/// accepts its value.
fn props_match(declared: &[(&str, usize)], given: &[(&str, usize)]) -> bool {
    given
        .iter()
        .all(|(k, i)| declared.iter().any(|(d, j)| d == k && i == j))
}

/// The node type `n` matches, by the documented rule: equal label sets
/// and matching properties.
fn node_type(nodes: &[ElementType], n: &Element) -> Option<usize> {
    nodes
        .iter()
        .position(|t| t.labels == n.labels)
        .filter(|&i| props_match(&nodes[i].props, &n.props))
}

fn run(e: &Engine, text: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut tx = e.begin(Isolation::Serializable).expect("begin");
    match rows_in(&mut tx, text, &Params::new()) {
        Ok(rows) => {
            tx.commit().map_err(|err| format!("commit: {err}"))?;
            Ok(rows)
        }
        Err(err) => Err(err.code().to_owned()),
    }
}

fn count(e: &Engine, text: &str) -> i64 {
    match run(e, text)
        .unwrap_or_else(|c| panic!("{text}: {c}"))
        .as_slice()
    {
        [row] => match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("{text}: {other:?}"),
        },
        other => panic!("{text}: {other:?}"),
    }
}

lpg_test! {
    /// In a graph of a seeded closed graph type, a seeded insert of a node,
    /// or of an edge with its two nodes, commits exactly when every
    /// element matches an element type by the documented rule (equal label
    /// set, or edge label and endpoint types; every property declared with
    /// a type that accepts its value); otherwise it fails with G2000 and
    /// writes nothing.
    fn an_insert_into_a_closed_graph_commits_iff_each_element_matches_a_type(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let e = ctx.new_engine();
        let mut outcomes = [0usize; 2];
        for g in 0..ctx.at_least(8) {
            // Node types: distinct non-empty label sets.
            let mut nodes: Vec<ElementType> = Vec::new();
            for _ in 0..ctx.next_in(1..=3usize) {
                let labels = labels(ctx, 1);
                if nodes.iter().all(|t| t.labels != labels) {
                    let props = props(ctx, &["p", "q"]);
                    nodes.push(ElementType { labels, props });
                }
            }
            let mut edges: Vec<EdgeType> = Vec::new();
            for label in EDGE_LABELS[..2].iter().copied() {
                if ctx.next_in(0..2u8) == 0 {
                    let (src, dst) = (ctx.next_in(0..nodes.len()), ctx.next_in(0..nodes.len()));
                    let props = props(ctx, &["w"]);
                    edges.push(EdgeType { label, src, dst, props });
                }
            }
            let mut parts: Vec<String> = nodes
                .iter()
                .map(|t| format!("({}{})", labels_text(&t.labels), props_text(&t.props, false)))
                .collect();
            parts.extend(edges.iter().map(|t| {
                format!(
                    "({})-[:{}{}]->({})",
                    labels_text(&nodes[t.src].labels),
                    t.label,
                    props_text(&t.props, false),
                    labels_text(&nodes[t.dst].labels)
                )
            }));
            let graph = format!("t{g}");
            let ddl = format!("CREATE GRAPH {graph} {{ {} }}", parts.join(", "));
            run(&e, &ddl).unwrap_or_else(|c| panic!("{ddl}: {c}"));
            let (mut want_nodes, mut want_edges) = (0i64, 0i64);
            for _ in 0..ctx.at_least(10) {
                let node = |ctx: &mut TestContext| -> Element {
                    // A label set that a type has, usually, or any set,
                    // the empty one included.
                    let labels = if !nodes.is_empty() && ctx.next_in(0..3u8) > 0 {
                        nodes[ctx.next_in(0..nodes.len())].labels.clone()
                    } else {
                        labels(ctx, 0)
                    };
                    let props = props(ctx, &["p", "q", "s"]);
                    Element { labels, props }
                };
                let a = node(ctx);
                let (text, ok, n_new, e_new) = if ctx.next_in(0..2u8) == 0 {
                    let ok = node_type(&nodes, &a).is_some();
                    let text = format!(
                        "USE {graph} INSERT ({}{})",
                        labels_text(&a.labels),
                        props_text(&a.props, true)
                    );
                    (text, ok, 1, 0)
                } else {
                    let b = node(ctx);
                    let label = EDGE_LABELS[ctx.next_in(0..EDGE_LABELS.len())];
                    let eprops = props(ctx, &["w", "v"]);
                    let (ta, tb) = (node_type(&nodes, &a), node_type(&nodes, &b));
                    let ok = ta.is_some()
                        && tb.is_some()
                        && edges.iter().any(|t| {
                            t.label == label
                                && Some(t.src) == ta
                                && Some(t.dst) == tb
                                && props_match(&t.props, &eprops)
                        });
                    let text = format!(
                        "USE {graph} INSERT ({}{})-[:{label}{}]->({}{})",
                        labels_text(&a.labels),
                        props_text(&a.props, true),
                        props_text(&eprops, true),
                        labels_text(&b.labels),
                        props_text(&b.props, true)
                    );
                    (text, ok, 2, 1)
                };
                let got = run(&e, &text);
                match (&got, ok) {
                    (Ok(_), true) => {
                        want_nodes += n_new;
                        want_edges += e_new;
                    }
                    (Err(c), false) if c == "G2000" => {}
                    _ => panic!("{ddl}\n{text}: got {got:?}, the model says {ok}"),
                }
                outcomes[usize::from(ok)] += 1;
                assert_eq!(count(&e, &format!("USE {graph} MATCH (n) RETURN count(*) AS c")), want_nodes, "{ddl}\n{text}");
                assert_eq!(
                    count(&e, &format!("USE {graph} MATCH ()-[r]->() RETURN count(*) AS c")),
                    want_edges,
                    "{ddl}\n{text}"
                );
            }
        }
        assert!(outcomes.iter().all(|&n| n > 0), "accepted and refused inserts: {outcomes:?}");
        e.close().expect("close");
    }
}

/// rmp #462: a graph type whose integer takes more than 64 bits is corrupt,
/// not one with the integer that remains without the bits above.
#[test]
fn a_graph_type_integer_of_more_than_64_bits_is_corruption() {
    use crate::catalog::DEFAULT_SCHEMA_ID;
    use crate::query::exec::graph_type_of;
    use crate::query::graph_type::{EdgeType, GraphType, NodeType};
    let node = |l: &str| NodeType {
        name: None,
        key: BTreeSet::from([l.into()]),
        labels: BTreeSet::from([l.into()]),
        props: vec![("p".into(), crate::types::value_type::TypeKind::Bool.into())],
    };
    let ty = GraphType {
        nodes: vec![node("A"), node("B")],
        edges: vec![EdgeType {
            name: None,
            label: "E".into(),
            implied: BTreeSet::new(),
            directed: true,
            src: 0,
            dst: 1,
            props: vec![],
        }],
    };
    let good = ty.encode();
    // Byte `i` as the first of ten, whose last is `last`.
    let ten = |i: usize, last: u8| {
        let mut b = good[..i].to_vec();
        b.push(good[i] | 0x80);
        b.extend([0x80; 8]);
        b.push(last);
        b.extend(&good[i + 1..]);
        b
    };
    let same = |b: &[u8]| GraphType::decode(b).is_some_and(|t| t.encode() == good);
    // The integers of the encoding: with a last byte of 0 the value stays.
    let integers: Vec<usize> = (1..good.len()).filter(|i| same(&ten(*i, 0))).collect();
    assert_eq!(integers.len(), 14, "{integers:?}");
    for i in integers {
        for last in [2, 3, 0x7F] {
            assert!(GraphType::decode(&ten(i, last)).is_none(), "{i} {last}");
        }
    }
    let (_d, e) = crate::tx::tests::db();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for (name, bytes, ok) in [("good", good.clone(), true), ("wide", ten(1, 2), false)] {
        let t = tx.create_graph_type(DEFAULT_SCHEMA_ID, name, "o", &bytes);
        let g = tx.create_graph(
            DEFAULT_SCHEMA_ID,
            &format!("g{name}"),
            "o",
            Some(t.unwrap()),
        );
        match graph_type_of(&mut tx, g.unwrap()) {
            Ok(t) => assert!(ok && t.is_some(), "{name}"),
            Err(err) => {
                assert!(!ok, "{name}: {err}");
                assert!(err.to_string().contains("corruption detected"), "{err}");
            }
        }
    }
    tx.abort();
}

/// rmp #575: names, key labels, implied labels and undirected edge types keep
/// their form through the encoding (version 2), each alone and all together,
/// while a type without them has the bytes of version 1, which 0.1.0 wrote.
/// An unknown version or flag, a flag of an edge type on a node type, and each
/// proper prefix are refused.
#[test]
fn the_encoding_keeps_names_keys_and_directions() {
    use crate::query::graph_type::{EdgeType, GraphType, NodeType};
    let set = |ls: &[&str]| -> BTreeSet<String> { ls.iter().map(|l| (*l).to_owned()).collect() };
    let mut seen = BTreeSet::new();
    for form in 0..32u8 {
        let has = |bit: u8| form & (1 << bit) != 0;
        let ty = GraphType {
            nodes: vec![
                NodeType {
                    name: has(0).then(|| "n".to_owned()),
                    key: if has(1) {
                        set(&["A"])
                    } else {
                        set(&["A", "B"])
                    },
                    labels: set(&["A", "B"]),
                    props: vec![("p".into(), crate::types::value_type::TypeKind::Bool.into())],
                },
                NodeType {
                    name: None,
                    key: BTreeSet::new(),
                    labels: BTreeSet::new(),
                    props: vec![],
                },
            ],
            edges: vec![EdgeType {
                name: has(2).then(|| "e".to_owned()),
                label: "E".into(),
                implied: if has(3) { set(&["X", "Y"]) } else { set(&[]) },
                directed: !has(4),
                src: 1,
                dst: 0,
                props: vec![],
            }],
        };
        let b = ty.encode();
        assert_eq!(b[0], if form == 0 { 1 } else { 2 }, "form {form}");
        assert_eq!(GraphType::decode(&b).as_ref(), Some(&ty), "form {form}");
        assert!(seen.insert(b.clone()), "form {form}");
        for n in 0..b.len() {
            assert!(
                GraphType::decode(&b[..n]).is_none(),
                "form {form}, prefix {n}"
            );
        }
        for version in [0, 3, 0xFF] {
            let mut other = b.clone();
            other[0] = version;
            assert!(GraphType::decode(&other).is_none(), "version {version}");
        }
        if form != 0 {
            // The version, the number of node types, the first one's flags.
            for flag in 2..8 {
                let mut other = b.clone();
                other[2] |= 1 << flag;
                assert!(
                    GraphType::decode(&other).is_none(),
                    "form {form}, flag {flag}"
                );
            }
        }
    }
    // Version 1, byte by byte: nodes, each its labels and properties, edges.
    let first = GraphType::decode(&[1, 1, 1, 1, b'A', 1, 1, b'p', 1, 1, 1, b'E', 0, 0, 0]);
    let first = first.expect("a type of version 1");
    assert_eq!(first.nodes[0].labels, set(&["A"]));
    assert_eq!(first.nodes[0].key, set(&["A"]));
    assert!(first.edges[0].directed && first.edges[0].label == "E");
}
