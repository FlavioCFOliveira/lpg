//! Seeded property graphs (TS-30 Generators; rmp #103), from the
//! generators of `src/test_support/generator.rs` (own code): endpoints drawn
//! uniformly or from a Zipf distribution through a seeded permutation, so
//! that degree and node position are uncorrelated (`power_law`), and the
//! properties of `property_graph` (every property kind of IV011, a
//! mixed-type property, `uid` and `eid` numbering the elements).
//!
//! Every orientation an edge can take between its endpoints is drawn on
//! purpose, not left to chance: self-loops, parallel edges (same
//! endpoints, direction and type as an earlier edge) and anti-parallel
//! edges (an earlier edge reversed), each with probability 1/10 per edge.
//! With [`GraphSpec::undirected`], three edges of ten are undirected (rmp #577).

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::names;
use super::values::{PROPERTY_KINDS, mixed_property_value, property_value};
use crate::test_support::generator::{EDGE_TYPES_NAMED, GenEdge, GenNode, LABELS, ZIPF_ALPHA};
use crate::types::Value;

/// How endpoints are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Degree {
    /// Uniformly over the nodes.
    Uniform,
    /// From a Zipf distribution with exponent [`ZIPF_ALPHA`].
    Zipf,
}

/// The shape of a generated graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GraphSpec {
    /// Nodes.
    pub(crate) nodes: usize,
    /// Edges; none when there is no node.
    pub(crate) edges: usize,
    /// How endpoints are drawn.
    pub(crate) degree: Degree,
    /// Whether property `mixed` holds values of a kind drawn per element.
    pub(crate) mixed: bool,
    /// Generated names ([`names::name`]) added to the labels
    /// ([`LABELS`]) and to the edge types ([`EDGE_TYPES_NAMED`]).
    pub(crate) names: usize,
    /// Whether some edges are undirected. A user whose oracle knows only
    /// directed edges leaves it out.
    pub(crate) undirected: bool,
}

impl GraphSpec {
    /// A spec of at most `max_nodes` nodes and `max_edges` edges, both
    /// degrees, with or without the mixed property, with up to two
    /// generated names.
    pub(crate) fn random(rng: &mut ChaCha8Rng, max_nodes: usize, max_edges: usize) -> GraphSpec {
        let nodes = rng.random_range(0..=max_nodes);
        GraphSpec {
            nodes,
            edges: if nodes == 0 {
                0
            } else {
                rng.random_range(0..=max_edges)
            },
            degree: if rng.random_bool(0.5) {
                Degree::Uniform
            } else {
                Degree::Zipf
            },
            mixed: rng.random_bool(0.5),
            names: rng.random_range(0..=2),
            undirected: false,
        }
    }
}

/// A generated graph: nodes, then edges by node position.
pub(crate) type Graph = (Vec<GenNode>, Vec<GenEdge>);

/// Properties of an element: its number `id.0 = id.1`, then property
/// `p<k>` of kind `k` with probability 1/2 each, then, with `mixed`,
/// property `mixed` with probability 0.7.
fn props(rng: &mut ChaCha8Rng, id: (&str, usize), mixed: bool) -> Vec<(String, Value)> {
    let mut p: Vec<(String, Value)> = vec![(id.0.to_owned(), Value::Int(id.1 as i64))];
    for k in 0..PROPERTY_KINDS {
        if rng.random_bool(0.5) {
            p.push((format!("p{k}"), property_value(rng, k)));
        }
    }
    if mixed && rng.random_bool(0.7) {
        p.push(("mixed".to_owned(), mixed_property_value(rng)));
    }
    p
}

/// A graph of shape `spec`. Each node has a random subset of the labels
/// (each with probability 0.4) and each edge one edge type; see the
/// module documentation for endpoints and orientations.
pub(crate) fn graph(rng: &mut ChaCha8Rng, spec: &GraphSpec) -> Graph {
    let mut labels: Vec<String> = LABELS.iter().map(|l| (*l).to_owned()).collect();
    let mut types: Vec<String> = EDGE_TYPES_NAMED.iter().map(|t| (*t).to_owned()).collect();
    for _ in 0..spec.names {
        labels.push(names::name(rng));
        types.push(names::name(rng));
    }
    labels.sort();
    labels.dedup();
    types.sort();
    types.dedup();
    let n = spec.nodes;
    let nodes: Vec<GenNode> = (0..n)
        .map(|i| GenNode {
            labels: labels
                .iter()
                .filter(|_| rng.random_bool(0.4))
                .cloned()
                .collect(),
            props: props(rng, ("uid", i), spec.mixed),
        })
        .collect();
    let mut perm: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        perm.swap(i, rng.random_range(0..=i));
    }
    let cdf: Vec<f64> = (1..=n)
        .scan(0.0, |sum, r| {
            *sum += 1.0 / (r as f64).powf(ZIPF_ALPHA);
            Some(*sum)
        })
        .collect();
    let pick = |rng: &mut ChaCha8Rng| {
        let rank = match spec.degree {
            Degree::Zipf => {
                let u = rng.random::<f64>() * cdf[n - 1];
                cdf.partition_point(|&x| x < u).min(n - 1)
            }
            Degree::Uniform => rng.random_range(0..n),
        };
        perm[rank]
    };
    let mut edges: Vec<GenEdge> = Vec::new();
    for i in 0..if n == 0 { 0 } else { spec.edges } {
        let (src, dst, ty) = match rng.random_range(0..10) {
            0 => {
                let v = pick(rng);
                (v, v, rng.random_range(0..types.len()))
            }
            1 | 2 if !edges.is_empty() => {
                let e = &edges[rng.random_range(0..edges.len())];
                let ty = types.iter().position(|t| *t == e.ty).expect("a known type");
                if rng.random_bool(0.5) {
                    (e.src, e.dst, ty)
                } else {
                    (e.dst, e.src, ty)
                }
            }
            _ => (pick(rng), pick(rng), rng.random_range(0..types.len())),
        };
        edges.push(GenEdge {
            directed: !spec.undirected || rng.random_bool(0.7),
            src,
            dst,
            ty: types[ty].clone(),
            props: props(rng, ("eid", i), spec.mixed),
        });
    }
    (nodes, edges)
}

/// The variants a graph shows, as the coverage tests count them.
#[must_use]
pub(crate) fn variants(spec: &GraphSpec, g: &Graph) -> Vec<&'static str> {
    let (nodes, edges) = g;
    let mut out = vec![match spec.degree {
        Degree::Uniform => "uniform",
        Degree::Zipf => "zipf",
    }];
    if nodes.is_empty() {
        out.push("empty");
    }
    if nodes.iter().any(|n| n.labels.is_empty()) {
        out.push("unlabelled node");
    }
    if nodes.iter().any(|n| n.labels.len() > 1) {
        out.push("multi-label node");
    }
    if edges.iter().any(|e| e.src == e.dst) {
        out.push("self-loop");
    }
    let mut seen = std::collections::BTreeSet::new();
    for e in edges {
        if !seen.insert((e.src, e.dst, e.ty.as_str())) && e.src != e.dst {
            out.push("parallel");
            break;
        }
    }
    if edges
        .iter()
        .any(|e| e.src != e.dst && edges.iter().any(|f| f.src == e.dst && f.dst == e.src))
    {
        out.push("anti-parallel");
    }
    let mixed_types = |els: &mut dyn Iterator<Item = &Vec<(String, Value)>>| {
        let types: std::collections::BTreeSet<String> = els
            .flat_map(|p| p.iter())
            .filter(|(k, _)| k == "mixed")
            .map(|(_, v)| crate::types::lexical::TypeName::of(v).to_string())
            .collect();
        types.len() > 1
    };
    if mixed_types(
        &mut nodes
            .iter()
            .map(|n| &n.props)
            .chain(edges.iter().map(|e| &e.props)),
    ) {
        out.push("mixed-type property");
    }
    if nodes
        .iter()
        .flat_map(|n| &n.labels)
        .any(|l| !LABELS.contains(&l.as_str()) && names::classify(l) != names::NameClass::Plain)
    {
        out.push("generated label");
    }
    out
}

/// Every variant [`variants`] reports.
pub(crate) const VARIANTS: [&str; 10] = [
    "uniform",
    "zipf",
    "empty",
    "unlabelled node",
    "multi-label node",
    "self-loop",
    "parallel",
    "anti-parallel",
    "mixed-type property",
    "generated label",
];
