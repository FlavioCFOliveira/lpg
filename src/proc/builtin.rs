//! The built-in routines ([TS-24] Built-in procedures; rmp #50).
//!
//! * The four catalog-listing procedures of FR-PROC-004, with the columns
//!   of the Neo4j `SHOW` command that lists the same objects: values as
//!   Neo4j writes them (index types `RANGE`, `LOOKUP`, `POINT`; constraint
//!   types such as `NODE_PROPERTY_UNIQUENESS`; property types such as
//!   `STRING | LIST<STRING NOT NULL>`; Cypher Manual "List indexes" and
//!   "List constraints", and "Transaction clauses" for `SHOW TRANSACTIONS`,
//!   read 2026-10-11). Indexes and constraints have no stored name: each
//!   is listed as `index_<id>` or `constraint_<id>`, as Neo4j generates a
//!   name for one created without a name. A transaction's identifier is
//!   `transaction-<id>`, Neo4j's `<database>-transaction-<id>` without a
//!   database name: one handle is one database.
//! * The point procedures of the user decision of 2026-10-08 (OQ-006,
//!   "Valores + CALL"): `point`, `point.distance`,
//!   `point.nodesWithinDistance`, `point.edgesWithinDistance`. The two
//!   searches use the ONLINE point index on the label or edge type and
//!   property when one exists ([`Transaction::within_chunk`]), else scan
//!   the elements with the same filter, so both give the same rows
//!   (FR-TYPE-005).
//!
//! Memory (rmp #415): what a built-in keeps for its rows grows with the
//! database, so it is charged ([`ReadContext::reserve`]): the matches of a
//! point search before they are held ([`Found`]), the rows of a listing one
//! by one ([`keep`]). What the catalog returns at once, the children of one
//! object or the definitions of one graph, is charged once it is read.
//!
//! No built-in creates a directory (FR-CAT-005) or takes a backup or
//! restores one (FR-OPS-010).
//!
//! [TS-24]: ../../../docs/technical-spec/interfaces.md

use std::collections::BTreeSet;

use super::{Body, Parameter, ReadContext, Routine, Rows, Signature};
use crate::auth::{Action, Object};
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, Definition, Kind, ROOT, TokenKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::{Entity, SchemaDef, SchemaKind, State, decode_element};
use crate::query::exec::row_bytes;
use crate::query::exec::write::inline_type_name;
use crate::query::graph_type::GraphType;
use crate::storage::graph::{Graph, element_of};
use crate::tx::Transaction;
use crate::tx::cursor::ScanMode;
use crate::types::Value;
use crate::types::spatial::{self, Point, Srid};

/// A built-in routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Builtin {
    ShowTransactions,
    ShowIndexes,
    ShowConstraints,
    ShowCatalog,
    Point,
    Distance,
    NodesWithin,
    EdgesWithin,
}

/// Every built-in routine with its signature.
pub(crate) fn all() -> Vec<Routine> {
    let r = |b: Builtin, name: &str, params: Vec<Parameter>, cols: &[&str]| Routine {
        sig: Signature::new(name, params, cols),
        body: Body::Builtin(b),
    };
    let p = Parameter::new;
    vec![
        r(
            Builtin::ShowTransactions,
            "show_transactions",
            vec![],
            &[
                "transactionId",
                "username",
                "currentQuery",
                "startTime",
                "status",
                "elapsedTime",
                "metaData",
            ],
        ),
        r(
            Builtin::ShowIndexes,
            "show_indexes",
            vec![],
            &[
                "id",
                "name",
                "state",
                "populationPercent",
                "type",
                "entityType",
                "labelsOrTypes",
                "properties",
                "owningConstraint",
                "graph",
            ],
        ),
        r(
            Builtin::ShowConstraints,
            "show_constraints",
            vec![],
            &[
                "id",
                "name",
                "type",
                "entityType",
                "labelsOrTypes",
                "properties",
                "propertyType",
                "ownedIndex",
                "graph",
            ],
        ),
        r(
            Builtin::ShowCatalog,
            "show_catalog",
            vec![],
            &["name", "type", "default", "home", "definition"],
        ),
        r(
            Builtin::Point,
            "point",
            vec![
                p("x"),
                p("y"),
                Parameter::with_default("z", Value::Null),
                Parameter::with_default("srid", Value::Null),
            ],
            &["point"],
        ),
        r(
            Builtin::Distance,
            "point.distance",
            vec![p("from"), p("to")],
            &["distance"],
        ),
        r(
            Builtin::NodesWithin,
            "point.nodesWithinDistance",
            vec![p("label"), p("property"), p("center"), p("distance")],
            &["node", "distance"],
        ),
        r(
            Builtin::EdgesWithin,
            "point.edgesWithinDistance",
            vec![p("edgeType"), p("property"), p("center"), p("distance")],
            &["edge", "distance"],
        ),
    ]
}

/// The execute action a built-in's call asks ([`super::RoutineRef::execute`]).
/// None for the `show_*` procedures: in Neo4j they are the `SHOW` commands,
/// not procedures, and the privileges on what they list govern them. None
/// for `point` and `point.distance`: they are built-in functions there and
/// read only their arguments.
pub(crate) fn execute(b: Builtin) -> Option<Action> {
    match b {
        Builtin::NodesWithin | Builtin::EdgesWithin => Some(Action::ExecuteProcedure),
        Builtin::ShowTransactions
        | Builtin::ShowIndexes
        | Builtin::ShowConstraints
        | Builtin::ShowCatalog
        | Builtin::Point
        | Builtin::Distance => None,
    }
}

/// Whether a built-in can return an element
/// ([`super::RoutineRef::yields_elements`]). `show_transactions` can: its
/// `metaData` holds the values an application gave as `tx_metadata`.
pub(crate) fn yields_elements(b: Builtin) -> bool {
    match b {
        Builtin::NodesWithin | Builtin::EdgesWithin | Builtin::ShowTransactions => true,
        Builtin::ShowIndexes
        | Builtin::ShowConstraints
        | Builtin::ShowCatalog
        | Builtin::Point
        | Builtin::Distance => false,
    }
}

/// The actions a built-in's call performs (TS-23): `SHOW INDEX` and `SHOW
/// CONSTRAINT` on every graph, `TRAVERSE` and `READ` of the working graph
/// for the point searches. `show_transactions` and `show_catalog` ask when
/// they run, per transaction of another principal (FR-OBS-003) and per
/// catalog object ([`catalog_rows`]), and leave out what is refused.
pub(crate) fn requests(b: Builtin) -> Vec<(Action, bool)> {
    match b {
        Builtin::ShowIndexes => vec![(Action::ShowIndex, true)],
        Builtin::ShowConstraints => vec![(Action::ShowConstraint, true)],
        Builtin::NodesWithin | Builtin::EdgesWithin => {
            vec![(Action::Traverse, false), (Action::Read, false)]
        }
        Builtin::ShowTransactions | Builtin::ShowCatalog | Builtin::Point | Builtin::Distance => {
            Vec::new()
        }
    }
}

/// Runs built-in `b` with `args`.
///
/// # Errors
///
/// The routine's errors: 22N11 for an argument outside its domain, 22G03
/// for one of the wrong type; storage errors.
pub(crate) fn run(b: Builtin, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
    let rows = match b {
        Builtin::ShowTransactions => transaction_rows(cx)?,
        Builtin::ShowIndexes => schema_rows(cx, true)?,
        Builtin::ShowConstraints => schema_rows(cx, false)?,
        Builtin::ShowCatalog => catalog_rows(cx)?,
        Builtin::Point => vec![vec![point(args)?]],
        Builtin::Distance => vec![vec![distance(&args[0], &args[1])?]],
        Builtin::NodesWithin => return within(cx, Entity::Node, args),
        Builtin::EdgesWithin => return within(cx, Entity::Edge, args),
    };
    Ok(Box::new(rows.into_iter().map(Ok)))
}

/// Adds `row` to the rows of a listing once it is charged, and counts it
/// towards the status check.
///
/// # Errors
///
/// As [`ReadContext::reserve`] and [`ReadContext::check`].
fn keep(cx: &mut ReadContext<'_>, out: &mut Vec<Vec<Value>>, row: Vec<Value>) -> Result<(), Error> {
    cx.st.tick()?;
    // `out` holds up to three times its rows' own bytes while it moves.
    cx.reserve(row_bytes(&row) + 2 * size_of::<Vec<Value>>() as u64)?;
    out.push(row);
    Ok(())
}

/// The rows of `show_transactions`, one per active transaction or operation
/// that the caller may see. The host returns them at once, and they are
/// charged then.
fn transaction_rows(cx: &mut ReadContext<'_>) -> Result<Vec<Vec<Value>>, Error> {
    let rows = match &cx.st.session.procs.host {
        Some(h) => h.transactions(&cx.st.session.principal, cx.tx.engine().status()),
        None => Vec::new(),
    };
    cx.reserve(rows.iter().map(|r| row_bytes(r)).sum())?;
    Ok(rows)
}

fn s(x: &str) -> Value {
    Value::string(x)
}

fn list(xs: Vec<String>) -> Value {
    Value::List(xs.into_iter().map(|x| s(&x)).collect::<Vec<_>>().into())
}

/// The name of token `id`, or its number if it has none.
fn token_name(tx: &Transaction, id: u64) -> String {
    tx.engine()
        .token_name(id)
        .map_or_else(|| format!("#{id}"), |(_, n)| n)
}

/// The rows of `show_indexes` (`indexes`) or `show_constraints`.
fn schema_rows(cx: &mut ReadContext<'_>, indexes: bool) -> Result<Vec<Vec<Value>>, Error> {
    let mut out = Vec::new();
    let graphs = cx.tx.graph_ids()?;
    cx.reserve(size_of_val(&graphs[..]) as u64)?;
    for g in graphs {
        cx.st.tick()?;
        let path = crate::auth::path_of(cx.tx, g)?;
        let defs = cx.tx.schema_defs(g)?;
        let props: usize = defs.iter().map(|d| size_of_val(&d.props[..])).sum();
        cx.reserve((size_of_val(&defs[..]) + props) as u64)?;
        for d in defs {
            if d.kind.is_index() != indexes {
                continue;
            }
            let row = if indexes {
                index_row(cx.tx, &d, &path)
            } else {
                constraint_row(cx.tx, &d, &path)
            };
            keep(cx, &mut out, row)?;
        }
    }
    Ok(out)
}

fn entity_name(e: Entity) -> &'static str {
    match e {
        Entity::Node => "NODE",
        Entity::Edge => "RELATIONSHIP",
    }
}

fn index_row(tx: &Transaction, d: &SchemaDef, graph: &str) -> Vec<Value> {
    let lookup = d.kind == SchemaKind::Lookup;
    let (labels, props) = if lookup {
        (Value::Null, Value::Null)
    } else {
        (
            list(vec![token_name(tx, d.token)]),
            list(d.props.iter().map(|p| token_name(tx, *p)).collect()),
        )
    };
    vec![
        Value::Int(i64::try_from(d.id).unwrap_or(i64::MAX)),
        s(&format!("index_{}", d.id)),
        s(match d.state {
            State::Online => "ONLINE",
            State::Populating => "POPULATING",
        }),
        // The build does not record its progress: unknown until ONLINE.
        match d.state {
            State::Online => Value::Float(100.0),
            State::Populating => Value::Null,
        },
        s(match d.kind {
            SchemaKind::Lookup => "LOOKUP",
            SchemaKind::Point => "POINT",
            _ => "RANGE",
        }),
        s(entity_name(d.entity)),
        labels,
        props,
        if d.link == 0 {
            Value::Null
        } else {
            s(&format!("constraint_{}", d.link))
        },
        s(graph),
    ]
}

fn constraint_row(tx: &Transaction, d: &SchemaDef, graph: &str) -> Vec<Value> {
    let side = match d.entity {
        Entity::Node => "NODE",
        Entity::Edge => "RELATIONSHIP",
    };
    let kind = match d.kind {
        SchemaKind::Unique => format!("{side}_PROPERTY_UNIQUENESS"),
        SchemaKind::Exists => format!("{side}_PROPERTY_EXISTENCE"),
        SchemaKind::Type(_) => format!("{side}_PROPERTY_TYPE"),
        _ => format!("{side}_KEY"),
    };
    vec![
        Value::Int(i64::try_from(d.id).unwrap_or(i64::MAX)),
        s(&format!("constraint_{}", d.id)),
        s(&kind),
        s(entity_name(d.entity)),
        list(vec![token_name(tx, d.token)]),
        list(d.props.iter().map(|p| token_name(tx, *p)).collect()),
        match &d.kind {
            SchemaKind::Type(t) => s(&t.describe()),
            _ => Value::Null,
        },
        if d.link == 0 {
            Value::Null
        } else {
            s(&format!("index_{}", d.link))
        },
        s(graph),
    ]
}

/// Whether the caller may see the catalog object at `path`, owned by
/// `owner`, in the listing: the authoriser's answer to `TRAVERSE` on it.
///
/// # Errors
///
/// Those of the request other than a refusal, such as a stop.
fn listed(cx: &ReadContext<'_>, path: &str, owner: &str) -> Result<bool, Error> {
    let Some(h) = &cx.st.session.procs.host else {
        return Ok(true);
    };
    let request = (
        Action::Traverse,
        Object::Catalog(path.to_string()),
        owner.to_string(),
    );
    match h.authorise(
        &cx.st.session.principal,
        &[request],
        cx.tx.engine().status(),
    ) {
        Ok(()) => Ok(true),
        Err(e) if e.status() == codes::C42NFF => Ok(false),
        Err(e) => Err(e),
    }
}

/// The bytes that [`catalog_rows`] holds for child `o` of the object at
/// `path` besides its row: the object, its name if it is left out, and its
/// path if its children are to be read.
fn object_bytes(o: &crate::catalog::Object, path: &str) -> u64 {
    let definition = match &o.definition {
        Definition::GraphType(d) => d.len(),
        Definition::None | Definition::Graph(_) => 0,
    };
    let own = size_of_val(o) + o.name.len() + o.owner.len() + definition;
    (own + path.len() + 2 * o.name.len() + 4 * size_of::<String>()) as u64
}

/// The rows of `show_catalog`: the catalog objects the caller may see
/// ([`listed`]), by path (rmp #428), as Neo4j filters `SHOW DATABASES` by
/// the `ACCESS` privilege (Operations Manual, "Listing databases", read
/// 2026-12-22). Each object is asked about on its own: one in a schema
/// that is refused is listed if it is allowed, as a statement on it runs.
/// The type of a graph with an inline type is named after its graph, so it
/// is left out with it. The definition of a graph type is its normal form
/// ([`GraphType::normal`]), the text that re-creates it, as Neo4j's `SHOW
/// CURRENT GRAPH TYPE` returns it.
fn catalog_rows(cx: &mut ReadContext<'_>) -> Result<Vec<Vec<Value>>, Error> {
    let (home_schema, home_graph) = (cx.st.session.home_schema, cx.st.session.home_graph);
    let mut out = Vec::new();
    let mut stack = vec![(ROOT, String::new())];
    while let Some((parent, path)) = stack.pop() {
        let children = cx.tx.children(parent)?;
        cx.reserve(children.iter().map(|o| object_bytes(o, &path)).sum())?;
        let mut hidden = BTreeSet::new();
        for o in &children {
            if !listed(cx, &format!("{path}/{}", o.name), &o.owner)? {
                hidden.insert(o.name.clone());
                if o.kind == Kind::Graph {
                    hidden.insert(inline_type_name(&o.name));
                }
            }
        }
        for o in children {
            let p = format!("{path}/{}", o.name);
            if matches!(o.kind, Kind::Directory | Kind::Schema) {
                stack.push((o.id, p.clone()));
            }
            if hidden.contains(&o.name) {
                continue;
            }
            let row = vec![
                s(&p),
                s(match o.kind {
                    Kind::Directory => "directory",
                    Kind::Schema => "schema",
                    Kind::GraphType => "graph type",
                    Kind::Graph => "graph",
                }),
                Value::Bool(o.id == DEFAULT_SCHEMA_ID || o.id == DEFAULT_GRAPH_ID),
                Value::Bool(o.id == home_schema || o.id == home_graph),
                match &o.definition {
                    Definition::GraphType(b) => {
                        let g = GraphType::decode(b).ok_or_else(|| {
                            crate::api::internal("a graph type that does not decode")
                        })?;
                        s(&g.normal().to_string())
                    }
                    Definition::None | Definition::Graph(_) => Value::Null,
                },
            ];
            keep(cx, &mut out, row)?;
        }
    }
    out.sort_by(|a, b| match (&a[0], &b[0]) {
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
    });
    Ok(out)
}

/// A number argument as a float (IA005: integers are accepted); `None`
/// for null.
fn float(v: &Value) -> Result<Option<f64>, Error> {
    match v {
        Value::Null => Ok(None),
        v => v.number().map(Some).ok_or_else(|| {
            Error::new(
                codes::C22G03,
                "invalid value type: a point coordinate or distance must be a number",
            )
        }),
    }
}

fn invalid(what: &'static str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// `point(x, y, z, srid)` (TS-24 Point procedures).
fn point(args: &[Value]) -> Result<Value, Error> {
    let (x, y, z) = (float(&args[0])?, float(&args[1])?, float(&args[2])?);
    let srid = match &args[3] {
        Value::Null => None,
        Value::Int(i) => Some(*i),
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: an SRID must be an integer",
            ));
        }
    };
    let srid = match srid {
        None if z.is_some() => Srid::Cartesian3D,
        None => Srid::Cartesian2D,
        Some(code) => u32::try_from(code)
            .ok()
            .and_then(Srid::from_code)
            .ok_or_else(|| invalid("an SRID other than 7203, 9157, 4326 and 4979"))?,
    };
    let three = matches!(srid, Srid::Cartesian3D | Srid::Wgs84_3D);
    if three != z.is_some() {
        return Err(invalid("z must be given exactly for SRIDs 9157 and 4979"));
    }
    let (Some(x), Some(y)) = (x, y) else {
        return Ok(Value::Null);
    };
    let mut c = vec![x, y];
    c.extend(z);
    Point::new(srid, &c)
        .map(|p| Value::Point(Box::new(p)))
        .ok_or_else(|| invalid("a coordinate that is not finite, or a latitude outside -90 to 90"))
}

fn point_arg(v: &Value) -> Result<Option<&Point>, Error> {
    match v {
        Value::Null => Ok(None),
        Value::Point(p) => Ok(Some(p)),
        _ => Err(Error::new(
            codes::C22G03,
            "invalid value type: a point argument must be a point",
        )),
    }
}

/// `point.distance(from, to)`.
fn distance(a: &Value, b: &Value) -> Result<Value, Error> {
    let (Some(a), Some(b)) = (point_arg(a)?, point_arg(b)?) else {
        return Ok(Value::Null);
    };
    Ok(spatial::distance(a, b).map_or(Value::Null, Value::Float))
}

fn string_arg(v: &Value) -> Result<Option<&str>, Error> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => Err(Error::new(
            codes::C22G03,
            "invalid value type: a label, edge type or property name must be a string",
        )),
    }
}

/// The matches of a point search, 16 bytes each, in vectors that never
/// grow, each charged before it is allocated: nothing is moved, so nothing
/// is held twice.
#[derive(Default)]
struct Found(Vec<Vec<(u64, f64)>>);

impl Found {
    /// The matches of the first vector, 4 KiB; each next one holds twice as
    /// many, up to [`Found::MOST`].
    const FIRST: usize = 256;
    /// The matches of the largest vectors, 128 KiB.
    const MOST: usize = 8192;

    /// A vector with room for a match: the last one, or a new one.
    ///
    /// # Errors
    ///
    /// As [`ReadContext::reserve`].
    fn room(&mut self, cx: &mut ReadContext<'_>) -> Result<&mut Vec<(u64, f64)>, Error> {
        let next = match self.0.last() {
            None => Some(Found::FIRST),
            Some(l) if l.len() >= l.capacity() => Some((2 * l.capacity()).min(Found::MOST)),
            Some(_) => None,
        };
        if let Some(n) = next {
            // The outer vector holds 24 bytes per vector, three times that
            // while it moves.
            cx.reserve((n * size_of::<(u64, f64)>() + 3 * size_of::<Vec<(u64, f64)>>()) as u64)?;
            self.0.push(Vec::with_capacity(n));
        }
        Ok(self.0.last_mut().expect("a vector was there or added"))
    }
}

/// What a point search looks for.
struct Search {
    g: Graph,
    entity: Entity,
    token: u64,
    prop: u64,
    center: Point,
    radius: f64,
}

/// The index keys a search reads between two status checks.
const KEYS: usize = 256;

/// `point.nodesWithinDistance` and `point.edgesWithinDistance`. The matches
/// are kept, charged, until their rows are read: the rows cannot be found
/// as they are read, since a routine has the transaction only while it is
/// called.
fn within(cx: &mut ReadContext<'_>, entity: Entity, args: &[Value]) -> Result<Rows, Error> {
    let none = || -> Result<Rows, Error> { Ok(Box::new(std::iter::empty())) };
    let (token, prop) = (string_arg(&args[0])?, string_arg(&args[1])?);
    let (Some(center), Some(radius)) = (point_arg(&args[2])?, float(&args[3])?) else {
        return none();
    };
    let kind = match entity {
        Entity::Node => TokenKind::Label,
        Entity::Edge => TokenKind::EdgeType,
    };
    let engine = cx.tx.engine();
    let (token, prop) = (
        token.and_then(|t| engine.token_id(kind, t)),
        prop.and_then(|p| engine.token_id(TokenKind::PropertyKey, p)),
    );
    let g = cx.st.graph(cx.graph)?;
    let (Some(token), Some(prop)) = (token, prop) else {
        cx.tx.read_nothing(tree_of(&g, entity), &[])?;
        return none();
    };
    let search = Search {
        g,
        entity,
        token,
        prop,
        center: *center,
        radius,
    };
    let index = cx.tx.schema_defs(search.g.id)?.into_iter().find(|d| {
        d.kind == SchemaKind::Point
            && d.state == State::Online
            && d.entity == entity
            && d.token == token
            && d.props == [prop]
    });
    let mut found = Found::default();
    match index {
        Some(d) => {
            // The index filters by the exact distance of the record the
            // snapshot sees.
            let mut scan = cx.tx.within_scan(&search.g, d.id, &search.center, radius)?;
            loop {
                cx.check()?;
                let out = found.room(cx)?;
                let limit = (out.capacity() - out.len()).min(KEYS);
                if !cx.tx.within_chunk(&search.g, &mut scan, limit, out)? {
                    break;
                }
            }
        }
        None => {
            let mut from = Some(Vec::new());
            while let Some(lo) = from {
                let out = found.room(cx)?;
                from = search_scan(cx, &search, &lo, out)?;
            }
        }
    }
    cx.st.scan_rows += found.0.iter().map(|v| v.len() as u64).sum::<u64>();
    Ok(Box::new(found.0.into_iter().flatten().map(
        move |(id, distance)| {
            let element = match entity {
                Entity::Node => Value::Node(id),
                Entity::Edge => Value::Edge(id),
            };
            Ok(vec![element, Value::Float(distance)])
        },
    )))
}

fn tree_of(g: &Graph, entity: Entity) -> crate::storage::btree::Tree {
    match entity {
        Entity::Node => g.nodes,
        Entity::Edge => g.edges,
    }
}

/// The point that property `prop` of record `v` holds, if the element has
/// token `token`.
fn point_of(entity: Entity, v: &[u8], token: u64, prop: u64) -> Result<Option<Point>, Error> {
    let el = decode_element(entity, v)
        .ok_or_else(|| crate::query::expr::internal("a malformed element record"))?;
    if !el.tokens.contains(&token) {
        return Ok(None);
    }
    Ok(match el.props.iter().find(|(k, _)| *k == prop) {
        Some((_, Value::Point(p))) => Some(**p),
        _ => None,
    })
}

/// Reads the elements of `s` from key `lo` on with a bulk cursor, which
/// holds one leaf (TS-14 Cursors), and adds those that match to `out`, with
/// their distances, until its capacity is used. Returns the key to go on
/// from, `None` after the last element: the cursor borrows the transaction,
/// which charges the next vector.
fn search_scan(
    cx: &mut ReadContext<'_>,
    s: &Search,
    lo: &[u8],
    out: &mut Vec<(u64, f64)>,
) -> Result<Option<Vec<u8>>, Error> {
    let mut c = cx
        .tx
        .cursor(tree_of(&s.g, s.entity), lo, None, ScanMode::Bulk)?;
    while let Some((k, v)) = c.next()? {
        cx.st.tick()?;
        cx.st.walked(v.len() as u64)?;
        let id =
            element_of(k).ok_or_else(|| crate::query::expr::internal("a malformed element key"))?;
        if let Some(p) = point_of(s.entity, v, s.token, s.prop)?
            && let Some(d) = spatial::distance(&s.center, &p).filter(|d| *d <= s.radius)
        {
            out.push((id, d));
            if out.len() >= out.capacity() {
                return Ok(Some([k, &[0]].concat()));
            }
        }
    }
    Ok(None)
}
