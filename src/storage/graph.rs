//! The graph layout (TS-06): each graph's node, edge and adjacency trees,
//! the crate-internal API that writes them through transactions, the
//! statistics they feed (TS-17) and their cross-tree integrity check
//! (TS-12).
//!
//! **Trees** (created with the graph, [`crate::catalog`]):
//! - node tree: node identifier (8 bytes, big-endian) → record (TS-21
//!   Record encoding: label tokens and properties); a mutable record whose
//!   `created_ts` field holds its `version_ts` (TS-06 Stamps);
//! - edge tree: edge identifier → source, target and edge type (8 bytes
//!   big-endian each), then a record of the edge's properties, with no
//!   label;
//! - adjacency tree: `(node, direction, edge type, neighbour, edge)`
//!   ([`ADJ_KEY_LEN`] bytes, [`adj_key`]) → empty value, two immutable
//!   entries per directed edge, OUT at the source and IN at the target, in
//!   field-delta leaves ([`crate::storage::btree::Keys::Fields`]).
//!
//! **Undirected edges** (storage format version 5, rmp #577). An undirected
//! edge has two endpoints and neither is its source: its record holds them
//! in ascending identifier order and bit 63 of the edge type set
//! ([`UNDIRECTED`]). It has one adjacency entry [`UND`] at each endpoint,
//! and only one if both are the same node, so the entries of a node sort as
//! OUT, IN, UND and an expansion in one direction still reads one key
//! range. Degree entries and the statistics of edges count UND entries as a
//! third direction, so an undirected edge between two nodes with one label
//! counts twice there, once per entry. A directed edge keeps the bytes it
//! had. The flag of the edge follows zu @ `a821319` (Apache-2.0)
//! `crates/zu-zu1/src/catalog.rs` (`undirected`), which keeps it per edge
//! type; GQL gives it to each edge.
//!
//! - Create: [`Transaction::create_edge`],
//!   [`Transaction::create_undirected_edge`].
//! - Expand: [`Transaction::expand`] and its chunked forms with direction
//!   [`OUT`], [`IN`] or [`UND`]; the three are disjoint.
//! - Whether an edge is directed: [`EdgeRecord::directed`].
//!
//! **Identifiers** are drawn from the database's element counter when the
//! write that needs them enters the write set, and never reused (TS-07,
//! BR-TYPE-001).
//!
//! **Locks** (TS-15 Lock table). Every write takes the graph's S lock and
//! the S schema lock of each label or edge type it writes; a node's labels
//! before and after a change both count, as Neo4j takes shared label locks
//! for the labels it adds and removes (R-NEO
//! `community/kernel/.../newapi/Operations.java:1379-1383`). Node content X
//! and edge X are the X locks a write takes on the record's key. A node
//! delete takes the node's existence X; an edge create or delete takes
//! existence S at each endpoint, the lower node identifier first, as Neo4j
//! orders its endpoint locks (R-NEO
//! `community/record-storage-engine/.../RecordStorageLocks.java:179-188`).
//! Write-write rule: an endpoint whose `deleted_ts` is above the snapshot
//! fails the transaction with 25N11.
//!
//! **Node deletion under snapshot isolation.** An edge creator holds only
//! existence S until it ends, so a node deleter that waited for it, then
//! checks its snapshot, would not see the new edge and would leave it
//! dangling. With the existence X held, no edge at the node can commit any
//! more, so the deleter reads the node's latest committed adjacency
//! entries: a live one committed after its snapshot fails it with 25N11.
//! PostgreSQL's referential check does the same in a transaction-snapshot
//! transaction: it reads the latest committed rows and errors out on one
//! its snapshot does not see (R-PG @ `1f22453`
//! `src/backend/utils/adt/ri_triggers.c:2683-2699`).
//!
//! **Label changes in a graph of a closed type** (rmp #432). An edge type
//! names the labels of its endpoints, so a label change and an edge
//! insertion at one node must not both commit unseen by each other. The
//! executor, which knows the type (`src/query/exec/write.rs`), makes the
//! label change take the node's existence X before it writes
//! ([`Transaction::lock_relabel`]) and read the edges committed after its
//! snapshot ([`Transaction::edge_since`]), as a node delete does; the edge
//! insertion, with its existence S held, reads the labels committed after
//! its snapshot ([`Transaction::labels_since`]).

use std::collections::{BTreeMap, BTreeSet};

use crate::catalog::stats::{Delta, StatKey};
use crate::catalog::{Definition, Kind, TokenKind};
use crate::index::build::{Phase, pause};
use crate::index::{Derived, DerivedWrite, Element, Entity};
use crate::storage::btree::node::{ADJ_KEY_LEN, Stamps};
use crate::storage::btree::{Store, Tree, ahead};
use crate::storage::check::Fingerprint;
use crate::storage::engine::{Core, Engine};
use crate::storage::error::{Error, Missing, Result};
use crate::tx::Transaction;
use crate::tx::conflict::Interval;
use crate::tx::lock::{Mode, Resource};
use crate::tx::writeset::WsCursor;
use crate::types::Value;
use crate::types::record;

#[cfg(test)]
mod check_tests;
pub(crate) mod degree;
pub(crate) mod elements;
#[cfg(test)]
mod tests;

/// The direction of an adjacency entry at its node: OUT at an edge's
/// source.
pub(crate) const OUT: u8 = 0;
/// The direction of an adjacency entry at its node: IN at an edge's
/// target.
pub(crate) const IN: u8 = 1;
/// The direction of an adjacency entry at its node: UND at each endpoint of
/// an undirected edge, once for a self-loop (storage format version 5).
pub(crate) const UND: u8 = 2;

/// The mark of an undirected edge in the edge type field of its record:
/// bit 63 (storage format version 5). An edge-type token never has it: the
/// token counter starts at 1 and counts up. The edge type in an adjacency
/// key, a degree key or a statistic never has it either; the direction says
/// it there.
pub(crate) const UNDIRECTED: u64 = 1 << 63;

/// Adjacency entries a node delete reads and deletes per chunk, and an
/// expansion reads per chunk (TS-14 Cursors, design D9): 1 024, the batch
/// size of the executor (TS-20).
pub(crate) const ADJ_CHUNK: usize = 1024;

/// The trees of one graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Graph {
    /// The graph's catalog object identifier.
    pub(crate) id: u64,
    /// The node tree.
    pub(crate) nodes: Tree,
    /// The edge tree.
    pub(crate) edges: Tree,
    /// The adjacency tree.
    pub(crate) adj: Tree,
    /// The degree tree's identifier ([`degree`]): read and written only
    /// by committers under the commit latch.
    pub(crate) degree: u64,
}

/// One adjacency entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Adj {
    /// The node the entry is at.
    pub(crate) node: u64,
    /// [`OUT`], [`IN`] or [`UND`].
    pub(crate) dir: u8,
    /// The edge type.
    pub(crate) ty: u64,
    /// The edge's other endpoint.
    pub(crate) nbr: u64,
    /// The edge.
    pub(crate) edge: u64,
}

/// An edge record.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EdgeRecord {
    /// The source node; of an undirected edge, the endpoint with the lower
    /// identifier.
    pub(crate) src: u64,
    /// The target node; of an undirected edge, the other endpoint.
    pub(crate) dst: u64,
    /// The edge type.
    pub(crate) ty: u64,
    /// Whether the edge has a source and a target.
    pub(crate) directed: bool,
    /// The properties, by key token.
    pub(crate) props: Vec<(u64, Value)>,
}

impl EdgeRecord {
    /// The edge's endpoints and type.
    pub(crate) fn ends(&self) -> EdgeEnds {
        EdgeEnds {
            src: self.src,
            dst: self.dst,
            ty: self.ty,
            directed: self.directed,
        }
    }
}

/// A node's labels and properties.
pub(crate) type NodeRecord = (Vec<u64>, Vec<(u64, Value)>);

/// A node record checked as [`record::decode`] checks it and kept encoded:
/// its labels and each property are decoded when they are read
/// ([`NodeBytes::labels`], [`NodeBytes::property`]).
///
/// PERF (rmp #243): a label test decoded every property of the node,
/// though a node the filter rejects has no property read, and a row reads
/// few properties of the others (Portal BASE, cap 25 %: decode 25.2 % of
/// the pass under label tests). PostgreSQL
/// deforms a tuple only up to the attribute asked for (R-PG @ `71e406c`
/// `src/backend/executor/execTuples.c:351-357, 1033` `slot_deform_heap_tuple`,
/// `tts_nvalid`).
#[derive(Debug)]
pub(crate) struct NodeBytes {
    bytes: Vec<u8>,
    /// Where the properties start in `bytes`.
    at: usize,
}

impl NodeBytes {
    /// The record `v`, or `None` where [`record::decode`] returns `None`.
    pub(crate) fn new(v: Vec<u8>) -> Option<NodeBytes> {
        let at = record::check(&v)?;
        Some(NodeBytes { bytes: v, at })
    }

    /// The labels, in ascending order.
    ///
    /// PERF (rmp #670): decoded here and not in [`NodeBytes::new`], where
    /// every read of a property allocated them too.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for bytes [`NodeBytes::new`] did not accept:
    /// never reached.
    pub(crate) fn labels(&self) -> Result<Vec<u64>> {
        record::decode_labels(&self.bytes).ok_or_else(|| corrupt("malformed node record"))
    }

    /// The value of property `key`, [`Value::Null`] if absent: the value
    /// [`record::decode`] gives it.
    pub(crate) fn property(&self, key: u64) -> Option<Value> {
        record::property(&self.bytes[self.at..], key)
    }

    /// The bytes of the encoded properties.
    pub(crate) fn props_len(&self) -> usize {
        self.bytes.len() - self.at
    }

    /// The bytes of the encoded record.
    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }
}

/// The key of an element in the node or edge tree.
pub(crate) fn element_key(id: u64) -> [u8; 8] {
    id.to_be_bytes()
}

/// The element identifier of a node- or edge-tree key.
pub(crate) fn element_of(k: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(k.try_into().ok()?))
}

/// The adjacency key of `a`.
pub(crate) fn adj_key(a: Adj) -> [u8; ADJ_KEY_LEN] {
    let mut k = [0u8; ADJ_KEY_LEN];
    k[0..8].copy_from_slice(&a.node.to_be_bytes());
    k[8] = a.dir;
    k[9..17].copy_from_slice(&a.ty.to_be_bytes());
    k[17..25].copy_from_slice(&a.nbr.to_be_bytes());
    k[25..33].copy_from_slice(&a.edge.to_be_bytes());
    k
}

/// The adjacency entry of key `k`; `None` if malformed.
pub(crate) fn decode_adj(k: &[u8]) -> Option<Adj> {
    if k.len() != ADJ_KEY_LEN || k[8] > UND {
        return None;
    }
    let be = |at: usize| u64::from_be_bytes(k[at..at + 8].try_into().expect("8 bytes"));
    Some(Adj {
        node: be(0),
        dir: k[8],
        ty: be(9),
        nbr: be(17),
        edge: be(25),
    })
}

/// The adjacency prefix of `node`, of its entries in `dir`, of its
/// entries in `dir` of type `ty` (TS-06 Expansion).
/// The first key above every key that starts with `p`
/// (`Interval::prefix(p).hi`), in `buf` when it fits; `None` when no key
/// is above them.
fn prefix_end<'b>(p: &[u8], buf: &'b mut [u8; 32]) -> Option<std::borrow::Cow<'b, [u8]>> {
    let i = p.iter().rposition(|&b| b < 0xFF)?;
    if i < buf.len() {
        buf[..=i].copy_from_slice(&p[..=i]);
        buf[i] += 1;
        Some(std::borrow::Cow::Borrowed(&buf[..=i]))
    } else {
        crate::tx::conflict::Interval::prefix(p)
            .hi
            .map(std::borrow::Cow::Owned)
    }
}

fn adj_prefix(node: u64, dir: Option<u8>, ty: Option<u64>) -> Vec<u8> {
    // PERF: one allocation, room for the neighbour `expand_into_chunk`
    // appends (25 bytes), instead of one growth per part (rmp #221).
    let mut p = Vec::with_capacity(25);
    p.extend_from_slice(&node.to_be_bytes());
    if let Some(d) = dir {
        p.push(d);
        if let Some(t) = ty {
            p.extend_from_slice(&t.to_be_bytes());
        }
    }
    p
}

fn too_large(_: record::TooLarge) -> Error {
    Error::InvalidArgument("a record too large or with a value out of range")
}

fn encode_node(labels: &[u64], props: &[(u64, Value)]) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    record::encode(labels, props, &mut v).map_err(too_large)?;
    Ok(v)
}

/// The endpoints and type of an edge: what the fixed part of its record
/// holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EdgeEnds {
    /// The source node, or the lower endpoint of an undirected edge.
    pub(crate) src: u64,
    /// The target node, or the other endpoint of an undirected edge.
    pub(crate) dst: u64,
    /// The edge type.
    pub(crate) ty: u64,
    /// Whether the edge has a source and a target.
    pub(crate) directed: bool,
}

impl EdgeEnds {
    /// A directed edge of type `ty` from `src` to `dst`.
    pub(crate) fn directed(src: u64, dst: u64, ty: u64) -> EdgeEnds {
        EdgeEnds {
            src,
            dst,
            ty,
            directed: true,
        }
    }

    /// An undirected edge of type `ty` between `a` and `b`, in any order.
    pub(crate) fn undirected(a: u64, b: u64, ty: u64) -> EdgeEnds {
        EdgeEnds {
            src: a.min(b),
            dst: a.max(b),
            ty,
            directed: false,
        }
    }

    /// An edge of type `ty` from `a` to `b` if `directed`, else between them.
    pub(crate) fn new(a: u64, b: u64, ty: u64, directed: bool) -> EdgeEnds {
        if directed {
            EdgeEnds::directed(a, b, ty)
        } else {
            EdgeEnds::undirected(a, b, ty)
        }
    }

    /// The fixed part of the edge's record.
    pub(crate) fn encode(&self) -> [u8; EDGE_ENDS] {
        let ty = if self.directed {
            self.ty
        } else {
            self.ty | UNDIRECTED
        };
        let mut b = [0u8; EDGE_ENDS];
        b[0..8].copy_from_slice(&self.src.to_be_bytes());
        b[8..16].copy_from_slice(&self.dst.to_be_bytes());
        b[16..24].copy_from_slice(&ty.to_be_bytes());
        b
    }

    /// The fixed part of edge record `v`; `None` if it is malformed: too
    /// short, or of an undirected edge whose endpoints are not in order.
    pub(crate) fn decode(v: &[u8]) -> Option<EdgeEnds> {
        let be = |at: usize| Some(u64::from_be_bytes(v.get(at..at + 8)?.try_into().ok()?));
        let (src, dst, ty) = (be(0)?, be(8)?, be(16)?);
        let directed = ty & UNDIRECTED == 0;
        (directed || src <= dst).then_some(EdgeEnds {
            src,
            dst,
            ty: ty & !UNDIRECTED,
            directed,
        })
    }

    /// The adjacency entries of the edge, whose identifier is `edge`: OUT at
    /// the source and IN at the target, or UND at each endpoint, once for an
    /// undirected self-loop.
    pub(crate) fn entries(&self, edge: u64) -> impl Iterator<Item = Adj> + use<> {
        let (out, into) = if self.directed { (OUT, IN) } else { (UND, UND) };
        let EdgeEnds { src, dst, ty, .. } = *self;
        let n = if self.directed || src != dst { 2 } else { 1 };
        [(src, out, dst), (dst, into, src)]
            .into_iter()
            .take(n)
            .map(move |(node, dir, nbr)| Adj {
                node,
                dir,
                ty,
                nbr,
                edge,
            })
    }
}

/// Bytes of the fixed part of an edge record: endpoints and type.
pub(crate) const EDGE_ENDS: usize = 24;

/// The record of a directed edge.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for properties too large to encode.
pub(crate) fn encode_edge(src: u64, dst: u64, ty: u64, props: &[(u64, Value)]) -> Result<Vec<u8>> {
    encode_edge_of(&EdgeEnds::directed(src, dst, ty), props)
}

/// The record of the edge `ends` with `props`.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for properties too large to encode.
pub(crate) fn encode_edge_of(ends: &EdgeEnds, props: &[(u64, Value)]) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity(32);
    v.extend_from_slice(&ends.encode());
    record::encode(&[], props, &mut v).map_err(too_large)?;
    Ok(v)
}

/// The edge record of an edge-tree value; `None` if malformed.
pub(crate) fn decode_edge(v: &[u8]) -> Option<EdgeRecord> {
    let e = EdgeEnds::decode(v)?;
    let (labels, props) = record::decode(&v[EDGE_ENDS..])?;
    labels.is_empty().then_some(EdgeRecord {
        src: e.src,
        dst: e.dst,
        ty: e.ty,
        directed: e.directed,
        props,
    })
}

/// [`decode_edge`] that builds only the properties whose key is in the
/// slice `keys` returns for the edge type, and checks the others without
/// building them ([`record::decode_selected`]): `None` exactly when
/// [`decode_edge`] returns `None`.
pub(crate) fn decode_edge_selected<'k>(
    v: &[u8],
    keys: impl FnOnce(u64) -> &'k [u64],
) -> Option<EdgeRecord> {
    let e = EdgeEnds::decode(v)?;
    let (labels, props) = record::decode_selected(&v[EDGE_ENDS..], |_| keys(e.ty))?;
    labels.is_empty().then_some(EdgeRecord {
        src: e.src,
        dst: e.dst,
        ty: e.ty,
        directed: e.directed,
        props,
    })
}

/// The element a node write gives the constraint checks ([`crate::index`]).
fn node_element(labels: &[u64], props: &[(u64, Value)]) -> Element {
    Element {
        tokens: labels.to_vec(),
        props: props.to_vec(),
    }
}

/// The element an edge write gives the constraint checks.
fn edge_element(ty: u64, props: &[(u64, Value)]) -> Element {
    Element {
        tokens: vec![ty],
        props: props.to_vec(),
    }
}

fn corrupt(what: &str) -> Error {
    Error::Corruption(what.into())
}

impl Transaction {
    /// The trees of graph `id`, as the snapshot sees its catalog entry.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the snapshot sees no graph `id`; errors of
    /// [`Transaction::object`].
    pub(crate) fn graph(&mut self, id: u64) -> Result<Graph> {
        let Some(o) = self.object(id)? else {
            return Err(Error::NotFound(Missing::Graph));
        };
        let (Kind::Graph, Definition::Graph(d)) = (o.kind, o.definition) else {
            return Err(Error::NotFound(Missing::Graph));
        };
        Ok(Graph {
            id,
            nodes: self.tree(d.nodes)?,
            edges: self.tree(d.edges)?,
            adj: self.tree(d.adj)?,
            degree: d.degree,
        })
    }

    /// Takes the graph S lock of a writer of `g` and records `g` for the
    /// statistics of the commit.
    fn graph_writer(&mut self, g: &Graph) -> Result<()> {
        self.lock_resource(Resource::Graph(g.id), Mode::S)?;
        // A fast initial load that committed after the snapshot changed
        // the graph: the write-write rule (TS-15, TS-26 step 6).
        if [g.nodes, g.edges, g.adj]
            .iter()
            .any(|t| self.hidden(t.id()))
        {
            return Err(self.abort_with(Error::Serialization));
        }
        if !self.graphs.iter().any(|x| x.id == g.id) {
            self.graphs.push(*g);
        }
        // A write set that has spilled holds the graph X lock of every graph
        // it writes (TS-15 Escalation).
        if self.writes.spilled() {
            self.escalate(g)?;
        }
        Ok(())
    }

    /// Fails with [`Error::InvalidArgument`] unless every identifier of
    /// `ids` is a token of `kind`: a label or edge type is stored by its
    /// token, drawn from the token table (TS-17 Tokens), as Neo4j resolves
    /// a token identifier only through its token holder, which throws for
    /// an unknown one (R-NEO `community/token-api/.../TokenHolder.java:77`).
    fn tokens_are(&self, kind: TokenKind, ids: &[u64]) -> Result<()> {
        let tokens = &self.engine().core().catalog.tokens;
        if ids.iter().all(|&id| tokens.kind(id) == Some(kind)) {
            Ok(())
        } else {
            Err(Error::InvalidArgument(match kind {
                TokenKind::Label => "a label that is not a label token",
                TokenKind::EdgeType => "an edge type that is not an edge-type token",
                TokenKind::PropertyKey => "a property key that is not a property-key token",
            }))
        }
    }

    /// Takes the S schema lock of each label or edge type of `tokens`.
    fn schema(&mut self, g: &Graph, tokens: &[u64]) -> Result<()> {
        for &token in tokens {
            self.lock_resource(Resource::Schema { graph: g.id, token }, Mode::S)?;
        }
        Ok(())
    }

    /// Takes the existence lock of `node` in `mode`, then applies the
    /// write-write rule: a `deleted_ts` above the snapshot fails the
    /// transaction with [`Error::Serialization`]; label and property
    /// changes do not count (TS-15).
    fn existence(&mut self, g: &Graph, node: u64, mode: Mode) -> Result<()> {
        self.lock_resource(Resource::Existence { graph: g.id, node }, mode)?;
        if g.nodes.is_pending() {
            return Ok(());
        }
        let mut v = Vec::new();
        match self
            .engine()
            .store()
            .get_stamped(g.nodes, &element_key(node), &mut v)
        {
            Ok(Some(st)) if st.deleted > self.snapshot() => {
                Err(self.abort_with(Error::Serialization))
            }
            Ok(_) => Ok(()),
            Err(e) => Err(self.abort_with(e)),
        }
    }

    /// Creates a node of `g` with `labels` and `props` and returns its
    /// identifier.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a label that is not a label token or
    /// a record too large to encode; the errors of [`Transaction::put`].
    pub(crate) fn create_node(
        &mut self,
        g: &Graph,
        labels: &[u64],
        props: &[(u64, Value)],
    ) -> Result<u64> {
        self.check_active()?;
        self.tokens_are(TokenKind::Label, labels)?;
        let v = encode_node(labels, props)?;
        self.graph_writer(g)?;
        self.schema(g, labels)?;
        let id = match self.engine().core().ids.element() {
            Ok(id) => id,
            Err(e) => return Err(self.abort_with(e)),
        };
        self.unique_values(g, Entity::Node, id, &node_element(labels, props))?;
        self.put(g.nodes, &element_key(id), &v)?;
        Ok(id)
    }

    /// Node `id` of `g` as the snapshot sees it with this transaction's
    /// changes: its labels and properties.
    ///
    /// # Errors
    ///
    /// Errors of [`Transaction::get`]; [`Error::Corruption`] for a
    /// malformed record.
    pub(crate) fn node(&mut self, g: &Graph, id: u64) -> Result<Option<NodeRecord>> {
        match self.get(g.nodes, &element_key(id))? {
            None => Ok(None),
            Some(v) => record::decode(&v)
                .map(Some)
                .ok_or_else(|| corrupt("malformed node record")),
        }
    }

    /// [`Transaction::node`] with the properties left encoded
    /// ([`NodeBytes`]).
    ///
    /// # Errors
    ///
    /// As [`Transaction::node`].
    pub(crate) fn node_bytes(&mut self, g: &Graph, id: u64) -> Result<Option<NodeBytes>> {
        match self.get(g.nodes, &element_key(id))? {
            None => Ok(None),
            Some(v) => NodeBytes::new(v)
                .map(Some)
                .ok_or_else(|| corrupt("malformed node record")),
        }
    }

    /// Replaces the labels and properties of node `id` of `g` (FR-TYPE-003:
    /// its identifier stays).
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the snapshot sees no such node; as
    /// [`Transaction::create_node`].
    pub(crate) fn set_node(
        &mut self,
        g: &Graph,
        id: u64,
        labels: &[u64],
        props: &[(u64, Value)],
    ) -> Result<()> {
        self.check_active()?;
        self.tokens_are(TokenKind::Label, labels)?;
        let v = encode_node(labels, props)?;
        self.graph_writer(g)?;
        let Some((old, _)) = self.node(g, id)? else {
            return Err(Error::NotFound(Missing::Node));
        };
        let both: BTreeSet<u64> = old.iter().chain(labels).copied().collect();
        self.schema(g, &both.into_iter().collect::<Vec<_>>())?;
        self.unique_values(g, Entity::Node, id, &node_element(labels, props))?;
        self.put(g.nodes, &element_key(id), &v)
    }

    /// Changes node `id` of `g` with `f`, applied to its labels and
    /// properties.
    fn change_node(
        &mut self,
        g: &Graph,
        id: u64,
        f: impl FnOnce(&mut Vec<u64>, &mut Vec<(u64, Value)>),
    ) -> Result<()> {
        let Some((mut labels, mut props)) = self.node(g, id)? else {
            return Err(Error::NotFound(Missing::Node));
        };
        f(&mut labels, &mut props);
        self.set_node(g, id, &labels, &props)
    }

    /// Adds label `label` to node `id` of `g`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::set_node`].
    pub(crate) fn add_label(&mut self, g: &Graph, id: u64, label: u64) -> Result<()> {
        self.change_node(g, id, |l, _| l.push(label))
    }

    /// Removes label `label` from node `id` of `g`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::set_node`].
    pub(crate) fn remove_label(&mut self, g: &Graph, id: u64, label: u64) -> Result<()> {
        self.change_node(g, id, |l, _| l.retain(|x| *x != label))
    }

    /// Sets property `key` of node `id` of `g` to `value`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::set_node`].
    pub(crate) fn set_property(
        &mut self,
        g: &Graph,
        id: u64,
        key: u64,
        value: Value,
    ) -> Result<()> {
        self.change_node(g, id, |_, p| {
            p.retain(|(k, _)| *k != key);
            p.push((key, value));
        })
    }

    /// Removes property `key` of node `id` of `g`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::set_node`].
    pub(crate) fn remove_property(&mut self, g: &Graph, id: u64, key: u64) -> Result<()> {
        self.change_node(g, id, |_, p| p.retain(|(k, _)| *k != key))
    }

    /// Deletes node `id` of `g`. A node with edges is deleted only with
    /// `detach`, which deletes its edges in the same call. Returns whether
    /// the snapshot saw the node.
    ///
    /// # Errors
    ///
    /// [`Error::EdgesStillExist`] (GQLSTATUS G1001) for a node with edges
    /// without `detach`; [`Error::Serialization`] when an edge at the node
    /// committed after the snapshot (module documentation); the errors of
    /// [`Transaction::delete`].
    pub(crate) fn delete_node(&mut self, g: &Graph, id: u64, detach: bool) -> Result<bool> {
        Ok(self.delete_node_counting(g, id, detach)?.is_some())
    }

    /// As [`Transaction::delete_node`], returning `None` when the snapshot
    /// did not see the node, else the number of edges the call deleted
    /// with it (zero without `detach`), for the statement's counters.
    ///
    /// # Errors
    ///
    /// As [`Transaction::delete_node`].
    pub(crate) fn delete_node_counting(
        &mut self,
        g: &Graph,
        id: u64,
        detach: bool,
    ) -> Result<Option<u64>> {
        self.check_active()?;
        self.graph_writer(g)?;
        self.existence(g, id, Mode::X)?;
        let Some((labels, _)) = self.node(g, id)? else {
            return Ok(None);
        };
        let mut detached = 0u64;
        self.schema(g, &labels)?;
        // The node's edges, deleted in chunks of `ADJ_CHUNK` (TS-14
        // Cursors): each chunk's cursor starts after the last key of the
        // one before, so the deletes a chunk adds to the write set are
        // merged into the next one and never disturb its iteration. A
        // self-loop's second entry finds its edge already deleted.
        let range = crate::tx::conflict::Interval::prefix(&id.to_be_bytes());
        let mut from = range.lo.clone();
        let mut edges = Vec::with_capacity(ADJ_CHUNK);
        loop {
            edges.clear();
            let mut bad = false;
            let resume =
                self.scan_chunk(g.adj, &from, range.hi.as_deref(), ADJ_CHUNK, |k, _| {
                    match decode_adj(k) {
                        Some(a) => edges.push(a.edge),
                        None => bad = true,
                    }
                    !bad
                })?;
            if bad {
                return Err(corrupt("malformed adjacency key"));
            }
            if !edges.is_empty() && !detach {
                return Err(Error::EdgesStillExist);
            }
            for &e in &edges {
                if self.delete_edge(g, e)? {
                    detached += 1;
                }
            }
            match resume {
                Some(r) => from = r,
                None => break,
            }
        }
        if !g.adj.is_pending() {
            let snapshot = self.snapshot();
            let mut later = false;
            let r =
                self.engine()
                    .store()
                    .scan_prefix_stamped(g.adj, &id.to_be_bytes(), |_, _, st| {
                        later = st.deleted == 0 && st.created > snapshot;
                        !later
                    });
            if let Err(e) = r {
                return Err(self.abort_with(e));
            }
            if later {
                return Err(self.abort_with(Error::Serialization));
            }
        }
        self.delete(g.nodes, &element_key(id))?;
        Ok(Some(detached))
    }

    /// Whether this transaction deleted node (`node` true) or edge `id` of
    /// `g`: its write set holds a delete stamp for the element's key. A
    /// statement uses it to tell a referent it deleted (GQLSTATUS 22G11,
    /// G1002) from an element no graph of it holds.
    ///
    /// # Errors
    ///
    /// Errors of [`crate::tx::writeset::WriteSet::get`].
    pub(crate) fn deleted_here(&self, g: &Graph, node: bool, id: u64) -> Result<bool> {
        let tree = if node { g.nodes } else { g.edges };
        Ok(matches!(
            self.writes.get(tree.id(), &element_key(id))?,
            Some(None)
        ))
    }

    /// Whether a graph other than `g` that the snapshot sees holds node
    /// (`node` true) or edge `id`, with this transaction's writes. Element
    /// identifiers are engine-wide (one allocator, `ids.element`), so such an
    /// element belongs to that graph only. Called only when `g` does not hold
    /// the element, so other writes pay nothing for it; it takes no lock,
    /// because an element never moves to another graph.
    ///
    /// # Errors
    ///
    /// Errors of [`Transaction::graph_ids`], [`Transaction::graph`] and
    /// [`Transaction::get_locked`].
    pub(crate) fn elsewhere(&mut self, g: &Graph, node: bool, id: u64) -> Result<bool> {
        for other in self.graph_ids()? {
            if other == g.id {
                continue;
            }
            let h = self.graph(other)?;
            let tree = if node { h.nodes } else { h.edges };
            if self.get_locked(tree, &element_key(id))?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes the existence lock of `node` in X mode for a change of its
    /// labels in a graph of a closed type (module documentation), before
    /// the change is written: a transaction that holds the lock in S mode
    /// and goes on to write the node's record then finds that record free.
    ///
    /// # Errors
    ///
    /// [`Error::Deadlock`]; [`Error::Serialization`] for a node deleted
    /// after the snapshot; errors of [`Transaction::lock_resource`].
    pub(crate) fn lock_relabel(&mut self, g: &Graph, node: u64) -> Result<()> {
        self.check_active()?;
        self.graph_writer(g)?;
        self.existence(g, node, Mode::X)
    }

    /// The latest committed labels of `node` in `g` if its record was
    /// written after the snapshot; `None` if it was not, if this
    /// transaction wrote it (it then holds the record's X lock) or if the
    /// node does not exist. Under the node's existence lock and in a graph
    /// of a closed type, the labels stay so until this transaction ends.
    ///
    /// # Errors
    ///
    /// Storage errors; [`Error::Corruption`] for a malformed record.
    pub(crate) fn labels_since(&mut self, g: &Graph, node: u64) -> Result<Option<Vec<u64>>> {
        self.check_active()?;
        let key = element_key(node);
        if g.nodes.is_pending() {
            return Ok(None);
        }
        match self.writes.get(g.nodes.id(), &key) {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(None),
            Err(e) => return Err(self.abort_with(e)),
        }
        let mut v = Vec::new();
        let r = self.engine().store().get_stamped(g.nodes, &key, &mut v);
        match r {
            Ok(Some(st)) if st.created > self.snapshot() && st.deleted == 0 => NodeBytes::new(v)
                .and_then(|n| n.labels().ok().map(Some))
                .ok_or_else(|| corrupt("malformed node record")),
            Ok(_) => Ok(None),
            Err(e) => Err(self.abort_with(e)),
        }
    }

    /// The first live adjacency entry of `node` in `g`, from key `from`
    /// (`None`: the first), that was committed after the snapshot, and the
    /// key to resume from, `None` when the node's entries are done. Reads
    /// at most `limit` entries, so that the caller can check its status.
    ///
    /// # Errors
    ///
    /// Storage errors; [`Error::Corruption`] for a malformed key.
    pub(crate) fn edge_since(
        &mut self,
        g: &Graph,
        node: u64,
        from: Option<&[u8]>,
        limit: usize,
    ) -> Result<(Option<Adj>, Option<Vec<u8>>)> {
        self.check_active()?;
        if g.adj.is_pending() {
            return Ok((None, None));
        }
        let range = Interval::prefix(&node.to_be_bytes());
        let snapshot = self.snapshot();
        let (mut n, mut found, mut resume) = (0, None, None);
        let r = self.engine().store().scan_range_stamped(
            g.adj,
            from.unwrap_or(&range.lo),
            range.hi.as_deref(),
            |k, _, st| {
                n += 1;
                if st.deleted == 0 && st.created > snapshot {
                    found = Some(decode_adj(k));
                }
                if found.is_none() && n < limit {
                    return true;
                }
                resume = Some([k, &[0]].concat());
                false
            },
        );
        if let Err(e) = r {
            return Err(self.abort_with(e));
        }
        match found {
            Some(None) => Err(corrupt("malformed adjacency key")),
            Some(a) => Ok((a, resume)),
            None => Ok((None, resume)),
        }
    }

    /// Creates an edge of type `ty` from `src` to `dst` in `g`, with
    /// `props`, and returns its identifier.
    ///
    /// # Errors
    ///
    /// [`Error::EndpointDeleted`] (G1002) for an endpoint this transaction
    /// deleted; [`Error::EndpointElsewhere`] (G1003) for an endpoint that
    /// another graph holds; [`Error::NotFound`] for another endpoint the
    /// snapshot does not see; [`Error::Serialization`] for an endpoint deleted after the snapshot;
    /// [`Error::InvalidArgument`] for an edge type that is not an
    /// edge-type token; as [`Transaction::create_node`].
    pub(crate) fn create_edge(
        &mut self,
        g: &Graph,
        src: u64,
        dst: u64,
        ty: u64,
        props: &[(u64, Value)],
    ) -> Result<u64> {
        self.insert_edge(g, EdgeEnds::directed(src, dst, ty), props)
    }

    /// Creates an undirected edge of type `ty` between `a` and `b` in `g`,
    /// in any order and possibly the same node, with `props`, and returns
    /// its identifier.
    ///
    /// # Errors
    ///
    /// As [`Transaction::create_edge`].
    pub(crate) fn create_undirected_edge(
        &mut self,
        g: &Graph,
        a: u64,
        b: u64,
        ty: u64,
        props: &[(u64, Value)],
    ) -> Result<u64> {
        self.insert_edge(g, EdgeEnds::undirected(a, b, ty), props)
    }

    /// Creates the edge `ends` of `g`: [`Transaction::create_edge`] and
    /// [`Transaction::create_undirected_edge`].
    ///
    /// # Errors
    ///
    /// As [`Transaction::create_edge`].
    pub(crate) fn insert_edge(
        &mut self,
        g: &Graph,
        ends: EdgeEnds,
        props: &[(u64, Value)],
    ) -> Result<u64> {
        let EdgeEnds { src, dst, ty, .. } = ends;
        self.check_active()?;
        self.tokens_are(TokenKind::EdgeType, &[ty])?;
        let v = encode_edge_of(&ends, props)?;
        self.graph_writer(g)?;
        self.schema(g, &[ty])?;
        for n in [src.min(dst), src.max(dst)] {
            self.existence(g, n, Mode::S)?;
        }
        // Under the existence locks: no read is recorded, so a concurrent
        // label or property change of an endpoint fails nothing (TS-15).
        for n in [src, dst] {
            if self.get_locked(g.nodes, &element_key(n))?.is_none() {
                return Err(if self.deleted_here(g, true, n)? {
                    Error::EndpointDeleted
                } else if self.elsewhere(g, true, n)? {
                    Error::EndpointElsewhere
                } else {
                    Error::NotFound(Missing::EndpointNode)
                });
            }
        }
        let id = match self.engine().core().ids.element() {
            Ok(id) => id,
            Err(e) => return Err(self.abort_with(e)),
        };
        self.unique_values(g, Entity::Edge, id, &edge_element(ty, props))?;
        self.put(g.edges, &element_key(id), &v)?;
        for a in ends.entries(id) {
            self.put(g.adj, &adj_key(a), &[])?;
        }
        Ok(id)
    }

    /// Edge `id` of `g` as the snapshot sees it with this transaction's
    /// changes.
    ///
    /// # Errors
    ///
    /// As [`Transaction::node`].
    pub(crate) fn edge(&mut self, g: &Graph, id: u64) -> Result<Option<EdgeRecord>> {
        match self.get(g.edges, &element_key(id))? {
            None => Ok(None),
            Some(v) => decode_edge(&v)
                .map(Some)
                .ok_or_else(|| corrupt("malformed edge record")),
        }
    }

    /// Replaces the properties of edge `id` of `g`.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the snapshot sees no such edge; as
    /// [`Transaction::create_node`].
    pub(crate) fn set_edge(&mut self, g: &Graph, id: u64, props: &[(u64, Value)]) -> Result<()> {
        self.check_active()?;
        self.graph_writer(g)?;
        let Some(e) = self.edge(g, id)? else {
            return Err(Error::NotFound(Missing::Edge));
        };
        let v = encode_edge_of(&e.ends(), props)?;
        self.schema(g, &[e.ty])?;
        self.unique_values(g, Entity::Edge, id, &edge_element(e.ty, props))?;
        self.put(g.edges, &element_key(id), &v)
    }

    /// Deletes edge `id` of `g` and its adjacency entries. Returns
    /// whether the snapshot saw the edge.
    ///
    /// # Errors
    ///
    /// [`Error::Serialization`] for an endpoint deleted, or an edge
    /// changed, after the snapshot; the errors of [`Transaction::delete`].
    pub(crate) fn delete_edge(&mut self, g: &Graph, id: u64) -> Result<bool> {
        self.check_active()?;
        self.graph_writer(g)?;
        let Some(e) = self.edge(g, id)? else {
            return Ok(false);
        };
        self.schema(g, &[e.ty])?;
        for n in [e.src.min(e.dst), e.src.max(e.dst)] {
            self.existence(g, n, Mode::S)?;
        }
        self.delete(g.edges, &element_key(id))?;
        for a in e.ends().entries(id) {
            self.delete(g.adj, &adj_key(a))?;
        }
        Ok(true)
    }

    /// The adjacency entries of `node` in `g` in direction `dir`, of type
    /// `ty` or of every type, as the snapshot sees them with this
    /// transaction's changes: one descent and a scan of the prefix (TS-06
    /// Expansion), read in chunks ([`Transaction::expand_chunk`]). The
    /// result holds every entry; the executor's `Expand` reads chunk by
    /// chunk instead (TS-20).
    ///
    /// # Errors
    ///
    /// As [`Transaction::expand_chunk`].
    pub(crate) fn expand(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        ty: Option<u64>,
    ) -> Result<Vec<Adj>> {
        let mut out = Vec::new();
        let mut from = None;
        loop {
            from = self.expand_chunk(g, node, dir, ty, from.as_deref(), ADJ_CHUNK, &mut out)?;
            if from.is_none() {
                return Ok(out);
            }
        }
    }

    /// Appends to `out` at most `limit` adjacency entries of `node` in `g`
    /// in direction `dir`, of type `ty` or of every type, as the snapshot
    /// sees them with this transaction's changes, from key `from` (`None`:
    /// the first), through a cursor that holds one leaf (TS-14 Cursors).
    /// Returns the key to resume from, `None` when the node's entries are
    /// done.
    ///
    /// # Errors
    ///
    /// Errors of [`Transaction::scan_chunk`]; [`Error::Corruption`] for a
    /// malformed key.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn expand_chunk(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        ty: Option<u64>,
        from: Option<&[u8]>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<Option<Vec<u8>>> {
        self.adj_chunk(g, &adj_prefix(node, Some(dir), ty), from, limit, out)
    }

    /// Finds the leaves of the records of the nodes `ids`, one per row, for
    /// the reads that follow ([`Transaction::find_ahead`]).
    pub(crate) fn find_nodes(&mut self, g: &Graph, ids: impl Iterator<Item = Option<u64>>) -> bool {
        self.find_ahead(ahead::NODES, g.nodes, &[], ids)
    }

    /// Finds the leaves in which the adjacency of the nodes `ids`, one per
    /// row, starts in direction `dir` with type `ty`, for the
    /// [`Transaction::expand_chunk`] calls that follow
    /// ([`Transaction::find_ahead`]).
    pub(crate) fn find_edges(
        &mut self,
        g: &Graph,
        dir: u8,
        ty: Option<u64>,
        ids: impl Iterator<Item = Option<u64>>,
    ) -> bool {
        let prefix = adj_prefix(0, Some(dir), ty);
        self.find_ahead(ahead::EDGES, g.adj, &prefix[8..], ids)
    }

    /// As [`Transaction::expand_chunk`], for the entries of type `ty`
    /// whose other endpoint is `nbr`: a scan of the prefix `(node, dir,
    /// ty, nbr)`, the point lookup of TS-20 `ExpandInto` (rmp #144).
    ///
    /// # Errors
    ///
    /// As [`Transaction::expand_chunk`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn expand_into_chunk(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        ty: u64,
        nbr: u64,
        from: Option<&[u8]>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<Option<Vec<u8>>> {
        let mut prefix = adj_prefix(node, Some(dir), Some(ty));
        prefix.extend_from_slice(&nbr.to_be_bytes());
        self.adj_chunk(g, &prefix, from, limit, out)
    }

    /// As [`Transaction::expand_chunk`] of every type, for the entries
    /// whose other endpoint is `nbr`: a skip scan of the type component
    /// (rmp #154). From the current position it reads the first entry,
    /// which names the next type `t`, then the entries of the prefix
    /// `(node, dir, t, nbr)`, then moves past `(node, dir, t)` to the next
    /// type, until the prefix `(node, dir)` ends. It reads one entry per
    /// type plus the matching entries, as MySQL's skip scan range access
    /// and PostgreSQL 18's B-tree skip scan read an index whose leading
    /// column is not constrained.
    ///
    /// # Errors
    ///
    /// As [`Transaction::expand_chunk`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn expand_into_any_type_chunk(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        nbr: u64,
        from: Option<&[u8]>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<Option<Vec<u8>>> {
        let all = crate::tx::conflict::Interval::prefix(&adj_prefix(node, Some(dir), None));
        let mut pos = from.map_or_else(|| all.lo.clone(), <[u8]>::to_vec);
        let start = out.len();
        // A chunk that ended inside the entries of `(node, dir, t, nbr)`
        // resumes within them, so that their end is not read as an entry.
        if let Some(f) = from
            && f.len() > 25
            && f.starts_with(&all.lo)
            && f[17..25] == nbr.to_be_bytes()
        {
            let run = &f[..25];
            if let Some(resume) = self.adj_chunk(g, run, Some(f), limit, out)? {
                return Ok(Some(resume));
            }
            match crate::tx::conflict::Interval::prefix(&f[..17]).hi {
                Some(end) => pos = end,
                None => return Ok(None),
            }
        }
        loop {
            // The first entry at or after `pos`: its type is the next one.
            let mut first = None;
            self.scan_chunk(g.adj, &pos, all.hi.as_deref(), 1, |k, _| {
                first = Some(k.to_vec());
                true
            })?;
            let Some(k) = first else {
                return Ok(None);
            };
            let a = decode_adj(&k).ok_or_else(|| corrupt("malformed adjacency key"))?;
            let mut run = adj_prefix(node, Some(dir), Some(a.ty));
            let type_end = crate::tx::conflict::Interval::prefix(&run).hi;
            if a.nbr <= nbr {
                run.extend_from_slice(&nbr.to_be_bytes());
                let lo = if a.nbr == nbr {
                    // The entry read above is the first of the run.
                    out.push(a);
                    let mut next = k;
                    next.push(0);
                    if out.len() - start >= limit {
                        return Ok(Some(next));
                    }
                    Some(next)
                } else {
                    None
                };
                let resume =
                    self.adj_chunk(g, &run, lo.as_deref(), limit - (out.len() - start), out)?;
                if resume.is_some() {
                    return Ok(resume);
                }
            }
            match type_end {
                Some(end) => pos = end,
                None => return Ok(None),
            }
        }
    }

    /// Appends to `out` the entries that [`Transaction::expand_chunk`] reads,
    /// when they are fewer than `limit` and in one leaf, and the transaction
    /// wrote nothing to the tree: one descent. Else `false`, and `out` is as
    /// it was.
    ///
    /// # Errors
    ///
    /// As [`Transaction::expand_chunk`].
    pub(crate) fn expand_in_place(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        ty: Option<u64>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<bool> {
        let prefix = adj_prefix(node, Some(dir), ty);
        let mut end = [0u8; 32];
        let hi = prefix_end(&prefix, &mut end);
        self.adj_in_place(g, &prefix, hi.as_deref(), limit, out)
    }

    /// Records the read that [`Transaction::expand_into_chunk`] of the same
    /// entries makes, for a caller that knows them from the adjacency of
    /// `node` or of `nbr` in the same snapshot.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn read_into(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        ty: u64,
        nbr: u64,
    ) -> Result<()> {
        let mut prefix = adj_prefix(node, Some(dir), Some(ty));
        prefix.extend_from_slice(&nbr.to_be_bytes());
        self.read_nothing(g.adj, &prefix)
    }

    /// Records the read that [`Transaction::expand_into_any_type_chunk`] of
    /// the same entries makes, for a caller that knows them, as
    /// [`Transaction::read_into`] does.
    ///
    /// That read depends on `nbr` and on the first entry of each type of
    /// `node` in `dir`: up to and with it, then the entries of the type
    /// towards `nbr` unless it is past them. `firsts` holds these entries, in
    /// key order; when it is `None` they are read here, one per type, and
    /// given to `keep`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::expand_chunk`].
    pub(crate) fn read_into_any_type(
        &mut self,
        g: &Graph,
        node: u64,
        dir: u8,
        nbr: u64,
        firsts: Option<&[Adj]>,
        mut keep: impl FnMut(Adj),
    ) -> Result<()> {
        use crate::tx::conflict::Interval;
        let all = Interval::prefix(&adj_prefix(node, Some(dir), None));
        let mut known = firsts.map(<[Adj]>::iter);
        let mut pos = all.lo;
        loop {
            let first = if let Some(known) = &mut known {
                let a = known.next().copied();
                let hi = match a {
                    Some(a) => Interval::point(&adj_key(a)).hi,
                    None => all.hi.clone(),
                };
                self.read_known(g.adj, Interval { lo: pos, hi })?;
                a
            } else {
                let mut a = None;
                self.scan_chunk(g.adj, &pos, all.hi.as_deref(), 1, |k, _| {
                    a = Some(decode_adj(k));
                    true
                })?;
                match a {
                    Some(None) => return Err(corrupt("malformed adjacency key")),
                    a => a.flatten().inspect(|a| keep(*a)),
                }
            };
            let Some(a) = first else {
                return Ok(());
            };
            let mut run = adj_prefix(node, Some(dir), Some(a.ty));
            let type_end = Interval::prefix(&run).hi;
            if a.nbr <= nbr {
                run.extend_from_slice(&nbr.to_be_bytes());
                let mut iv = Interval::prefix(&run);
                if a.nbr == nbr {
                    // The entry above is the first of the run, which goes on
                    // after it.
                    iv.lo = adj_key(a).to_vec();
                    iv.lo.push(0);
                }
                self.read_known(g.adj, iv)?;
            }
            match type_end {
                Some(end) => pos = end,
                None => return Ok(()),
            }
        }
    }

    /// Appends to `out` the entries of `g` under `prefix`, whose end is `hi`,
    /// when they are fewer than `limit` and can be read in place; else
    /// `false`, and `out` is as it was.
    ///
    /// PERF: a prefix whose entries fit in one leaf is read without a cursor
    /// (rmp #243, `Transaction::scan_prefix_in_leaf`).
    fn adj_in_place(
        &mut self,
        g: &Graph,
        prefix: &[u8],
        hi: Option<&[u8]>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<bool> {
        let start = out.len();
        let mut bad = false;
        let done = self.scan_prefix_in_leaf(g.adj, prefix, hi, limit, |k| match decode_adj(k) {
            Some(a) => out.push(a),
            None => bad = true,
        })?;
        if bad {
            return Err(corrupt("malformed adjacency key"));
        }
        if !done {
            out.truncate(start);
        }
        Ok(done)
    }

    /// Appends to `out` at most `limit` adjacency entries of `g` under
    /// `prefix`, from key `from` (`None`: the first); returns the key to
    /// resume from, `None` when the prefix is done.
    fn adj_chunk(
        &mut self,
        g: &Graph,
        prefix: &[u8],
        from: Option<&[u8]>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Result<Option<Vec<u8>>> {
        // PERF: the range's end on the stack, not the two key vectors of an
        // `Interval` per call (rmp #221).
        let mut end = [0u8; 32];
        let hi = prefix_end(prefix, &mut end);
        let mut bad = false;
        if from.is_none() && self.adj_in_place(g, prefix, hi.as_deref(), limit, out)? {
            return Ok(None);
        }
        let resume = self.scan_chunk(
            g.adj,
            from.unwrap_or(prefix),
            hi.as_deref(),
            limit,
            |k, _| {
                match decode_adj(k) {
                    Some(a) => out.push(a),
                    None => bad = true,
                }
                !bad
            },
        )?;
        if bad {
            return Err(corrupt("malformed adjacency key"));
        }
        Ok(resume)
    }
}

// ---------------------------------------------------------------------------
// Statistics (TS-17).

/// The labels of node `node` in the latest committed state (none for an
/// absent or deleted node).
fn committed_labels(store: &Store<'_>, nodes: Tree, node: u64) -> Result<Vec<u64>> {
    if nodes.is_pending() {
        return Ok(Vec::new());
    }
    let mut v = Vec::new();
    match store.get_stamped(nodes, &element_key(node), &mut v)? {
        Some(st) if st.deleted == 0 => {
            record::decode_labels(&v).ok_or_else(|| corrupt("malformed node record"))
        }
        _ => Ok(Vec::new()),
    }
}

fn add_edges(d: &mut Delta, graph: u64, labels: &[u64], (dir, ty): (u8, u64), by: i64) {
    if by == 0 {
        return;
    }
    for &label in labels {
        d.add(
            StatKey::Edges {
                graph,
                label,
                ty,
                dir,
            },
            by,
        );
    }
}

/// Adds the degree write of `value` (`None`: delete) under `key` in the
/// degree tree `t`, a write key of the commit (TS-15).
fn push_degree(
    d: &mut Derived<'_>,
    t: Tree,
    key: [u8; degree::DEGREE_KEY_LEN],
    value: Option<[u8; 16]>,
) -> Result<()> {
    d.push(
        DerivedWrite {
            tree: t,
            key: key.to_vec(),
            value: value.map(|v| v.to_vec()),
            stamp: 0,
            exempt: false,
        },
        true,
    )
}

/// The next node write of a write-set cursor: the node and its write.
fn next_node(c: &mut WsCursor<'_>) -> Result<Option<(u64, Option<Vec<u8>>)>> {
    match c.next()? {
        Some((_, k, v)) => {
            let node = element_of(k).ok_or(Error::InvalidArgument("a malformed node key"))?;
            Ok(Some((node, v.map(<[u8]>::to_vec))))
        }
        None => Ok(None),
    }
}

/// The next adjacency write of a write-set cursor: the entry and whether
/// it is a put.
fn next_adj(c: &mut WsCursor<'_>) -> Result<Option<(Adj, bool)>> {
    match c.next()? {
        Some((_, k, v)) => {
            let a = decode_adj(k).ok_or(Error::InvalidArgument("a malformed adjacency key"))?;
            Ok(Some((a, v.is_some())))
        }
        None => Ok(None),
    }
}

/// The statistics and degree-tree changes of `tx`'s commit at `ts` (TS-17
/// Statistics, Degree tree), added to `d`, read from the write set and
/// the latest committed state before the commit's pages change.
///
/// One pass per graph merges the write set's node writes and adjacency
/// writes by node (adjacency keys start with their node), holding one
/// node's state, so memory does not grow with the write set (TS-16 Large
/// path):
/// - node counts move from each written node's labels before the commit to
///   its labels after; an adjacency entry the commit creates counts with
///   its node's labels after, one it deletes with its labels before;
/// - every other adjacency entry of a node whose labels change moves from
///   the labels before to the labels after, counted from the node's degree
///   entries when it has them, less the entries the commit deletes, else
///   read from its adjacency prefix, fewer than
///   [`degree::DEGREE_THRESHOLD`] live entries, leaving out the keys the
///   commit writes;
/// - a node with degree entries gets ±1 per entry its commit creates or
///   deletes at `(node, direction, type)`, with the commit's timestamp; a
///   node without them whose commit adds edges is counted by one scan of
///   its adjacency prefix and gets its entries when its total reaches the
///   threshold; a deleted node's entries are deleted ([`degree`]).
///
/// The labels of a written node are stable under its key's X lock. The
/// labels of an endpoint the commit does not write, and a node's degree
/// entries and adjacency prefix, are not: a pre-latch derivation records
/// them in `d.watch` (TS-16 Pre-latch phase).
///
/// # Errors
///
/// Storage errors; [`Error::Corruption`] for a malformed committed record
/// or entry; [`Error::InvalidArgument`] for a malformed record or key in
/// the write set.
pub(crate) fn derive(
    core: &Core,
    store: &Store<'_>,
    tx: &Transaction,
    ts: u64,
    d: &mut Derived<'_>,
) -> Result<()> {
    let pool = &core.pool;
    for g in &tx.graphs {
        let mut nodes = tx.writes.cursor(g.nodes.id(), &[], pool)?;
        let mut adj = tx.writes.cursor(g.adj.id(), &[], pool)?;
        let mut nh = next_node(&mut nodes)?;
        let mut ah = next_adj(&mut adj)?;
        let mut dtree: Option<Tree> = None;
        let prefix = |node: u64| Interval::prefix(&node.to_be_bytes());
        loop {
            let node = match (&nh, &ah) {
                (None, None) => break,
                (Some((n, _)), None) => *n,
                (None, Some((a, _))) => a.node,
                (Some((n, _)), Some((a, _))) => (*n).min(a.node),
            };
            let written = if nh.as_ref().is_some_and(|(n, _)| *n == node) {
                let w = nh.take().map(|(_, v)| v);
                nh = next_node(&mut nodes)?;
                w
            } else {
                None
            };
            let (before, after) = match &written {
                Some(v) => {
                    let b = committed_labels(store, g.nodes, node)?;
                    let a = match v {
                        Some(v) => record::decode_labels(v)
                            .ok_or(Error::InvalidArgument("a malformed node record"))?,
                        None => Vec::new(),
                    };
                    for &label in &b {
                        d.stats.add(StatKey::Nodes { graph: g.id, label }, -1);
                    }
                    for &label in &a {
                        d.stats.add(StatKey::Nodes { graph: g.id, label }, 1);
                    }
                    (Some(b), Some(a))
                }
                None => (None, None),
            };
            // The committed labels of an endpoint the commit does not write.
            let mut endpoint: Option<Vec<u64>> = None;
            let mut deltas: BTreeMap<(u8, u64), i64> = BTreeMap::new();
            let mut own_deletes: BTreeMap<(u8, u64), u64> = BTreeMap::new();
            while let Some((a, put)) = ah.filter(|(a, _)| a.node == node) {
                let known = matches!(
                    (put, &after, &before),
                    (true, Some(_), _) | (false, _, Some(_))
                );
                if !known && endpoint.is_none() {
                    endpoint = Some(committed_labels(store, g.nodes, node)?);
                    if !g.nodes.is_pending() {
                        d.watch(pool, g.nodes.id(), Interval::point(&element_key(node)))?;
                    }
                }
                let labels = match (put, &after, &before) {
                    (true, Some(l), _) | (false, _, Some(l)) => l.as_slice(),
                    _ => endpoint.as_deref().expect("read above"),
                };
                let by = if put { 1 } else { -1 };
                add_edges(&mut d.stats, g.id, labels, (a.dir, a.ty), by);
                *deltas.entry((a.dir, a.ty)).or_insert(0) += by;
                if !put {
                    *own_deletes.entry((a.dir, a.ty)).or_insert(0) += 1;
                }
                ah = next_adj(&mut adj)?;
            }
            let mut tree = || -> Result<Tree> {
                match dtree {
                    Some(t) => Ok(t),
                    None => Ok(*dtree.insert(degree::tree(store, tx, g)?)),
                }
            };
            if let (Some(b), Some(a)) = (&before, &after)
                && a != b
                && !g.adj.is_pending()
            {
                let t = tree()?;
                d.watch(pool, t.id(), prefix(node))?;
                d.watch(pool, g.adj.id(), prefix(node))?;
                let dense = degree::entries(store, t, node)?;
                #[cfg(test)]
                core.label_change_reads
                    .fetch_add(dense.len() as u64, crate::sync::atomic::Ordering::Relaxed);
                if !dense.is_empty() {
                    for (&(dir, ty), &(count, _)) in &dense {
                        let gone = own_deletes.get(&(dir, ty)).copied().unwrap_or(0);
                        let others = i64::try_from(count.saturating_sub(gone))
                            .map_err(|_| corrupt("a degree count out of range"))?;
                        add_edges(&mut d.stats, g.id, b, (dir, ty), -others);
                        add_edges(&mut d.stats, g.id, a, (dir, ty), others);
                    }
                } else {
                    let mut bad = false;
                    let mut failed = None;
                    let stats = &mut d.stats;
                    store.scan_prefix_stamped(g.adj, &node.to_be_bytes(), |k, _, st| {
                        #[cfg(test)]
                        core.label_change_reads
                            .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
                        if st.deleted != 0 {
                            return true;
                        }
                        match tx.writes.contains(g.adj.id(), k) {
                            Ok(true) => {}
                            Ok(false) => match decode_adj(k) {
                                Some(e) => {
                                    add_edges(stats, g.id, b, (e.dir, e.ty), -1);
                                    add_edges(stats, g.id, a, (e.dir, e.ty), 1);
                                }
                                None => bad = true,
                            },
                            Err(x) => failed = Some(x),
                        }
                        !bad && failed.is_none()
                    })?;
                    if let Some(x) = failed {
                        return Err(x);
                    }
                    if bad {
                        return Err(corrupt("malformed adjacency key"));
                    }
                }
            }
            // The degree tree (TS-17 Degree tree).
            let deleted = matches!(written, Some(None)) && !g.nodes.is_pending();
            if !deleted && deltas.values().all(|&x| x == 0) {
                continue;
            }
            let t = tree()?;
            d.watch(pool, t.id(), prefix(node))?;
            let have = degree::entries(store, t, node)?;
            if deleted {
                // A deleted node's entries go with it; its edges are deleted
                // by the same commit.
                for &(dir, ty) in have.keys() {
                    push_degree(d, t, degree::key(node, dir, ty), None)?;
                }
                continue;
            }
            if !have.is_empty() {
                for (&(dir, ty), &delta) in &deltas {
                    if delta == 0 {
                        continue;
                    }
                    let old = have.get(&(dir, ty)).copied().unwrap_or((0, 0));
                    if let Some((c, last)) = degree::reapply(old, delta, ts) {
                        push_degree(
                            d,
                            t,
                            degree::key(node, dir, ty),
                            Some(degree::value(c, last)),
                        )?;
                    }
                }
                continue;
            }
            // A node without entries has fewer live adjacency entries than
            // the threshold, so only a commit that adds edges can bring it
            // there, and the scan reads fewer than the threshold.
            let net: i64 = deltas.values().sum();
            if net <= 0 {
                continue;
            }
            d.watch(pool, g.adj.id(), prefix(node))?;
            let (mut counts, total) = degree::adjacency_counts(store, g.adj, node)?;
            if total.saturating_add_signed(net) < degree::DEGREE_THRESHOLD {
                continue;
            }
            for (&(dir, ty), &delta) in &deltas {
                let c = counts.entry((dir, ty)).or_insert(0);
                *c = c.saturating_add_signed(delta);
            }
            for ((dir, ty), c) in counts {
                if c > 0 {
                    push_degree(d, t, degree::key(node, dir, ty), Some(degree::value(c, ts)))?;
                }
            }
        }
    }
    Ok(())
}

/// The exact statistics of the latest committed state
/// ([`crate::catalog::stats::StatKey::is_exact`]): one scan of each live
/// graph's node tree and of the adjacency prefix of each labelled node,
/// and one of each ONLINE index. Open never runs it (TS-17); the integrity
/// check runs it under the commit latch, so it needs no snapshot. It reads
/// through `store`, of the same database.
///
/// # Errors
///
/// Storage errors; [`Error::Corruption`] for a malformed record or key or
/// a graph tree that the directory does not list.
pub(crate) fn recount(core: &Core, store: &Store<'_>) -> Result<BTreeMap<StatKey, u64>> {
    #[cfg(test)]
    core.recounts
        .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
    let graphs: Vec<(u64, u64, u64)> = core
        .catalog
        .objects()
        .values()
        .filter_map(|o| match &o.definition {
            Definition::Graph(d) => Some((o.id, d.nodes, d.adj)),
            _ => None,
        })
        .collect();
    let mut counts: BTreeMap<StatKey, u64> = BTreeMap::new();
    let tree = |id| {
        store
            .tree(id)?
            .ok_or_else(|| corrupt("a graph tree is missing"))
    };
    for (graph, nodes, adj) in graphs {
        let (nodes, adj) = (tree(nodes)?, tree(adj)?);
        let mut err: Option<Error> = None;
        store.scan_prefix_stamped(nodes, b"", |k, v, st| {
            if st.deleted != 0 {
                return true;
            }
            let Some(labels) = record::decode_labels(v) else {
                err = Some(corrupt("malformed node record"));
                return false;
            };
            if labels.is_empty() {
                return true;
            }
            for &label in &labels {
                *counts.entry(StatKey::Nodes { graph, label }).or_insert(0) += 1;
            }
            let r = store.scan_prefix_stamped(adj, k, |ak, _, ast| {
                if ast.deleted != 0 {
                    return true;
                }
                let Some(a) = decode_adj(ak) else {
                    err = Some(corrupt("malformed adjacency key"));
                    return false;
                };
                for &label in &labels {
                    let key = StatKey::Edges {
                        graph,
                        label,
                        ty: a.ty,
                        dir: a.dir,
                    };
                    *counts.entry(key).or_insert(0) += 1;
                }
                true
            });
            if let Err(e) = r {
                err = Some(e);
            }
            err.is_none()
        })?;
        if let Some(e) = err {
            return Err(e);
        }
    }
    crate::index::recount(core, store, &mut counts)?;
    Ok(counts)
}

// ---------------------------------------------------------------------------
// Integrity (TS-12).

/// The problems a check reports, at most
/// [`crate::storage::check::MAX_PROBLEMS`] of them, as [`Store::check`].
#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn push(&mut self, msg: String) {
        if self.0.len() < crate::storage::check::MAX_PROBLEMS {
            self.0.push(msg);
        }
    }

    /// Reports the corruption that ended a part of the check, so that the
    /// other parts still run; any other error is the caller's.
    fn corruption(&mut self, r: Result<()>) -> Result<()> {
        match r {
            Err(Error::Corruption(m)) => {
                self.push(m);
                Ok(())
            }
            r => r,
        }
    }
}

/// Whether a node with stamps `node` (`None`: absent) may be an endpoint
/// of an edge deleted at `deleted` (0: live). A live edge needs a live
/// endpoint. A deleted edge was deleted no later than its endpoints (a
/// node delete deletes its edges or fails), and garbage collection may
/// have removed an endpoint deleted before it.
fn endpoint_ok(deleted: u64, node: Option<Stamps>) -> bool {
    match (deleted, node) {
        (0, Some(ns)) => ns.deleted == 0,
        (0, None) => false,
        (_, None) => true,
        (d, Some(ns)) => ns.deleted == 0 || ns.deleted >= d,
    }
}

/// Whether garbage collection has removed the entry `key` of `tree`,
/// deleted at `deleted` (0: live), which is absent (rmp #210): it carried
/// a delete stamp and its garbage-tree entry is gone. A pass removes the
/// targets of one chunk of garbage entries per internal batch, in
/// garbage-key order `(deleted_ts, tree, key)`
/// ([`crate::storage::btree::garbage_key`], [`crate::tx::gc`]), and
/// releases the commit latch between batches, so the entries one commit
/// deleted can go in different batches: a `DETACH DELETE`'s edge records
/// before their adjacency entries. Between two batches, and after a pass
/// that stopped between them until the next pass, a delete-stamped entry
/// lacks its removed counterpart; no snapshot sees either. PostgreSQL's
/// amcheck likewise fingerprints only the heap tuples its MVCC snapshot
/// sees and skips dead index items, which VACUUM removes apart from their
/// heap tuples (R-PG @ `71e406c` `contrib/amcheck/verify_nbtree.c:423-436,
/// 1474`).
///
/// # Errors
///
/// Storage errors of the garbage-tree lookup.
fn collected(store: &Store<'_>, deleted: u64, tree: Tree, key: &[u8]) -> Result<bool> {
    if deleted == 0 {
        return Ok(false);
    }
    let Some(garbage) = store.trees.garbage() else {
        return Ok(true);
    };
    let gk = crate::storage::btree::garbage_key(deleted, tree.id(), key);
    Ok(store.get_stamps(garbage, &gk)?.is_none())
}

/// The cross-tree checks of graph `gid` (see [`Engine::check_graphs`]):
/// [`graph_is_clean`] decides in two sequential scans whether the graph
/// has no problem; only if it may have one does [`check_graph_exact`]
/// find and report each problem.
fn check_graph(store: &Store<'_>, gid: u64, g: &Graph, p: &mut Problems) -> Result<()> {
    if graph_is_clean(store, g)? {
        return Ok(());
    }
    check_graph_exact(store, gid, g, p)
}

/// Whether graph `g` passes every check of [`check_graph_exact`], decided
/// with one scan of the edge tree, one of the adjacency tree and one node
/// lookup per node that has adjacency entries; `false` means it may not.
///
/// The edge scan fingerprints the adjacency entries each edge record needs
/// ([`EdgeEnds::entries`], with the record's delete stamp); the adjacency scan fingerprints the entries
/// present with their own delete stamps. Equal fingerprints mean the two
/// sets are equal ([`Fingerprint`]): every edge has both entries with
/// its stamp, and every entry belongs to an edge it matches. The endpoint
/// of each edge is the node of one of its entries, so the endpoint rule is
/// checked in the adjacency scan with the entry's stamp, which the
/// equality makes the edge's; the scan meets each node's entries together,
/// in node order, so it reads each node once. It holds one entry at a time.
/// While garbage collection is between two batches ([`collected`]), the
/// sets differ and the exact pass decides.
fn graph_is_clean(store: &Store<'_>, g: &Graph) -> Result<bool> {
    let mut clean = true;
    let mut want = Fingerprint::default();
    store.scan_prefix_stamped(g.edges, b"", |k, v, st| {
        let (Some(edge), Some(ends)) = (element_of(k), EdgeEnds::decode(v)) else {
            clean = false;
            return false;
        };
        for a in ends.entries(edge) {
            want.add_words(&[a.node, u64::from(a.dir), a.ty, a.nbr, a.edge, st.deleted]);
        }
        true
    })?;
    if !clean {
        return Ok(false);
    }
    let mut have = Fingerprint::default();
    let mut err: Option<Error> = None;
    let mut n_val = Vec::new();
    // The node of the entries being scanned and its stamps.
    let mut at: Option<(u64, Option<Stamps>)> = None;
    store.scan_prefix_stamped(g.adj, b"", |k, _, st| {
        let Some(a) = decode_adj(k) else {
            clean = false;
            return false;
        };
        have.add_words(&[a.node, u64::from(a.dir), a.ty, a.nbr, a.edge, st.deleted]);
        let node = match at {
            Some((n, ns)) if n == a.node => ns,
            _ => match store.get_stamped(g.nodes, &element_key(a.node), &mut n_val) {
                Ok(ns) => {
                    at = Some((a.node, ns));
                    ns
                }
                Err(e) => {
                    err = Some(e);
                    return false;
                }
            },
        };
        if !endpoint_ok(st.deleted, node) {
            clean = false;
            return false;
        }
        true
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    Ok(clean && want == have)
}

/// The cross-tree checks of graph `gid`, reporting each problem: one scan
/// of the edge tree and one of the adjacency tree, each with point
/// lookups in the other trees, so the check holds one entry at a time. A
/// delete-stamped entry whose counterpart garbage collection has removed
/// ([`collected`]) is no problem.
fn check_graph_exact(store: &Store<'_>, gid: u64, g: &Graph, p: &mut Problems) -> Result<()> {
    let mut err: Option<Error> = None;
    let (mut a_val, mut n_val) = (Vec::new(), Vec::new());
    store.scan_prefix_stamped(g.edges, b"", |k, v, st| {
        let (Some(edge), Some(ends)) = (element_of(k), EdgeEnds::decode(v)) else {
            p.push(format!("graph {gid}: malformed edge entry {k:?}"));
            return true;
        };
        let r = (|| -> Result<()> {
            for a in ends.entries(edge) {
                match store.get_stamped(g.adj, &adj_key(a), &mut a_val)? {
                    None if collected(store, st.deleted, g.adj, &adj_key(a))? => {}
                    None => p.push(format!(
                        "graph {gid}: edge {edge} has no adjacency entry {a:?}"
                    )),
                    // TS-12: the delete stamps are equal (0: live).
                    Some(ast) if ast.deleted != st.deleted => p.push(format!(
                        "graph {gid}: edge {edge} deleted at {}, its entry {a:?} at {}",
                        st.deleted, ast.deleted
                    )),
                    Some(_) => {}
                }
            }
            let EdgeEnds { src, dst, .. } = ends;
            for n in [src, dst].into_iter().take(if src == dst { 1 } else { 2 }) {
                let node = store.get_stamped(g.nodes, &element_key(n), &mut n_val)?;
                if !endpoint_ok(st.deleted, node) {
                    p.push(format!(
                        "graph {gid}: edge {edge} (deleted at {}) has endpoint {n}, \
                         which is not a node at that time ({node:?})",
                        st.deleted
                    ));
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            err = Some(e);
        }
        err.is_none()
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    let mut e_val = Vec::new();
    store.scan_prefix_stamped(g.adj, b"", |k, _, st| {
        let Some(a) = decode_adj(k) else {
            p.push(format!("graph {gid}: malformed adjacency key {k:?}"));
            return true;
        };
        // The stamps of an entry whose edge matches were compared in the
        // edge scan.
        let ek = element_key(a.edge);
        // `None`: the edge was collected before this entry.
        let found = store
            .get_stamped(g.edges, &ek, &mut e_val)
            .and_then(|found| match found {
                None if collected(store, st.deleted, g.edges, &ek)? => Ok(None),
                found => Ok(Some(found)),
            });
        match found {
            Ok(None) => true,
            Ok(Some(found)) => {
                let ends = found.and_then(|_| EdgeEnds::decode(&e_val));
                let matches = ends.is_some_and(|e| e.entries(a.edge).any(|x| x == a));
                if !matches {
                    p.push(format!(
                        "graph {gid}: adjacency entry {a:?} belongs to no edge"
                    ));
                }
                true
            }
            Err(e) => {
                err = Some(e);
                false
            }
        }
    })?;
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl Engine {
    /// The cross-tree part of the integrity check (TS-12), over every
    /// graph of the latest committed catalog, under the commit latch, so
    /// no commit and no garbage-collection pass changes a tree while it
    /// runs, as [`Store::check`]. It reads every entry with its stamps:
    /// - each edge record has its adjacency entries, with its type: OUT at
    ///   the source and IN at the target, or UND at each endpoint of an
    ///   undirected edge; their delete stamps equal the record's, for every
    ///   stamp present (0 for a live edge);
    /// - each adjacency entry belongs to an edge record that it matches;
    /// - a live edge's endpoints are live nodes of the graph; a deleted
    ///   edge's endpoint, if present, was not deleted before it;
    /// - each record decodes, its identifier was given out and is that of
    ///   one element, its names exist, and it satisfies the constraints
    ///   ([`elements::check`]);
    /// - each node's degree entries match its adjacency entries, and a
    ///   node without them is below the threshold ([`degree::check`]);
    /// - the catalog cache equals the catalog tree's latest committed
    ///   entries, each tree they name is live, and each live tree is named
    ///   by them ([`crate::catalog::check`]);
    /// - each ONLINE index matches the data in both directions
    ///   ([`crate::index::check`]);
    /// - the statistics each commit keeps exact equal an exact recount
    ///   ([`recount`]; distinct keys and update counters follow the
    ///   background job and are not compared): a count that
    ///   a commit would take below zero is clamped
    ///   ([`crate::catalog::stats::Stats::apply`]) and reported here, as
    ///   Neo4j's consistency checker compares its counts store with the
    ///   counts it computes (R-NEO
    ///   `community/record-storage-engine/.../consistency/checker/CountsState.java:217-229`).
    ///
    /// It needs no snapshot: under the latch the trees hold exactly the
    /// latest committed state, and every version that any snapshot can
    /// still read. PostgreSQL's `bt_index_parent_check` likewise holds a
    /// lock that blocks every physical change of the heap and index for
    /// its whole run (R-PG @ `1f22453`
    /// `contrib/amcheck/verify_nbtree.c:278-302, 348-358`).
    ///
    /// Memory: the edge and adjacency checks of a graph first scan the edge
    /// and adjacency trees once each, compare order-independent
    /// fingerprints of the adjacency entries the edges need and of those
    /// present, and read each node once, in adjacency order
    /// ([`graph_is_clean`], after PostgreSQL amcheck's `heapallindexed`);
    /// only a graph that may have a problem is checked again entry by
    /// entry with point lookups in the other trees, as SQLite's
    /// `integrity_check` probes each index for each row (R-SQLITE @
    /// `97048e9` `src/pragma.c:2075-2095`), to report each problem. Both
    /// hold one entry at a time; pages come from the buffer pool, within
    /// the cap. The problem list is bounded as [`Store::check`]'s; the
    /// recount holds one count per statistic, as the statistics do.
    ///
    /// Returns the problems found.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`]; storage errors, among them
    /// [`Error::MemoryLimit`] when the pool cannot hold a page;
    /// [`Error::Stopped`], at the next page read, once this handle's request
    /// is stopped.
    pub(crate) fn check_graphs(&self) -> Result<Vec<String>> {
        self.check_graphs_except(&[])
    }

    /// [`Engine::check_graphs`], with `raw` the trees a test created
    /// outside the catalog ([`Engine::create_trees`]), which no catalog
    /// definition names.
    ///
    /// # Errors
    ///
    /// As [`Engine::check_graphs`].
    pub(crate) fn check_graphs_except(&self, raw: &[u64]) -> Result<Vec<String>> {
        let core = self.core();
        core.health.check()?;
        // Every pass reads through it, so a stop ends each of them.
        let store = self.request_store();
        let _latch = store.lock();
        core.health.check()?;
        let mut p = Problems::default();
        crate::catalog::check(core, &store, raw, &mut |m| p.push(m))?;
        let graphs: Vec<(u64, crate::catalog::GraphDef)> = core
            .catalog
            .objects()
            .values()
            .filter_map(|o| match &o.definition {
                Definition::Graph(d) => Some((o.id, *d)),
                _ => None,
            })
            .collect();
        for (gid, d) in graphs {
            let tree = |id| store.tree(id);
            let (Some(nodes), Some(edges), Some(adj), Some(degrees)) = (
                tree(d.nodes)?,
                tree(d.edges)?,
                tree(d.adj)?,
                tree(d.degree)?,
            ) else {
                p.push(format!("graph {gid}: a tree of the graph is missing"));
                continue;
            };
            let g = Graph {
                id: gid,
                nodes,
                edges,
                adj,
                degree: d.degree,
            };
            pause(core, Phase::CheckingGraph);
            let next = core.ids.current().next_element_id;
            let r = elements::check(core, &store, &g, next, &mut |m| p.push(m));
            p.corruption(r)?;
            let r = check_graph(&store, gid, &g, &mut p);
            p.corruption(r)?;
            pause(core, Phase::CheckingDegrees);
            let r = degree::check(&store, gid, (nodes, adj, degrees), &mut |m| p.push(m));
            p.corruption(r)?;
        }
        pause(core, Phase::CheckingIndexes);
        let r = crate::index::check(core, &store, &mut |m| p.push(m));
        p.corruption(r)?;
        pause(core, Phase::Recounting);
        match recount(core, &store) {
            Ok(want) => {
                let got = core.catalog.stats().exact();
                let got = &got;
                for k in got.keys().chain(want.keys()).collect::<BTreeSet<_>>() {
                    let (a, b) = (got.get(k), want.get(k));
                    if a != b {
                        p.push(format!(
                            "statistic {k:?} is {}, a recount gives {}",
                            a.copied().unwrap_or(0),
                            b.copied().unwrap_or(0)
                        ));
                    }
                }
            }
            Err(Error::Corruption(m)) => p.push(format!("statistics recount: {m}")),
            Err(e) => return Err(e),
        }
        Ok(p.0)
    }

    /// The whole integrity check (TS-12): the page and tree checks of
    /// [`Store::check`], then [`Engine::check_graphs`]. Returns the
    /// problems found.
    ///
    /// # Errors
    ///
    /// As [`Store::check`] and [`Engine::check_graphs`].
    pub(crate) fn check_integrity(&self) -> Result<Vec<String>> {
        self.check_integrity_except(&[])
    }

    /// [`Engine::check_integrity`], with `raw` as in
    /// [`Engine::check_graphs_except`].
    ///
    /// # Errors
    ///
    /// As [`Engine::check_integrity`].
    pub(crate) fn check_integrity_except(&self, raw: &[u64]) -> Result<Vec<String>> {
        let mut problems = self.request_store().check()?.problems;
        problems.extend(self.check_graphs_except(raw)?);
        Ok(problems)
    }
}
