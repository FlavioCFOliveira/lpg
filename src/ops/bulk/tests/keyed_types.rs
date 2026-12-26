//! Closed graph types with key and implied labels, types that share labels,
//! and undirected edge types (rmp #575, #576, #578): seeded types and elements
//! against a model of the rules that `src/query/graph_type.rs` states, in
//! statements and in both import modes from every format.

use std::collections::{BTreeMap, BTreeSet};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::ops::bulk::import::graph_at;
use crate::query::exec::Params;
use crate::query::exec::tests::support::{rows, rows_in};
use crate::test_support::lpg_test;

const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];
const FORMATS: [Format; 4] = [
    Format::Dump,
    Format::Csv,
    Format::JsonLines,
    Format::GraphMl,
];
const LABELS: [&str; 3] = ["A", "B", "C"];
const EDGES: [&str; 2] = ["E", "F"];

type Set = BTreeSet<&'static str>;

/// What a type says of the property `p` of a node or `q` of an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prop {
    Undeclared,
    Int,
    Text,
    IntNotNull,
}

/// The value of that property; `None` without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Given {
    None,
    Int,
    Text,
}

impl Prop {
    /// What a property of this declaration takes.
    fn fitting(self, rng: &mut ChaCha8Rng) -> Given {
        let empty = rng.random_bool(0.3);
        match self {
            Prop::Undeclared => Given::None,
            Prop::Int | Prop::Text if empty => Given::None,
            Prop::Int | Prop::IntNotNull => Given::Int,
            Prop::Text => Given::Text,
        }
    }

    fn takes(self, v: Given) -> bool {
        match v {
            Given::None => self != Prop::IntNotNull,
            Given::Int => matches!(self, Prop::Int | Prop::IntNotNull),
            Given::Text => self == Prop::Text,
        }
    }

    fn text(self, name: &str) -> String {
        match self {
            Prop::Undeclared => String::new(),
            Prop::Int => format!(", {name} INT"),
            Prop::Text => format!(", {name} STRING"),
            Prop::IntNotNull => format!(", {name} INT NOT NULL"),
        }
    }
}

impl Given {
    fn text(self, name: &str) -> String {
        match self {
            Given::None => String::new(),
            Given::Int => format!(", {name}: 7"),
            Given::Text => format!(", {name}: 's'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NodeType {
    key: Set,
    implied: Set,
    p: Prop,
}

impl NodeType {
    fn has_labels(&self, l: &Set) -> bool {
        self.key.is_subset(l)
            && l.iter()
                .all(|x| self.key.contains(x) || self.implied.contains(x))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct EdgeType {
    label: &'static str,
    ends: (usize, usize),
    directed: bool,
    q: Prop,
}

#[derive(Debug, Clone)]
struct Node {
    labels: Set,
    p: Given,
}

#[derive(Debug, Clone)]
struct Edge {
    label: &'static str,
    ends: (usize, usize),
    directed: bool,
    q: Given,
}

/// A drawn graph type.
#[derive(Debug)]
struct Model {
    nodes: Vec<NodeType>,
    edges: Vec<EdgeType>,
}

impl Model {
    fn draw(rng: &mut ChaCha8Rng) -> Model {
        let props = [Prop::Undeclared, Prop::Int, Prop::Text, Prop::IntNotNull];
        let mut nodes: Vec<NodeType> = Vec::new();
        while nodes.len() < 3 {
            let mut key = labels(rng, 0.4);
            if key.is_empty() {
                key.insert(LABELS[rng.random_range(0..3)]);
            }
            let implied: Set = &labels(rng, 0.4) - &key;
            let p = props[rng.random_range(0..4)];
            let t = NodeType { key, implied, p };
            // Two types of one content are refused.
            if !nodes.contains(&t) {
                nodes.push(t);
            }
        }
        let mut edges: Vec<EdgeType> = Vec::new();
        while edges.len() < 4 {
            let t = EdgeType {
                label: EDGES[rng.random_range(0..2)],
                ends: (rng.random_range(0..3), rng.random_range(0..3)),
                directed: rng.random_bool(0.6),
                q: props[rng.random_range(0..4)],
            };
            let turned = EdgeType {
                ends: (t.ends.1, t.ends.0),
                ..t.clone()
            };
            if !edges.contains(&t) && (t.directed || !edges.contains(&turned)) {
                edges.push(t);
            }
        }
        Model { nodes, edges }
    }

    /// The type as GQL text; an edge type is written from either end.
    fn text(&self, rng: &mut ChaCha8Rng) -> String {
        let mut parts = Vec::new();
        for (i, t) in self.nodes.iter().enumerate() {
            let implied = match t.implied.is_empty() {
                true => String::new(),
                false => format!(" => :{}", joined(&t.implied)),
            };
            let (key, p) = (joined(&t.key), t.p.text("p"));
            parts.push(format!("(n{i}:{key}{implied} {{uid INT{p}}})"));
        }
        for t in &self.edges {
            let (a, b) = t.ends;
            let body = format!("[:{} {{eid INT{}}}]", t.label, t.q.text("q"));
            parts.push(match (t.directed, rng.random::<bool>()) {
                (true, true) => format!("(n{a})-{body}->(n{b})"),
                (true, false) => format!("(n{b})<-{body}-(n{a})"),
                (false, true) => format!("(n{a})~{body}~(n{b})"),
                (false, false) => format!("(n{b})~{body}~(n{a})"),
            });
        }
        format!("{{{}}}", parts.join(", "))
    }

    /// A node of one of the types, or of any labels and property.
    fn node(&self, rng: &mut ChaCha8Rng) -> Node {
        if rng.random_bool(0.4) {
            return Node {
                labels: labels(rng, 0.5),
                p: given(rng),
            };
        }
        let t = &self.nodes[rng.random_range(0..self.nodes.len())];
        let mut l = t.key.clone();
        l.extend(t.implied.iter().filter(|_| rng.random_bool(0.5)));
        Node {
            labels: l,
            p: t.p.fitting(rng),
        }
    }

    /// An edge of one of the types between nodes of its ends, where there are
    /// some, or of any label, ends, direction and property.
    fn edge(&self, rng: &mut ChaCha8Rng, nodes: &[Node]) -> Edge {
        let t = &self.edges[rng.random_range(0..self.edges.len())];
        let mut end = |i: usize| {
            let of = |n: &&usize| {
                self.nodes[i].has_labels(&nodes[**n].labels) && self.takes_node(&nodes[**n])
            };
            let all: Vec<usize> = (0..nodes.len()).collect();
            let fit: Vec<usize> = all.iter().filter(of).copied().collect();
            (!fit.is_empty()).then(|| fit[rng.random_range(0..fit.len())])
        };
        let ends = end(t.ends.0).zip(end(t.ends.1));
        match ends {
            Some((a, b)) if rng.random_bool(0.6) => Edge {
                label: t.label,
                // An undirected edge has no first end.
                ends: if !t.directed && rng.random() {
                    (b, a)
                } else {
                    (a, b)
                },
                directed: t.directed,
                q: t.q.fitting(rng),
            },
            _ => Edge {
                label: EDGES[rng.random_range(0..2)],
                ends: (
                    rng.random_range(0..nodes.len()),
                    rng.random_range(0..nodes.len()),
                ),
                directed: rng.random_bool(0.6),
                q: given(rng),
            },
        }
    }

    fn takes_node(&self, n: &Node) -> bool {
        self.nodes
            .iter()
            .any(|t| t.has_labels(&n.labels) && t.p.takes(n.p))
    }

    fn takes_edge(&self, e: &Edge, nodes: &[Node]) -> bool {
        let (a, b) = (&nodes[e.ends.0].labels, &nodes[e.ends.1].labels);
        self.edges.iter().any(|t| {
            let (x, y) = (&self.nodes[t.ends.0], &self.nodes[t.ends.1]);
            let ends = x.has_labels(a) && y.has_labels(b)
                || !t.directed && x.has_labels(b) && y.has_labels(a);
            t.label == e.label && t.directed == e.directed && ends && t.q.takes(e.q)
        })
    }
}

fn labels(rng: &mut ChaCha8Rng, p: f64) -> Set {
    LABELS.into_iter().filter(|_| rng.random_bool(p)).collect()
}

fn joined(l: &Set) -> String {
    l.iter().copied().collect::<Vec<_>>().join("&")
}

fn given(rng: &mut ChaCha8Rng) -> Given {
    [Given::None, Given::Int, Given::Int, Given::Text][rng.random_range(0..4)]
}

fn node_text(i: usize, n: &Node) -> String {
    let colon = if n.labels.is_empty() { "" } else { ":" };
    let p = n.p.text("p");
    format!("(n{i}{colon}{} {{uid: {i}{p}}})", joined(&n.labels))
}

fn edge_text(i: usize, e: &Edge) -> String {
    let (a, b) = e.ends;
    let body = format!("[:{} {{eid: {i}{}}}]", e.label, e.q.text("q"));
    if e.directed {
        format!("(n{a})-{body}->(n{b})")
    } else {
        format!("(n{a})~{body}~(n{b})")
    }
}

/// Runs `text` in a transaction of its own; the GQLSTATUS of its failure.
fn run(e: &Engine, text: &str) -> Result<(), String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    match rows_in(&mut tx, text, &Params::new()) {
        Ok(_) => {
            tx.commit().unwrap();
            Ok(())
        }
        Err(err) => {
            tx.abort();
            Err(err.code().to_owned())
        }
    }
}

/// `Ok` for `true`, G2000 otherwise.
fn verdict(ok: bool) -> Result<(), String> {
    if ok { Ok(()) } else { Err("G2000".to_owned()) }
}

lpg_test! {
    /// An element enters a graph of a closed type exactly when the model takes
    /// it: one statement for each element, and an import with skip of all of
    /// them, in each mode from each format, store the same graph. A change of a
    /// node's labels succeeds exactly when the model still takes the node and
    /// each of its edges.
    fn statements_and_imports_follow_the_types_that_share_labels(ctx) {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        // What happened: elements taken and refused, relabellings likewise.
        let mut seen = [[0; 2]; 3];
        for round in 0..24 {
            let rng = ctx.rng();
            let model = Model::draw(rng);
            let ty = model.text(rng);
            let mut nodes: Vec<Node> = (0..10).map(|_| model.node(rng)).collect();
            let edges: Vec<Edge> = (0..30).map(|_| model.edge(rng, &nodes)).collect();
            let what = format!("seed {} round {round}: {ty}\n{nodes:?}\n{edges:?}", ctx.seed_text());
            let make = |name: &str, ty: &str| {
                rows(&e, &format!("CREATE GRAPH /public/{name}{round} {ty}"));
                graph_at(&e, &format!("/public/{name}{round}")).unwrap().0
            };
            // Every element, in a graph of an open type.
            let open = make("loose", "ANY");
            let all: Vec<String> = (nodes.iter().enumerate().map(|(i, n)| node_text(i, n)))
                .chain(edges.iter().enumerate().map(|(i, x)| edge_text(i, x)))
                .collect();
            run(&e, &format!("USE /public/loose{round} INSERT {}", all.join(", "))).unwrap();
            // Statements.
            let closed = make("strict", &ty);
            let of = |text: String| run(&e, &format!("USE /public/strict{round} {text}"));
            for (i, n) in nodes.iter().enumerate() {
                let ok = model.takes_node(n);
                seen[0][usize::from(ok)] += 1;
                assert_eq!(of(format!("INSERT {}", node_text(i, n))), verdict(ok), "node {i}: {what}");
            }
            let mut stored: Vec<usize> = Vec::new();
            for (i, x) in edges.iter().enumerate() {
                let (a, b) = x.ends;
                if !model.takes_node(&nodes[a]) || !model.takes_node(&nodes[b]) {
                    continue;
                }
                let ok = model.takes_edge(x, &nodes);
                seen[1][usize::from(ok)] += 1;
                let ends = match a == b {
                    true => format!("(n{a} {{uid: {a}}})"),
                    false => format!("(n{a} {{uid: {a}}}), (n{b} {{uid: {b}}})"),
                };
                let text = format!("MATCH {ends} INSERT {}", edge_text(i, x));
                assert_eq!(of(text), verdict(ok), "edge {i}: {what}");
                if ok {
                    stored.push(i);
                }
            }
            // Imports.
            let want = content(&e, closed);
            assert_eq!(want.edges.len(), stored.len(), "{what}");
            let refused = (all.len() - want.nodes.len() - want.edges.len()) as u64;
            for (j, format) in FORMATS.into_iter().enumerate() {
                let names = export_graph(&e, open, format, &dir, &format!("f{round}x{j}"));
                for (k, mode) in MODES.into_iter().enumerate() {
                    let to = make(&format!("to{j}x{k}x"), &ty);
                    let path = format!("/public/to{j}x{k}x{round}");
                    let mut req = request(format, &path, &dir, &names, &format!("r{round}{j}{k}"));
                    req.mode = mode;
                    req.on_invalid = OnInvalid::Skip;
                    let what = format!("{format:?} {mode:?}: {what}");
                    let s = import(&e, &req).unwrap_or_else(|err| panic!("{err}: {what}"));
                    assert_eq!(s.invalid, refused, "{what}");
                    assert_same(&want, &content(&e, to), &what);
                }
            }
            // Relabellings, of the nodes stored.
            for _ in 0..20 {
                let at = ctx.rng().random_range(0..nodes.len());
                let l = LABELS[ctx.rng().random_range(0..3)];
                if !want.nodes.iter().any(|n| n.0 == at as i64) {
                    continue;
                }
                let before = nodes[at].labels.clone();
                let text = if nodes[at].labels.remove(l) {
                    format!("MATCH (n {{uid: {at}}}) REMOVE n:{l}")
                } else {
                    nodes[at].labels.insert(l);
                    format!("MATCH (n {{uid: {at}}}) SET n:{l}")
                };
                let ok = model.takes_node(&nodes[at])
                    && stored
                        .iter()
                        .filter(|&&i| edges[i].ends.0 == at || edges[i].ends.1 == at)
                        .all(|&i| model.takes_edge(&edges[i], &nodes));
                seen[2][usize::from(ok)] += 1;
                assert_eq!(of(text.clone()), verdict(ok), "{text} from {before:?}: {what}");
                if !ok {
                    nodes[at].labels = before;
                }
            }
            let got: BTreeMap<i64, Vec<String>> = (content(&e, closed).nodes.into_iter())
                .map(|n| (n.0, n.1))
                .collect();
            for (at, l) in &got {
                assert!(l.iter().eq(nodes[*at as usize].labels.iter()), "node {at}: {what}");
            }
        }
        assert!(seen.iter().flatten().all(|&n| n > 20), "{seen:?}");
        assert_intact(&e, "closed graphs");
    }
}

/// rmp #602: an edge type written with its arrow to the left has the source on
/// the right, as an edge pattern has. Version 0.1.0 stored the ends exchanged,
/// so such a graph took edges from B to A and refused those from A to B.
#[test]
fn an_edge_type_with_a_left_arrow_starts_at_its_right_end() {
    let (_d, e) = crate::tx::tests::db();
    for (i, edge) in [
        "(:B)<-[:T]-(:A)",
        "(:A)-[:T]->(:B)",
        "DIRECTED EDGE t LABEL T CONNECTING (b <- a)",
        "DIRECTED EDGE t LABEL T CONNECTING (a -> b)",
    ]
    .into_iter()
    .enumerate()
    {
        let ty = format!("CREATE GRAPH TYPE /public/t{i} {{(a:A), (b:B), {edge}}}");
        run(&e, &ty).unwrap_or_else(|c| panic!("{ty}: {c}"));
        run(&e, &format!("CREATE GRAPH /public/g{i} TYPED /public/t{i}")).unwrap();
        let insert = |x: &str| run(&e, &format!("USE /public/g{i} INSERT {x}"));
        assert_eq!(insert("(:A)-[:T]->(:B)"), Ok(()), "{edge}");
        assert_eq!(insert("(:B)<-[:T]-(:A)"), Ok(()), "{edge}");
        assert_eq!(insert("(:B)-[:T]->(:A)"), verdict(false), "{edge}");
        assert_eq!(insert("(:A)<-[:T]-(:B)"), verdict(false), "{edge}");
    }
}

/// rmp #576: a relabelled node keeps its edges only if one type takes each of
/// them. An edge that another transaction committed after the snapshot, whose
/// properties would decide between types of one label, makes the relabelling
/// fail as a serialization failure, never commit an edge without a type.
#[test]
fn an_edge_committed_during_a_relabelling_is_checked() {
    let (_d, e) = crate::tx::tests::db();
    run(
        &e,
        "CREATE GRAPH /public/g {(a:A), (c:A&C), (b:B), (a)-[:E {q INT}]->(b), \
         (c)-[:E {q STRING}]->(b), (a)-[:E {q BOOL}]->(b), (c)-[:E {q BOOL}]->(b)}",
    )
    .unwrap();
    for (q, alone) in [("1", verdict(false)), ("TRUE", Ok(()))] {
        run(&e, "USE /public/g MATCH (n) DETACH DELETE n").unwrap();
        run(&e, "USE /public/g INSERT (:A), (:B)").unwrap();
        let edge = format!("USE /public/g MATCH (a:A), (b:B) INSERT (a)-[:E {{q: {q}}}]->(b)");
        let relabel = "USE /public/g MATCH (a:A) SET a:C";
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        // Its snapshot is before the edge.
        rows_in(
            &mut tx,
            "USE /public/g MATCH (b:B) RETURN b",
            &Params::new(),
        )
        .unwrap();
        run(&e, &edge).unwrap();
        let late = match rows_in(&mut tx, relabel, &Params::new()) {
            Ok(_) => tx
                .commit()
                .map(drop)
                .map_err(|x| crate::Error::from(x).code().to_owned()),
            Err(x) => Err(x.code().to_owned()),
        };
        assert_eq!(late, Err("25N11".to_owned()), "q: {q}");
        assert_eq!(run(&e, relabel), alone, "q: {q}, in a new transaction");
    }
    assert_intact(&e, "relabelled");
}

/// rmp #576: a string for types of other lengths: one that a type takes as it
/// is stays whole, whichever is declared first; one too long for each by
/// spaces only is cut for the first type that then takes it; one too long by
/// other characters is refused. Imports store what `INSERT` stores; the values
/// of a dump are checked and never changed (TS-26).
#[test]
fn a_string_takes_the_first_of_several_types_that_fits() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let ty = "{(a:A {uid INT, s STRING(2)}), (b:A => :B {uid INT, s STRING(4)})}";
    run(&e, &format!("CREATE GRAPH /public/g {ty}")).unwrap();
    let insert = |i: i64, s: &str| {
        let text = format!("USE /public/g INSERT (:A {{uid: {i}, s: '{s}'}})");
        run(&e, &text)
    };
    for (i, s) in [
        (0, "ab"),
        (1, "abcd"),
        (2, "ab  "),
        (3, "ab   "),
        (4, "abc    "),
    ] {
        assert_eq!(insert(i, s), Ok(()), "{s:?}");
    }
    assert!(insert(5, "abcde").is_err());
    let g = graph_at(&e, "/public/g").unwrap().0;
    let strings = |g: u64| -> Vec<Value> {
        let nodes = content(&e, g).nodes;
        nodes.into_iter().map(|n| n.2[0].1.clone()).collect()
    };
    let want = ["ab", "abcd", "ab  ", "ab", "abc "].map(Value::string);
    assert_eq!(strings(g), want);
    // The same strings from an open graph, by each import mode.
    let open = new_graph(&e, "loose");
    for (i, s) in ["ab", "abcd", "ab  ", "ab   ", "abc    "]
        .into_iter()
        .enumerate()
    {
        run(
            &e,
            &format!("USE /public/loose INSERT (:A {{uid: {i}, s: '{s}'}})"),
        )
        .unwrap();
    }
    for (j, format) in FORMATS.into_iter().enumerate() {
        let names = export_graph(&e, open, format, &dir, &format!("f{j}"));
        for (k, mode) in MODES.into_iter().enumerate() {
            run(&e, &format!("CREATE GRAPH /public/to{j}{k} {ty}")).unwrap();
            let path = format!("/public/to{j}{k}");
            let mut req = request(format, &path, &dir, &names, &format!("r{j}{k}"));
            req.mode = mode;
            let what = format!("{format:?} {mode:?}");
            let dump = format == Format::Dump;
            if dump {
                assert_eq!(import(&e, &req).unwrap_err().code(), "G2000", "{what}");
                req = request(format, &path, &dir, &names, &format!("s{j}{k}"));
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
            }
            let s = import(&e, &req).unwrap_or_else(|x| panic!("{what}: {x}"));
            let (invalid, want) = if dump {
                (2, &want[..3])
            } else {
                (0, &want[..])
            };
            assert_eq!(s.invalid, invalid, "{what}");
            let to = graph_at(&e, &path).unwrap().0;
            assert_eq!(strings(to), want, "{what}");
        }
    }
}
