//! Closed graph types (rmp #46; [TS-17] "Closed graph types", provisional
//! OQ-005): the model of a graph type written with GG03, its catalog
//! encoding, and the check that an element matches one of its element
//! types.
//!
//! **Rules** (provisional: the General Rules that define them are not in
//! the ISO inserts, OQ-005):
//!
//! * An element type may have a name (GG20), which no other element type of
//!   the graph type has; the end of an edge type may use it.
//! * A node type has a key label set and implied labels. `(:A => :B)`
//!   writes both (GG21). Without `=>` the key is the whole label set, or the
//!   name of the type when it has no label (GG22). Only a type with neither
//!   has no key label (GG23): it describes nodes without labels. An explicit
//!   key has 1 to [`MAX_KEY_LABELS`] labels (IL003).
//! * An edge type has exactly one key label, its edge type (IL002, IL003),
//!   and two end node types, a source and a target or, for an undirected
//!   edge type (GH02), a pair without order. It may imply more labels, which
//!   no edge has.
//! * A node has the labels of a node type when it has every key label and
//!   its other labels are among the implied ones. It matches the type when
//!   also each of its properties is declared by the type with a type that
//!   accepts its value. A declared property may be absent unless its type is
//!   `NOT NULL` (GV90).
//! * An edge matches an edge type when its edge type is the key label, it is
//!   directed as the type says, its endpoints have the labels of the end
//!   node types, and its properties are declared as for nodes. The
//!   properties of the endpoints are not looked at: like a relationship type
//!   of Neo4j, whose ends are labels, an edge type says which labels it
//!   joins.
//! * Element types may share labels (GG24, GG25) and may give one property
//!   name different types (GG26): an element belongs to the graph when at
//!   least one element type accepts it. Only two element types with the same
//!   content are refused.
//! * A change of a node's labels can leave its edges without a type, so
//!   they are checked with it (rmp #432; `src/query/exec/write.rs`).
//!
//! The matching follows zu @ `a821319` (<https://github.com/tamnd/zu>,
//! Apache-2.0, see `LICENSE-APACHE`), `crates/zu-zu1/src/catalog.rs`
//! (`GraphType`, `closed`, `types_for`, `closed_type_of`) and
//! `crates/zu/src/declare.rs` (`promised`: an element that no element
//! type describes fails with G2000). Adapted: property values are checked by
//! type. The type descriptors of
//! frogql @ `b5dd0f0` (MIT) `src/typing/` were studied only.
//!
//! **Names and tokens.** A [`GraphType`] names its labels and properties by
//! `N`: text, as the catalog holds it and a statement checks it, or tokens
//! ([`GraphType::by_token`]), as a bulk import checks it
//! (`src/ops/bulk/types.rs`; rmp #430). One implementation of the rules
//! serves both.
//!
//! **Encoding** (the catalog's graph-type definition bytes, never
//! changed after creation): a version byte; the node types (count,
//! then per type its labels and properties); the edge types (count, then
//! per type its label, source and target node type indexes and
//! properties). In version 2 each element type begins with a byte of flags:
//! bit 0, a name follows; bit 1, a key label set follows, which is not the
//! whole label set (of an edge type: the implied labels follow); bit 2, an
//! undirected edge type. The name and the labels then come before the rest.
//! Counts and indexes are LEB128 varints, names are a varint
//! length and UTF-8 bytes. Version 1, the form of 0.1.0, has one byte per
//! property type; version 2 (storage format version 5, rmp #556) has the
//! binary form of a value type ([`ValueType::encode`]), whose first twelve
//! tags are those bytes. A type that version 1 can express is written in
//! it, so each graph type has one encoding.
//!
//! [TS-17]: ../../../docs/technical-spec/catalog-and-indexes.md

use std::collections::BTreeSet;

use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;
use crate::types::cast::{self, Site};
use crate::types::value_type::{MAX_DEPTH, ValueType};

/// A node type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct NodeType<N = String> {
    /// Its name (GG20).
    pub(crate) name: Option<String>,
    /// The labels a node of the type must have, among `labels`.
    pub(crate) key: BTreeSet<N>,
    /// Every label a node of the type may have, sorted.
    pub(crate) labels: BTreeSet<N>,
    /// Its properties, sorted by name.
    pub(crate) props: Vec<(N, ValueType)>,
}

/// An edge type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EdgeType<N = String> {
    /// Its name (GG20).
    pub(crate) name: Option<String>,
    /// Its key label: the edge type.
    pub(crate) label: N,
    /// The labels it implies. No edge has them: they are kept for the text
    /// of the type.
    pub(crate) implied: BTreeSet<N>,
    /// Whether its edges are directed. `src` and `dst` of an undirected edge
    /// type have no order.
    pub(crate) directed: bool,
    /// Its source node type (an index into [`GraphType::nodes`]).
    pub(crate) src: usize,
    /// Its target node type.
    pub(crate) dst: usize,
    /// Its properties, sorted by name.
    pub(crate) props: Vec<(N, ValueType)>,
}

/// A graph type, whose names are of type `N` (module documentation).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct GraphType<N = String> {
    /// The node types.
    pub(crate) nodes: Vec<NodeType<N>>,
    /// The edge types.
    pub(crate) edges: Vec<EdgeType<N>>,
}

/// The most key labels of a node type (IL003).
pub(crate) const MAX_KEY_LABELS: usize = 63;

impl<N: Ord> NodeType<N> {
    /// Whether a node with `labels`, sorted and without repeats, has the
    /// labels of this type.
    pub(crate) fn takes<'a, L>(&self, labels: L) -> bool
    where
        N: 'a,
        L: IntoIterator<Item = &'a N> + Copy,
    {
        if self.key.len() == self.labels.len() {
            return self.labels.iter().eq(labels);
        }
        labels.into_iter().all(|l| self.labels.contains(l))
            && self.key.iter().all(|k| labels.into_iter().any(|l| l == k))
    }

    /// What says which nodes the type describes: its labels and properties,
    /// without its name.
    fn content(&self) -> impl Ord + use<'_, N> {
        (&self.key, &self.labels, &self.props)
    }
}

impl<N: Ord> EdgeType<N> {
    /// What says which edges the type describes: neither its name nor the
    /// labels it implies, which no edge has. The ends of an undirected type
    /// have no order.
    fn content(&self) -> impl Ord + use<'_, N> {
        let ends = if self.directed {
            (self.src, self.dst)
        } else {
            (self.src.min(self.dst), self.src.max(self.dst))
        };
        (&self.label, self.directed, ends, &self.props)
    }
}

/// An element type of a [`GraphType`], by its index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Element {
    /// A node type.
    Node(usize),
    /// An edge type.
    Edge(usize),
}

impl GraphType {
    /// The normal form (IV003), whose text re-creates the type: labels and
    /// properties are sorted already, and here the node types too, by their
    /// labels, then their properties and name, and the edge types by their
    /// labels, then their ends, properties and name. Neo4j's `SHOW CURRENT
    /// GRAPH TYPE` is the precedent (`docs/technical-spec/values-and-types.md`,
    /// IV003).
    pub(crate) fn normal(&self) -> GraphType {
        // The labels first: the end of an edge type that names a node type by
        // its labels alone means the first with them, which is then the one
        // without properties.
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by_key(|i| {
            let n = &self.nodes[*i];
            (&n.labels, &n.key, &n.props, &n.name)
        });
        let mut place = vec![0; order.len()];
        for (new, old) in order.iter().enumerate() {
            place[*old] = new;
        }
        let edge = |e: &EdgeType| {
            let (a, b) = (place[e.src], place[e.dst]);
            let (src, dst) = if e.directed || a <= b { (a, b) } else { (b, a) };
            EdgeType {
                src,
                dst,
                ..e.clone()
            }
        };
        let mut edges: Vec<EdgeType> = self.edges.iter().map(edge).collect();
        edges.sort_by(|x, y| {
            let key = |e: &EdgeType| (e.src, e.dst, !e.directed);
            (&x.label, &x.implied, key(x), &x.props, &x.name).cmp(&(
                &y.label,
                &y.implied,
                key(y),
                &y.props,
                &y.name,
            ))
        });
        GraphType {
            nodes: order.iter().map(|i| self.nodes[*i].clone()).collect(),
            edges,
        }
    }

    /// The first element type that breaks a rule of the module documentation
    /// about a graph type as a whole, and that rule; `None` for a valid graph
    /// type. The binder applies it to a type written in GQL and a dump to a
    /// type that it holds (`src/ops/bulk/dump.rs`), so that every type that a
    /// database can hold can also be imported (rmp #604).
    pub(crate) fn broken_rule(&self) -> Option<(Element, String)> {
        fn twice<'a>(names: &mut BTreeSet<&'a str>, name: Option<&'a String>) -> Option<String> {
            let n = name.filter(|n| !names.insert(n.as_str()))?;
            Some(format!("two element types are named '{n}'"))
        }
        let mut names = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for (i, n) in self.nodes.iter().enumerate() {
            let broken = if n.key.len() > MAX_KEY_LABELS {
                Some(format!(
                    "a node type with more than {MAX_KEY_LABELS} key labels"
                ))
            } else if n.key.is_empty() && !n.labels.is_empty() {
                Some("a node type with labels and no key label".into())
            } else if !seen.insert(n.content()) {
                Some("two node types with the same labels and properties".into())
            } else {
                twice(&mut names, n.name.as_ref())
            };
            if let Some(rule) = broken {
                return Some((Element::Node(i), rule));
            }
        }
        let mut seen = BTreeSet::new();
        for (i, e) in self.edges.iter().enumerate() {
            let broken = if e.implied.contains(&e.label) {
                Some("an edge type that implies its key label".into())
            } else if !seen.insert(e.content()) {
                Some("two edge types with the same label, end node types and properties".into())
            } else {
                twice(&mut names, e.name.as_ref())
            };
            if let Some(rule) = broken {
                return Some((Element::Edge(i), rule));
            }
        }
        None
    }
}

/// Whether the properties `props` (name, value) are all declared by
/// `declared`, which is sorted by name, with an accepting type, and hold
/// every `NOT NULL` one (GV90).
pub(crate) fn props_match<N: Ord>(declared: &[(N, ValueType)], props: &[(N, Value)]) -> bool {
    props.iter().all(|(n, v)| {
        declared
            .binary_search_by(|(d, _)| d.cmp(n))
            .is_ok_and(|i| declared[i].1.accepts(v))
    }) && declared
        .iter()
        .all(|(n, t)| t.is_nullable() || props.iter().any(|(p, _)| p == n))
}

/// Whether a site of one of the types `declared` can change a value.
pub(crate) fn adjusts<N>(declared: &[(N, ValueType)]) -> bool {
    declared.iter().any(|(_, t)| cast::adjusts(t))
}

/// Adjusts the properties `props` of an element to the types its element
/// type declares ([`cast::fit`]): the one rule of every writer of a closed
/// graph. `declared` has the properties of each type that the element may be
/// of; types that share labels (GG24) may declare different lengths. The
/// first type that takes the properties as they are is chosen, else the
/// first that takes them once they are adjusted. A value that no type takes
/// is left to the check of the element.
///
/// # Errors
///
/// Those of [`cast::fit`].
pub(crate) fn fit_props<N: Ord + Clone>(
    declared: &[&[(N, ValueType)]],
    props: &mut [(N, Value)],
    site: &mut dyn Site,
) -> Result<(), Error> {
    if let [one] = declared {
        return fit_to(one, props, site);
    }
    if let Some(d) = declared.iter().find(|d| props_match(d, props)) {
        return if d.iter().any(|(_, t)| cast::rescales(t)) {
            fit_to(d, props, site)
        } else {
            Ok(())
        };
    }
    for d in declared.iter().filter(|d| adjusts(d)) {
        let mut fitted = props.to_vec();
        match fit_to(d, &mut fitted, site) {
            Ok(()) if props_match(d, &fitted) => {
                props.clone_from_slice(&fitted);
                return Ok(());
            }
            Ok(()) => {}
            Err(e) if cast::is_data_exception(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Adjusts `props` to `declared`, the properties of one element type.
fn fit_to<N: Ord>(
    declared: &[(N, ValueType)],
    props: &mut [(N, Value)],
    site: &mut dyn Site,
) -> Result<(), Error> {
    for (name, v) in props {
        if let Ok(i) = declared.binary_search_by(|(n, _)| n.cmp(name)) {
            let t = &declared[i].1;
            if cast::rescales(t) || !t.accepts(v) {
                *v = cast::fit(std::mem::replace(v, Value::Null), t, site)?;
            }
        }
    }
    Ok(())
}

/// The error of an element that no element type describes.
fn violation(what: &str) -> Error {
    Error::new(codes::CG2000, format!("graph type violation: {what}"))
}

/// The error of a node with `labels` and properties named `props` that no
/// node type describes.
pub(crate) fn node_violation(labels: &BTreeSet<String>, props: &[&String]) -> Error {
    violation(&format!(
        "no node type describes a node with labels {labels:?} and properties {props:?}"
    ))
}

/// The error of an edge of type `label` between nodes with labels `src` and
/// `dst` that no edge type describes.
pub(crate) fn edge_violation(label: &str, src: &BTreeSet<String>, dst: &BTreeSet<String>) -> Error {
    violation(&format!(
        "no edge type describes an edge of type '{label}' from {src:?} to {dst:?}"
    ))
}

/// The error of an element, `what`, that no element type describes, for a
/// principal that may not read it: it holds nothing of the element.
pub(crate) fn unnamed_violation(what: &str) -> Error {
    violation(&format!(
        "no {what} type describes the {what}, whose labels and properties are named only to a \
         principal that may READ the graph"
    ))
}

impl<N: Ord> GraphType<N> {
    /// The node type a node with `labels`, sorted and without repeats, and
    /// `props` matches.
    pub(crate) fn node_type<'a, L>(&self, labels: L, props: &[(N, Value)]) -> Option<usize>
    where
        N: 'a,
        L: IntoIterator<Item = &'a N> + Copy,
    {
        self.nodes
            .iter()
            .position(|t| t.takes(labels) && props_match(&t.props, props))
    }

    /// The edge types with the label `label` whose end node types have the
    /// labels `src` and `dst`, in either order for an undirected one.
    pub(crate) fn edges_between<'t>(
        &'t self,
        label: &'t N,
        src: &'t BTreeSet<N>,
        dst: &'t BTreeSet<N>,
    ) -> impl Iterator<Item = &'t EdgeType<N>> {
        self.edges.iter().filter(move |t| {
            let (a, b) = (&self.nodes[t.src], &self.nodes[t.dst]);
            t.label == *label
                && (a.takes(src) && b.takes(dst) || !t.directed && a.takes(dst) && b.takes(src))
        })
    }

    /// Whether an edge of type `label` with `props`, `directed` or not,
    /// between nodes with labels `src` and `dst` matches an edge type.
    pub(crate) fn edge_matches(
        &self,
        label: &N,
        props: &[(N, Value)],
        directed: bool,
        (src, dst): (&BTreeSet<N>, &BTreeSet<N>),
    ) -> bool {
        self.edges_between(label, src, dst)
            .any(|t| t.directed == directed && props_match(&t.props, props))
    }

    /// Whether an edge type has the label `label`, `directed` or not, between
    /// nodes with labels `src` and `dst`: the test of an edge whose
    /// properties its writer checked.
    ///
    /// Edge types of one label between the same nodes may declare other
    /// properties (GG24), so the edge may still match none of these: the
    /// caller must then compare the properties too ([`GraphType::one_form`]).
    pub(crate) fn edge_joins(
        &self,
        label: &N,
        directed: bool,
        (src, dst): (&BTreeSet<N>, &BTreeSet<N>),
    ) -> bool {
        self.edges_between(label, src, dst)
            .any(|t| t.directed == directed)
    }

    /// Whether all edge types with the label `label` declare the same
    /// properties, so that an edge that matched one of them matches every
    /// other whose ends fit.
    pub(crate) fn one_form(&self, label: &N) -> bool {
        let mut types = self.edges.iter().filter(|t| t.label == *label);
        types
            .next()
            .is_none_or(|first| types.all(|t| t.props == first.props))
    }
}

impl GraphType {
    /// Whether the two types have the same element types: a graph type is a
    /// set of them, so neither their order nor that of the ends of an
    /// undirected edge type counts.
    pub(crate) fn same(&self, o: &GraphType) -> bool {
        self.nodes.len() == o.nodes.len()
            && self.edges.len() == o.edges.len()
            && self.sorted() == o.sorted()
    }

    /// The element types in order. No two node types of a graph type are
    /// equal ([`GraphType::broken_rule`]), so there is one such order.
    fn sorted(&self) -> GraphType {
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by(|a, b| self.nodes[*a].cmp(&self.nodes[*b]));
        let mut place = vec![0; order.len()];
        for (to, from) in order.iter().enumerate() {
            place[*from] = to;
        }
        let mut edges = self.edges.clone();
        for e in &mut edges {
            (e.src, e.dst) = (place[e.src], place[e.dst]);
            if !e.directed && e.src > e.dst {
                std::mem::swap(&mut e.src, &mut e.dst);
            }
        }
        edges.sort();
        GraphType {
            nodes: order.iter().map(|i| self.nodes[*i].clone()).collect(),
            edges,
        }
    }

    /// The type with its names replaced by the tokens `token` gives, one of
    /// its own for each name of a kind.
    pub(crate) fn by_token(&self, token: impl Fn(TokenKind, &str) -> u64) -> GraphType<u64> {
        let props = |ps: &[(String, ValueType)]| {
            let mut v: Vec<(u64, ValueType)> = ps
                .iter()
                .map(|(n, t)| (token(TokenKind::PropertyKey, n), t.clone()))
                .collect();
            v.sort_unstable_by_key(|(n, _)| *n);
            v
        };
        let labels = |ls: &BTreeSet<String>| -> BTreeSet<u64> {
            ls.iter().map(|l| token(TokenKind::Label, l)).collect()
        };
        GraphType {
            nodes: self
                .nodes
                .iter()
                .map(|t| NodeType {
                    name: t.name.clone(),
                    key: labels(&t.key),
                    labels: labels(&t.labels),
                    props: props(&t.props),
                })
                .collect(),
            edges: self
                .edges
                .iter()
                .map(|t| EdgeType {
                    name: t.name.clone(),
                    label: token(TokenKind::EdgeType, &t.label),
                    // No edge has them.
                    implied: BTreeSet::new(),
                    directed: t.directed,
                    src: t.src,
                    dst: t.dst,
                    props: props(&t.props),
                })
                .collect(),
        }
    }

    /// The encoding of the type (module documentation).
    pub(crate) fn encode(&self) -> Vec<u8> {
        let first = |ps: &[(String, ValueType)]| ps.iter().all(|(_, t)| t.is_in_first_form());
        let first =
            self.nodes
                .iter()
                .all(|n| n.name.is_none() && n.key == n.labels && first(&n.props))
                && self.edges.iter().all(|e| {
                    e.name.is_none() && e.implied.is_empty() && e.directed && first(&e.props)
                });
        let mut out = vec![if first { 1u8 } else { 2 }];
        let props = |out: &mut Vec<u8>, ps: &[(String, ValueType)]| {
            varint(out, ps.len() as u64);
            for (n, t) in ps {
                string(out, n);
                t.encode(out);
            }
        };
        let labels = |out: &mut Vec<u8>, ls: &BTreeSet<String>| {
            varint(out, ls.len() as u64);
            for l in ls {
                string(out, l);
            }
        };
        let head = |out: &mut Vec<u8>, name: Option<&String>, flags: u8| {
            if !first {
                out.push(flags | u8::from(name.is_some()));
                if let Some(n) = name {
                    string(out, n);
                }
            }
        };
        varint(&mut out, self.nodes.len() as u64);
        for n in &self.nodes {
            let keyed = n.key != n.labels;
            head(&mut out, n.name.as_ref(), if keyed { KEYED } else { 0 });
            if keyed {
                labels(&mut out, &n.key);
            }
            labels(&mut out, &n.labels);
            props(&mut out, &n.props);
        }
        varint(&mut out, self.edges.len() as u64);
        for e in &self.edges {
            let keyed = !e.implied.is_empty();
            let flags = if keyed { KEYED } else { 0 } | if e.directed { 0 } else { UNDIRECTED };
            head(&mut out, e.name.as_ref(), flags);
            if keyed {
                labels(&mut out, &e.implied);
            }
            string(&mut out, &e.label);
            varint(&mut out, e.src as u64);
            varint(&mut out, e.dst as u64);
            props(&mut out, &e.props);
        }
        out
    }

    /// Decodes [`GraphType::encode`]'s bytes; `None` if malformed.
    pub(crate) fn decode(b: &[u8]) -> Option<GraphType> {
        GraphType::decode_at(b, MAX_DEPTH)
    }

    /// [`GraphType::decode`] of a type whose property types may nest
    /// `depth` deep.
    pub(crate) fn decode_at(b: &[u8], depth: usize) -> Option<GraphType> {
        let mut r = Reader { b, at: 0 };
        let first = match r.byte()? {
            1 => true,
            2 => false,
            _ => return None,
        };
        let props = |r: &mut Reader<'_>| -> Option<Vec<(String, ValueType)>> {
            let n = r.varint()?;
            let mut v = Vec::new();
            for _ in 0..n {
                let name = r.string()?;
                let t = ValueType::decode_at(r, depth)?;
                if first && !t.is_in_first_form() {
                    return None;
                }
                v.push((name, t));
            }
            // Sorted by name, each name once, as a type is searched.
            v.is_sorted_by(|a, b| a.0 < b.0).then_some(v)
        };
        let labels = |r: &mut Reader<'_>| -> Option<BTreeSet<String>> {
            let mut ls = BTreeSet::new();
            for _ in 0..r.varint()? {
                ls.insert(r.string()?);
            }
            Some(ls)
        };
        // The flags and the name.
        let head = |r: &mut Reader<'_>, known: u8| -> Option<(u8, Option<String>)> {
            let flags = if first { 0 } else { r.byte()? };
            if flags & !(NAMED | known) != 0 {
                return None;
            }
            let name = if flags & NAMED != 0 {
                Some(r.string()?)
            } else {
                None
            };
            Some((flags, name))
        };
        let mut g = GraphType::default();
        for _ in 0..r.varint()? {
            let (flags, name) = head(&mut r, KEYED)?;
            let key = if flags & KEYED != 0 {
                Some(labels(&mut r)?)
            } else {
                None
            };
            let labels = labels(&mut r)?;
            let key = match key {
                Some(k) if k.len() < labels.len() && k.is_subset(&labels) => k,
                Some(_) => return None,
                None => labels.clone(),
            };
            g.nodes.push(NodeType {
                name,
                key,
                labels,
                props: props(&mut r)?,
            });
        }
        for _ in 0..r.varint()? {
            let (flags, name) = head(&mut r, KEYED | UNDIRECTED)?;
            let implied = if flags & KEYED != 0 {
                labels(&mut r)?
            } else {
                BTreeSet::new()
            };
            let label = r.string()?;
            let src = usize::try_from(r.varint()?).ok()?;
            let dst = usize::try_from(r.varint()?).ok()?;
            if src >= g.nodes.len() || dst >= g.nodes.len() {
                return None;
            }
            g.edges.push(EdgeType {
                name,
                label,
                implied,
                directed: flags & UNDIRECTED == 0,
                src,
                dst,
                props: props(&mut r)?,
            });
        }
        (r.at == b.len()).then_some(g)
    }
}

/// The flag of an element type with a name (module documentation, Encoding).
const NAMED: u8 = 1;
/// The flag of a node type with a key label set of its own, and of an edge
/// type with implied labels.
const KEYED: u8 = 2;
/// The flag of an undirected edge type.
const UNDIRECTED: u8 = 4;

pub(crate) fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub(crate) fn string(out: &mut Vec<u8>, s: &str) {
    varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A reader of a definition's bytes.
pub(crate) struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, at: 0 }
    }

    /// Whether every byte is read.
    pub(crate) fn is_empty(&self) -> bool {
        self.at == self.b.len()
    }

    pub(crate) fn byte(&mut self) -> Option<u8> {
        let b = *self.b.get(self.at)?;
        self.at += 1;
        Some(b)
    }

    pub(crate) fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            // The tenth byte holds the highest bit alone: any other bit
            // would be lost (rmp #462).
            if shift == 63 && b > 1 {
                return None;
            }
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        let n = usize::try_from(self.varint()?).ok()?;
        std::str::from_utf8(self.take(n)?).ok().map(str::to_string)
    }

    /// The next `n` bytes.
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(b)
    }
}

#[cfg(test)]
mod tests;
