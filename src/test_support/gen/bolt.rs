//! Seeded generators of what a Bolt connection carries (TS-22; rmp #511):
//! values with the PackStream bytes a peer may send for them, divisions of
//! messages into chunks, and malformed messages. The endpoints' tests
//! reuse them.
//!
//! The bytes are written here from the specification
//! (<https://neo4j.com/docs/bolt/current/packstream/> and
//! `bolt/structure-semantics/`, read 2026-12-24), not by the encoder of
//! `src/bolt/`, so that a mistake of the encoder is not repeated. A size or
//! an integer is written in any form that holds it, not only the shortest.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::values;
use crate::bolt::Version;
use crate::bolt::value::{
    Contents, Data, Edge, EdgeContent, Node, NodeContent, Path, PathStep, Unsupported, Vector,
};
use crate::sync::Arc;
use crate::types::Value;

/// The variants [`sent`] produces, as [`variants`] names them.
pub(crate) const VARIANTS: &[&str] = &[
    "value",
    "list",
    "map",
    "node",
    "edge",
    "path",
    "uuid",
    "vector",
    "unsupported",
];

/// The variants of `d`, its elements included.
pub(crate) fn variants(d: &Data, cov: &mut super::Coverage) {
    let of = |props: &[(Arc<str>, Data)], cov: &mut super::Coverage| {
        props.iter().for_each(|(_, d)| variants(d, cov));
    };
    match d {
        Data::Value(_) => cov.add("value"),
        Data::List(l) => {
            cov.add("list");
            l.iter().for_each(|d| variants(d, cov));
        }
        Data::Map(m) => {
            cov.add("map");
            of(m, cov);
        }
        Data::Node(n) => {
            cov.add("node");
            of(&n.properties, cov);
        }
        Data::Edge(e) => {
            cov.add("edge");
            of(&e.properties, cov);
        }
        Data::Path(_) => cov.add("path"),
        Data::Uuid(_) => cov.add("uuid"),
        Data::Vector(_) => cov.add("vector"),
        Data::Unsupported(_) => cov.add("unsupported"),
    }
}

/// A version of [`Version::SUPPORTED`].
pub(crate) fn version(rng: &mut ChaCha8Rng) -> Version {
    Version::SUPPORTED[rng.random_range(0..Version::SUPPORTED.len())]
}

/// Appends integer `v` in a form drawn from those that hold it.
fn int(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, v: i64) {
    let least = match v {
        -16..=127 => 0,
        -128..=-17 => 1,
        -32_768..=32_767 => 2,
        -2_147_483_648..=2_147_483_647 => 3,
        _ => 4,
    };
    match rng.random_range(least..=4) {
        0 => out.push(v as u8),
        1 => out.extend([0xC8, v as u8]),
        2 => {
            out.push(0xC9);
            out.extend((v as i16).to_be_bytes());
        }
        3 => {
            out.push(0xCA);
            out.extend((v as i32).to_be_bytes());
        }
        _ => {
            out.push(0xCB);
            out.extend(v.to_be_bytes());
        }
    }
}

/// Appends a size: in the marker `tiny`, or after `wide` or one of the two
/// markers that follow it.
fn size(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, tiny: Option<u8>, wide: u8, n: usize) {
    let least = match n {
        0..=15 if tiny.is_some() => 0,
        0..=255 => 1,
        256..=65_535 => 2,
        _ => 3,
    };
    match rng.random_range(least..=3) {
        0 => out.push(tiny.expect("checked") | n as u8),
        1 => out.extend([wide, n as u8]),
        2 => {
            out.push(wide + 1);
            out.extend((n as u16).to_be_bytes());
        }
        _ => {
            out.push(wide + 2);
            out.extend((n as u32).to_be_bytes());
        }
    }
}

fn string(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, s: &str) {
    size(rng, out, Some(0x80), 0xD0, s.len());
    out.extend(s.as_bytes());
}

fn bytes(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, b: &[u8]) {
    size(rng, out, None, 0xCC, b.len());
    out.extend(b);
}

fn list(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, n: usize) {
    size(rng, out, Some(0x90), 0xD4, n);
}

fn text(rng: &mut ChaCha8Rng) -> Arc<str> {
    let long = "x".repeat(rng.random_range(16..300));
    Arc::from(["", "a", "é", "𝄞", "name", "\0", &long][rng.random_range(0..7)])
}

/// A value without structures, with its bytes; it nests at most `left`
/// levels.
fn plain(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, left: u32) -> Value {
    match rng.random_range(0..if left == 0 { 6 } else { 8 }) {
        0 => {
            out.push(0xC0);
            Value::Null
        }
        1 => {
            let b = rng.random();
            out.push(if b { 0xC3 } else { 0xC2 });
            Value::Bool(b)
        }
        2 => {
            let v = rng.random::<i64>() >> rng.random_range(0..64);
            int(rng, out, v);
            Value::Int(v)
        }
        3 => {
            let v: f64 = [0.0, -0.0, 1.5, f64::INFINITY, rng.random()][rng.random_range(0..5)];
            out.push(0xC1);
            out.extend(v.to_be_bytes());
            Value::Float(v)
        }
        4 => {
            let s = text(rng);
            string(rng, out, &s);
            Value::String(s)
        }
        5 => {
            let b: Vec<u8> = (0..rng.random_range(0..300))
                .map(|_| rng.random())
                .collect();
            bytes(rng, out, &b);
            Value::Bytes(b.into())
        }
        6 => {
            let n = rng.random_range(0..20);
            list(rng, out, n);
            Value::List((0..n).map(|_| plain(rng, out, left - 1)).collect())
        }
        _ => {
            let n = rng.random_range(0..20);
            size(rng, out, Some(0xA0), 0xD8, n);
            let field = |i| {
                let name: Arc<str> = Arc::from(format!("k{i}"));
                string(rng, out, &name);
                (name, plain(rng, out, left - 1))
            };
            Value::Record((0..n).map(field).collect())
        }
    }
}

fn properties(
    rng: &mut ChaCha8Rng,
    out: &mut Vec<u8>,
    version: Version,
    left: u32,
) -> Vec<(Arc<str>, Data)> {
    let n = rng.random_range(0..4);
    size(rng, out, Some(0xA0), 0xD8, n);
    let field = |i| {
        let name: Arc<str> = Arc::from(format!("p{i}"));
        string(rng, out, &name);
        (name, sent(rng, out, version, left))
    };
    (0..n).map(field).collect()
}

fn node(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, version: Version, id: i64) -> Node {
    out.extend([0xB4, 0x4E]);
    int(rng, out, id);
    let n = rng.random_range(0..3);
    list(rng, out, n);
    let mut labels = Vec::new();
    for _ in 0..n {
        let l = text(rng);
        string(rng, out, &l);
        labels.push(l);
    }
    let properties = properties(rng, out, version, 0);
    let element_id: Arc<str> = Arc::from(format!("4:x:{id}"));
    string(rng, out, &element_id);
    Node {
        id,
        element_id,
        labels,
        properties,
    }
}

/// A value that a server of `version` may send, with its bytes; lists and
/// dictionaries nest at most `left` levels.
pub(crate) fn sent(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, version: Version, left: u32) -> Data {
    // The last two kinds need 6.0, and the last 6.1.
    let kinds = 6 + 2 * u32::from(version.has_vector()) + u32::from(version.has_uuid());
    match rng.random_range(if left == 0 { 5 } else { 0 }..kinds) {
        0 => {
            // A list with a UUID, a vector or an element is a `Data::List`.
            let n = rng.random_range(1..20);
            list(rng, out, n);
            let all: Vec<Data> = (0..n).map(|_| sent(rng, out, version, left - 1)).collect();
            joined(all)
        }
        1 => {
            let all = properties(rng, out, version, left - 1);
            joined_map(all)
        }
        2 => {
            let id = rng.random_range(0..1000);
            Data::Node(Box::new(node(rng, out, version, id)))
        }
        3 => {
            let (id, start, end) = (rng.random_range(0..1000), 3i64, 400i64);
            out.extend([0xB8, 0x52]);
            for i in [id, start, end] {
                int(rng, out, i);
            }
            string(rng, out, "KNOWS");
            let properties = properties(rng, out, version, 0);
            for s in ["5:x", "4:s", "4:e"] {
                string(rng, out, s);
            }
            Data::Edge(Box::new(Edge {
                id,
                element_id: Arc::from("5:x"),
                kind: Arc::from("KNOWS"),
                properties,
                start: (start, Arc::from("4:s")),
                end: (end, Arc::from("4:e")),
            }))
        }
        4 => path(rng, out, version),
        5 => Data::Value(plain(rng, out, left)),
        6 => {
            let n = rng.random_range(0..5);
            let (kind, v) = match rng.random_range(0..6) {
                0 => (0xC8, Vector::Int8((0..n).map(|_| rng.random()).collect())),
                1 => (0xC9, Vector::Int16((0..n).map(|_| rng.random()).collect())),
                2 => (0xCA, Vector::Int32((0..n).map(|_| rng.random()).collect())),
                3 => (0xCB, Vector::Int64((0..n).map(|_| rng.random()).collect())),
                4 => (
                    0xC6,
                    Vector::Float32((0..n).map(|_| rng.random()).collect()),
                ),
                _ => (
                    0xC1,
                    Vector::Float64((0..n).map(|_| rng.random()).collect()),
                ),
            };
            let data: Vec<u8> = match &v {
                Vector::Int8(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
                Vector::Int16(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
                Vector::Int32(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
                Vector::Int64(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
                Vector::Float32(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
                Vector::Float64(v) => v.iter().flat_map(|x| x.to_be_bytes()).collect(),
            };
            out.extend([0xB2, 0x56]);
            bytes(rng, out, &[kind]);
            bytes(rng, out, &data);
            Data::Vector(v)
        }
        7 => {
            let message = rng.random_bool(0.5).then(|| text(rng));
            out.extend([0xB4, 0x3F]);
            string(rng, out, "QuantumFloat");
            int(rng, out, 42);
            int(rng, out, 21);
            size(rng, out, Some(0xA0), 0xD8, usize::from(message.is_some()));
            if let Some(m) = &message {
                string(rng, out, "message");
                string(rng, out, m);
            }
            Data::Unsupported(Box::new(Unsupported {
                name: Arc::from("QuantumFloat"),
                minimum: (42, 21),
                message,
            }))
        }
        _ => {
            let u: [u8; 16] = rng.random();
            out.push(0xE0);
            out.extend(u);
            Data::Uuid(u)
        }
    }
}

/// `all` as the decoder returns it: a value when each element is one.
fn joined(all: Vec<Data>) -> Data {
    let one = |d: &Data| match d {
        Data::Value(v) => Some(v.clone()),
        _ => None,
    };
    match all.iter().map(one).collect::<Option<Vec<Value>>>() {
        Some(values) => Data::Value(Value::List(values.into())),
        None => Data::List(all),
    }
}

fn joined_map(all: Vec<(Arc<str>, Data)>) -> Data {
    let one = |(k, d): &(Arc<str>, Data)| match d {
        Data::Value(v) => Some((Arc::clone(k), v.clone())),
        _ => None,
    };
    match all.iter().map(one).collect::<Option<Vec<_>>>() {
        Some(fields) => Data::Value(Value::Record(fields.into())),
        None => Data::Map(all),
    }
}

/// A walk over a ring of at most three nodes, whose edge `i` goes from
/// node `i` to the next, in either direction.
fn path(rng: &mut ChaCha8Rng, out: &mut Vec<u8>, version: Version) -> Data {
    let n = rng.random_range(1..4usize);
    out.extend([0xB3, 0x50]);
    list(rng, out, n);
    let nodes: Vec<Node> = (0..n).map(|i| node(rng, out, version, i as i64)).collect();
    let mut edges = Vec::new();
    list(rng, out, n);
    for (i, start) in nodes.iter().enumerate() {
        let id = 100 + i as i64;
        out.extend([0xB4, 0x72]);
        int(rng, out, id);
        string(rng, out, "R");
        let properties = properties(rng, out, version, 0);
        string(rng, out, "5:r");
        let end = &nodes[(i + 1) % n];
        edges.push(Edge {
            id,
            element_id: Arc::from("5:r"),
            kind: Arc::from("R"),
            properties,
            start: (start.id, Arc::clone(&start.element_id)),
            end: (end.id, Arc::clone(&end.element_id)),
        });
    }
    let mut steps = Vec::new();
    let mut at = 0;
    for _ in 0..rng.random_range(0..12) {
        let forward = rng.random();
        let to = (at + if forward { 1 } else { n - 1 }) % n;
        let edge = if forward { at } else { to };
        steps.push(PathStep {
            edge,
            forward,
            node: to,
        });
        at = to;
    }
    // An edge that no step passes has no end nodes.
    for (i, e) in edges.iter_mut().enumerate() {
        if !steps.iter().any(|s| s.edge == i) {
            e.start = (-1, Arc::from(""));
            e.end = (-1, Arc::from(""));
        }
    }
    list(rng, out, 2 * steps.len());
    for s in &steps {
        let index = s.edge as i64 + 1;
        int(rng, out, if s.forward { index } else { -index });
        int(rng, out, s.node as i64);
    }
    Data::Path(Box::new(Path {
        nodes,
        edges,
        steps,
    }))
}

/// `message` as chunks of random sizes, after up to two no-ops, with the
/// end of the message.
pub(crate) fn chunks(rng: &mut ChaCha8Rng, message: &[u8], out: &mut Vec<u8>) {
    for _ in 0..rng.random_range(0..3) {
        out.extend([0, 0]);
    }
    let most = [1, 7, 300, 0xFFFF][rng.random_range(0..4)];
    let mut rest = message;
    while !rest.is_empty() {
        let n = rng.random_range(1..=most.min(rest.len()));
        out.extend((n as u16).to_be_bytes());
        out.extend(&rest[..n]);
        rest = &rest[n..];
    }
    out.extend([0, 0]);
}

/// Changes `message`, at least one byte long, into one that is likely, but
/// not certain, to be malformed: cut short, with a byte changed, with a
/// reserved marker or a huge size in it, or with bytes after its end.
pub(crate) fn damage(rng: &mut ChaCha8Rng, message: &mut Vec<u8>) {
    let at = rng.random_range(0..message.len());
    match rng.random_range(0..5) {
        0 => message.truncate(at),
        1 => message[at] = rng.random(),
        2 => {
            message[at] =
                [0xC4, 0xCF, 0xD3, 0xD7, 0xDB, 0xDC, 0xDF, 0xE1, 0xEF][rng.random_range(0..9)]
        }
        3 => {
            let head = [0xCE, 0xD2, 0xD6, 0xDA][rng.random_range(0..4)];
            let n = [0x7FFF_FFFFu32, u32::MAX, 0x0100_0000][rng.random_range(0..3)];
            message.truncate(at);
            message.push(head);
            message.extend(n.to_be_bytes());
        }
        _ => message.extend((0..rng.random_range(1..5)).map(|_| rng.random::<u8>())),
    }
}

/// The elements of a small graph, some of them deleted, for the values of
/// [`values::random_value`], whose nodes are 0 to 3 and edges 0 to 6.
#[derive(Debug)]
pub(crate) struct Elements {
    nodes: Vec<Option<(Vec<Arc<str>>, Fields)>>,
    edges: Vec<Option<(u64, u64, Fields)>>,
}

type Fields = Vec<(Arc<str>, Value)>;

impl Elements {
    /// Random elements.
    pub(crate) fn new(rng: &mut ChaCha8Rng) -> Elements {
        fn fields(rng: &mut ChaCha8Rng) -> Fields {
            let n = rng.random_range(0..3);
            (0..n)
                .map(|i| {
                    (
                        Arc::from(format!("p{i}")),
                        values::mixed_property_value(rng),
                    )
                })
                .collect()
        }
        let nodes = (0..8)
            .map(|_| {
                let labels = [&[][..], &["A"], &["A", "B"]][rng.random_range(0..3)];
                let labels = labels.iter().map(|l| Arc::from(*l)).collect();
                rng.random_bool(0.8).then(|| (labels, fields(rng)))
            })
            .collect();
        let edges = (0..8)
            .map(|_| {
                let (start, end) = (rng.random_range(0..4), rng.random_range(0..4));
                rng.random_bool(0.8).then(|| (start, end, fields(rng)))
            })
            .collect();
        Elements { nodes, edges }
    }
}

impl Contents for Elements {
    fn node(&self, id: u64) -> Option<NodeContent<'_>> {
        let (labels, properties) = self.nodes[id as usize].as_ref()?;
        Some(NodeContent { labels, properties })
    }

    fn edge(&self, id: u64) -> Option<EdgeContent<'_>> {
        let (start, end, properties) = self.edges[id as usize].as_ref()?;
        Some(EdgeContent {
            kind: "T",
            start: *start,
            end: *end,
            properties,
        })
    }
}
