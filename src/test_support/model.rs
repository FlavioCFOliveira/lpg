//! The graph model of the workload driver and the database state of the
//! check on close (TS-30 Test framework, Workload driver; rmp #105).
//!
//! [`GraphModel`] is the reference the workload driver checks lpg
//! against: an in-memory graph per graph path, with labels, edge types,
//! properties, and the indexes and constraints created through the API.
//! It applies the GQL semantics of each generated statement (the
//! [`Effect`] of [`super::r#gen::gql`]) and answers its reads. It plays
//! the role of the model of Lucene's `RandomIndexWriter` tests, which
//! check every reader against the documents they added
//! (`index/RandomIndexWriter.java`, `util/TestUtil.assertReaderEquals`;
//! Lucene @ `3d903e3`, Apache-2.0), and of the shadow state of Turso's
//! simulator, to which each interaction applies its effect and whose
//! properties are checked against the database
//! (`testing/simulator/model/`, `generation/property.rs`; Turso @
//! `1ce6968`, MIT, studied only).
//!
//! Nodes of the model are keyed by their `uid` property: every node the
//! generators create has a distinct one per graph (statements take fresh
//! `uid`s, imported graphs number their nodes), so a database read maps to
//! the model without its element identifiers, which a restore or an import
//! renumbers. Edges are a multiset of (source `uid`, type, properties,
//! target `uid`).
//!
//! [`DbState`] is everything a snapshot of a database shows, keyed by
//! element and catalog identifiers: the check on close compares the state
//! of one database before and after a crash, where the identifiers stay.
//! Property values compare bit for bit ([`bit_eq`]: floats by their bits,
//! any NaN equal to any NaN).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::r#gen::gql::{EDGES_STILL_EXIST, Effect, NewNode, Read};
use crate::catalog::{Kind, ROOT};
use crate::index::{Entity, SchemaKind};
use crate::storage::engine::Engine;
use crate::test_support::generator::{GenEdge, GenNode};
use crate::tx::Isolation;
use crate::types::Value;
use crate::types::lexical::bit_eq;

/// The path of the default graph (`crate::catalog::DEFAULT_SCHEMA` and
/// `DEFAULT_GRAPH`).
pub(crate) const DEFAULT_GRAPH_PATH: &str = "/public/lpg";

/// The path of graph `name` of the default schema.
#[must_use]
pub(crate) fn graph_path(name: &str) -> String {
    format!("/{}/{name}", crate::catalog::DEFAULT_SCHEMA)
}

/// A sort key of a value that equal values ([`bit_eq`]) share: floats and
/// point coordinates by their bits, NaN as one value.
fn canon(v: &Value, out: &mut String) {
    let float = |x: f64, out: &mut String| {
        if x.is_nan() {
            out.push_str("NaN");
        } else {
            let _ = write!(out, "{:016x}", x.to_bits());
        }
    };
    match v {
        Value::Float(x) => {
            out.push('F');
            float(*x, out);
        }
        Value::Point(p) => {
            let _ = write!(out, "P{:?}", p.srid());
            for c in p.coords() {
                out.push(',');
                float(*c, out);
            }
        }
        Value::List(l) => {
            out.push('[');
            for x in l.iter() {
                canon(x, out);
                out.push(',');
            }
            out.push(']');
        }
        Value::Record(r) => {
            out.push('{');
            for (k, x) in r.iter() {
                let _ = write!(out, "{k:?}:");
                canon(x, out);
                out.push(',');
            }
            out.push('}');
        }
        other => {
            let _ = write!(out, "{other:?}");
        }
    }
}

fn same_props(a: &BTreeMap<String, Value>, b: &BTreeMap<String, Value>) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0 && bit_eq(x.1, y.1))
}

/// Two rows of values are equal value by value ([`bit_eq`]).
#[must_use]
pub(crate) fn same_rows(a: &[Vec<Value>], b: &[Vec<Value>]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.len() == y.len() && x.iter().zip(y).all(|(p, q)| bit_eq(p, q)))
}

/// A node of the model: its labels and properties, `uid` included.
#[derive(Debug, Clone)]
pub(crate) struct ModelNode {
    pub(crate) labels: BTreeSet<String>,
    pub(crate) props: BTreeMap<String, Value>,
}

/// An edge of the model, by the `uid`s of its endpoints.
#[derive(Debug, Clone)]
pub(crate) struct ModelEdge {
    pub(crate) src: i64,
    pub(crate) ty: String,
    pub(crate) props: BTreeMap<String, Value>,
    pub(crate) dst: i64,
}

impl ModelEdge {
    fn key(&self) -> String {
        let mut k = format!("{}|{}|{:?}|", self.src, self.dst, self.ty);
        for (name, v) in &self.props {
            let _ = write!(k, "{name:?}=");
            canon(v, &mut k);
            k.push(';');
        }
        k
    }
}

/// One graph of the model.
#[derive(Debug, Clone, Default)]
pub(crate) struct ModelGraph {
    /// Nodes by `uid`.
    pub(crate) nodes: BTreeMap<i64, ModelNode>,
    /// Edges, in no order.
    pub(crate) edges: Vec<ModelEdge>,
}

fn props_map(p: &[(String, Value)]) -> BTreeMap<String, Value> {
    p.iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn uid_of(props: &BTreeMap<String, Value>) -> Option<i64> {
    match props.get("uid") {
        Some(Value::Int(u)) => Some(*u),
        _ => None,
    }
}

impl ModelGraph {
    /// The graph a generator made ([`super::r#gen::graph::graph`]): node
    /// `i` has `uid` `i`.
    #[must_use]
    pub(crate) fn generated(nodes: &[GenNode], edges: &[GenEdge]) -> ModelGraph {
        let mut g = ModelGraph::default();
        for (i, n) in nodes.iter().enumerate() {
            g.nodes.insert(
                i as i64,
                ModelNode {
                    labels: n.labels.iter().cloned().collect(),
                    props: props_map(&n.props),
                },
            );
        }
        for e in edges {
            g.edges.push(ModelEdge {
                src: e.src as i64,
                ty: e.ty.clone(),
                props: props_map(&e.props),
                dst: e.dst as i64,
            });
        }
        g
    }

    fn insert(&mut self, n: &NewNode) -> i64 {
        let props = props_map(&n.props);
        let uid = uid_of(&props).expect("a generated node has an integer uid");
        self.nodes.insert(
            uid,
            ModelNode {
                labels: n.labels.iter().cloned().collect(),
                props,
            },
        );
        uid
    }

    /// The nodes with `label` and `uid`.
    fn matching(&mut self, label: &str, uid: i64) -> impl Iterator<Item = &mut ModelNode> {
        self.nodes
            .get_mut(&uid)
            .filter(|n| n.labels.contains(label))
            .into_iter()
    }

    /// The first difference between `self` (expected) and `got`, if any.
    fn diff(&self, got: &ModelGraph) -> Option<String> {
        let (a, b): (BTreeSet<&i64>, BTreeSet<&i64>) =
            (self.nodes.keys().collect(), got.nodes.keys().collect());
        if a != b {
            let missing: Vec<_> = a.difference(&b).collect();
            let extra: Vec<_> = b.difference(&a).collect();
            return Some(format!(
                "node uids differ: missing {missing:?}, unexpected {extra:?}"
            ));
        }
        for (uid, n) in &self.nodes {
            let m = &got.nodes[uid];
            if n.labels != m.labels {
                return Some(format!(
                    "node uid {uid}: labels {:?}, expected {:?}",
                    m.labels, n.labels
                ));
            }
            if !same_props(&n.props, &m.props) {
                return Some(format!(
                    "node uid {uid}: properties {:?}, expected {:?}",
                    m.props, n.props
                ));
            }
        }
        let mut x: Vec<(String, &ModelEdge)> = self.edges.iter().map(|e| (e.key(), e)).collect();
        let mut y: Vec<(String, &ModelEdge)> = got.edges.iter().map(|e| (e.key(), e)).collect();
        x.sort_by(|p, q| p.0.cmp(&q.0));
        y.sort_by(|p, q| p.0.cmp(&q.0));
        if x.len() != y.len() {
            return Some(format!("{} edges, expected {}", y.len(), x.len()));
        }
        for ((_, e), (_, f)) in x.iter().zip(&y) {
            if e.src != f.src || e.dst != f.dst || e.ty != f.ty || !same_props(&e.props, &f.props) {
                return Some(format!("edge {f:?}, expected {e:?}"));
            }
        }
        None
    }
}

/// An index or constraint of the model, created through the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelDef {
    /// The path of its graph.
    pub(crate) graph: String,
    /// `Range`, `Point`, `Unique`, `Exists`, `NodeKey` or `Type`.
    pub(crate) kind: String,
    pub(crate) entity: Entity,
    /// The label or edge type.
    pub(crate) label: String,
    pub(crate) props: Vec<String>,
}

/// The reference graph state of the workload driver: graphs by path, and
/// the indexes and constraints by identifier. Lookup indexes and the
/// indexes a constraint owns are not modelled: the catalog makes them, not
/// a statement.
#[derive(Debug, Clone)]
pub(crate) struct GraphModel {
    pub(crate) graphs: BTreeMap<String, ModelGraph>,
    pub(crate) schema: BTreeMap<u64, ModelDef>,
}

impl Default for GraphModel {
    fn default() -> GraphModel {
        GraphModel::new()
    }
}

impl GraphModel {
    /// A new database: the empty default graph.
    #[must_use]
    pub(crate) fn new() -> GraphModel {
        GraphModel {
            graphs: [(DEFAULT_GRAPH_PATH.to_owned(), ModelGraph::default())].into(),
            schema: BTreeMap::new(),
        }
    }

    fn graph(&mut self, path: &str) -> &mut ModelGraph {
        self.graphs
            .get_mut(path)
            .unwrap_or_else(|| panic!("the model has no graph {path}"))
    }

    /// Applies the effect of a statement that ran in graph `path` and
    /// succeeded (a read or an error changes nothing).
    pub(crate) fn apply(&mut self, path: &str, effect: &Effect) {
        match effect {
            Effect::Read(_) | Effect::Error { .. } => {}
            Effect::InsertNodes(nodes) => {
                let g = self.graph(path);
                for n in nodes {
                    g.insert(n);
                }
            }
            Effect::InsertEdge {
                src,
                ty,
                props,
                dst,
            } => {
                let g = self.graph(path);
                let (s, d) = (g.insert(src), g.insert(dst));
                g.edges.push(ModelEdge {
                    src: s,
                    ty: ty.clone(),
                    props: props_map(props),
                    dst: d,
                });
            }
            Effect::SetProperty {
                label,
                uid,
                key,
                value,
            } => {
                for n in self.graph(path).matching(label, *uid) {
                    if value.is_null() {
                        n.props.remove(key);
                    } else {
                        n.props.insert(key.clone(), value.clone());
                    }
                }
            }
            Effect::RemoveProperty { label, uid, key } => {
                for n in self.graph(path).matching(label, *uid) {
                    n.props.remove(key);
                }
            }
            Effect::SetLabel { label, uid, new } => {
                for n in self.graph(path).matching(label, *uid) {
                    n.labels.insert(new.clone());
                }
            }
            Effect::RemoveLabel { label, uid, old } => {
                for n in self.graph(path).matching(label, *uid) {
                    n.labels.remove(old);
                }
            }
            Effect::DeleteNode { label, uid, .. } => {
                // A refused delete never reaches `apply` (`refusal`), so
                // the node's edges go with it.
                let g = self.graph(path);
                if g.matching(label, *uid).next().is_some() {
                    g.nodes.remove(uid);
                    g.edges.retain(|e| e.src != *uid && e.dst != *uid);
                }
            }
            Effect::DeleteEdges { label, uid, ty } => {
                let g = self.graph(path);
                if g.matching(label, *uid).next().is_some() {
                    g.edges.retain(|e| !(e.src == *uid && e.ty == *ty));
                }
            }
            Effect::CreateGraph { name } => {
                self.graphs.insert(graph_path(name), ModelGraph::default());
            }
            Effect::DropGraph { name } => {
                let p = graph_path(name);
                self.graphs.remove(&p);
                self.schema.retain(|_, d| d.graph != p);
            }
        }
    }

    /// The GQLSTATUS with which a statement of `effect` in graph `path`
    /// must fail given the model's state, if any: a `DELETE` without
    /// `DETACH` of a node that has an edge fails with G1001 (ISO 13.5).
    #[must_use]
    pub(crate) fn refusal(&self, path: &str, effect: &Effect) -> Option<&'static str> {
        match effect {
            Effect::DeleteNode {
                label,
                uid,
                detach: false,
            } => {
                let g = self.graphs.get(path)?;
                let matched = g.nodes.get(uid).is_some_and(|n| n.labels.contains(label));
                (matched && g.edges.iter().any(|e| e.src == *uid || e.dst == *uid))
                    .then_some(EDGES_STILL_EXIST)
            }
            _ => None,
        }
    }

    /// The rows read `r` returns in graph `path`, in the statement's
    /// order (`Uids` ascending; the others have at most one row, or one
    /// row per matching node, of which there is at most one).
    #[must_use]
    pub(crate) fn answer(&self, path: &str, r: &Read) -> Vec<Vec<Value>> {
        let g = &self.graphs[path];
        match r {
            Read::CountNodes { label } => {
                let n = g
                    .nodes
                    .values()
                    .filter(|n| n.labels.contains(label))
                    .count();
                vec![vec![Value::Int(n as i64)]]
            }
            Read::CountEdges { ty } => {
                let n = g.edges.iter().filter(|e| e.ty == *ty).count();
                vec![vec![Value::Int(n as i64)]]
            }
            Read::EachEdge { ty } => {
                let n = g.edges.iter().filter(|e| e.ty == *ty).count();
                vec![vec![Value::Int(1)]; n]
            }
            Read::Property { label, uid, key } => g
                .nodes
                .get(uid)
                .filter(|n| n.labels.contains(label))
                .map(|n| vec![n.props.get(key).cloned().unwrap_or(Value::Null)])
                .into_iter()
                .collect(),
            Read::Uids { label } => g
                .nodes
                .iter()
                .filter(|(_, n)| n.labels.contains(label))
                .map(|(u, _)| vec![Value::Int(*u)])
                .collect(),
        }
    }

    /// The first difference between `self` (expected) and `got`, if any.
    #[must_use]
    pub(crate) fn diff(&self, got: &GraphModel) -> Option<String> {
        let (a, b): (Vec<&String>, Vec<&String>) =
            (self.graphs.keys().collect(), got.graphs.keys().collect());
        if a != b {
            return Some(format!("graphs {b:?}, expected {a:?}"));
        }
        for (path, g) in &self.graphs {
            if let Some(d) = g.diff(&got.graphs[path]) {
                return Some(format!("graph {path}: {d}"));
            }
        }
        if self.schema != got.schema {
            return Some(format!(
                "indexes and constraints {:?}, expected {:?}",
                got.schema, self.schema
            ));
        }
        None
    }

    /// The model of what a snapshot of `e` shows ([`DbState::read`]).
    ///
    /// # Errors
    ///
    /// A message if the database cannot be read, or a node has no integer
    /// `uid` or shares it with another node of its graph.
    pub(crate) fn observe(e: &Engine) -> Result<GraphModel, String> {
        DbState::read(e)?.model()
    }
}

/// An index or constraint as the catalog holds it, with names for its
/// tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DefRow {
    pub(crate) id: u64,
    pub(crate) graph: String,
    pub(crate) kind: SchemaKind,
    pub(crate) entity: Entity,
    pub(crate) label: String,
    pub(crate) props: Vec<String>,
    /// Its owning constraint or owned index, 0 for none.
    pub(crate) link: u64,
}

/// A node as a snapshot shows it: identifier, sorted labels, properties
/// sorted by key.
pub(crate) type NodeRow = (u64, Vec<String>, Vec<(String, Value)>);
/// An edge: identifier, endpoints, type, properties sorted by key, and whether
/// it is directed. The endpoints of an undirected edge are as its record holds
/// them.
pub(crate) type EdgeRow = (u64, u64, u64, String, Vec<(String, Value)>, bool);

/// Everything one snapshot of a database shows: the catalog objects, the
/// index and constraint definitions (without their build state, which a
/// reopen may advance) and every graph's nodes and edges.
#[derive(Debug, Clone)]
pub(crate) struct DbState {
    /// `(id, parent, name, kind, owner)` of each catalog object.
    pub(crate) objects: Vec<(u64, u64, String, Kind, String)>,
    pub(crate) schema: Vec<DefRow>,
    /// Nodes and edges by graph path.
    pub(crate) graphs: BTreeMap<String, (Vec<NodeRow>, Vec<EdgeRow>)>,
}

fn same_list(a: &[(String, Value)], b: &[(String, Value)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.0 == y.0 && bit_eq(&x.1, &y.1))
}

impl DbState {
    /// Reads one snapshot of `e`.
    ///
    /// # Errors
    ///
    /// A message naming the read that failed.
    pub(crate) fn read(e: &Engine) -> Result<DbState, String> {
        let objects: Vec<(u64, u64, String, Kind, String)> = e
            .core()
            .catalog
            .objects()
            .values()
            .map(|o| (o.id, o.parent, o.name.clone(), o.kind, o.owner.clone()))
            .collect();
        let path = |id: u64| -> String {
            let mut parts = Vec::new();
            let mut at = id;
            while at != ROOT {
                let Some(o) = objects.iter().find(|o| o.0 == at) else {
                    return format!("<unknown object {id}>");
                };
                parts.push(o.2.clone());
                // Damage can make an object its own ancestor.
                if parts.len() > objects.len() {
                    return format!("<cycle of parents at {id}>");
                }
                at = o.1;
            }
            parts.reverse();
            format!("/{}", parts.join("/"))
        };
        // Token identifiers start at 0, so 0 is a token too; a lookup
        // index names none.
        let name = |t: u64| -> String {
            e.token_name(t)
                .map_or_else(|| format!("<token {t}>"), |(_, n)| n)
        };
        let mut schema: Vec<DefRow> = e
            .core()
            .catalog
            .schema()
            .values()
            .map(|d| DefRow {
                id: d.id,
                graph: path(d.graph),
                kind: d.kind.clone(),
                entity: d.entity,
                label: if d.kind == SchemaKind::Lookup {
                    String::new()
                } else {
                    name(d.token)
                },
                props: d.props.iter().map(|p| name(*p)).collect(),
                link: d.link,
            })
            .collect();
        schema.sort_by_key(|d| d.id);
        let mut graphs = BTreeMap::new();
        let mut tx = e
            .begin(Isolation::Snapshot)
            .map_err(|err| format!("begin a snapshot: {err}"))?;
        for o in objects.iter().filter(|o| o.3 == Kind::Graph) {
            let g = tx
                .graph(o.0)
                .map_err(|err| format!("open graph {}: {err}", path(o.0)))?;
            let mut nodes: Vec<NodeRow> = Vec::new();
            crate::ops::bulk::export::each_node(e, &mut tx, &g, &mut |n| {
                let mut labels = n.labels;
                labels.sort();
                let mut props = n.props;
                props.sort_by(|a, b| a.0.cmp(&b.0));
                nodes.push((n.id, labels, props));
                Ok(())
            })
            .map_err(|err| format!("scan the nodes of {}: {err}", path(o.0)))?;
            let mut edges: Vec<EdgeRow> = Vec::new();
            crate::ops::bulk::export::each_edge(e, &mut tx, &g, &mut |ed| {
                let mut props = ed.props;
                props.sort_by(|a, b| a.0.cmp(&b.0));
                edges.push((ed.id, ed.src, ed.dst, ed.ty, props, ed.directed));
                Ok(())
            })
            .map_err(|err| format!("scan the edges of {}: {err}", path(o.0)))?;
            nodes.sort_by_key(|n| n.0);
            edges.sort_by_key(|e| e.0);
            graphs.insert(path(o.0), (nodes, edges));
        }
        tx.abort();
        Ok(DbState {
            objects,
            schema,
            graphs,
        })
    }

    /// The first difference between `self` (expected) and `got`, if any.
    #[must_use]
    pub(crate) fn diff(&self, got: &DbState) -> Option<String> {
        if self.objects != got.objects {
            return Some(format!(
                "catalog objects {:?}, expected {:?}",
                got.objects, self.objects
            ));
        }
        if self.schema != got.schema {
            return Some(format!(
                "indexes and constraints {:?}, expected {:?}",
                got.schema, self.schema
            ));
        }
        for (path, (nodes, edges)) in &self.graphs {
            let Some((n2, e2)) = got.graphs.get(path) else {
                return Some(format!("graph {path} is missing"));
            };
            if nodes.len() != n2.len() {
                return Some(format!(
                    "graph {path}: {} nodes, expected {}",
                    n2.len(),
                    nodes.len()
                ));
            }
            for (a, b) in nodes.iter().zip(n2) {
                if a.0 != b.0 || a.1 != b.1 || !same_list(&a.2, &b.2) {
                    return Some(format!("graph {path}: node {b:?}, expected {a:?}"));
                }
            }
            if edges.len() != e2.len() {
                return Some(format!(
                    "graph {path}: {} edges, expected {}",
                    e2.len(),
                    edges.len()
                ));
            }
            for (a, b) in edges.iter().zip(e2) {
                if (a.0, a.1, a.2, &a.3, a.5) != (b.0, b.1, b.2, &b.3, b.5)
                    || !same_list(&a.4, &b.4)
                {
                    return Some(format!("graph {path}: edge {b:?}, expected {a:?}"));
                }
            }
        }
        if got.graphs.len() != self.graphs.len() {
            return Some(format!(
                "graphs {:?}, expected {:?}",
                got.graphs.keys().collect::<Vec<_>>(),
                self.graphs.keys().collect::<Vec<_>>()
            ));
        }
        None
    }

    /// The [`GraphModel`] of this state: nodes by `uid`, edges by their
    /// endpoints' `uid`s; lookup indexes and the indexes constraints own
    /// left out.
    ///
    /// # Errors
    ///
    /// A message if a node has no integer `uid` or shares it with another
    /// node of its graph.
    pub(crate) fn model(&self) -> Result<GraphModel, String> {
        let mut graphs = BTreeMap::new();
        for (path, (nodes, edges)) in &self.graphs {
            let mut g = ModelGraph::default();
            let mut by_id = BTreeMap::new();
            for (id, labels, props) in nodes {
                let props = props_map(props);
                let uid = uid_of(&props).ok_or_else(|| {
                    format!("graph {path}: node {id} has no integer uid: {props:?}")
                })?;
                if by_id.insert(*id, uid).is_some() || g.nodes.contains_key(&uid) {
                    return Err(format!("graph {path}: two nodes have uid {uid}"));
                }
                g.nodes.insert(
                    uid,
                    ModelNode {
                        labels: labels.iter().cloned().collect(),
                        props,
                    },
                );
            }
            for (id, src, dst, ty, props, _) in edges {
                let end = |n: &u64| {
                    by_id
                        .get(n)
                        .copied()
                        .ok_or_else(|| format!("graph {path}: edge {id} names a missing node {n}"))
                };
                g.edges.push(ModelEdge {
                    src: end(src)?,
                    ty: ty.clone(),
                    props: props_map(props),
                    dst: end(dst)?,
                });
            }
            graphs.insert(path.clone(), g);
        }
        let schema = self
            .schema
            .iter()
            .filter(|d| d.kind != SchemaKind::Lookup && !(d.link != 0 && d.kind.is_index()))
            .map(|d| {
                (
                    d.id,
                    ModelDef {
                        graph: d.graph.clone(),
                        kind: kind_name(&d.kind).to_owned(),
                        entity: d.entity,
                        label: d.label.clone(),
                        props: d.props.clone(),
                    },
                )
            })
            .collect();
        Ok(GraphModel { graphs, schema })
    }
}

/// The model's name of a schema kind.
#[must_use]
pub(crate) fn kind_name(k: &SchemaKind) -> &'static str {
    match k {
        SchemaKind::Lookup => "Lookup",
        SchemaKind::Range => "Range",
        SchemaKind::Point => "Point",
        SchemaKind::Unique => "Unique",
        SchemaKind::Exists => "Exists",
        SchemaKind::Type(_) => "Type",
        SchemaKind::NodeKey => "NodeKey",
    }
}
