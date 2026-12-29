//! The data-modifying and catalog-modifying operators (rmp #45, #46,
//! #194, #195): `INSERT`, `SET`, `REMOVE` (of properties and labels),
//! `DELETE`, the closed-graph-type check at the end of each of them (TS-17,
//! FR-GQL-004), and the catalog statements (GC01, GC04; FR-CAT-001,
//! FR-CAT-004).
//!
//! * A write operator is blocking: it reads all its input, then writes
//!   row by row in the caller's transaction, then emits its rows (module
//!   documentation of [`super`]). Its input rows, its output rows and the
//!   elements it wrote are each a [`RowSpool`] (design Q4 of M-S8Q, rmp
//!   #91; TS-20 Write operators): in memory up to a third of the operator
//!   quota each, then in a spill file of `tmp/`, read back in the order
//!   they were appended, as PostgreSQL's `tuplestore.c` keeps tuples in
//!   memory up to its limit and then in a `BufFile` (R-PG @ `71e406c`
//!   `src/backend/utils/sort/tuplestore.c:16-23`). So neither the rows
//!   nor the written elements are bounded by the memory cap.
//! * **Closed graph types.** After a write operator on a graph of a closed
//!   type has written every row, each element it created or changed is
//!   checked against the type ([`crate::query::graph_type`]); one that no
//!   element type describes fails the statement with G2000, as does an edge
//!   that an endpoint's change of labels leaves without a type (rmp #432):
//!   the edges at a node whose labels changed are checked with it, against
//!   concurrent writers too ([`check_closed`]). The
//!   statement's failure aborts the transaction, so none of its writes
//!   stays. A graph of an open type runs no check ([`super::State::type_checks`]).
//!   The message names the element's labels and properties only to a
//!   principal that may read them ([`violation`]).
//! * **Labels** (GD02). `SET n:L` adds a label the node lacks and
//!   `REMOVE n:L` removes one it has; anything else changes nothing and
//!   counts nothing (openCypher TCK `Set3.feature`, `Remove2.feature`). The
//!   change is a new version of the node's record, so the label lookup,
//!   range and point indexes and the constraints of the labels before and
//!   after follow it at commit (TS-18 Maintenance), and a uniqueness or
//!   node key of the new label is checked at once
//!   ([`crate::storage::graph`] `set_node`).
//! * **Values of a `SET`.** The binder computes them in a projection below
//!   the operator (`before_writing`, `src/query/binder/statements.rs`), so
//!   every item of every row reads the graph as it was before the `SET`, as
//!   in an SQL `UPDATE` (rmp #497). The operator only assigns them.
//! * **Items of one row.** The items of a `SET` or `REMOVE` change the
//!   records in memory, and each record is written once, after the last
//!   item ([`Changes`]).
//! * **Deletes** (GD04). Each row's delete items are evaluated; NULL is
//!   ignored, a node, an edge or a path's elements are deleted, any other
//!   value fails with 22G03. Edges are deleted as their row is applied;
//!   nodes are kept in a spool and deleted after the last row, so a
//!   `NODETACH` delete fails with G1001 only for a node with an edge that
//!   no item of the statement deletes, as `MATCH (a)-[r]-(b) DELETE r, a,
//!   b` needs (openCypher TCK `Delete4.feature` [1]). `DETACH` deletes the
//!   node's edges with it. Deleting an element twice, or one already
//!   deleted, changes nothing.
//! * **Elements of another graph.** A row may hold them, after `NEXT` with
//!   another `USE`. A `SET`, `REMOVE` or `DELETE` of one fails with 22G03
//!   ([`of_this_graph`]), and an `INSERT` of an edge to one with G1003.
//! * **Deleted referents.** A `SET` or `REMOVE` of an element this
//!   transaction deleted fails with 22G11, as a read of its properties does
//!   ([`super::Cx::referent`]); so does one of an element that no graph
//!   holds, which a parameter may bring (rmp #621); an `INSERT` of an edge to such a node fails
//!   with G1002 in both cases (rmp #615).
//! * **Property values** (IV011): a property is set to a property value;
//!   NULL removes it (Neo4j: setting a property to null removes it); any
//!   other value fails with 22G03.
//! * **Catalog statements** run in the caller's transaction (GP18), each
//!   recording the session's principal as owner (FR-AUTH-002). An inline
//!   graph type of `CREATE GRAPH` becomes a graph type object named
//!   `$graph type of <graph>` in the same schema, dropped with the graph.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::charge::Charge;
use super::copy::copy_graph;
use super::ops::{corrupt, too_large};
use super::{Batch, CHECK_EVERY, Cx, Operator, Workspace, no_external, take, value_bytes};
use crate::auth::{Action, on_graph};
use crate::catalog::{Definition, INLINE_TYPE, Kind, ROOT, TokenKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::bound::{
    CatalogOp, GraphTypeOf, GraphTypeSource, InsertPattern, Name, OnExisting, RemoveItem, SetItem,
    catalog_failure,
};
use crate::query::expr::typed::InGraph;
use crate::query::expr::{Expr, eval, invalid_type, type_name};
use crate::query::graph_type::{
    GraphType, adjusts, edge_violation, node_violation, unnamed_violation,
};
use crate::storage::error::{Error as StorageError, Missing};
use crate::storage::graph::{Graph, IN, OUT, UND};
use crate::storage::spill::{OP_KIND, RowSpool};
use crate::types::Value;
use crate::types::record::encode_shared_row;
use crate::types::value_type::ValueType;

/// What a write operator writes.
enum Kind_ {
    Insert(InsertPattern),
    Set(Vec<SetItem>),
    Remove(Vec<RemoveItem>),
    Delete { detach: bool, items: Vec<Expr> },
}

/// The spools a write operator keeps alive at once (input, output and
/// written elements); each workspace takes this share of the operator
/// quota (TS-20 Memory).
const SPOOLS: u64 = 3;

/// A write operator (module documentation).
struct Write {
    child: Box<dyn Operator>,
    graph: usize,
    kind: Kind_,
    /// The output rows, read back once every row is applied and checked.
    out: Option<Box<RowSpool>>,
    /// The workspace of the input spool.
    wi: Workspace,
    /// The workspace of the output spool.
    wo: Workspace,
    /// The workspace of the spool of nodes a `DELETE` deletes after its
    /// last row.
    wd: Workspace,
    /// The sum of the peaks of the operator's workspaces: at least the
    /// most bytes it reserved at once (PROFILE).
    peak: u64,
    /// The encoding buffer of one row.
    buf: Vec<u8>,
    done: bool,
}

pub(super) fn insert(
    child: Box<dyn Operator>,
    graph: usize,
    p: InsertPattern,
) -> Box<dyn Operator> {
    write(child, graph, Kind_::Insert(p))
}

pub(super) fn set(
    child: Box<dyn Operator>,
    graph: usize,
    items: Vec<SetItem>,
) -> Box<dyn Operator> {
    write(child, graph, Kind_::Set(items))
}

pub(super) fn remove(
    child: Box<dyn Operator>,
    graph: usize,
    items: Vec<RemoveItem>,
) -> Box<dyn Operator> {
    write(child, graph, Kind_::Remove(items))
}

pub(super) fn delete(
    child: Box<dyn Operator>,
    graph: usize,
    detach: bool,
    items: Vec<Expr>,
) -> Box<dyn Operator> {
    write(child, graph, Kind_::Delete { detach, items })
}

fn write(child: Box<dyn Operator>, graph: usize, kind: Kind_) -> Box<dyn Operator> {
    Box::new(Write {
        child,
        graph,
        kind,
        out: None,
        wi: Workspace::part(SPOOLS),
        wo: Workspace::part(SPOOLS),
        wd: Workspace::part(SPOOLS),
        peak: 0,
        buf: Vec::new(),
        done: false,
    })
}

/// Fails unless `v` is a property value (IV011).
fn property_value(v: &Value) -> Result<(), Error> {
    let scalar = |v: &Value| {
        matches!(
            v,
            Value::Bool(_)
                | Value::Int(_)
                | Value::Float(_)
                | Value::Numeric(_)
                | Value::String(_)
                | Value::Bytes(_)
                | Value::Date(_)
                | Value::LocalTime(_)
                | Value::LocalDateTime(_)
                | Value::ZonedTime(_)
                | Value::ZonedDateTime(_)
                | Value::Duration(_)
                | Value::Point(_)
        )
    };
    let ok = match v {
        Value::List(l) => l
            .iter()
            .all(|x| scalar(x) && crate::types::numeric::same_kind(x, &l[0])),
        v => scalar(v),
    };
    if ok {
        Ok(())
    } else {
        Err(invalid_type(&format!(
            "{} is not a property value",
            type_name(v)
        )))
    }
}

/// The token of a property key, created if missing.
fn key_token(cx: &mut Cx<'_>, k: &Name) -> Result<u64, Error> {
    match k.token {
        Some(t) => Ok(t),
        None => Ok(cx.tx.token(TokenKind::PropertyKey, &k.name)?),
    }
}

/// The token of `n`, if there is one now. An earlier part of the statement,
/// such as `SET n:New` before `REMOVE n:New`, may have created it after the
/// statement was bound (rmp #650).
fn current(cx: &Cx<'_>, kind: TokenKind, n: &Name) -> Option<u64> {
    n.token.or_else(|| cx.tx.engine().token_id(kind, &n.name))
}

/// The properties `props` evaluated over `row`: NULLs dropped, the others
/// checked.
fn eval_props(
    cx: &mut Cx<'_>,
    props: &[(Name, crate::query::expr::Expr)],
    row: &[Value],
) -> Result<Vec<(u64, Value)>, Error> {
    let mut out = Vec::with_capacity(props.len());
    for (k, e) in props {
        let v = eval(e, row, cx)?;
        if v.is_null() {
            continue;
        }
        property_value(&v)?;
        out.push((key_token(cx, k)?, v));
    }
    Ok(out)
}

/// The element whose properties [`fit_to_type`] prepares.
pub(super) enum Owner<'a> {
    /// A node with these labels.
    Node(&'a [u64]),
    /// An edge of this type, from a node to a node, and whether it is
    /// directed.
    Edge(u64, u64, u64, bool),
}

/// [`fit_to_type`] for graph `graph` of the statement, `g`, if its type is
/// closed.
///
/// # Errors
///
/// As [`fit_to_type`].
fn fit_props(
    cx: &mut Cx<'_>,
    g: &Graph,
    graph: usize,
    owner: &Owner<'_>,
    props: &mut [(u64, Value)],
) -> Result<(), Error> {
    // Taken out for the call, which needs `cx`: a copy for each row would cost.
    let Some(gt) = cx.st.graph_types[graph].take() else {
        return Ok(());
    };
    let r = fit_to_type(cx, g, &gt, owner, props);
    cx.st.graph_types[graph] = Some(gt);
    r
}

/// Adjusts the properties `props` of `owner` to the types that `gt`, the
/// closed type of `g`, declares ([`crate::query::graph_type::fit_props`]). A
/// value or an element of another type is left to the check at the end of the
/// statement.
///
/// # Errors
///
/// Those of [`crate::types::cast::fit`]; storage errors.
pub(super) fn fit_to_type(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    owner: &Owner<'_>,
    props: &mut [(u64, Value)],
) -> Result<(), Error> {
    // The types the element may be of. Those that share labels (GG24) may
    // declare different lengths.
    let declared: Vec<Vec<(String, ValueType)>> = match *owner {
        Owner::Node(labels) => {
            if !gt.nodes.iter().any(|t| adjusts(&t.props)) {
                return Ok(());
            }
            let labels = names(cx, labels);
            gt.nodes
                .iter()
                .filter(|t| t.takes(&labels))
                .map(|t| t.props.clone())
                .collect()
        }
        Owner::Edge(ty, src, dst, directed) => {
            if !gt.edges.iter().any(|t| adjusts(&t.props)) {
                return Ok(());
            }
            let Some((_, label)) = cx.tx.engine().token_name(ty) else {
                return Ok(());
            };
            let mut ends = [src, dst].into_iter().map(|id| -> Result<_, Error> {
                Ok(cx.tx.node(g, id)?.map_or(Vec::new(), |(labels, _)| labels))
            });
            let (src, dst) = match (ends.next(), ends.next()) {
                (Some(a), Some(b)) => (a?, b?),
                _ => return Ok(()),
            };
            let (src, dst) = (names(cx, &src), names(cx, &dst));
            gt.edges_between(&label, &src, &dst)
                .filter(|t| t.directed == directed)
                .map(|t| t.props.clone())
                .collect()
        }
    };
    let declared: Vec<&[(String, ValueType)]> = declared.iter().map(Vec::as_slice).collect();
    let mut named: Vec<(String, Value)> = props
        .iter()
        .map(|(k, v)| {
            let name = cx.tx.engine().token_name(*k).map(|(_, n)| n);
            (name.unwrap_or_default(), v.clone())
        })
        .collect();
    crate::query::graph_type::fit_props(&declared, &mut named, &mut InGraph(cx))?;
    for ((_, v), (_, fitted)) in props.iter_mut().zip(named) {
        *v = fitted;
    }
    Ok(())
}

fn null_element() -> Error {
    Error::new(
        codes::C22004,
        "null value not allowed: a write to a NULL node or edge",
    )
}

/// Creates the names an `INSERT` or the label items of a `SET` are missing,
/// in batches: one commit of its own per name made a pattern of thousands
/// of labels wait for as many syncs, between two status checks (rmp #417).
/// Property keys are left to [`key_token`], since a NULL creates none.
fn create_names(cx: &mut Cx<'_>, kind: &Kind_) -> Result<(), Error> {
    let missing = |kind: TokenKind, n: &Name| n.token.is_none().then(|| (kind, n.name.to_string()));
    let names: Vec<(TokenKind, String)> = match kind {
        Kind_::Insert(p) => p
            .nodes
            .iter()
            .flat_map(|n| &n.labels)
            .filter_map(|l| missing(TokenKind::Label, l))
            .collect(),
        Kind_::Set(items) => items
            .iter()
            .filter_map(|i| match i {
                SetItem::Label(_, l) => missing(TokenKind::Label, l),
                _ => None,
            })
            .collect(),
        Kind_::Remove(_) | Kind_::Delete { .. } => Vec::new(),
    };
    for part in names.chunks(crate::catalog::TOKEN_BATCH) {
        cx.st.check_now()?;
        cx.tx.engine().create_tokens(part)?;
    }
    Ok(())
}

/// Writes one row of a write operator of `kind`; records the elements
/// written, and the nodes a `DELETE` deletes after its last row in
/// `nodes`.
fn apply(
    kind: &Kind_,
    cx: &mut Cx<'_>,
    (g, graph): (&Graph, usize),
    mut row: Vec<Value>,
    written: &mut Written,
    nodes: &mut Nodes<'_>,
) -> Result<Vec<Value>, Error> {
    match kind {
        Kind_::Insert(p) => {
            let mut ids = Vec::with_capacity(p.nodes.len());
            for n in &p.nodes {
                if n.existing {
                    match row[n.slot] {
                        Value::Node(id) => ids.push(id),
                        Value::Null => return Err(null_element()),
                        ref v => {
                            return Err(invalid_type(&format!(
                                "an edge at {}: its ends must be nodes",
                                type_name(v)
                            )));
                        }
                    }
                    continue;
                }
                let mut labels = Vec::with_capacity(n.labels.len());
                for l in &n.labels {
                    cx.st.tick()?;
                    labels.push(match l.token {
                        Some(t) => t,
                        None => cx.tx.token(TokenKind::Label, &l.name)?,
                    });
                }
                // The record holds a label once, in any order.
                labels.sort_unstable();
                labels.dedup();
                let mut props = eval_props(cx, &n.props, &row)?;
                fit_props(cx, g, graph, &Owner::Node(&labels), &mut props)?;
                let id = cx.tx.create_node(g, &labels, &props)?;
                cx.st.counters.nodes_created += 1;
                cx.st.counters.labels_added += labels.len() as u64;
                cx.st.counters.properties_set += props.len() as u64;
                row[n.slot] = Value::Node(id);
                written.push(cx, &Value::Node(id))?;
                ids.push(id);
            }
            for e in &p.edges {
                let ty = match e.ty.token {
                    Some(t) => t,
                    None => cx.tx.token(TokenKind::EdgeType, &e.ty.name)?,
                };
                let mut props = eval_props(cx, &e.props, &row)?;
                let (src, dst) = (ids[e.src], ids[e.dst]);
                let owner = Owner::Edge(ty, src, dst, e.directed);
                fit_props(cx, g, graph, &owner, &mut props)?;
                let id = if e.directed {
                    cx.tx.create_edge(g, src, dst, ty, &props)
                } else {
                    cx.tx.create_undirected_edge(g, src, dst, ty, &props)
                }
                .map_err(|e| match e {
                    // No graph has it: a parameter brought a node that
                    // another transaction deleted (rmp #615).
                    StorageError::NotFound(Missing::EndpointNode) => StorageError::EndpointDeleted,
                    e => e,
                })?;
                cx.st.counters.edges_created += 1;
                cx.st.counters.properties_set += props.len() as u64;
                row[e.slot] = Value::Edge(id);
                written.push(cx, &Value::Edge(id))?;
            }
        }
        Kind_::Set(items) => {
            // The properties this SET has assigned in this row, by
            // element; `None` stands for all of them (`SET n = {…}`).
            let mut assigned: HashSet<(Element, Option<u64>)> = HashSet::new();
            let mut changes = Changes::of_graph(graph);
            for item in items {
                cx.st.tick()?;
                let (SetItem::Prop(s, ..) | SetItem::All(s, _) | SetItem::Label(s, _)) = item;
                match item {
                    SetItem::Prop(_, k, e) => {
                        let v = eval(e, &row, cx)?;
                        if !v.is_null() {
                            property_value(&v)?;
                        }
                        let key = key_token(cx, k)?;
                        once(&mut assigned, &row[*s], Some(key))?;
                        // A NULL element is left alone and counts no
                        // property set (openCypher TCK `Set1.feature`
                        // [8]: no side effects).
                        if let Some(c) = changes.of(cx, g, &row[*s])? {
                            // A NULL removes the property: an absent one
                            // changes nothing and is not counted.
                            let counted = if v.is_null() {
                                c.props.remove(&key).is_some()
                            } else {
                                c.props.insert(key, v);
                                true
                            };
                            c.dirty = true;
                            cx.st.counters.properties_set += u64::from(counted);
                        }
                    }
                    SetItem::All(_, ps) => {
                        let props = eval_props(cx, ps, &row)?;
                        once(&mut assigned, &row[*s], None)?;
                        // As above (`Set4.feature` [5]).
                        if let Some(c) = changes.of(cx, g, &row[*s])? {
                            // Those it sets and those it drops.
                            let old = std::mem::replace(&mut c.props, props.into_iter().collect());
                            let dropped = old.keys().filter(|k| !c.props.contains_key(k)).count();
                            c.dirty = true;
                            cx.st.counters.properties_set += (c.props.len() + dropped) as u64;
                        }
                    }
                    SetItem::Label(_, l) => {
                        let token = match l.token {
                            Some(t) => t,
                            None => cx.tx.token(TokenKind::Label, &l.name)?,
                        };
                        if let Some(c) = changes.of_node(cx, g, &row[*s])?
                            && c.labels.insert(token)
                        {
                            c.dirty = true;
                            cx.st.counters.labels_added += 1;
                            written.relabelled(cx, g, c.el.1)?;
                        }
                    }
                }
                written.push(cx, &row[*s])?;
            }
            changes.write(cx, g)?;
        }
        Kind_::Remove(items) => {
            let mut changes = Changes::of_graph(graph);
            for item in items {
                cx.st.tick()?;
                let (RemoveItem::Prop(s, _) | RemoveItem::Label(s, _)) = item;
                // No element has a property or a label the token table
                // lacks now; a deleted referent still fails.
                match item {
                    RemoveItem::Prop(_, k) => {
                        if let Some(c) = changes.of(cx, g, &row[*s])?
                            && let Some(key) = current(cx, TokenKind::PropertyKey, k)
                        {
                            if c.props.remove(&key).is_some() {
                                cx.st.counters.properties_set += 1;
                            }
                            c.dirty = true;
                        }
                    }
                    RemoveItem::Label(_, l) => {
                        if let Some(c) = changes.of_node(cx, g, &row[*s])?
                            && current(cx, TokenKind::Label, l).is_some_and(|t| c.labels.remove(&t))
                        {
                            c.dirty = true;
                            cx.st.counters.labels_removed += 1;
                            written.relabelled(cx, g, c.el.1)?;
                        }
                    }
                }
                written.push(cx, &row[*s])?;
            }
            changes.write(cx, g)?;
        }
        Kind_::Delete { items, .. } => {
            for e in items {
                match eval(e, &row, cx)? {
                    Value::Null => {}
                    Value::Node(id) => nodes.push(cx, id)?,
                    Value::Edge(id) => delete_edge(cx, g, id)?,
                    // A path: its start node, then each edge and the node
                    // after it (TS-21).
                    Value::Path(p) => {
                        for (i, &id) in p.iter().enumerate() {
                            if i % 2 == 1 {
                                delete_edge(cx, g, id)?;
                            } else {
                                nodes.push(cx, id)?;
                            }
                        }
                    }
                    other => {
                        return Err(invalid_type(&format!(
                            "a delete of {}: a delete item must be a node, an edge or a path",
                            type_name(&other)
                        )));
                    }
                }
            }
        }
    }
    Ok(row)
}

/// Deletes edge `id` of `g` and counts it if the snapshot saw it.
///
/// # Errors
///
/// As [`of_this_graph`]; errors of [`crate::tx::Transaction::delete_edge`].
fn delete_edge(cx: &mut Cx<'_>, g: &Graph, id: u64) -> Result<(), Error> {
    if cx.tx.delete_edge(g, id)? {
        cx.st.counters.edges_deleted += 1;
        Ok(())
    } else {
        of_this_graph(cx, g, (false, id))
    }
}

/// Fails if `el`, which `g` does not hold, is an element of another graph: a
/// statement writes the elements of the graph in use, and leaving one out
/// would lose the write without an error (rmp #616).
///
/// # Errors
///
/// 22G03: no source states the rule, and G1003 is for an endpoint of an edge
/// (Neo4j @ `60ecacb5` refuses with 22000 and the cause 42N04, whose text is
/// about the database of a session); those of
/// [`crate::tx::Transaction::elsewhere`].
fn of_this_graph(cx: &mut Cx<'_>, g: &Graph, el: Element) -> Result<(), Error> {
    let (node, id) = el;
    // First, so that a second `DELETE` of one element searches no graph.
    if cx.tx.deleted_here(g, node, id)? || !cx.tx.elsewhere(g, node, id)? {
        return Ok(());
    }
    let what = if node { "a node" } else { "an edge" };
    Err(invalid_type(&format!(
        "a write to {what} of another graph than the one in use"
    )))
}

/// The nodes a `DELETE` deletes after its last row (module
/// documentation): node identifiers, 8 bytes big-endian each, in a
/// [`RowSpool`] with its own workspace. Other write operators keep none.
struct Nodes<'w> {
    spool: Option<RowSpool>,
    ws: &'w mut Workspace,
}

impl Nodes<'_> {
    fn push(&mut self, cx: &mut Cx<'_>, id: u64) -> Result<(), Error> {
        let spool = self
            .spool
            .get_or_insert_with(|| RowSpool::new(cx.tx.engine().spill_dir(OP_KIND)));
        spool.push(&id.to_be_bytes(), &mut self.ws.budget(cx))
    }

    /// Deletes the recorded nodes of `g` in the order they were recorded,
    /// with their edges if `detach`, and counts what was deleted.
    ///
    /// # Errors
    ///
    /// G1001 for a node that still has an edge without `detach`; as
    /// [`of_this_graph`]; errors of
    /// [`crate::tx::Transaction::delete_node`]; the spool's read errors.
    fn delete(&mut self, cx: &mut Cx<'_>, g: &Graph, detach: bool) -> Result<(), Error> {
        let Some(spool) = &mut self.spool else {
            return Ok(());
        };
        loop {
            let id = {
                let mut b = self.ws.budget(cx);
                match spool.next(&mut b)? {
                    None => break,
                    Some(rec) => u64::from_be_bytes(rec.try_into().map_err(|_| corrupt())?),
                }
            };
            cx.st.tick()?;
            if let Some(edges) = cx.tx.delete_node_counting(g, id, detach)? {
                cx.st.counters.nodes_deleted += 1;
                cx.st.counters.edges_deleted += edges;
            } else {
                of_this_graph(cx, g, (true, id))?;
            }
        }
        self.spool = None;
        Ok(())
    }
}

/// A node (`true`) or an edge, by identifier.
type Element = (bool, u64);

/// `el` as an [`Element`]; `None` for any other value.
fn element(el: &Value) -> Option<Element> {
    match *el {
        Value::Node(id) => Some((true, id)),
        Value::Edge(id) => Some((false, id)),
        _ => None,
    }
}

/// The record of an element that a `SET` or a `REMOVE` is changing.
struct Change {
    el: Element,
    /// The type and the ends of an edge, and whether it is directed.
    edge: Option<(u64, u64, u64, bool)>,
    labels: BTreeSet<u64>,
    props: BTreeMap<u64, Value>,
    /// Whether an item changed it.
    dirty: bool,
    /// The bytes of the record as it was read, and their charge.
    bytes: u64,
    _charge: Option<Charge>,
    #[cfg(test)]
    before: BTreeMap<u64, Value>,
}

/// The records a row's `SET` or `REMOVE` items are changing, written once
/// each and not once per item: a list of `n` items on one element writes
/// its record once, not `n` records of up to `n` properties (rmp #417). The
/// constraints and the declared types see the record that all the items leave,
/// so none is written before the last item. Each is charged from its read to
/// its write.
struct Changes {
    /// The graph, by its index in the statement.
    graph: usize,
    list: Vec<Change>,
}

impl Changes {
    fn of_graph(graph: usize) -> Changes {
        Changes {
            graph,
            list: Vec::new(),
        }
    }

    /// The record of `el`, read when no item has touched it yet. `None`
    /// when there is no element to change: a NULL (a write on an optional
    /// match's NULL) is left alone.
    ///
    /// # Errors
    ///
    /// 22G11 for an element that was deleted; 22G03 for a value
    /// that is no element or one of another graph; 51N72 or 51N73 when the
    /// memory refuses the record.
    fn of(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        value: &Value,
    ) -> Result<Option<&mut Change>, Error> {
        if value.is_null() {
            return Ok(None);
        }
        let Some(el) = element(value) else {
            return Err(invalid_type(&format!("a write to {}", type_name(value))));
        };
        if let Some(i) = self.list.iter().position(|c| c.el == el) {
            return Ok(self.list.get_mut(i));
        }
        let record = if el.0 {
            cx.tx
                .node(g, el.1)?
                .map(|(labels, props)| (None, labels, props))
        } else {
            cx.tx
                .edge(g, el.1)?
                .map(|e| (Some((e.ty, e.src, e.dst, e.directed)), Vec::new(), e.props))
        };
        let Some((edge, labels, props)) = record else {
            cx.referent(value)?;
            of_this_graph(cx, g, el)?;
            // No graph has it: a parameter brought an element that another
            // transaction deleted. Skipping it would lose the write.
            return Err(Error::new(
                codes::C22G11,
                "reference value, referent deleted: the element of a write no longer exists",
            ));
        };
        let bytes = 8 * labels.len() + props.iter().map(|(_, v)| 8 + value_bytes(v)).sum::<usize>();
        let mark = cx.mark();
        cx.build(bytes as u64)?;
        let props: BTreeMap<u64, Value> = props.into_iter().collect();
        self.list.push(Change {
            el,
            edge,
            bytes: bytes as u64,
            _charge: cx.claim(mark),
            labels: labels.into_iter().collect(),
            #[cfg(test)]
            before: props.clone(),
            props,
            dirty: false,
        });
        Ok(self.list.last_mut())
    }

    /// As [`Changes::of`], for a change of labels.
    ///
    /// # Errors
    ///
    /// As [`Changes::of`]; 22G03 for an edge too: only a node has labels.
    fn of_node(
        &mut self,
        cx: &mut Cx<'_>,
        g: &Graph,
        value: &Value,
    ) -> Result<Option<&mut Change>, Error> {
        if !matches!(value, Value::Null | Value::Node(_)) {
            return Err(invalid_type(&format!(
                "a label change of {}: only a node has labels",
                type_name(value)
            )));
        }
        self.of(cx, g, value)
    }

    /// Writes the changed records and forgets them all. The status is
    /// checked as often as the size of the records asks.
    ///
    /// # Errors
    ///
    /// Errors of [`crate::tx::Transaction::set_node`] and `set_edge`, among
    /// them a uniqueness or node key violation (22N79); the status check's.
    fn write(&mut self, cx: &mut Cx<'_>, g: &Graph) -> Result<(), Error> {
        for c in self.list.drain(..).filter(|c| c.dirty) {
            for _ in 0..c.props.len() + c.labels.len() {
                cx.st.tick()?;
            }
            cx.walked(c.bytes)?;
            // Planted defect of the workload's self-test (rmp #105): a
            // write that changes the node is dropped once.
            #[cfg(test)]
            if c.el.0
                && c.props != c.before
                && cx
                    .tx
                    .engine()
                    .core()
                    .wal
                    .points
                    .drop_property_write
                    .swap(false, crate::sync::atomic::Ordering::SeqCst)
            {
                continue;
            }
            let mut props: Vec<(u64, Value)> = c.props.into_iter().collect();
            if c.el.0 {
                let labels: Vec<u64> = c.labels.into_iter().collect();
                fit_props(cx, g, self.graph, &Owner::Node(&labels), &mut props)?;
                cx.tx.set_node(g, c.el.1, &labels, &props)?;
            } else {
                if let Some(owner) = c
                    .edge
                    .map(|(ty, src, dst, directed)| Owner::Edge(ty, src, dst, directed))
                {
                    fit_props(cx, g, self.graph, &owner, &mut props)?;
                }
                cx.tx.set_edge(g, c.el.1, &props)?;
            }
        }
        Ok(())
    }
}

/// Records that one SET assigns property `key` (all properties if `None`)
/// of the element `el` in the current row.
///
/// # Errors
///
/// 22G0M, multiple assignments to a graph element property, when the SET
/// has already assigned that property of that element (gql-compat
/// `condition/22g0m/multiple-assignments-to-one-property`, ISO subclause
/// 13.3). A NULL element is not recorded.
fn once(
    assigned: &mut HashSet<(Element, Option<u64>)>,
    el: &Value,
    key: Option<u64>,
) -> Result<(), Error> {
    let Some(el) = element(el) else {
        return Ok(());
    };
    // The key `u64::MAX`, which no token has, marks an element with any
    // assignment, for a later assignment of all its properties.
    let clash = match key {
        Some(_) => assigned.contains(&(el, None)) || !assigned.insert((el, key)),
        None => assigned.contains(&(el, Some(u64::MAX))) || !assigned.insert((el, None)),
    };
    if clash {
        return Err(Error::new(
            codes::C22G0M,
            "multiple assignments to a graph element property",
        ));
    }
    assigned.insert((el, Some(u64::MAX)));
    Ok(())
}

/// The kinds of the records of [`Written`]: a node, an edge, and a node
/// whose labels changed, whose edges are checked too.
const NODE: u8 = 0;
const EDGE: u8 = 1;
const RELABELLED: u8 = 2;

/// Edges of a relabelled node read at once: a buffer of 3 KiB.
const INCIDENT: usize = 64;

/// The names of tokens.
fn names(cx: &Cx<'_>, tokens: &[u64]) -> BTreeSet<String> {
    tokens
        .iter()
        .filter_map(|t| cx.tx.engine().token_name(*t).map(|(_, n)| n))
        .collect()
}

fn named_props(cx: &Cx<'_>, props: Vec<(u64, Value)>) -> Vec<(String, Value)> {
    props
        .into_iter()
        .filter_map(|(k, v)| cx.tx.engine().token_name(k).map(|(_, n)| (n, v)))
        .collect()
}

/// Bytes [`check_closed`] charges per element of its set of elements
/// already checked: the 16-byte key and its share of the B-tree nodes. A
/// leaf of `BTreeSet<(u8, u64)>` holds at most 11 keys in 192 bytes and at
/// least 5 once split, so a key takes at most 38.4 bytes of leaves, and
/// the internal nodes add less than 10; a test measures the heap per entry
/// and checks that this covers it (`spill_write_tests.rs`).
pub(crate) const SEEN_ENTRY: u64 = 48;

/// The elements a write statement or an algorithm's write mode wrote, in
/// write order with repeats, for the closed-graph-type check (module
/// documentation). On a graph of an open type nothing is kept, since
/// nothing is checked; on a closed type each node or edge is a 9-byte
/// record (its kind, [`NODE`], [`EDGE`] or [`RELABELLED`], then the
/// identifier in big endian) of a [`RowSpool`] charged to its own workspace.
pub(crate) struct Written {
    spool: Option<Box<RowSpool>>,
    /// Whether the type has edge types: without one no node has an edge.
    edges: bool,
    ws: Workspace,
    count: u64,
}

impl Written {
    /// The written elements of a statement on graph `graph` of `cx` (an
    /// index of its graphs); the workspace takes one `parts`-th of the
    /// operator quota.
    pub(crate) fn new(cx: &Cx<'_>, graph: usize, parts: u64) -> Written {
        let spool = cx.st.graph_types[graph]
            .is_some()
            .then(|| Box::new(RowSpool::new(cx.tx.engine().spill_dir(OP_KIND))));
        let edges = cx.st.graph_types[graph]
            .as_ref()
            .is_some_and(|t| !t.edges.is_empty());
        Written {
            spool,
            edges,
            ws: Workspace::part(parts),
            count: 0,
        }
    }

    /// Records that `el` was written. A value that is no node or edge (a
    /// NULL element) is counted, and not kept: the check skips it.
    ///
    /// # Errors
    ///
    /// The spool's storage errors (ENOSPC included); 51N72 or 51N73 when
    /// the memory refuses its minimum workspace.
    pub(crate) fn push(&mut self, cx: &mut Cx<'_>, el: &Value) -> Result<(), Error> {
        self.count += 1;
        match *el {
            Value::Node(id) => self.record(cx, NODE, id),
            Value::Edge(id) => self.record(cx, EDGE, id),
            _ => Ok(()),
        }
    }

    /// Records that the labels of node `id` of `g` are to change, so that
    /// its edges are checked with it, and locks out the edge insertions at
    /// the node ([`crate::tx::Transaction::lock_relabel`]). The change of a
    /// property needs neither: an edge type depends on the labels of its
    /// endpoints only.
    ///
    /// # Errors
    ///
    /// As [`Written::push`]; those of the lock: 50N05 for a deadlock, 25N11
    /// for a node deleted after the snapshot.
    fn relabelled(&mut self, cx: &mut Cx<'_>, g: &Graph, id: u64) -> Result<(), Error> {
        if self.edges {
            cx.tx.lock_relabel(g, id)?;
            self.record(cx, RELABELLED, id)?;
        }
        Ok(())
    }

    fn record(&mut self, cx: &mut Cx<'_>, kind: u8, id: u64) -> Result<(), Error> {
        let Some(spool) = &mut self.spool else {
            return Ok(());
        };
        let mut rec = [0u8; 9];
        rec[0] = kind;
        rec[1..].copy_from_slice(&id.to_be_bytes());
        spool.push(&rec, &mut self.ws.budget(cx))
    }

    /// The elements recorded, repeats and NULLs included.
    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    /// The bytes its workspace holds now (tests).
    #[cfg(test)]
    pub(crate) fn reserved(&self) -> u64 {
        self.ws.reserved()
    }

    /// The most bytes its workspace reserved at once.
    pub(crate) fn peak(&self) -> u64 {
        self.ws.peak()
    }

    /// Runs the closed-graph-type check of graph `graph` of `cx` over the
    /// recorded elements, if its type is closed ([`check_closed`]).
    ///
    /// # Errors
    ///
    /// As [`check_closed`].
    pub(crate) fn check(&mut self, cx: &mut Cx<'_>, g: &Graph, graph: usize) -> Result<(), Error> {
        if let Some(gt) = cx.st.graph_types[graph].clone() {
            check_closed(cx, g, &gt, self)?;
        }
        Ok(())
    }
}

/// The closed-graph-type check of the elements a statement wrote
/// (module documentation), in write order. Each element is checked once
/// while the set of checked elements grows within the workspace; past a
/// refusal, a repeat is checked again, which gives the same outcome: the
/// check reads the statement's final state and writes nothing.
///
/// The edges at a node whose labels changed are read in chunks and checked
/// after the node, in both directions.
///
/// **Concurrent writers.** The snapshot does not show an edge, or a change
/// of an endpoint's labels, committed after it. Both sides therefore also
/// check the latest committed state, which the node's existence lock keeps
/// as it is ([`crate::storage::graph`]): [`check_later_edges`] for a node
/// whose labels changed, [`check_later_labels`] for a written edge. What
/// they find fails the transaction with 25N11 whatever its isolation.
///
/// # Errors
///
/// G2000 for the first element in write order that no type describes; 25N11
/// for one that no type describes because of a later commit;
/// the spool's read errors.
pub(crate) fn check_closed(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    written: &mut Written,
) -> Result<(), Error> {
    cx.st.type_checks += 1;
    let Written { spool, ws, .. } = written;
    let Some(spool) = spool else {
        return Ok(());
    };
    #[cfg(test)]
    if spool.spilled() {
        spy::SPILLED_WRITTEN.with(|c| c.set(c.get() + 1));
    }
    let mut seen = Seen::default();
    loop {
        let (kind, id) = {
            let mut b = ws.budget(cx);
            match spool.next(&mut b)? {
                None => break,
                Some(rec) => {
                    let (&kind, id) = rec.split_first().ok_or_else(corrupt)?;
                    let id: [u8; 8] = id.try_into().map_err(|_| corrupt())?;
                    (kind, u64::from_be_bytes(id))
                }
            }
        };
        cx.st.tick()?;
        if !seen.first(cx, ws, (kind, id))? {
            continue;
        }
        match kind {
            NODE => check_node(cx, g, gt, id)?,
            EDGE => check_edge(cx, g, gt, id, None)?,
            RELABELLED => {
                if seen.first(cx, ws, (NODE, id))? {
                    check_node(cx, g, gt, id)?;
                }
                check_incident(cx, g, gt, id, ws, &mut seen)?;
            }
            _ => return Err(corrupt()),
        }
    }
    Ok(())
}

/// The elements [`check_closed`] has checked, while its workspace holds
/// them.
#[derive(Default)]
struct Seen {
    set: BTreeSet<(u8, u64)>,
    full: bool,
}

impl Seen {
    /// Whether `key` is to be checked: `false` once it was given before and
    /// kept.
    ///
    /// # Errors
    ///
    /// As [`Workspace::try_grow`].
    fn first(
        &mut self,
        cx: &mut Cx<'_>,
        ws: &mut Workspace,
        key: (u8, u64),
    ) -> Result<bool, Error> {
        if self.set.contains(&key) {
            return Ok(false);
        }
        if !self.full {
            if ws.try_grow(cx, SEEN_ENTRY)? {
                self.set.insert(key);
            } else {
                self.full = true;
            }
        }
        Ok(true)
    }
}

/// The G2000 error of an element of `g`, a `what`, that no type describes:
/// `named`, whose message holds the element's labels and property names, if
/// the principal may `READ` the graph, and one without them otherwise
/// (rmp #431). The rule does not depend on how the statement got the
/// element: a `MATCH` asks `READ` before the statement starts, but an
/// `INSERT` of new elements and a write to an element of a parameter get
/// here without it.
///
/// `READ` is asked here and not before the statement, which may never need
/// it: a principal allowed only `CREATE` still inserts. PostgreSQL also
/// decides when the constraint is violated: the detail leaves out the
/// columns the user may not `SELECT`, but keeps those the statement wrote
/// (REL_18_0 `src/backend/executor/execMain.c:2380`,
/// `ExecBuildSlotValueDescription`). Any failure to get an answer, such as a
/// stop, counts as a refusal, so that the code stays G2000.
fn violation(cx: &mut Cx<'_>, g: &Graph, what: &str, named: Error) -> Error {
    let session = &cx.st.session;
    let Some(h) = &session.procs.host else {
        return named;
    };
    let request = match on_graph(cx.tx, Action::Read, g.id) {
        Ok(r) => r,
        Err(e) => return e,
    };
    match h.authorise(&session.principal, &[request], cx.tx.engine().status()) {
        Ok(()) => named,
        Err(_) => unnamed_violation(what),
    }
}

/// Checks node `id` of `g`, if it still exists, against `gt`.
///
/// # Errors
///
/// G2000 if no node type describes it.
pub(super) fn check_node(cx: &mut Cx<'_>, g: &Graph, gt: &GraphType, id: u64) -> Result<(), Error> {
    let Some((labels, props)) = cx.tx.node(g, id)? else {
        return Ok(());
    };
    let labels = names(cx, &labels);
    let props = named_props(cx, props);
    if gt.node_type(&labels, &props).is_none() {
        let props: Vec<&String> = props.iter().map(|(n, _)| n).collect();
        let named = node_violation(&labels, &props);
        return Err(violation(cx, g, "node", named));
    }
    Ok(())
}

/// Checks edge `id` of `g`, if it still exists, against `gt`. The labels of
/// the node `near`, an endpoint of many edges, are not read again.
///
/// # Errors
///
/// G2000 if no edge type describes it.
pub(super) fn check_edge(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    id: u64,
    near: Option<(u64, &BTreeSet<String>)>,
) -> Result<(), Error> {
    let Some(e) = cx.tx.edge(g, id)? else {
        return Ok(());
    };
    let label = cx
        .tx
        .engine()
        .token_name(e.ty)
        .map(|(_, n)| n)
        .unwrap_or_default();
    cx.walked(e.props.iter().map(|(_, v)| value_bytes(v) as u64).sum())?;
    let props = named_props(cx, e.props);
    let src = labels_of(cx, g, e.src, near)?;
    let dst = labels_of(cx, g, e.dst, near)?;
    if !gt.edge_matches(&label, &props, e.directed, (&src, &dst)) {
        let named = edge_violation(&label, &src, &dst);
        return Err(violation(cx, g, "edge", named));
    }
    if near.is_none() {
        let edge = (&label, props.as_slice(), e.directed);
        check_later_labels(cx, g, gt, edge, (e.src, &src), (e.dst, &dst))?;
    }
    Ok(())
}

/// Checks a written edge, given by its label, its properties and whether it
/// is directed, against the labels its endpoints, given with those the
/// snapshot sees, have since then.
///
/// # Errors
///
/// 25N11 if a later change of labels leaves the edge without a type.
fn check_later_labels(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    (label, props, directed): (&String, &[(String, Value)], bool),
    (src, src_labels): (u64, &BTreeSet<String>),
    (dst, dst_labels): (u64, &BTreeSet<String>),
) -> Result<(), Error> {
    let new_src = cx.tx.labels_since(g, src)?.map(|l| names(cx, &l));
    let new_dst = cx.tx.labels_since(g, dst)?.map(|l| names(cx, &l));
    if new_src.is_none() && new_dst.is_none() {
        return Ok(());
    }
    let src = new_src.as_ref().unwrap_or(src_labels);
    let dst = new_dst.as_ref().unwrap_or(dst_labels);
    if !gt.edge_matches(label, props, directed, (src, dst)) {
        return Err(StorageError::Serialization.into());
    }
    Ok(())
}

/// Checks the edges at node `id` of `g`, to which the statement gave
/// `labels`, that were committed after the snapshot. Their own properties
/// were checked by their writers, and the snapshot does not see them: where
/// they decide between edge types of one label, the transaction fails.
///
/// # Errors
///
/// 25N11 if the new labels leave one without a type, or may do so.
fn check_later_edges(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    id: u64,
    labels: &BTreeSet<String>,
) -> Result<(), Error> {
    let mut from = None;
    loop {
        cx.st.check_now()?;
        let (found, resume) = cx.tx.edge_since(g, id, from.as_deref(), CHECK_EVERY)?;
        if let Some(a) = found {
            let far = match cx.tx.labels_since(g, a.nbr)? {
                Some(l) if a.nbr != id => Cow::Owned(names(cx, &l)),
                _ => labels_of(cx, g, a.nbr, Some((id, labels)))?,
            };
            let (src, dst) = if a.dir == OUT {
                (labels, &*far)
            } else {
                (&*far, labels)
            };
            let label = cx
                .tx
                .engine()
                .token_name(a.ty)
                .map(|(_, n)| n)
                .unwrap_or_default();
            if !gt.edge_joins(&label, a.dir != UND, (src, dst)) || !gt.one_form(&label) {
                return Err(StorageError::Serialization.into());
            }
        }
        match resume {
            Some(k) => from = Some(k),
            None => return Ok(()),
        }
    }
}

/// The labels of node `id` of `g`, none if it does not exist; those of
/// `near` if it is that node.
fn labels_of<'a>(
    cx: &mut Cx<'_>,
    g: &Graph,
    id: u64,
    near: Option<(u64, &'a BTreeSet<String>)>,
) -> Result<Cow<'a, BTreeSet<String>>, Error> {
    if let Some((n, labels)) = near
        && n == id
    {
        return Ok(Cow::Borrowed(labels));
    }
    let Some(n) = cx.tx.node_bytes(g, id)? else {
        return Ok(Cow::Owned(BTreeSet::new()));
    };
    cx.walked(n.props_len() as u64)?;
    Ok(Cow::Owned(names(cx, &n.labels()?)))
}

/// Checks the edges at node `id` of `g`, whose labels the statement changed,
/// in every direction. An edge type names the label sets of both its
/// endpoints exactly, so the first edge read normally decides; all are read
/// only when each has a type, as when a change of labels mends edges stored
/// before this check existed. The edges committed after the snapshot follow
/// ([`check_later_edges`]).
///
/// # Errors
///
/// G2000 for the first edge that no edge type describes; 25N11 for one
/// committed after the snapshot.
fn check_incident(
    cx: &mut Cx<'_>,
    g: &Graph,
    gt: &GraphType,
    id: u64,
    ws: &mut Workspace,
    seen: &mut Seen,
) -> Result<(), Error> {
    let Some(node) = cx.tx.node_bytes(g, id)? else {
        return Ok(());
    };
    let labels = names(cx, &node.labels()?);
    drop(node);
    let mut adj = Vec::with_capacity(INCIDENT);
    for dir in [OUT, IN, UND] {
        let mut from = None;
        loop {
            adj.clear();
            from = cx
                .tx
                .expand_chunk(g, id, dir, None, from.as_deref(), INCIDENT, &mut adj)?;
            for a in &adj {
                cx.st.tick()?;
                if seen.first(cx, ws, (EDGE, a.edge))? {
                    check_edge(cx, g, gt, a.edge, Some((id, &labels)))?;
                }
            }
            if from.is_none() {
                break;
            }
        }
    }
    check_later_edges(cx, g, gt, id, &labels)
}

impl Write {
    /// Spools the whole input, applies every row appending its output row
    /// to the output spool, and runs the closed-graph-type check (module
    /// documentation). `next` is the first batch of the input.
    #[inline(never)]
    fn run(&mut self, cx: &mut Cx<'_>, mut next: Option<Batch>) -> Result<(), Error> {
        let mut input = RowSpool::new(cx.tx.engine().spill_dir(OP_KIND));
        let mark = cx.mark();
        while let Some(b) = next {
            for row in b.rows() {
                cx.forget(mark);
                cx.scratch(row)?;
                self.buf.clear();
                encode_shared_row(row, &mut self.buf).map_err(too_large)?;
                input.push(&self.buf, &mut self.wi.budget(cx))?;
            }
            drop(b);
            next = cx.pull(&mut *self.child)?;
        }
        // The input is at its end: nothing below keeps its memory (rmp #656).
        self.child.reset();
        // The writes reserve through the transaction, which cannot take back
        // what the statement holds for the input that has ended: they were
        // refused beside memory that nothing used any more (rmp #673).
        cx.trim();
        // A failure from here on may leave writes behind. It ends the
        // transaction now, so that it cannot wait behind the rows of an
        // operator above ([`super::deferred`]) and an application that stops
        // reading before it cannot store them.
        let r = self.apply_all(cx, input);
        if r.is_err() {
            cx.tx.fail_active();
        }
        r
    }

    /// The part of [`Write::run`] that writes.
    #[inline(never)]
    fn apply_all(&mut self, cx: &mut Cx<'_>, mut input: RowSpool) -> Result<(), Error> {
        let mark = cx.mark();
        let g = cx.st.graph(self.graph)?;
        let mut written = Written::new(cx, self.graph, SPOOLS);
        let out = self
            .out
            .insert(Box::new(RowSpool::new(cx.tx.engine().spill_dir(OP_KIND))));
        let mut nodes = Nodes {
            spool: None,
            ws: &mut self.wd,
        };
        let mut named = false;
        loop {
            cx.forget(mark);
            let Some(rec) = input.next(&mut self.wi.budget(cx))? else {
                break;
            };
            let row = cx.decode_row(rec)?;
            cx.st.tick()?;
            if !named {
                create_names(cx, &self.kind)?;
                named = true;
            }
            let r = apply(
                &self.kind,
                cx,
                (&g, self.graph),
                row,
                &mut written,
                &mut nodes,
            )?;
            self.buf.clear();
            cx.scratch(&r)?;
            encode_shared_row(&r, &mut self.buf).map_err(too_large)?;
            out.push(&self.buf, &mut self.wo.budget(cx))?;
        }
        cx.forget(mark);
        #[cfg(test)]
        {
            if input.spilled() {
                spy::SPILLED_INPUT.with(|c| c.set(c.get() + 1));
            }
            if out.spilled() {
                spy::SPILLED_OUTPUT.with(|c| c.set(c.get() + 1));
            }
        }
        drop(input);
        if let Kind_::Delete { detach, .. } = self.kind {
            nodes.delete(cx, &g, detach)?;
        }
        drop(nodes);
        let r = written.check(cx, &g, self.graph);
        self.peak = self
            .peak
            .max(self.wi.peak() + self.wo.peak() + self.wd.peak() + written.peak());
        self.wi.release();
        self.wd.release();
        r
    }
}

impl Operator for Write {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        if !self.done {
            self.done = true;
            let next = cx.pull(&mut *self.child)?;
            self.run(cx, next)?;
        }
        let Some(out) = &mut self.out else {
            return Ok(None);
        };
        let mark = cx.mark();
        let mut batch = Batch::new(cx.st.width);
        while !cx.full(batch.len(), mark) {
            let Some(rec) = out.next(&mut self.wo.budget(cx))? else {
                break;
            };
            let row = cx.decode_row(rec)?;
            if row.len() != cx.st.width {
                return Err(corrupt());
            }
            batch.push_owned(row);
        }
        if !cx.full(batch.len(), mark) {
            // The spool is exhausted: its file and its memory go now.
            self.out = None;
            self.wo.release();
        }
        Ok((!batch.is_empty()).then_some(batch))
    }

    fn reset(&mut self) {
        self.child.reset();
        self.out = None;
        self.wi.release();
        self.wo.release();
        self.wd.release();
        self.done = false;
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.push(take(&mut self.child));
    }

    fn held(&self) -> u64 {
        self.peak
    }
}

/// The catalog-statement operator: without an input it runs its statements
/// once and gives no row; with one, once per row, which it passes on.
struct Catalog {
    child: Option<Box<dyn Operator>>,
    ops: Vec<CatalogOp>,
    done: bool,
}

pub(super) fn catalog(child: Option<Box<dyn Operator>>, ops: Vec<CatalogOp>) -> Box<dyn Operator> {
    Box::new(Catalog {
        child,
        ops,
        done: false,
    })
}

fn invalid_reference(path: &[Box<str>], what: &str) -> Error {
    Error::new(
        codes::C42002,
        format!(
            "invalid reference: no {what} at /{}",
            path.iter().map(|s| &**s).collect::<Vec<_>>().join("/")
        ),
    )
}

/// The object at `path` if it is of `kind`.
fn resolve(cx: &mut Cx<'_>, path: &[Box<str>], kind: Kind) -> Result<Option<u64>, Error> {
    let names: Vec<&str> = path.iter().map(|s| &**s).collect();
    Ok(cx
        .tx
        .resolve(&names)?
        .filter(|o| o.kind == kind)
        .map(|o| o.id))
}

/// The parent of `path` (a directory or the root) and its name.
fn in_directory<'p>(cx: &mut Cx<'_>, path: &'p [Box<str>]) -> Result<(u64, &'p str), Error> {
    let (name, dirs) = path.split_last().expect("a path has a name");
    let parent = if dirs.is_empty() {
        ROOT
    } else {
        resolve(cx, dirs, Kind::Directory)?.ok_or_else(|| invalid_reference(dirs, "directory"))?
    };
    Ok((parent, name))
}

/// The schema of `path` (all but its last name) and its name.
fn in_schema<'p>(cx: &mut Cx<'_>, path: &'p [Box<str>]) -> Result<(u64, &'p str), Error> {
    let (name, schema) = path.split_last().expect("a path has a name");
    let s =
        resolve(cx, schema, Kind::Schema)?.ok_or_else(|| invalid_reference(schema, "schema"))?;
    Ok((s, name))
}

/// The name of the graph type object of a graph's inline type.
pub(crate) fn inline_type_name(graph: &str) -> String {
    format!("{INLINE_TYPE}{graph}")
}

/// Drops `name` of `kind` in `parent`; 42002 if there is none.
fn drop_named(
    cx: &mut Cx<'_>,
    parent: u64,
    name: &str,
    kind: Kind,
    path: &[Box<str>],
    what: &str,
) -> Result<(), Error> {
    match cx.tx.lookup(parent, name)? {
        Some(o) if o.kind == kind => {
            let inline = match (&o.definition, kind) {
                (Definition::Graph(d), Kind::Graph) if d.graph_type != 0 => cx
                    .tx
                    .object(d.graph_type)?
                    .filter(|t| t.name == inline_type_name(name))
                    .map(|t| t.name),
                _ => None,
            };
            cx.tx.drop_object(parent, name)?;
            if let Some(t) = inline {
                cx.tx.drop_object(parent, &t)?;
            }
            Ok(())
        }
        _ => Err(invalid_reference(path, what)),
    }
}

/// Whether an object of `kind` is called `name` in `parent`.
fn is_there(cx: &mut Cx<'_>, parent: u64, name: &str, kind: Kind) -> Result<bool, Error> {
    Ok(cx.tx.lookup(parent, name)?.is_some_and(|o| o.kind == kind))
}

/// The graph type of a graph, for `LIKE` (GG04).
enum TypeLike {
    /// A graph type of the catalog, by its identifier.
    Named(u64),
    /// The type written with the graph, which is a part of it: its encoding.
    Inline(Vec<u8>),
}

/// The graph type of the graph at `path`; `None` for an open graph.
fn type_like(cx: &mut Cx<'_>, path: &[Box<str>]) -> Result<Option<TypeLike>, Error> {
    let missing = || invalid_reference(path, "graph");
    let id = resolve(cx, path, Kind::Graph)?.ok_or_else(missing)?;
    let g = cx.tx.object(id)?.ok_or_else(missing)?;
    let Definition::Graph(d) = &g.definition else {
        return Err(missing());
    };
    if d.graph_type == 0 {
        return Ok(None);
    }
    let t = cx.tx.object(d.graph_type)?.ok_or_else(corrupt)?;
    Ok(Some(match t.definition {
        Definition::GraphType(b) if t.name == inline_type_name(&g.name) => TypeLike::Inline(b),
        _ => TypeLike::Named(t.id),
    }))
}

/// A name that no object of `schema` has.
fn free_name(cx: &mut Cx<'_>, schema: u64) -> Result<String, Error> {
    let mut n = 0u64;
    loop {
        let name = format!("$copy {n}");
        if cx.tx.lookup(schema, &name)?.is_none() {
            return Ok(name);
        }
        n += 1;
    }
}

/// Runs `op`. One that finds nothing to do because of its `IF [NOT] EXISTS`
/// succeeds and counts as no catalog update. For `DROP ... IF EXISTS` the
/// parent may be absent too, as no object is there then (opengql/tck @
/// `d5f9e88` `drop1.feature` [7]); an object of another kind with the name is
/// not the one the statement names, so nothing is dropped.
fn run_catalog(cx: &mut Cx<'_>, op: &CatalogOp) -> Result<(), Error> {
    let owner = cx.st.session.principal.clone();
    match op {
        CatalogOp::CreateSchema { path, existing } => {
            let (parent, name) = in_directory(cx, path)?;
            if *existing == OnExisting::Keep && is_there(cx, parent, name, Kind::Schema)? {
                return Ok(());
            }
            cx.tx.create_schema(parent, name, &owner)?;
        }
        CatalogOp::DropSchema { path, if_exists } => {
            // The standard has a warning for a graph and a graph type only.
            if *if_exists && resolve(cx, path, Kind::Schema)?.is_none() {
                return Ok(());
            }
            let (parent, name) = in_directory(cx, path)?;
            drop_named(cx, parent, name, Kind::Schema, path, "schema")?;
        }
        CatalogOp::CreateGraph {
            path,
            existing,
            graph_type,
            copy,
        } => {
            let (schema, name) = in_schema(cx, path)?;
            let old = match existing {
                OnExisting::Fail => None,
                _ => cx.tx.lookup(schema, name)?,
            };
            let old = old.filter(|o| o.kind == Kind::Graph);
            if *existing == OnExisting::Keep && old.is_some() {
                return Ok(());
            }
            // What the statement reads is resolved before anything changes: it
            // may be the graph that it replaces.
            let source = match copy {
                None => None,
                Some(h) => Some(
                    resolve(cx, h, Kind::Graph)?.ok_or_else(|| invalid_reference(h, "graph"))?,
                ),
            };
            let like = match graph_type {
                GraphTypeOf::Like(h) => type_like(cx, h)?,
                _ => None,
            };
            // The name of the new graph until the graph it replaces, from
            // which it is copied, is dropped.
            let mut made = name.to_string();
            if let Some(old) = old {
                if source == Some(old.id) {
                    made = free_name(cx, schema)?;
                } else {
                    drop_named(cx, schema, name, Kind::Graph, path, "graph")?;
                }
            }
            let gt = match graph_type {
                GraphTypeOf::Open => None,
                GraphTypeOf::Named(p) => Some(
                    resolve(cx, p, Kind::GraphType)?
                        .ok_or_else(|| invalid_reference(p, "graph type"))?,
                ),
                GraphTypeOf::Inline(t) => Some(cx.tx.create_graph_type(
                    schema,
                    &inline_type_name(&made),
                    &owner,
                    &t.encode(),
                )?),
                GraphTypeOf::Like(_) => match like {
                    None => None,
                    Some(TypeLike::Named(id)) => Some(id),
                    Some(TypeLike::Inline(bytes)) => Some(cx.tx.create_graph_type(
                        schema,
                        &inline_type_name(&made),
                        &owner,
                        &bytes,
                    )?),
                },
            };
            let new = cx.tx.create_graph(schema, &made, &owner, gt)?;
            if let Some(h) = source {
                copy_graph(cx, h, new)?;
            }
            if made != name {
                drop_named(cx, schema, name, Kind::Graph, path, "graph")?;
                cx.tx.rename_object(schema, &made, name)?;
                let inline = inline_type_name(&made);
                if is_there(cx, schema, &inline, Kind::GraphType)? {
                    cx.tx
                        .rename_object(schema, &inline, &inline_type_name(name))?;
                }
            }
        }
        CatalogOp::DropGraph { path, if_exists } => {
            if *if_exists && resolve(cx, path, Kind::Graph)?.is_none() {
                cx.st.warn(codes::C01G03);
                return Ok(());
            }
            let (schema, name) = in_schema(cx, path)?;
            drop_named(cx, schema, name, Kind::Graph, path, "graph")?;
        }
        CatalogOp::CreateGraphType {
            path,
            existing,
            source,
        } => {
            let (schema, name) = in_schema(cx, path)?;
            let there =
                *existing != OnExisting::Fail && is_there(cx, schema, name, Kind::GraphType)?;
            if there && *existing == OnExisting::Keep {
                return Ok(());
            }
            let bytes = match source {
                GraphTypeSource::Inline(t) => t.encode(),
                GraphTypeSource::External(uri) => match cx.st.external.get(uri) {
                    Some(t) => t.encode(),
                    None => return Err(no_external()),
                },
                GraphTypeSource::Copy(p) => {
                    let id = resolve(cx, p, Kind::GraphType)?
                        .ok_or_else(|| invalid_reference(p, "graph type"))?;
                    match cx.tx.object(id)?.map(|o| o.definition) {
                        Some(Definition::GraphType(b)) => b,
                        _ => return Err(invalid_reference(p, "graph type")),
                    }
                }
                GraphTypeSource::Like(h) => {
                    let bytes = match type_like(cx, h)? {
                        None => None,
                        Some(TypeLike::Inline(b)) => Some(b),
                        Some(TypeLike::Named(id)) => {
                            match cx.tx.object(id)?.map(|o| o.definition) {
                                Some(Definition::GraphType(b)) => Some(b),
                                _ => None,
                            }
                        }
                    };
                    bytes.ok_or_else(|| {
                        Error::new(
                            codes::C42000,
                            "syntax error or access rule violation: a graph type like a graph \
                             whose graph type is open",
                        )
                    })?
                }
            };
            if there {
                drop_named(cx, schema, name, Kind::GraphType, path, "graph type")?;
            }
            cx.tx.create_graph_type(schema, name, &owner, &bytes)?;
        }
        CatalogOp::DropGraphType { path, if_exists } => {
            if *if_exists && resolve(cx, path, Kind::GraphType)?.is_none() {
                cx.st.warn(codes::C01G04);
                return Ok(());
            }
            let (schema, name) = in_schema(cx, path)?;
            drop_named(cx, schema, name, Kind::GraphType, path, "graph type")?;
        }
    }
    cx.st.counters.catalog_updates += 1;
    Ok(())
}

impl Operator for Catalog {
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let run = |cx: &mut Cx<'_>| {
            self.ops
                .iter()
                .try_for_each(|op| run_catalog(cx, op).map_err(catalog_failure))?;
            cx.reopen_graphs()
        };
        let Some(child) = &mut self.child else {
            if !std::mem::replace(&mut self.done, true) {
                run(cx)?;
            }
            return Ok(None);
        };
        let batch = child.next_batch(cx)?;
        for _ in 0..batch.as_ref().map_or(0, Batch::len) {
            cx.st.tick()?;
            run(cx)?;
        }
        Ok(batch)
    }

    fn reset(&mut self) {
        self.done = false;
        if let Some(c) = &mut self.child {
            c.reset();
        }
    }

    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>) {
        out.extend(self.child.as_mut().map(take));
    }
}

/// Test hooks of the write operators and write modes (rmp #91): spools
/// that spilled to a file, counted when each is read back.
#[cfg(test)]
pub(crate) mod spy {
    use std::cell::Cell;

    thread_local! {
        /// Input spools of write operators.
        pub(crate) static SPILLED_INPUT: Cell<u64> = const { Cell::new(0) };
        /// Output spools of write operators.
        pub(crate) static SPILLED_OUTPUT: Cell<u64> = const { Cell::new(0) };
        /// Spools of written elements, write operators' and write modes'.
        pub(crate) static SPILLED_WRITTEN: Cell<u64> = const { Cell::new(0) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::spill_tests::state;
    use super::super::tests::support::rows;
    use super::*;
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::tx::Isolation;
    use crate::tx::tests::db;

    /// rmp #415: a record that `SET` or `REMOVE` items change is charged from
    /// its read to its write.
    #[test]
    fn the_records_of_a_row_are_charged_until_they_are_written() {
        const BYTES: usize = 100_000;
        let (_d, e) = db();
        let text = "a".repeat(BYTES);
        rows(
            &e,
            &format!("INSERT (:W {{s: '{text}'}}), (:W {{s: '{text}'}})"),
        );
        let nodes = rows(&e, "MATCH (n:W) RETURN n");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let mut st = state(None);
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let mut changes = Changes::of_graph(0);
        for (i, n) in nodes.iter().enumerate() {
            // The second item on a node charges nothing more.
            for _ in 0..2 {
                assert!(changes.of(&mut cx, &g, &n[0]).unwrap().is_some());
                let charged = cx.st.ledger.charged();
                let want = (i + 1) * BYTES;
                assert!(
                    charged >= want as u64 && charged < (want + BYTES) as u64,
                    "{charged} B for {} records",
                    i + 1
                );
            }
        }
        changes.write(&mut cx, &g).unwrap();
        assert_eq!(cx.st.ledger.charged(), 0);
    }

    /// TS-20 Labels: the binder refuses these with 42000, so no statement
    /// reaches them; a change that did would fail with 22G03.
    #[test]
    fn a_change_of_no_element_or_of_an_edge_label_is_refused() {
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let mut st = state(None);
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let mut changes = Changes::of_graph(0);
        let code = |r: Result<Option<&mut Change>, Error>| r.err().map(|e| e.code().to_string());
        let refused = Some("22G03".to_string());
        assert_eq!(code(changes.of(&mut cx, &g, &Value::Int(1))), refused);
        assert_eq!(code(changes.of_node(&mut cx, &g, &Value::Int(1))), refused);
        assert_eq!(code(changes.of_node(&mut cx, &g, &Value::Edge(1))), refused);
        assert_eq!(code(changes.of(&mut cx, &g, &Value::Null)), None);
    }
}
