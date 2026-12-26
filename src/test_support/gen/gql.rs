//! Seeded semantic GQL statements over a known schema, each with its
//! expected effect (TS-30 Generators; rmp #103).
//!
//! The design is Turso's `sql_generation` (Turso @ `1ce6968`, MIT, studied
//! only): a statement is drawn from a context that knows the schema
//! (`ArbitraryFrom<&Table>`, `sql_generation/generation/query.rs`), it is
//! a structured value that prints as text (`Display` of
//! `sql_generation/model/query/*.rs`), and its effect on a model is a
//! separate description that the simulator's `Shadow` trait applies
//! (`testing/simulator/generation/mod.rs:11-23`). Here the text is GQL,
//! values travel as parameters (so every property kind, NaN and the
//! zoned values included, reaches a statement without a literal syntax
//! for it), and the description is [`Effect`], which the graph model of
//! rmp #105 applies and checks.
//!
//! Every node a statement inserts gets a fresh `uid`, and statements
//! address existing nodes by label and `uid`, so the effect of a match is
//! known to a model that tracks `uid`s. Names come from [`super::names`]
//! and are written as delimited identifiers ([`super::names::quote`]).
//! Intended errors carry the GQLSTATUS the binder must report.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::names::{self, quote};
use super::values::{PROPERTY_KINDS, property_value};
use crate::api::Parameters;
use crate::types::Value;

/// The schema statements are drawn over, and the state the generator
/// keeps between statements: the next fresh `uid` and the graphs that a
/// `DROP GRAPH` may name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GqlSchema {
    /// Labels.
    pub(crate) labels: Vec<String>,
    /// Edge types.
    pub(crate) edge_types: Vec<String>,
    /// Property keys other than `uid`.
    pub(crate) keys: Vec<String>,
    /// Graphs of the current schema a `DROP GRAPH` may name.
    pub(crate) graphs: Vec<String>,
    /// The next fresh `uid`.
    pub(crate) next_uid: i64,
    /// The number of graphs created so far, for fresh graph names.
    pub(crate) created: u64,
    /// Whether a value may be a number outside INT64 and FLOAT64, which Bolt
    /// does not carry.
    pub(crate) wide: bool,
}

impl GqlSchema {
    /// Two to four labels, one to three edge types and two to five keys
    /// from [`names::name`] (distinct, and other than `uid`), no graph.
    pub(crate) fn random(rng: &mut ChaCha8Rng) -> GqlSchema {
        let draw = |rng: &mut ChaCha8Rng, n: usize, taken: &[String]| {
            let mut out: Vec<String> = Vec::new();
            while out.len() < n {
                let s = names::name(rng);
                if s != "uid" && !out.contains(&s) && !taken.contains(&s) {
                    out.push(s);
                }
            }
            out
        };
        let n = rng.random_range(2..=4);
        let labels = draw(rng, n, &[]);
        let n = rng.random_range(1..=3);
        let edge_types = draw(rng, n, &[]);
        let n = rng.random_range(2..=5);
        let keys = draw(rng, n, &[]);
        GqlSchema {
            labels,
            edge_types,
            keys,
            graphs: Vec::new(),
            next_uid: 0,
            created: 0,
            wide: true,
        }
    }

    fn uid(&mut self) -> i64 {
        self.next_uid += 1;
        self.next_uid - 1
    }

    /// A `uid` of a node a statement may address: one given out so far,
    /// or a fresh one that matches nothing.
    fn some_uid(&self, rng: &mut ChaCha8Rng) -> i64 {
        rng.random_range(0..=self.next_uid)
    }
}

/// A node an insert creates: its labels and properties, `uid` first.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NewNode {
    pub(crate) labels: Vec<String>,
    pub(crate) props: Vec<(String, Value)>,
}

/// What a read returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    /// One row, column `c`: the number of nodes with `label`.
    CountNodes { label: String },
    /// One row, column `c`: the number of edges of type `ty`.
    CountEdges { ty: String },
    /// One row per edge of type `ty`, column `c`: 1, the length of its group
    /// (GE09).
    EachEdge { ty: String },
    /// One row per node with `label` and `uid`, column `v`: its
    /// property `key` (null when absent).
    Property {
        label: String,
        uid: i64,
        key: String,
    },
    /// One row per node with `label`, column `uid`, in ascending order.
    Uids { label: String },
}

/// The effect of a statement on the graph and the catalog, for a model
/// to apply and check (rmp #105).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Effect {
    /// A read; nothing changes.
    Read(Read),
    /// The nodes are inserted.
    InsertNodes(Vec<NewNode>),
    /// `src` and `dst` are inserted with an edge of type `ty` and
    /// properties `props` from `src` to `dst`.
    InsertEdge {
        src: NewNode,
        ty: String,
        props: Vec<(String, Value)>,
        dst: NewNode,
    },
    /// Property `key` of every node with `label` and `uid` becomes `value`.
    SetProperty {
        label: String,
        uid: i64,
        key: String,
        value: Value,
    },
    /// Property `key` of every node with `label` and `uid` is removed.
    RemoveProperty {
        label: String,
        uid: i64,
        key: String,
    },
    /// Label `new` is added to every node with `label` and `uid`.
    SetLabel {
        label: String,
        uid: i64,
        new: String,
    },
    /// Label `old` is removed from every node with `label` and `uid`.
    RemoveLabel {
        label: String,
        uid: i64,
        old: String,
    },
    /// Every node with `label` and `uid` is deleted, with its edges if
    /// `detach`. Without `detach`, a node that has an edge makes the
    /// statement fail with [`EDGES_STILL_EXIST`] and change nothing: the
    /// model decides, since the generator does not know the edges
    /// (`GraphModel::refusal`).
    DeleteNode {
        label: String,
        uid: i64,
        detach: bool,
    },
    /// Every edge of type `ty` from a node with `label` and `uid` is
    /// deleted; its endpoints stay.
    DeleteEdges { label: String, uid: i64, ty: String },
    /// Graph `name` of the current schema is created, of any type.
    CreateGraph { name: String },
    /// Graph `name` of the current schema is dropped.
    DropGraph { name: String },
    /// The statement fails with this GQLSTATUS and changes nothing.
    Error { code: &'static str },
}

impl Effect {
    /// Its variant, as the coverage tests count it.
    #[must_use]
    pub(crate) fn variant(&self) -> &'static str {
        match self {
            Effect::Read(Read::CountNodes { .. }) => "read: count nodes",
            Effect::Read(Read::CountEdges { .. }) => "read: count edges",
            Effect::Read(Read::EachEdge { .. }) => "read: count of each group",
            Effect::Read(Read::Property { .. }) => "read: property",
            Effect::Read(Read::Uids { .. }) => "read: ordered uids",
            Effect::InsertNodes(_) => "insert nodes",
            Effect::InsertEdge { .. } => "insert edge",
            Effect::SetProperty { .. } => "set property",
            Effect::RemoveProperty { .. } => "remove property",
            Effect::SetLabel { .. } => "set label",
            Effect::RemoveLabel { .. } => "remove label",
            Effect::DeleteNode { detach: false, .. } => "delete node",
            Effect::DeleteNode { detach: true, .. } => "detach delete node",
            Effect::DeleteEdges { .. } => "delete edges",
            Effect::CreateGraph { .. } => "create graph",
            Effect::DropGraph { .. } => "drop graph",
            Effect::Error { code: UNDEFINED } => "error: undefined variable",
            Effect::Error { code: BAD_DATE } => "error: invalid date literal",
            Effect::Error { .. } => "error: duplicate column",
        }
    }
}

/// Every variant [`Effect::variant`] reports.
pub(crate) const VARIANTS: [&str; 19] = [
    "read: count nodes",
    "read: count edges",
    "read: count of each group",
    "read: property",
    "read: ordered uids",
    "insert nodes",
    "insert edge",
    "set property",
    "remove property",
    "set label",
    "remove label",
    "delete node",
    "detach delete node",
    "delete edges",
    "create graph",
    "drop graph",
    "error: undefined variable",
    "error: invalid date literal",
    "error: duplicate column",
];

/// 42002, an undefined variable (`src/query/binder/statements.rs`,
/// `undefined`).
pub(crate) const UNDEFINED: &str = "42002";
/// 22007, a date literal that is not a date (`src/query/binder/expr.rs`,
/// `temporal_literal`).
pub(crate) const BAD_DATE: &str = "22007";
/// 22G05, a temporal component the value's type has not
/// (`src/query/functions.rs`, `component`).
pub(crate) const NO_COMPONENT: &str = "22G05";
/// G1001, edges still exist: a `DELETE` without `DETACH` of a node that
/// has an edge (`src/storage/graph.rs`, `delete_node`).
pub(crate) const EDGES_STILL_EXIST: &str = "G1001";
/// 42000, a result with two columns of one name
/// (`src/query/binder/statements.rs`, `rule`).
pub(crate) const DUPLICATE_COLUMN: &str = "42000";

/// A statement: its text, its parameters and its expected effect.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Statement {
    pub(crate) text: String,
    pub(crate) params: Parameters,
    pub(crate) effect: Effect,
}

/// The statements' parameters: `$p0`, `$p1`, … in order.
struct Params(Parameters);

impl Params {
    fn add(&mut self, v: Value) -> String {
        let name = format!("p{}", self.0.len());
        self.0.insert(name.clone(), v);
        format!("${name}")
    }
}

fn pick<'a>(rng: &mut ChaCha8Rng, xs: &'a [String]) -> &'a String {
    &xs[rng.random_range(0..xs.len())]
}

/// A property value of a kind drawn uniformly ([`property_value`]); without
/// `wide`, none that Bolt lacks.
fn value(rng: &mut ChaCha8Rng, wide: bool) -> Value {
    let k = rng.random_range(0..PROPERTY_KINDS - usize::from(!wide));
    property_value(rng, k)
}

/// A new node: one or two labels, a fresh `uid`, up to three other keys.
fn new_node(rng: &mut ChaCha8Rng, s: &mut GqlSchema) -> NewNode {
    let mut labels = vec![pick(rng, &s.labels).clone()];
    let second = pick(rng, &s.labels).clone();
    if rng.random_bool(0.3) && !labels.contains(&second) {
        labels.push(second);
    }
    let mut props = vec![("uid".to_owned(), Value::Int(s.uid()))];
    for _ in 0..rng.random_range(0..=3) {
        let k = pick(rng, &s.keys).clone();
        if !props.iter().any(|(n, _)| *n == k) {
            props.push((k, value(rng, s.wide)));
        }
    }
    NewNode { labels, props }
}

/// `(v:L&M {k: $p, …})`.
fn node_pattern(var: &str, n: &NewNode, p: &mut Params) -> String {
    let labels: Vec<String> = n.labels.iter().map(|l| quote(l)).collect();
    let props: Vec<String> = n
        .props
        .iter()
        .map(|(k, v)| format!("{}: {}", quote(k), p.add(v.clone())))
        .collect();
    format!("({var}:{} {{{}}})", labels.join("&"), props.join(", "))
}

/// `(props)` of an edge: `{k: $p, …}`, or nothing.
fn edge_props(
    rng: &mut ChaCha8Rng,
    s: &GqlSchema,
    p: &mut Params,
) -> (String, Vec<(String, Value)>) {
    let mut props: Vec<(String, Value)> = Vec::new();
    for _ in 0..rng.random_range(0..=2) {
        let k = pick(rng, &s.keys).clone();
        if !props.iter().any(|(n, _)| *n == k) {
            props.push((k, value(rng, s.wide)));
        }
    }
    if props.is_empty() {
        return (String::new(), props);
    }
    let text: Vec<String> = props
        .iter()
        .map(|(k, v)| format!("{}: {}", quote(k), p.add(v.clone())))
        .collect();
    (format!(" {{{}}}", text.join(", ")), props)
}

/// `MATCH (n:L) WHERE n.uid = $p` for a node a statement addresses.
fn match_node(rng: &mut ChaCha8Rng, s: &GqlSchema, p: &mut Params) -> (String, String, i64) {
    let label = pick(rng, &s.labels).clone();
    let uid = s.some_uid(rng);
    let text = format!(
        "MATCH (n:{}) WHERE n.uid = {}",
        quote(&label),
        p.add(Value::Int(uid))
    );
    (text, label, uid)
}

/// One statement over `s`, which keeps the generator's state: an insert
/// takes fresh `uid`s, a `CREATE GRAPH` adds its graph and a `DROP GRAPH`
/// removes it, as if each statement ran.
pub(crate) fn statement(rng: &mut ChaCha8Rng, s: &mut GqlSchema) -> Statement {
    let mut p = Params(Parameters::new());
    let (text, effect) = match rng.random_range(0..17) {
        0 => {
            let label = pick(rng, &s.labels).clone();
            let l = quote(&label);
            let count = format!("MATCH (n:{l}) RETURN count(n) AS c");
            // The count, or the same count through a value query
            // expression (GQ18, rmp #198), the cardinality of the collected
            // nodes (GF10, GF12, rmp #202; a node is never NULL), or a
            // count after `NEXT` (GQ20, rmp #203).
            let text = match rng.random_range(0..4) {
                0 => count,
                1 => format!("RETURN VALUE {{ {count} }} AS c"),
                2 => format!("MATCH (n:{l}) RETURN CARDINALITY(COLLECT_LIST(n)) AS c"),
                _ => format!("MATCH (n:{l}) RETURN n NEXT RETURN count(n) AS c"),
            };
            (text, Effect::Read(Read::CountNodes { label }))
        }
        1 => {
            let ty = pick(rng, &s.edge_types).clone();
            let t = quote(&ty);
            // The count of the edges of a type, directly or through the
            // path pattern forms that match each edge once (rmp #199–#201):
            // an edge pointing left (G043), a path variable (G004), a
            // quantified edge or path of one iteration (G036, G035, G038,
            // G060; over the group variable of the edge, the count is one
            // of each row, GE09, rmp #569), `ALL` (G015), and `ALL SHORTEST` over one iteration
            // (G017), whose search keeps every edge between two nodes and
            // finds a self-loop as a closed path of one iteration.
            let form = rng.random_range(0..7);
            let text = match form {
                0 => format!("MATCH ()-[e:{t}]->() RETURN count(e) AS c"),
                1 => format!("MATCH ()<-[e:{t}]-() RETURN count(e) AS c"),
                2 => format!("MATCH p = ()-[:{t}]->() RETURN count(p) AS c"),
                3 => format!("MATCH ()-[e:{t}]->{{1}}() RETURN count(e) AS c"),
                4 => format!("MATCH (()-[:{t}]->()){{1,1}} RETURN count(*) AS c"),
                5 => format!("MATCH ALL ()-[e:{t}]->() RETURN count(e) AS c"),
                _ => format!("MATCH ALL SHORTEST ()-[:{t}]->{{1,1}}() RETURN count(*) AS c"),
            };
            let read = if form == 3 {
                Read::EachEdge { ty }
            } else {
                Read::CountEdges { ty }
            };
            (text, Effect::Read(read))
        }
        2 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            let key = pick(rng, &s.keys).clone();
            // Directly, or through a `LET` variable (GQ09, rmp #204).
            let text = if rng.random_bool(0.5) {
                format!("{m} RETURN n.{} AS v", quote(&key))
            } else {
                format!("{m} LET v = n.{} RETURN v", quote(&key))
            };
            (text, Effect::Read(Read::Property { label, uid, key }))
        }
        3 => {
            let label = pick(rng, &s.labels).clone();
            // Sorted after `RETURN`, or after `NEXT YIELD` (GQ20, rmp #203).
            let text = if rng.random_bool(0.5) {
                format!(
                    "MATCH (n:{}) RETURN n.uid AS uid ORDER BY uid",
                    quote(&label)
                )
            } else {
                format!(
                    "MATCH (n:{}) RETURN n.uid AS u NEXT YIELD u AS uid RETURN uid ORDER BY uid",
                    quote(&label)
                )
            };
            (text, Effect::Read(Read::Uids { label }))
        }
        4 => {
            let nodes: Vec<NewNode> = (0..rng.random_range(1..=3))
                .map(|_| new_node(rng, s))
                .collect();
            let patterns: Vec<String> = nodes
                .iter()
                .enumerate()
                .map(|(i, n)| node_pattern(&format!("n{i}"), n, &mut p))
                .collect();
            (
                format!("INSERT {}", patterns.join(", ")),
                Effect::InsertNodes(nodes),
            )
        }
        5 => {
            let (src, dst) = (new_node(rng, s), new_node(rng, s));
            let ty = pick(rng, &s.edge_types).clone();
            let a = node_pattern("a", &src, &mut p);
            let b = node_pattern("b", &dst, &mut p);
            let (props_text, props) = edge_props(rng, s, &mut p);
            // Both arrow directions write the same edge from `src` to `dst`.
            let text = if rng.random_bool(0.5) {
                format!("INSERT {a}-[:{}{props_text}]->{b}", quote(&ty))
            } else {
                format!("INSERT {b}<-[:{}{props_text}]-{a}", quote(&ty))
            };
            (
                text,
                Effect::InsertEdge {
                    src,
                    ty,
                    props,
                    dst,
                },
            )
        }
        6 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            let key = pick(rng, &s.keys).clone();
            let value = value(rng, s.wide);
            (
                format!("{m} SET n.{} = {}", quote(&key), p.add(value.clone())),
                Effect::SetProperty {
                    label,
                    uid,
                    key,
                    value,
                },
            )
        }
        7 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            let key = pick(rng, &s.keys).clone();
            (
                format!("{m} REMOVE n.{}", quote(&key)),
                Effect::RemoveProperty { label, uid, key },
            )
        }
        8 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            // NODETACH is the default; both spellings are drawn.
            let (detach, word) = match rng.random_range(0..3) {
                0 => (true, "DETACH "),
                1 => (false, "NODETACH "),
                _ => (false, ""),
            };
            // The matched node, or the same node as the one row of a
            // correlated value query expression (GD03, rmp #198), once per
            // matched node: several nodes may share a label and a `uid`, and
            // an uncorrelated subquery returning two rows fails with 22000.
            let text = if rng.random_bool(0.5) {
                format!("{m} {word}DELETE n")
            } else {
                format!("{m} {word}DELETE VALUE {{ RETURN n }}")
            };
            (text, Effect::DeleteNode { label, uid, detach })
        }
        9 => {
            let label = pick(rng, &s.labels).clone();
            let ty = pick(rng, &s.edge_types).clone();
            let uid = s.some_uid(rng);
            // `WHERE`, or a `FILTER` statement (GQ08, rmp #204).
            let cond = if rng.random_bool(0.5) {
                "WHERE"
            } else {
                "FILTER"
            };
            (
                format!(
                    "MATCH (n:{})-[e:{}]->() {cond} n.uid = {} DELETE e",
                    quote(&label),
                    quote(&ty),
                    p.add(Value::Int(uid))
                ),
                Effect::DeleteEdges { label, uid, ty },
            )
        }
        15 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            let new = pick(rng, &s.labels).clone();
            // Both spellings of `isOrColon`.
            let sep = if rng.random_bool(0.5) { ":" } else { " IS " };
            (
                format!("{m} SET n{sep}{}", quote(&new)),
                Effect::SetLabel { label, uid, new },
            )
        }
        16 => {
            let (m, label, uid) = match_node(rng, s, &mut p);
            let old = pick(rng, &s.labels).clone();
            let sep = if rng.random_bool(0.5) { ":" } else { " IS " };
            (
                format!("{m} REMOVE n{sep}{}", quote(&old)),
                Effect::RemoveLabel { label, uid, old },
            )
        }
        10 | 11 if !s.graphs.is_empty() && rng.random_bool(0.5) => {
            let i = rng.random_range(0..s.graphs.len());
            let name = s.graphs.remove(i);
            (
                format!("DROP GRAPH {}", quote(&name)),
                Effect::DropGraph { name },
            )
        }
        10 | 11 => {
            s.created += 1;
            let name = format!("g{}", s.created);
            s.graphs.push(name.clone());
            (
                format!("CREATE GRAPH {} ANY", quote(&name)),
                Effect::CreateGraph { name },
            )
        }
        12 => {
            let label = pick(rng, &s.labels).clone();
            (
                format!("MATCH (n:{}) RETURN m AS v", quote(&label)),
                Effect::Error { code: UNDEFINED },
            )
        }
        13 if rng.random_bool(0.5) => {
            // A component a date has not (rmp #205), of a date built from
            // epoch milliseconds or written as a literal.
            let date = if rng.random_bool(0.5) {
                format!(
                    "DATE({{epochMillis: {}}})",
                    p.add(Value::Int(
                        rng.random_range(-10_000_000_000_000..10_000_000_000_000)
                    ))
                )
            } else {
                "DATE '2026-02-28'".to_string()
            };
            // Delimited: MINUTE and SECOND are reserved words, and the
            // parser takes only an identifier after a dot.
            let part = ["hour", "minute", "second", "epochMillis", "timezone"];
            (
                format!(
                    "RETURN ({date}).`{}` AS v",
                    part[rng.random_range(0..part.len())]
                ),
                Effect::Error { code: NO_COMPONENT },
            )
        }
        13 => {
            let bad = ["2026-02-30", "2026-13-01", "20x6-01-01", "2026-00-10"];
            (
                format!("RETURN DATE '{}' AS d", bad[rng.random_range(0..bad.len())]),
                Effect::Error { code: BAD_DATE },
            )
        }
        _ => {
            let key = pick(rng, &s.keys).clone();
            (
                format!("RETURN 1 AS {k}, 2 AS {k}", k = quote(&key)),
                Effect::Error {
                    code: DUPLICATE_COLUMN,
                },
            )
        }
    };
    Statement {
        text,
        params: p.0,
        effect,
    }
}
