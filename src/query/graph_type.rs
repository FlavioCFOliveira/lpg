//! Closed graph types (rmp #46; [TS-17] "Closed graph types", provisional
//! OQ-005): the model of a graph type written with GG03, its catalog
//! encoding, and the check that an element matches one of its element
//! types.
//!
//! **Rules** (provisional: the General Rules that define them are not in
//! the ISO inserts, OQ-005):
//!
//! * A node type is identified by its label set, which has at least one
//!   label (IL003: each element type has a key label set; without GG21 and
//!   GG23 the label set is that key). No two node types have the same
//!   label set.
//! * An edge type has exactly one label, its edge type (IL003), a source
//!   and a target node type. No two edge types have the same label
//!   (without GG25).
//! * A node matches a node type when its label set equals the type's and
//!   each of its properties is declared by the type with a type that
//!   accepts its value. An edge matches an edge type when its edge type is
//!   the type's label, its endpoints match the source and target node
//!   types, and its properties are declared as for nodes. A declared
//!   property may be absent: without GV90 every property type is
//!   nullable.
//! * A change of a node's labels can leave its edges without a type, so
//!   they are checked with it (rmp #432; `src/query/exec/write.rs`).
//!
//! The matching follows zu @ `a821319` (<https://github.com/tamnd/zu>,
//! Apache-2.0, see `LICENSE-APACHE`), `crates/zu-zu1/src/catalog.rs`
//! (`GraphType`, `closed`, `types_for`, `closed_type_of`) and
//! `crates/zu/src/declare.rs` (`promised`: an element that no element
//! type describes fails with G2000). Adapted: one element type per label
//! set; property values are checked by type. The type descriptors of
//! frogql @ `b5dd0f0` (MIT) `src/typing/` were studied only.
//!
//! **Names and tokens.** A [`GraphType`] names its labels and properties by
//! `N`: text, as the catalog holds it and a statement checks it, or tokens
//! ([`GraphType::by_token`]), as a bulk import checks it
//! (`src/ops/bulk/types.rs`; rmp #430). One implementation of the rules
//! serves both.
//!
//! **Encoding** (the catalog's graph-type definition bytes, never
//! changed after creation): a version byte 1; the node types (count,
//! then per type its labels and properties); the edge types (count, then
//! per type its label, source and target node type indexes and
//! properties). Counts and indexes are LEB128 varints, names are a varint
//! length and UTF-8 bytes, property types one byte.
//!
//! [TS-17]: ../../../docs/technical-spec/catalog-and-indexes.md

use std::collections::BTreeSet;

use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// The type of a declared property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PropType {
    Bool = 1,
    Int = 2,
    Float = 3,
    String = 4,
    Date = 5,
    LocalTime = 6,
    ZonedTime = 7,
    LocalDateTime = 8,
    ZonedDateTime = 9,
    YearToMonth = 10,
    DayToSecond = 11,
    Duration = 12,
}

impl PropType {
    fn from_byte(b: u8) -> Option<PropType> {
        use PropType as P;
        Some(match b {
            1 => P::Bool,
            2 => P::Int,
            3 => P::Float,
            4 => P::String,
            5 => P::Date,
            6 => P::LocalTime,
            7 => P::ZonedTime,
            8 => P::LocalDateTime,
            9 => P::ZonedDateTime,
            10 => P::YearToMonth,
            11 => P::DayToSecond,
            12 => P::Duration,
            _ => return None,
        })
    }

    /// Whether a value of the property may be `v`.
    pub(crate) fn accepts(self, v: &Value) -> bool {
        use PropType as P;
        match (self, v) {
            // The two GQL types are the durations of one half of the
            // components (rmp #451).
            (P::YearToMonth, Value::Duration(d)) => (d.days(), d.seconds(), d.nanos()) == (0, 0, 0),
            (P::DayToSecond, Value::Duration(d)) => d.months() == 0,
            _ => matches!(
                (self, v),
                (_, Value::Null)
                    | (P::Bool, Value::Bool(_))
                    | (P::Int, Value::Int(_))
                    | (P::Float, Value::Float(_))
                    | (P::String, Value::String(_))
                    | (P::Date, Value::Date(_))
                    | (P::LocalTime, Value::LocalTime(_))
                    | (P::ZonedTime, Value::ZonedTime(_))
                    | (P::LocalDateTime, Value::LocalDateTime(_))
                    | (P::ZonedDateTime, Value::ZonedDateTime(_))
                    | (P::Duration, Value::Duration(_))
            ),
        }
    }
}

/// A node type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeType<N = String> {
    /// Its labels, sorted.
    pub(crate) labels: BTreeSet<N>,
    /// Its properties, sorted by name.
    pub(crate) props: Vec<(N, PropType)>,
}

/// An edge type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EdgeType<N = String> {
    /// Its label: the edge type.
    pub(crate) label: N,
    /// Its source node type (an index into [`GraphType::nodes`]).
    pub(crate) src: usize,
    /// Its target node type.
    pub(crate) dst: usize,
    /// Its properties, sorted by name.
    pub(crate) props: Vec<(N, PropType)>,
}

/// A graph type, whose names are of type `N` (module documentation).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GraphType<N = String> {
    /// The node types.
    pub(crate) nodes: Vec<NodeType<N>>,
    /// The edge types.
    pub(crate) edges: Vec<EdgeType<N>>,
}

/// Whether the properties `props` (name, value) are all declared by
/// `declared`, which is sorted by name, with an accepting type.
fn props_match<N: Ord>(declared: &[(N, PropType)], props: &[(N, Value)]) -> bool {
    props.iter().all(|(n, v)| {
        declared
            .binary_search_by(|(d, _)| d.cmp(n))
            .is_ok_and(|i| declared[i].1.accepts(v))
    })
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
            .position(|t| t.labels.iter().eq(labels) && props_match(&t.props, props))
    }

    /// Whether an edge of type `label` with `props` between nodes with
    /// labels `src` and `dst` matches an edge type.
    pub(crate) fn edge_matches(
        &self,
        label: &N,
        props: &[(N, Value)],
        src: &BTreeSet<N>,
        dst: &BTreeSet<N>,
    ) -> bool {
        self.edges.iter().any(|t| {
            t.label == *label
                && &self.nodes[t.src].labels == src
                && &self.nodes[t.dst].labels == dst
                && props_match(&t.props, props)
        })
    }
}

impl GraphType {
    /// The type with its names replaced by the tokens `token` gives, one of
    /// its own for each name of a kind.
    pub(crate) fn by_token(&self, token: impl Fn(TokenKind, &str) -> u64) -> GraphType<u64> {
        let props = |ps: &[(String, PropType)]| {
            let mut v: Vec<(u64, PropType)> = ps
                .iter()
                .map(|(n, t)| (token(TokenKind::PropertyKey, n), *t))
                .collect();
            v.sort_unstable();
            v
        };
        GraphType {
            nodes: self
                .nodes
                .iter()
                .map(|t| NodeType {
                    labels: t
                        .labels
                        .iter()
                        .map(|l| token(TokenKind::Label, l))
                        .collect(),
                    props: props(&t.props),
                })
                .collect(),
            edges: self
                .edges
                .iter()
                .map(|t| EdgeType {
                    label: token(TokenKind::EdgeType, &t.label),
                    src: t.src,
                    dst: t.dst,
                    props: props(&t.props),
                })
                .collect(),
        }
    }

    /// The encoding of the type (module documentation).
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = vec![1u8];
        let props = |out: &mut Vec<u8>, ps: &[(String, PropType)]| {
            varint(out, ps.len() as u64);
            for (n, t) in ps {
                string(out, n);
                out.push(*t as u8);
            }
        };
        varint(&mut out, self.nodes.len() as u64);
        for n in &self.nodes {
            varint(&mut out, n.labels.len() as u64);
            for l in &n.labels {
                string(&mut out, l);
            }
            props(&mut out, &n.props);
        }
        varint(&mut out, self.edges.len() as u64);
        for e in &self.edges {
            string(&mut out, &e.label);
            varint(&mut out, e.src as u64);
            varint(&mut out, e.dst as u64);
            props(&mut out, &e.props);
        }
        out
    }

    /// Decodes [`GraphType::encode`]'s bytes; `None` if malformed.
    pub(crate) fn decode(b: &[u8]) -> Option<GraphType> {
        let mut r = Reader { b, at: 0 };
        if r.byte()? != 1 {
            return None;
        }
        let props = |r: &mut Reader<'_>| -> Option<Vec<(String, PropType)>> {
            let n = r.varint()?;
            let mut v = Vec::new();
            for _ in 0..n {
                let name = r.string()?;
                v.push((name, PropType::from_byte(r.byte()?)?));
            }
            Some(v)
        };
        let mut g = GraphType::default();
        for _ in 0..r.varint()? {
            let mut labels = BTreeSet::new();
            for _ in 0..r.varint()? {
                labels.insert(r.string()?);
            }
            g.nodes.push(NodeType {
                labels,
                props: props(&mut r)?,
            });
        }
        for _ in 0..r.varint()? {
            let label = r.string()?;
            let src = usize::try_from(r.varint()?).ok()?;
            let dst = usize::try_from(r.varint()?).ok()?;
            if src >= g.nodes.len() || dst >= g.nodes.len() {
                return None;
            }
            g.edges.push(EdgeType {
                label,
                src,
                dst,
                props: props(&mut r)?,
            });
        }
        (r.at == b.len()).then_some(g)
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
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

fn string(out: &mut Vec<u8>, s: &str) {
    varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.b.get(self.at)?;
        self.at += 1;
        Some(b)
    }

    fn varint(&mut self) -> Option<u64> {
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

    fn string(&mut self) -> Option<String> {
        let n = usize::try_from(self.varint()?).ok()?;
        let s = std::str::from_utf8(self.b.get(self.at..self.at.checked_add(n)?)?).ok()?;
        self.at += n;
        Some(s.to_string())
    }
}

#[cfg(test)]
mod tests;
