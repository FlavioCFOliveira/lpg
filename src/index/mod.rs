//! Indexes and constraints (TS-18; FR-IDX-001 to FR-IDX-006,
//! FR-TYPE-005).
//!
//! **Definitions** are catalog entries keyed by `(graph_id, object_id)`
//! (kind byte [`SCHEMA`], TS-17), stamped like every catalog entry, so they
//! commit and roll back with the transaction that writes them. The latest
//! committed ones are kept in the catalog cache ([`crate::catalog::Catalog::schema`]),
//! loaded at open and changed when each commit is applied, under the commit
//! latch. A definition ([`SchemaDef`]) is an index of a kind of
//! [`SchemaKind::is_index`] in state POPULATING or ONLINE, or a constraint.
//!
//! **Index keys** ([`index_keys`]), in one B+tree per index, of stamped
//! entries with empty values (TS-18 table), with the key encoding of
//! [`crate::types::key`]:
//!
//! | Kind | Key |
//! |---|---|
//! | label or edge-type lookup | token, element (8 bytes big-endian each), one per label of a node |
//! | range, one property or composite | index id (8, BE), the values' encodings, element |
//! | point | index id, SRID (4, BE), Hilbert key (8, BE), element |
//!
//! A range index covers an element with its label or edge type and every
//! property present and not null, as Neo4j's range indexes do; a point
//! index covers an element whose property is a point, keyed by its
//! [`crate::types::spatial::canonical`] point. The distinct-key count of
//! an index counts the keys without their element ([`prefix_of`]).
//!
//! **Statistics** (TS-17). A commit changes an ONLINE index's entry count
//! and update counter by the keys it adds and removes, with no read of the
//! index. Its distinct keys are recounted by a background job
//! ([`refresh_distinct`]) on the thread `lpg-gc`, after a pass, once the
//! update counter exceeds 50 plus a tenth of the entries
//! ([`crate::catalog::stats::distinct_due`]): one cursor pass over the
//! index at a snapshot, through the buffer pool's ring
//! ([`ScanMode::Bulk`]), compares each key's prefix with the previous one,
//! with constant memory. This is the pattern of PostgreSQL's autovacuum,
//! whose worker processes run ANALYZE in the background once a table's
//! changes since the last one exceed its threshold, and decide vacuum and
//! analyze in one pass over the tables (R-PG @ `71e406c`
//! `src/backend/postmaster/autovacuum.c:2143-2147, 2919-2922, 3274-3331`),
//! and of Turso's ANALYZE, which counts the distinct prefixes of an index
//! in one ordered scan by comparing each entry with the previous one
//! (R-TURSO @ `1ce6968` `core/translate/analyze.rs:492-616`,
//! `core/stats.rs:417-452`). PostgreSQL samples rows (Vitter's reservoir,
//! `src/backend/commands/analyze.c:1336-1394`); lpg counts exactly, since
//! a sorted index gives the exact count in one pass.
//!
//! **Maintenance** ([`derive`], TS-18 step 2). No index entry is written at
//! write time: under the commit latch, before the write keys are registered
//! (TS-16 step 5), the committer derives, from each record its write set
//! changes and that record's latest committed version, the keys every index
//! of the catalog cache loses and gains. For an ONLINE index they are
//! stamped deletes and puts of this commit, with their write keys, so a
//! serializable reader of an index range conflicts with them (TS-15). For a
//! POPULATING index they are records of its side tree ([`side`]). The
//! write-write rule makes the replaced record versions the latest committed
//! ones, and the index keys end with the element, so two transactions never
//! write one index key.
//!
//! **Reads** ([`Transaction::index_scan_chunk`], [`Transaction::within_chunk`])
//! use an index only from the snapshot that sees its definition ONLINE
//! (TS-18), read its entries at the snapshot, record the ranges they read
//! (TS-15 Read sets), and apply the transaction's own record changes.
//!
//! **Constraints** (TS-18 Constraints). Uniqueness and node key own a range
//! index over their properties, created ONLINE with them. A writer of an
//! element with a constrained value takes the X lock on `(constraint,
//! value)` and fails at once if the owned index holds the value for another
//! element ([`Transaction::unique_values`]); the commit checks again under
//! the latch, as Turso checks unique index keys at commit
//! ([`unique_violation`]). Property existence, property type and node key
//! existence are checked over the write set at commit
//! ([`check_constraint`]). A node or edge missing one of the properties of
//! a uniqueness or property type constraint is not subject to it, as the
//! Neo4j Cypher Manual states for both ("Nodes or relationships missing
//! one or more of the specified properties are not subject to this rule";
//! "Nodes or relationships without the constrained property are not
//! subject to this rule", <https://neo4j.com/docs/cypher-manual/current/schema/constraints/create-constraints/>,
//! read 2026-10-08). NaN is not equal to NaN, so a write never finds two
//! elements with NaN in a constrained property duplicates
//! ([`exempt_from_unique`]); creation does, as in Neo4j. Creation is in
//! [`build`].

pub(crate) mod build;
pub(crate) mod side;

#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod nan_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(crate) use build::{Builds, restart_builds};

use crate::catalog::stats::{Delta, StatKey};
use crate::catalog::{CATALOG_TREE, Kind, TokenKind, name_key};
use crate::query::graph_type::Reader;
use crate::storage::btree::{MAX_STAMPED_KEY, Store, Tree};
use crate::storage::check::Fingerprint;
use crate::storage::engine::{Core, Engine};
use crate::storage::error::{Error, Missing, Result, Violation};
use crate::storage::graph::{EdgeRecord, Graph, decode_edge, element_key, element_of};
use crate::storage::memory::Reservation;
use crate::storage::spill::{Quota, SpillMap};
use crate::sync::Arc;
use crate::tx::Isolation;
use crate::tx::Transaction;
use crate::tx::conflict::ReadSet;
use crate::tx::cursor::ScanMode;
use crate::tx::lock::{Mode, Resource};
use crate::types::spatial::{self, Point};
use crate::types::value_type::{MAX_DEPTH, TypeKind, ValueType};
use crate::types::{Value, key, record};

/// The kind byte of definition entries in the catalog tree (TS-17).
pub(crate) const SCHEMA: u8 = 5;

/// The most properties of one index or constraint.
pub(crate) const MAX_PROPERTIES: usize = 16;

/// What an index or constraint is defined on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Entity {
    /// Nodes, by label.
    Node = 0,
    /// Edges, by edge type.
    Edge = 1,
}

/// A property type of a property type constraint: the Neo4j Cypher
/// Manual's allowed types ("Create constraints", "Allowed types",
/// <https://neo4j.com/docs/cypher-manual/current/schema/constraints/create-constraints/>,
/// read 2026-10-08) that lpg's values have, and `BYTES`. `DURATION` covers
/// both of lpg's durations. Neo4j's `UUID` and `VECTOR` have no lpg value
/// and are not offered; `MAP` is not an allowed type there either.
/// `BYTES` (and so `LIST<BYTES NOT NULL>`) is an lpg extension: Neo4j has
/// no byte-string property type, lpg has byte-string values (TS-21; user
/// decision 2026-10-08, rmp #34).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyType {
    Boolean = 0,
    Integer = 1,
    Float = 2,
    String = 3,
    Date = 4,
    LocalTime = 5,
    LocalDateTime = 6,
    ZonedTime = 7,
    ZonedDateTime = 8,
    Duration = 9,
    Point = 10,
    /// lpg extension: a byte string.
    Bytes = 11,
    /// lpg extension: a decimal of any precision and scale.
    Decimal = 12,
    /// lpg extension: an integer outside the 64-bit range.
    WideInteger = 13,
    /// lpg extension: a float that 64 bits do not hold.
    WideFloat = 14,
}

impl PropertyType {
    /// The type of `v`; `None` for a value no property type names.
    pub(crate) fn of(v: &Value) -> Option<PropertyType> {
        Some(match v {
            Value::Bool(_) => PropertyType::Boolean,
            Value::Int(_) => PropertyType::Integer,
            Value::Float(_) => PropertyType::Float,
            Value::String(_) => PropertyType::String,
            Value::Date(_) => PropertyType::Date,
            Value::LocalTime(_) => PropertyType::LocalTime,
            Value::LocalDateTime(_) => PropertyType::LocalDateTime,
            Value::ZonedTime(_) => PropertyType::ZonedTime,
            Value::ZonedDateTime(_) => PropertyType::ZonedDateTime,
            Value::Duration(_) => PropertyType::Duration,
            Value::Point(_) => PropertyType::Point,
            Value::Bytes(_) => PropertyType::Bytes,
            Value::Numeric(n) if n.is_integer() => PropertyType::WideInteger,
            Value::Numeric(n) if n.is_float() => PropertyType::WideFloat,
            Value::Numeric(_) => PropertyType::Decimal,
            _ => return None,
        })
    }
}

/// The types a property type constraint accepts: a closed union of
/// property types `T` and typed lists `LIST<T NOT NULL>` (the same page:
/// "Any closed dynamic union of the above types, e.g. `INTEGER | FLOAT |
/// STRING`"). Bit `t` stands for `T`, bit `16 + t` for `LIST<T NOT NULL>`.
/// The types that declare a length, a precision or another width stand beside
/// them, sorted, each once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TypeSet {
    bits: u32,
    declared: Arc<[ValueType]>,
}

/// The bit of `LIST<T NOT NULL>` above the bit of `T`.
const LIST_SHIFT: u32 = 16;

/// Every bit a [`TypeSet`] may hold.
const TYPE_BITS: u32 = ((1 << 15) - 1) | (((1 << 15) - 1) << LIST_SHIFT);

impl TypeSet {
    fn of_bits(bits: u32) -> TypeSet {
        TypeSet {
            bits,
            declared: Vec::new().into(),
        }
    }

    /// The set of the declared type `t` alone; `None` if `t` is neither the
    /// type of a scalar property nor a list of one whose elements are not
    /// null.
    pub(crate) fn declared(t: ValueType) -> Option<TypeSet> {
        use TypeKind as K;
        let scalar = |t: &ValueType| {
            matches!(
                t.kind(),
                K::Bool
                    | K::Int(_)
                    | K::Decimal(_)
                    | K::Float(_)
                    | K::String(_)
                    | K::Bytes(_)
                    | K::Date
                    | K::LocalTime
                    | K::LocalDateTime
                    | K::ZonedTime
                    | K::ZonedDateTime
                    | K::Duration
                    | K::YearToMonth
                    | K::DayToSecond
                    | K::Point
            )
        };
        let holds = match t.kind() {
            K::List(e, _) => !e.is_nullable() && scalar(e),
            _ => scalar(&t),
        };
        holds.then(|| TypeSet {
            bits: 0,
            declared: vec![t].into(),
        })
    }

    /// The declared types.
    pub(crate) fn declared_types(&self) -> &[ValueType] {
        &self.declared
    }

    /// Whether `T`, or `LIST<T NOT NULL>` if `list` holds, is in the set
    /// without a declared length or precision.
    pub(crate) fn has(&self, t: PropertyType, list: bool) -> bool {
        let shift = if list { LIST_SHIFT } else { 0 };
        self.bits & (1 << (shift + t as u32)) != 0
    }

    /// The set of `T` alone.
    pub(crate) fn of(t: PropertyType) -> TypeSet {
        TypeSet::of_bits(1 << t as u32)
    }

    /// The set of `LIST<T NOT NULL>` alone.
    pub(crate) fn list(t: PropertyType) -> TypeSet {
        TypeSet::of_bits(1 << (LIST_SHIFT + t as u32))
    }

    /// The union of both sets.
    #[must_use]
    pub(crate) fn or(self, other: TypeSet) -> TypeSet {
        let bits = self.bits | other.bits;
        if other.declared.is_empty() {
            return TypeSet { bits, ..self };
        }
        let mut all: Vec<ValueType> = self
            .declared
            .iter()
            .chain(other.declared.iter())
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        TypeSet {
            bits,
            declared: all.into(),
        }
    }

    /// The set of `bits` and the binary form `declared` of its declared types;
    /// `None` if empty, with a bit no type has, or malformed.
    fn decode(bits: u64, declared: &[u8]) -> Option<TypeSet> {
        let bits = u32::try_from(bits).ok()?;
        let mut types = Vec::new();
        let mut r = Reader::new(declared);
        while !r.is_empty() {
            types.push(ValueType::decode_at(&mut r, MAX_DEPTH)?);
        }
        if bits & !TYPE_BITS != 0
            || bits == 0 && types.is_empty()
            || !types.is_sorted_by(|a, b| a < b)
        {
            return None;
        }
        Some(TypeSet {
            bits,
            declared: types.into(),
        })
    }

    /// The set as Neo4j's `SHOW CONSTRAINTS` writes it: its types in
    /// order, then its list types, joined by ` | `, such as `STRING |
    /// LIST<STRING NOT NULL>` (Cypher Manual, "List constraints", read
    /// 2026-10-11).
    pub(crate) fn describe(&self) -> String {
        const NAMES: [&str; 15] = [
            "BOOLEAN",
            "INTEGER",
            "FLOAT",
            "STRING",
            "DATE",
            "LOCAL TIME",
            "LOCAL DATETIME",
            "ZONED TIME",
            "ZONED DATETIME",
            "DURATION",
            "POINT",
            "BYTES",
            "DECIMAL",
            "WIDE INTEGER",
            "WIDE FLOAT",
        ];
        let mut parts: Vec<String> = Vec::new();
        for (i, n) in NAMES.iter().enumerate() {
            if self.bits & (1 << i) != 0 {
                parts.push((*n).to_string());
            }
        }
        for (i, n) in NAMES.iter().enumerate() {
            if self.bits & (1 << (LIST_SHIFT as usize + i)) != 0 {
                parts.push(format!("LIST<{n} NOT NULL>"));
            }
        }
        parts.extend(self.declared.iter().map(ToString::to_string));
        parts.join(" | ")
    }

    /// Whether `v` has one of the set's types. A list has `LIST<T NOT
    /// NULL>` when every element has type `T` and none is null; an empty
    /// list has every list type, as the Cypher Manual's type predicates
    /// state ("An empty list will match on all inner types",
    /// <https://neo4j.com/docs/cypher-manual/current/expressions/predicates/type-predicate-expressions/>,
    /// read 2026-10-08).
    pub(crate) fn accepts(&self, v: &Value) -> bool {
        self.declared.iter().any(|t| t.accepts(v)) || self.names(v)
    }

    /// Whether the property types without a declaration hold `v`.
    fn names(&self, v: &Value) -> bool {
        match v {
            Value::List(items) => {
                let lists = self.bits >> LIST_SHIFT;
                match items.first() {
                    None => lists != 0,
                    Some(first) => PropertyType::of(first).is_some_and(|t| {
                        lists & (1 << t as u32) != 0
                            && items.iter().all(|x| PropertyType::of(x) == Some(t))
                    }),
                }
            }
            _ => PropertyType::of(v).is_some_and(|t| self.has(t, false)),
        }
    }
}

/// The kind of an index or constraint (FR-IDX-001, FR-IDX-002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaKind {
    /// A label or edge-type lookup index: every element by its tokens.
    Lookup,
    /// A range index on one property, or on several (composite).
    Range,
    /// A point index on one property.
    Point,
    /// A uniqueness constraint.
    Unique,
    /// A property existence constraint.
    Exists,
    /// A property type constraint.
    Type(TypeSet),
    /// A node key constraint: existence and uniqueness.
    NodeKey,
}

impl SchemaKind {
    /// Whether this is an index kind.
    pub(crate) fn is_index(&self) -> bool {
        matches!(
            self,
            SchemaKind::Lookup | SchemaKind::Range | SchemaKind::Point
        )
    }

    /// Whether this constraint owns a range index.
    pub(crate) fn owns_index(&self) -> bool {
        matches!(self, SchemaKind::Unique | SchemaKind::NodeKey)
    }

    fn bytes(&self) -> [u8; 2] {
        match self {
            SchemaKind::Lookup => [1, 0],
            SchemaKind::Range => [2, 0],
            SchemaKind::Point => [3, 0],
            SchemaKind::Unique => [4, 0],
            SchemaKind::Exists => [5, 0],
            SchemaKind::Type(t) if t.declared.is_empty() => [6, 0],
            // With declared types.
            SchemaKind::Type(_) => [6, 1],
            SchemaKind::NodeKey => [7, 0],
        }
    }

    /// The kind of bytes `a`, `b`; a property type constraint's types are
    /// `types` and `declared`.
    fn from_bytes(a: u8, b: u8, types: u64, declared: &[u8]) -> Option<SchemaKind> {
        Some(match (a, b) {
            (1, 0) => SchemaKind::Lookup,
            (2, 0) => SchemaKind::Range,
            (3, 0) => SchemaKind::Point,
            (4, 0) => SchemaKind::Unique,
            (5, 0) => SchemaKind::Exists,
            (6, 0 | 1) => SchemaKind::Type(TypeSet::decode(types, declared)?),
            (7, 0) => SchemaKind::NodeKey,
            _ => return None,
        })
    }
}

/// The state of an index (TS-18 Online build).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// Being built: committers write its changes to its side tree.
    Populating = 0,
    /// Built: committers maintain it, readers may use it.
    Online = 1,
}

/// An index or constraint definition (module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchemaDef {
    /// Its catalog object identifier.
    pub(crate) id: u64,
    /// The graph it is defined on (FR-IDX-003).
    pub(crate) graph: u64,
    /// Its kind.
    pub(crate) kind: SchemaKind,
    /// Nodes or edges.
    pub(crate) entity: Entity,
    /// The label or edge type; 0 for a lookup index.
    pub(crate) token: u64,
    /// The property keys, in order.
    pub(crate) props: Vec<u64>,
    /// An index's state; ONLINE for a constraint.
    pub(crate) state: State,
    /// An index's tree; 0 for a constraint.
    pub(crate) tree: u64,
    /// A POPULATING index's side tree; 0 otherwise.
    pub(crate) side: u64,
    /// An index's owning constraint, a constraint's owned index; 0 for
    /// none.
    pub(crate) link: u64,
}

/// The default lookup indexes of graph `graph` (TS-18 Default lookup
/// indexes, design D11): a node-label lookup index with identifier
/// `ids[0]` and tree `trees[0]`, and an edge-type lookup index with
/// identifier `ids[1]` and tree `trees[1]`, ONLINE from creation. Both are
/// ordinary lookup indexes. PostgreSQL likewise declares the indexes of its
/// system catalogs as ordinary indexes that bootstrap creates with the
/// catalogs (R-PG @ `71e406c` `src/include/catalog/pg_class.h:162-163`;
/// `src/backend/bootstrap/bootstrap.c:1121-1182`), and Turso creates a
/// table's automatic index with the table (`/tmp/turso` @ `1ce6968`
/// `core/schema.rs:4029`).
pub(crate) fn default_lookups(graph: u64, ids: [u64; 2], trees: [u64; 2]) -> [SchemaDef; 2] {
    let def = |id, entity, tree| SchemaDef {
        id,
        graph,
        kind: SchemaKind::Lookup,
        entity,
        token: 0,
        props: Vec::new(),
        state: State::Online,
        tree,
        side: 0,
        link: 0,
    };
    [
        def(ids[0], Entity::Node, trees[0]),
        def(ids[1], Entity::Edge, trees[1]),
    ]
}

/// The catalog key of definition `id` of `graph`.
pub(crate) fn schema_key(graph: u64, id: u64) -> [u8; 17] {
    let mut k = [0u8; 17];
    k[0] = SCHEMA;
    k[1..9].copy_from_slice(&graph.to_be_bytes());
    k[9..].copy_from_slice(&id.to_be_bytes());
    k
}

fn graph_prefix(graph: u64) -> [u8; 9] {
    let mut k = [0u8; 9];
    k[0] = SCHEMA;
    k[1..].copy_from_slice(&graph.to_be_bytes());
    k
}

/// Bytes of a definition entry's value before its property keys
/// ([`SchemaDef::encode`]).
const HEADER: usize = 44;

fn le(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

impl SchemaDef {
    /// The definition entry's value: kind (2 bytes), entity, state, then
    /// token, tree, side tree, link and the types of a property type
    /// constraint ([`TypeSet`], 0 otherwise) (8 bytes little-endian each),
    /// then, for a constraint with declared types, the length (8 bytes) and
    /// the binary form of those, then the property keys (8 bytes each).
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER + 8 * self.props.len());
        v.extend_from_slice(&self.kind.bytes());
        v.push(self.entity as u8);
        v.push(self.state as u8);
        let types = match &self.kind {
            SchemaKind::Type(t) => u64::from(t.bits),
            _ => 0,
        };
        for x in [self.token, self.tree, self.side, self.link, types] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        if let SchemaKind::Type(t) = &self.kind
            && !t.declared.is_empty()
        {
            let mut types = Vec::new();
            t.declared.iter().for_each(|t| t.encode(&mut types));
            v.extend_from_slice(&(types.len() as u64).to_le_bytes());
            v.extend_from_slice(&types);
        }
        for p in &self.props {
            v.extend_from_slice(&p.to_le_bytes());
        }
        v
    }

    /// The definition of entry `key` → `value`; `None` if malformed.
    pub(crate) fn decode(key: &[u8], v: &[u8]) -> Option<SchemaDef> {
        if key.len() != 17 || key[0] != SCHEMA || v.len() < HEADER {
            return None;
        }
        let (declared, props) = if v[..2] == [6, 1] {
            let n = usize::try_from(le(v, HEADER)?).ok()?;
            v[HEADER + 8..].split_at_checked(n)?
        } else {
            v[HEADER..].split_at(0)
        };
        if !props.len().is_multiple_of(8) || v[..2] == [6, 1] && declared.is_empty() {
            return None;
        }
        let be = |at: usize| u64::from_be_bytes(key[at..at + 8].try_into().expect("8 bytes"));
        Some(SchemaDef {
            graph: be(1),
            id: be(9),
            kind: SchemaKind::from_bytes(v[0], v[1], le(v, 36)?, declared)?,
            entity: match v[2] {
                0 => Entity::Node,
                1 => Entity::Edge,
                _ => return None,
            },
            state: match v[3] {
                0 => State::Populating,
                1 => State::Online,
                _ => return None,
            },
            token: le(v, 4)?,
            tree: le(v, 12)?,
            side: le(v, 20)?,
            link: le(v, 28)?,
            props: (0..props.len())
                .step_by(8)
                .map(|at| le(props, at))
                .collect::<Option<_>>()?,
        })
    }

    /// The bytes every key of this index starts with: its identifier,
    /// none for a lookup index.
    fn key_prefix(&self) -> Vec<u8> {
        match self.kind {
            SchemaKind::Lookup => Vec::new(),
            _ => self.id.to_be_bytes().to_vec(),
        }
    }
}

// ---------------------------------------------------------------------------
// Keys.

/// An element's tokens (its labels, or its edge type) and properties.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Element {
    /// The labels of a node; the edge type of an edge.
    pub(crate) tokens: Vec<u64>,
    /// The properties.
    pub(crate) props: Vec<(u64, Value)>,
}

/// The element of record `v` in the node or edge tree; `None` if
/// malformed.
pub(crate) fn decode_element(entity: Entity, v: &[u8]) -> Option<Element> {
    match entity {
        Entity::Node => {
            let (tokens, props) = record::decode(v)?;
            Some(Element { tokens, props })
        }
        Entity::Edge => {
            let EdgeRecord { ty, props, .. } = decode_edge(v)?;
            Some(Element {
                tokens: vec![ty],
                props,
            })
        }
    }
}

/// The property keys of `def` that an element with `tokens` gives keys
/// or constraint checks for: `def`'s properties if the element has its
/// token, else none ([`index_keys`], [`check_constraint`]).
fn wanted<'d>(def: &'d SchemaDef, tokens: &[u64]) -> &'d [u64] {
    if tokens.contains(&def.token) {
        &def.props
    } else {
        &[]
    }
}

/// The element of record `v` with only the properties `def` reads
/// ([`wanted`]): the same tokens as [`decode_element`], and the same
/// [`index_keys`] and [`check_constraint`] outcome for `def`; `None`
/// exactly when [`decode_element`] returns `None`, since the properties not
/// built are still checked ([`record::decode_selected`]).
///
/// PERF (rmp #243): an index build decoded every property of every record
/// of the element tree, records without the index's label included: 49 %
/// of an SNB index build's CPU, at least 123 ms per index.
pub(crate) fn decode_element_for(def: &SchemaDef, v: &[u8]) -> Option<Element> {
    match def.entity {
        Entity::Node => {
            let (tokens, props) = record::decode_selected(v, |t| wanted(def, t))?;
            Some(Element { tokens, props })
        }
        Entity::Edge => {
            let EdgeRecord { ty, props, .. } =
                crate::storage::graph::decode_edge_selected(v, |ty| wanted(def, &[ty]))?;
            Some(Element {
                tokens: vec![ty],
                props,
            })
        }
    }
}

/// The value of property `key`, absent if null.
fn prop(props: &[(u64, Value)], key: u64) -> Option<&Value> {
    props
        .iter()
        .find(|(k, v)| *k == key && *v != Value::Null)
        .map(|(_, v)| v)
}

/// The key encoding of `def`'s properties of `el`, if `el` has `def`'s
/// token and every property: the value a uniqueness constraint or a range
/// index covers.
fn values(def: &SchemaDef, el: &Element) -> Option<Vec<u8>> {
    if !el.tokens.contains(&def.token) {
        return None;
    }
    let mut out = Vec::new();
    for &p in &def.props {
        key::encode(prop(&el.props, p)?, &mut out);
    }
    Some(out)
}

/// Whether a write of `el` is exempt from the uniqueness that `def`, a
/// uniqueness or node-key constraint or the index it owns, requires: a
/// constrained property is NaN, which equals no value, itself included
/// (rmp #450). One such property exempts a composite key; a NaN inside a
/// list does not exempt. Both are Neo4j 2026.09.0's behaviour, observed.
/// The index holds the element's entry all the same.
///
/// Elements with one key encoding are all exempt or none is, because every
/// NaN has one encoding that no other value has ([`key::encode`]).
pub(crate) fn exempt_from_unique(def: &SchemaDef, el: &Element) -> bool {
    def.props
        .iter()
        .any(|&p| matches!(prop(&el.props, p), Some(Value::Float(f)) if f.is_nan()))
}

/// Checks an index key against the stamped-key limit: index trees are
/// stamped, so a key leaves 8 bytes for a version entry (TS-05 Key size,
/// format version 2).
///
/// # Errors
///
/// [`Error::InvalidArgument`] for a key longer than 1 000 bytes.
pub(crate) fn check_index_key(key: &[u8]) -> Result<()> {
    if key.len() > MAX_STAMPED_KEY {
        return Err(Error::InvalidArgument(
            "a value too large for an index key of 1 000 bytes",
        ));
    }
    Ok(())
}

/// The keys of element `id`, `el`, in index `def` (module documentation).
pub(crate) fn index_keys(def: &SchemaDef, id: u64, el: &Element) -> Vec<Vec<u8>> {
    let tail = id.to_be_bytes();
    match def.kind {
        SchemaKind::Lookup => el
            .tokens
            .iter()
            .map(|t| [t.to_be_bytes(), tail].concat())
            .collect(),
        SchemaKind::Range => values(def, el)
            .map(|v| vec![[&def.id.to_be_bytes()[..], &v, &tail].concat()])
            .unwrap_or_default(),
        SchemaKind::Point => {
            if !el.tokens.contains(&def.token) {
                return Vec::new();
            }
            match def.props.first().and_then(|&p| prop(&el.props, p)) {
                Some(Value::Point(p)) => vec![point_key(def.id, p, id)],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// [`index_keys`] written one after the other into `buf`, the end of each
/// in `ends` (both cleared first): the same keys in the same order, with
/// no allocation once the buffers have grown (rmp #221).
pub(crate) fn index_keys_into(
    def: &SchemaDef,
    id: u64,
    el: &Element,
    buf: &mut Vec<u8>,
    ends: &mut Vec<usize>,
) {
    buf.clear();
    ends.clear();
    let tail = id.to_be_bytes();
    match def.kind {
        SchemaKind::Lookup => {
            for t in &el.tokens {
                buf.extend_from_slice(&t.to_be_bytes());
                buf.extend_from_slice(&tail);
                ends.push(buf.len());
            }
        }
        SchemaKind::Range => {
            if !el.tokens.contains(&def.token) {
                return;
            }
            buf.extend_from_slice(&def.id.to_be_bytes());
            for &p in &def.props {
                let Some(v) = prop(&el.props, p) else {
                    buf.clear();
                    return;
                };
                key::encode(v, buf);
            }
            buf.extend_from_slice(&tail);
            ends.push(buf.len());
        }
        SchemaKind::Point => {
            if !el.tokens.contains(&def.token) {
                return;
            }
            if let Some(Value::Point(p)) = def.props.first().and_then(|&p| prop(&el.props, p)) {
                buf.extend_from_slice(&point_key(def.id, p, id));
                ends.push(buf.len());
            }
        }
        _ => {}
    }
}

fn point_key(index: u64, p: &Point, id: u64) -> Vec<u8> {
    let c = spatial::canonical(p);
    let mut k = Vec::with_capacity(28);
    k.extend_from_slice(&index.to_be_bytes());
    k.extend_from_slice(&c.srid().code().to_be_bytes());
    k.extend_from_slice(&spatial::key(&c).to_be_bytes());
    k.extend_from_slice(&id.to_be_bytes());
    k
}

/// An index key without its element: the key whose distinct values the
/// distinct-key count counts.
pub(crate) fn prefix_of(key: &[u8]) -> &[u8] {
    &key[..key.len().saturating_sub(8)]
}

/// The element of an index key.
pub(crate) fn element_of_key(key: &[u8]) -> Option<u64> {
    element_of(key.get(key.len().checked_sub(8)?..)?)
}

/// Whether `tree` holds, in its latest committed state, a live key that
/// starts with `prefix`, has an element after it, and is not in `skip`.
fn live_with_prefix(
    store: &Store<'_>,
    tree: Tree,
    prefix: &[u8],
    skip: &HashSet<Vec<u8>>,
) -> Result<bool> {
    let mut found = false;
    store.scan_prefix_stamped(tree, prefix, |k, _, st| {
        found = st.deleted == 0 && k.len() == prefix.len() + 8 && !skip.contains(k);
        !found
    })?;
    Ok(found)
}

fn tree_of(store: &Store<'_>, id: u64) -> Result<Tree> {
    store
        .tree(id)?
        .ok_or_else(|| Error::Corruption(format!("index tree {id} is missing")))
}

/// The element tree of `entity` of graph `graph` in the latest committed
/// catalog.
pub(crate) fn element_tree(core: &Core, graph: u64, entity: Entity) -> Result<Option<Tree>> {
    let d = match core
        .catalog
        .objects()
        .get(&graph)
        .map(|o| o.definition.clone())
    {
        Some(crate::catalog::Definition::Graph(d)) => d,
        _ => return Ok(None),
    };
    core.store().tree(match entity {
        Entity::Node => d.nodes,
        Entity::Edge => d.edges,
    })
}

// ---------------------------------------------------------------------------
// Commit-time maintenance.

/// A write that a commit derives from its record changes.
#[derive(Debug)]
pub(crate) struct DerivedWrite {
    /// The index or side tree.
    pub(crate) tree: Tree,
    /// The key.
    pub(crate) key: Vec<u8>,
    /// The value to put, or `None` to delete.
    pub(crate) value: Option<Vec<u8>>,
    /// The commit timestamp it stamps, or 0 for a frozen write.
    pub(crate) stamp: u64,
    /// Whether it puts an index entry exempt from uniqueness
    /// ([`exempt_from_unique`]).
    pub(crate) exempt: bool,
}

/// The ONLINE switch of an index build (TS-18 step 6), carried by the
/// transaction that commits it ([`Transaction::online`]).
#[derive(Debug, Clone)]
pub(crate) struct Online {
    /// The index.
    pub(crate) index: u64,
    /// The last side-tree key the builder replayed; empty for none.
    pub(crate) from: Vec<u8>,
    /// The index's entries after the builder's replay.
    pub(crate) entries: u64,
    /// Its distinct keys after the builder's replay.
    pub(crate) distinct: u64,
}

/// This transaction's record changes as the keys of one index, derived
/// once per index scan ([`Transaction::index_scan_chunk`]; TS-18 Own
/// writes), in a spill map: in memory up to the write-set quota, then in
/// sorted runs, so its memory stays bounded whatever the write set holds
/// (TS-14 Private write sets).
pub(crate) struct OwnKeys {
    /// The keys the changed elements give now, with empty values.
    added: SpillMap,
    /// The memory `added` holds in memory.
    _charge: Option<Reservation>,
    /// Whether the transaction changed any element of the index's entity.
    changed: bool,
}

/// A search of a point index around a point, read in chunks
/// ([`Transaction::within_scan`]). It holds its position and the keys of
/// [`OwnKeys`], and no element.
pub(crate) struct WithinScan {
    index: u64,
    /// The elements' tree.
    tree: Tree,
    entity: Entity,
    prop: u64,
    center: Point,
    radius: f64,
    /// The Hilbert ranges to read, inclusive, ascending and disjoint.
    ranges: Vec<(u64, u64)>,
    /// The range being read, and the key to go on from in it.
    next: usize,
    resume: Option<Vec<u8>>,
    own: Option<OwnKeys>,
}

fn stat(graph: u64, index: u64, distinct: bool) -> StatKey {
    StatKey::Index {
        graph,
        index,
        distinct,
    }
}

/// The keys an index loses and gains in one commit.
#[derive(Debug, Default)]
struct Change {
    added: BTreeSet<Vec<u8>>,
    removed: HashSet<Vec<u8>>,
}

/// The statistics change of index `def` when its latest committed state
/// loses `removed` keys and gains `added` (TS-17): its entries, and its
/// update counter by both. Nothing is read: the distinct keys are the
/// background job's ([`refresh_distinct`]).
fn index_stats(def: &SchemaDef, added: usize, removed: usize, d: &mut Delta) {
    d.add(
        stat(def.graph, def.id, false),
        added as i64 - removed as i64,
    );
    d.add(
        StatKey::Updates {
            graph: def.graph,
            index: def.id,
        },
        (added + removed) as i64,
    );
}

/// The latest committed version of record `key` of `tree`, live.
fn committed_element(
    store: &Store<'_>,
    tree: Tree,
    entity: Entity,
    key: &[u8],
    buf: &mut Vec<u8>,
) -> Result<Option<Element>> {
    match store.get_stamped(tree, key, buf)? {
        Some(st) if st.deleted == 0 => decode_element(entity, buf)
            .map(Some)
            .ok_or_else(|| Error::Corruption("malformed record".into())),
        _ => Ok(None),
    }
}

/// Fails with [`Error::ConstraintViolation`] if element `el`, which has
/// the constraint's token, violates existence, type or node-key existence
/// constraint `def`.
pub(crate) fn check_constraint(def: &SchemaDef, el: &Element) -> Result<()> {
    match &def.kind {
        SchemaKind::Exists | SchemaKind::NodeKey => {
            if def.props.iter().any(|&p| prop(&el.props, p).is_none()) {
                return Err(Error::ConstraintViolation(Violation::MissingProperty));
            }
        }
        SchemaKind::Type(t) => {
            if let Some(v) = prop(&el.props, def.props[0])
                && !t.accepts(v)
            {
                return Err(Error::ConstraintViolation(Violation::PropertyType));
            }
        }
        _ => {}
    }
    Ok(())
}

/// The commit timestamp of writes derived before the commit latch, before
/// the commit draws its own: [`Derived::restamp`] replaces it (TS-16
/// Pre-latch phase). No commit draws it (TS-07: below 2⁶³).
pub(crate) const PLACEHOLDER_TS: u64 = u64::MAX;

/// Flag of a spilled derived write: a put.
const SPILL_PUT: u8 = 1;
/// Flag of a spilled derived write: stamped with the commit's timestamp.
const SPILL_STAMPED: u8 = 2;
/// Flag of a spilled derived write: [`DerivedWrite::exempt`].
const SPILL_EXEMPT: u8 = 4;

/// The derived writes of a large commit (TS-16 Large path, L3): a spill
/// map keyed by tree identifier and key, so that they are bounded in
/// memory, sorted, and read once by each later pass (the ordered checks,
/// the logical log, the apply).
pub(crate) struct DerivedSpill<'p> {
    map: SpillMap,
    budget: Quota<'p>,
    /// The handle of each tree written.
    trees: HashMap<u64, Tree>,
    /// Per tree, the lowest and highest write key: the write keys of the
    /// large commit, registered as summaries (TS-15 Summaries).
    pub(crate) ranges: BTreeMap<u64, (Vec<u8>, Vec<u8>)>,
    /// The commit timestamp of the stamped writes.
    ts: u64,
}

impl DerivedSpill<'_> {
    /// The longest value written, in bytes.
    pub(crate) fn longest(&self) -> usize {
        self.map.longest()
    }

    /// Bytes a cursor reserves ([`SpillMap::cursor_bytes`]).
    pub(crate) fn cursor_bytes(&self) -> u64 {
        self.map.cursor_bytes()
    }

    /// A cursor over the writes in `(tree, key)` order, whose memory,
    /// [`DerivedSpill::cursor_bytes`], the caller has reserved (a large
    /// commit, before its commit point, rmp #130).
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::cursor_uncharged`].
    pub(crate) fn cursor_uncharged(&self) -> Result<DerivedCursor<'_>> {
        Ok(DerivedCursor {
            inner: self.map.cursor_uncharged(&[])?,
            spill: self,
        })
    }
}

/// A derived write as `(tree, key, value, stamp)`, `value` `None` for a
/// delete.
pub(crate) type DerivedEntry<'a> = (Tree, &'a [u8], Option<&'a [u8]>, u64);

/// An index tree of [`Ordered`]: its handle, whether a constraint owns it,
/// and, if the commit creates it, its `(graph, index)`.
type OrderedTree = (Tree, bool, Option<(u64, u64)>);

/// A cursor of [`DerivedSpill::cursor`].
pub(crate) struct DerivedCursor<'s> {
    inner: crate::storage::spill::MapCursor<'s>,
    spill: &'s DerivedSpill<'s>,
}

impl DerivedCursor<'_> {
    /// The next write as `(tree, key, value, stamp)`.
    ///
    /// # Errors
    ///
    /// I/O errors of a run; [`Error::Corruption`] for a malformed entry.
    pub(crate) fn next(&mut self) -> Result<Option<DerivedEntry<'_>>> {
        let Some((k, v)) = self.inner.next()? else {
            return Ok(None);
        };
        let bad = || Error::Corruption("a malformed derived write".into());
        let id = u64::from_be_bytes(k.get(..8).and_then(|b| b.try_into().ok()).ok_or_else(bad)?);
        let tree = *self.spill.trees.get(&id).ok_or_else(bad)?;
        let (&flags, value) = v.split_first().ok_or_else(bad)?;
        let value = (flags & SPILL_PUT != 0).then_some(value);
        let stamp = if flags & SPILL_STAMPED != 0 {
            self.spill.ts
        } else {
            0
        };
        Ok(Some((tree, &k[8..], value, stamp)))
    }
}

/// The index, side-tree and degree-tree writes, write keys and statistics
/// a commit derives ([`derive`], [`crate::storage::graph::derive`]), and the
/// reads a pre-latch derivation must validate under the latch (TS-16
/// Pre-latch phase).
#[derive(Default)]
pub(crate) struct Derived<'p> {
    /// The writes, applied with the commit's batch (small path).
    pub(crate) writes: Vec<DerivedWrite>,
    /// The write keys of the stamped index writes and of the degree
    /// writes (TS-15), small path.
    pub(crate) keys: Vec<(u64, Box<[u8]>)>,
    /// The index and graph statistics changes (TS-17).
    pub(crate) stats: Delta,
    /// The large path's writes, in place of `writes` and `keys`.
    pub(crate) spill: Option<DerivedSpill<'p>>,
    /// The intervals of the reads of a pre-latch derivation that no lock
    /// keeps stable, validated against later commits' write keys under the
    /// latch; `None` under the latch.
    pub(crate) watch: Option<ReadSet>,
}

impl<'p> Derived<'p> {
    /// The derivation of a large commit at `ts`: its writes go to a spill
    /// map in `dir`, in memory up to `quota` bytes from `pool`.
    pub(crate) fn spilling(
        pool: &'p crate::storage::pool::Pool,
        dir: crate::storage::spill::SpillDir,
        quota: u64,
        ts: u64,
    ) -> Derived<'p> {
        Derived {
            spill: Some(DerivedSpill {
                map: SpillMap::new(dir),
                budget: Quota::new(pool, quota),
                trees: HashMap::new(),
                ranges: BTreeMap::new(),
                ts,
            }),
            ..Derived::default()
        }
    }

    /// A pre-latch derivation, which records the reads to validate.
    pub(crate) fn watched() -> Derived<'p> {
        Derived {
            watch: Some(ReadSet::default()),
            ..Derived::default()
        }
    }

    /// Adds `w`; with `key`, its key is a write key of the commit.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::insert`] on the large path.
    pub(crate) fn push(&mut self, w: DerivedWrite, key: bool) -> Result<()> {
        let Some(s) = &mut self.spill else {
            if key {
                self.keys.push((w.tree.id(), w.key.as_slice().into()));
            }
            self.writes.push(w);
            return Ok(());
        };
        if key {
            let r = s
                .ranges
                .entry(w.tree.id())
                .or_insert_with(|| (w.key.clone(), w.key.clone()));
            if w.key < r.0 {
                r.0.clone_from(&w.key);
            }
            if w.key > r.1 {
                r.1.clone_from(&w.key);
            }
        }
        s.trees.insert(w.tree.id(), w.tree);
        let mut flags = 0;
        if w.value.is_some() {
            flags |= SPILL_PUT;
        }
        if w.stamp != 0 {
            flags |= SPILL_STAMPED;
        }
        if w.exempt {
            flags |= SPILL_EXEMPT;
        }
        let mut v = Vec::with_capacity(1 + w.value.as_ref().map_or(0, Vec::len));
        v.push(flags);
        v.extend_from_slice(w.value.as_deref().unwrap_or_default());
        let mut k = Vec::with_capacity(8 + w.key.len());
        k.extend_from_slice(&w.tree.id().to_be_bytes());
        k.extend_from_slice(&w.key);
        s.map.insert(&k, &v, &mut s.budget)
    }

    /// Records `iv` of tree `tree` as a read to validate, in a pre-latch
    /// derivation.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] from `pool`.
    pub(crate) fn watch(
        &mut self,
        pool: &crate::storage::pool::Pool,
        tree: u64,
        iv: crate::tx::conflict::Interval,
    ) -> Result<()> {
        match &mut self.watch {
            Some(r) => r.add(|b| pool.reserve(b), tree, iv),
            None => Ok(()),
        }
    }

    /// Gives the writes derived with [`PLACEHOLDER_TS`] the commit
    /// timestamp `ts`: their stamps, and the side-tree record keys, which
    /// start with it ([`side::record_key`]). No other derived key starts
    /// with eight 0xFF bytes: element, token and index identifiers are
    /// below 2⁶³.
    ///
    /// A degree write's value ends with the commit timestamp
    /// ([`crate::storage::graph::degree::value`]), little-endian: a 17-byte
    /// key with a 16-byte value ending in eight 0xFF bytes is one. No other
    /// derived write has that shape: a side record's value and an index
    /// key end with an element identifier, below 2⁶³.
    pub(crate) fn restamp(&mut self, ts: u64) {
        let mark = PLACEHOLDER_TS.to_be_bytes();
        for w in &mut self.writes {
            if w.stamp == PLACEHOLDER_TS {
                w.stamp = ts;
            }
            if w.stamp == 0 && w.key.len() == side::RECORD_KEY_LEN && w.key[..8] == mark {
                w.key[..8].copy_from_slice(&ts.to_be_bytes());
            }
            if let Some(v) = &mut w.value
                && w.stamp == 0
                && w.key.len() == crate::storage::graph::degree::DEGREE_KEY_LEN
                && v.len() == 16
                && v[8..] == mark
            {
                v[8..].copy_from_slice(&ts.to_le_bytes());
            }
        }
    }

    /// The number of writes (small path).
    pub(crate) fn len(&self) -> usize {
        self.writes.len()
    }
}

/// The checks of a commit's index writes that need them in key order
/// (TS-18): no owned index of a uniqueness or node-key constraint gains two
/// keys of one value, or one whose value a live committed entry that the
/// commit does not remove holds; and the distinct keys of each index the
/// commit creates. Index keys end with the element, so the keys of one
/// value are adjacent.
struct Ordered {
    /// Per index tree: its handle, whether it is a constraint's owned
    /// index, and, for an index the commit creates, its `(graph, id)`.
    trees: HashMap<u64, OrderedTree>,
    /// The group in progress: its tree and value prefix.
    cur: Option<(u64, Vec<u8>)>,
    added: usize,
    /// Whether the group's added keys are exempt from uniqueness, which is
    /// one answer for the whole group ([`exempt_from_unique`]).
    exempt: bool,
    removed: HashSet<Vec<u8>>,
    /// The distinct-key counts of the created indexes.
    stats: Delta,
    /// Whether the prefix reads are recorded (pre-latch), and those read.
    watch: bool,
    watched: Vec<(u64, Vec<u8>)>,
}

impl Ordered {
    /// Takes the next write in `(tree, key)` order: a put, `exempt` from
    /// uniqueness or not, or a delete.
    fn feed(
        &mut self,
        store: &Store<'_>,
        tree: u64,
        key: &[u8],
        put: bool,
        exempt: bool,
    ) -> Result<()> {
        if !self.trees.contains_key(&tree) {
            return Ok(());
        }
        let p = prefix_of(key);
        if self.cur.as_ref().is_none_or(|(t, q)| *t != tree || q != p) {
            self.close(store)?;
            self.cur = Some((tree, p.to_vec()));
        }
        if put {
            self.added += 1;
            self.exempt = exempt;
        } else {
            self.removed.insert(key.to_vec());
        }
        Ok(())
    }

    fn close(&mut self, store: &Store<'_>) -> Result<()> {
        let Some((id, p)) = self.cur.take() else {
            return Ok(());
        };
        let (tree, unique, created) = self.trees[&id];
        let added = std::mem::take(&mut self.added);
        let exempt = std::mem::take(&mut self.exempt);
        let removed = std::mem::take(&mut self.removed);
        if added == 0 {
            return Ok(());
        }
        if let Some((graph, index)) = created {
            self.stats.add(stat(graph, index, true), 1);
        }
        if unique && !exempt {
            if added > 1 {
                return Err(Error::ConstraintViolation(Violation::ValueInUse));
            }
            if !tree.is_pending() {
                // No lock keeps the committed entries of the prefix stable
                // against a commit that removes one: validated (TS-16
                // Pre-latch phase).
                if self.watch {
                    self.watched.push((id, p.clone()));
                }
                if live_with_prefix(store, tree, &p, &removed)? {
                    return Err(Error::ConstraintViolation(Violation::ValueInUse));
                }
            }
        }
        Ok(())
    }
}

/// TS-18 step 2 and the constraint checks of a commit at `ts` (module
/// documentation), before its write keys are registered: the index changes
/// of every index of the catalog cache on a graph the transaction wrote,
/// the ONLINE switch of [`Transaction::online`], and the checks of every
/// constraint, added to `d`. It reads the write set, in key order, and the
/// latest committed version of each record written, which the record's X
/// lock keeps stable until the commit ends (TS-16 Pre-latch phase); the
/// uniqueness checks' prefix reads are recorded in `d.watch`.
///
/// The uniqueness check is a port of Turso's `check_index_for_conflicts`
/// (R-TURSO @ `8cc059b` `core/mvcc/database/mod.rs:2129-2190`, MIT
/// licence, "Copyright 2024 the Turso authors"; notice in `src/sync.rs`): a
/// prefix scan of the unique index over the indexed values, the entries
/// without the row identifier, for an entry of another row, with the
/// latest committed state in place of Turso's version chains.
///
/// # Errors
///
/// [`Error::ConstraintViolation`]; [`Error::InvalidArgument`] for an index
/// key longer than 1 000 bytes (TS-05 Key size: index trees are stamped)
/// or a malformed record in the write set; storage errors.
pub(crate) fn derive(
    core: &Core,
    store: &Store<'_>,
    tx: &Transaction,
    ts: u64,
    d: &mut Derived<'_>,
) -> Result<()> {
    if let Some(on) = &tx.online {
        switch(core, store, on, d)?;
    }
    let mut defs: Vec<SchemaDef> = {
        let cache = core.catalog.schema();
        cache
            .values()
            .filter(|s| tx.graphs.iter().any(|g| g.id == s.graph))
            .cloned()
            .collect()
    };
    // The ONLINE indexes this transaction creates, with empty trees, on a
    // graph it writes: the default lookup indexes of a graph it creates
    // (TS-18 Default lookup indexes). Their entries for its record changes
    // are put by this commit.
    {
        let mut c = tx.writes.cursor(CATALOG_TREE, &[SCHEMA], &core.pool)?;
        while let Some((_, key, value)) = c.next()? {
            if key.first() != Some(&SCHEMA) {
                break;
            }
            if let Some(v) = value
                && let Some(def) = SchemaDef::decode(key, v)
                && def.kind.is_index()
                && def.state == State::Online
                && tx.graphs.iter().any(|g| g.id == def.graph)
                && tx.created.iter().any(|c| c.id == def.tree)
            {
                defs.retain(|s| s.id != def.id);
                defs.push(def);
            }
        }
    }
    if defs.is_empty() {
        return Ok(());
    }
    // The index trees and side trees, resolved once.
    let mut trees: HashMap<u64, (Tree, Option<Tree>)> = HashMap::new();
    let mut ordered = Ordered {
        trees: HashMap::new(),
        cur: None,
        added: 0,
        exempt: false,
        removed: HashSet::new(),
        stats: Delta::default(),
        watch: false,
        watched: Vec::new(),
    };
    for def in defs.iter().filter(|s| s.kind.is_index()) {
        let created = tx.created.iter().any(|t| t.id == def.tree);
        let t = if created {
            Tree::pending(def.tree)
        } else {
            tree_of(store, def.tree)?
        };
        let side = match def.state {
            State::Populating => Some(tree_of(store, def.side)?),
            State::Online => None,
        };
        trees.insert(def.id, (t, side));
        let unique = defs.iter().any(|c| c.kind.owns_index() && c.link == def.id);
        if def.state == State::Online && (unique || created) {
            ordered
                .trees
                .insert(t.id(), (t, unique, created.then_some((def.graph, def.id))));
        }
    }
    let mut buf = Vec::new();
    let mut seq = 0u32;
    for g in &tx.graphs {
        for (entity, tree) in [(Entity::Node, g.nodes), (Entity::Edge, g.edges)] {
            let these: Vec<&SchemaDef> = defs
                .iter()
                .filter(|s| s.graph == g.id && s.entity == entity)
                .collect();
            if these.is_empty() {
                continue;
            }
            let mut c = tx.writes.cursor(tree.id(), &[], &core.pool)?;
            while let Some((_, key, value)) = c.next()? {
                let id =
                    element_of(key).ok_or(Error::InvalidArgument("a malformed element key"))?;
                // A tree this transaction creates has no committed record.
                let old = if tree.is_pending() {
                    None
                } else {
                    committed_element(store, tree, entity, key, &mut buf)?
                };
                let new = match value {
                    Some(v) => Some(
                        decode_element(entity, v)
                            .ok_or(Error::InvalidArgument("a malformed record"))?,
                    ),
                    None => None,
                };
                for def in &these {
                    if def.kind.is_index() {
                        let keys = |e: &Option<Element>| -> BTreeSet<Vec<u8>> {
                            e.as_ref()
                                .map(|e| index_keys(def, id, e))
                                .unwrap_or_default()
                                .into_iter()
                                .collect()
                        };
                        let (before, after) = (keys(&old), keys(&new));
                        let (t, side) = trees[&def.id];
                        let removed: Vec<&Vec<u8>> = before.difference(&after).collect();
                        let added: Vec<&Vec<u8>> = after.difference(&before).collect();
                        for k in &added {
                            check_index_key(k)?;
                        }
                        let exempt = new.as_ref().is_some_and(|e| exempt_from_unique(def, e));
                        if let Some(side_tree) = side {
                            let ops = removed
                                .iter()
                                .map(|k| (side::Op::Delete, *k))
                                .chain(added.iter().map(|k| (side::Op::Insert, *k)));
                            for (op, k) in ops {
                                d.push(
                                    DerivedWrite {
                                        tree: side_tree,
                                        key: side::record_key(ts, seq).to_vec(),
                                        value: Some(side::record_value(op, k)),
                                        stamp: 0,
                                        exempt: false,
                                    },
                                    false,
                                )?;
                                seq = seq.checked_add(1).ok_or(Error::InvalidArgument(
                                    "too many index changes in one commit",
                                ))?;
                            }
                            continue;
                        }
                        if t.is_pending() {
                            // Created empty by this commit: no committed
                            // entry; its distinct keys are counted in key
                            // order ([`Ordered`]).
                            d.stats
                                .add(stat(def.graph, def.id, false), added.len() as i64);
                        } else {
                            index_stats(def, added.len(), removed.len(), &mut d.stats);
                        }
                        for k in removed {
                            d.push(
                                DerivedWrite {
                                    tree: t,
                                    key: k.clone(),
                                    value: None,
                                    stamp: ts,
                                    exempt: false,
                                },
                                true,
                            )?;
                        }
                        for k in added {
                            d.push(
                                DerivedWrite {
                                    tree: t,
                                    key: k.clone(),
                                    value: Some(Vec::new()),
                                    stamp: ts,
                                    exempt,
                                },
                                true,
                            )?;
                        }
                    } else if let Some(el) = &new
                        && el.tokens.contains(&def.token)
                    {
                        check_constraint(def, el)?;
                    }
                }
            }
        }
    }
    // The checks in key order: a violation fails the commit before any
    // write.
    if !ordered.trees.is_empty() {
        ordered.watch = d.watch.is_some();
        match &d.spill {
            None => {
                d.writes
                    .sort_by(|a, b| (a.tree.id(), &a.key).cmp(&(b.tree.id(), &b.key)));
                for w in &d.writes {
                    ordered.feed(store, w.tree.id(), &w.key, w.value.is_some(), w.exempt)?;
                }
            }
            Some(s) => {
                let mut cur = s.map.cursor(&[], &core.pool)?;
                while let Some((k, v)) = cur.next()? {
                    let t = u64::from_be_bytes(k[..8].try_into().expect("8-byte tree"));
                    let is = |flag| v.first().is_some_and(|f| f & flag != 0);
                    ordered.feed(store, t, &k[8..], is(SPILL_PUT), is(SPILL_EXEMPT))?;
                }
            }
        }
        ordered.close(store)?;
        d.stats.merge(&ordered.stats);
        for (t, p) in std::mem::take(&mut ordered.watched) {
            d.watch(&core.pool, t, crate::tx::conflict::Interval::prefix(&p))?;
        }
    }
    Ok(())
}

/// An index tree as a replay sees it: its latest committed entries, with
/// the replay's own changes over them; the changes become frozen writes.
pub(crate) struct BatchTarget<'s> {
    store: Store<'s>,
    tree: Tree,
    /// Each key the replay touched: whether the tree held it, and whether
    /// it holds it now.
    pending: BTreeMap<Vec<u8>, (bool, bool)>,
}

impl<'s> BatchTarget<'s> {
    pub(crate) fn new(store: Store<'s>, tree: Tree) -> BatchTarget<'s> {
        BatchTarget {
            store,
            tree,
            pending: BTreeMap::new(),
        }
    }

    /// The keys added and removed: those whose state differs from the
    /// tree's.
    fn change(&self) -> Change {
        let mut c = Change::default();
        for (k, &(was, is)) in &self.pending {
            match (was, is) {
                (false, true) => {
                    c.added.insert(k.clone());
                }
                (true, false) => {
                    c.removed.insert(k.clone());
                }
                _ => {}
            }
        }
        c
    }

    /// The frozen writes of the changes (TS-18 step 5: an insert adds a
    /// frozen entry and a delete removes the entry).
    pub(crate) fn into_writes(self) -> Vec<DerivedWrite> {
        let tree = self.tree;
        self.pending
            .into_iter()
            .filter(|(_, (was, is))| was != is)
            .map(|(key, (_, present))| DerivedWrite {
                tree,
                key,
                value: present.then(Vec::new),
                stamp: 0,
                exempt: false,
            })
            .collect()
    }
}

impl side::Target for BatchTarget<'_> {
    fn present(&mut self, key: &[u8]) -> Result<bool> {
        if let Some(&(_, is)) = self.pending.get(key) {
            return Ok(is);
        }
        let mut v = Vec::new();
        let was = self
            .store
            .get_stamped(self.tree, key, &mut v)?
            .is_some_and(|st| st.deleted == 0);
        self.pending.insert(key.to_vec(), (was, was));
        Ok(was)
    }

    fn set(&mut self, key: &[u8], present: bool) {
        // The replay asks `present` before every `set`.
        if let Some(e) = self.pending.get_mut(key) {
            e.1 = present;
        }
    }
}

/// A side-tree record: its key, operation and index key.
pub(crate) type SideRecord = (Vec<u8>, side::Op, Vec<u8>);

/// The side-tree records after key `after` (all if empty), at most
/// `limit`, in commit order: `(key, operation, index key)`.
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed record; storage errors.
pub(crate) fn read_side(
    store: &Store<'_>,
    side_tree: Tree,
    after: &[u8],
    limit: usize,
) -> Result<Vec<SideRecord>> {
    let mut lo = after.to_vec();
    if !lo.is_empty() {
        lo.push(0);
    }
    let mut out = Vec::new();
    let mut bad = None;
    store.scan_range_stamped(side_tree, &lo, None, |k, v, _| {
        match side::decode_value(v) {
            Ok((op, key)) if k.len() == side::RECORD_KEY_LEN => {
                out.push((k.to_vec(), op, key.to_vec()));
            }
            Ok(_) => bad = Some(Error::Corruption("malformed side-tree key".into())),
            Err(e) => bad = Some(e),
        }
        bad.is_none() && out.len() < limit
    })?;
    match bad {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

/// The ONLINE switch's part of a commit (TS-18 step 6), under the commit
/// latch: replays the side tree after the builder's last replayed record
/// into the index, as frozen writes, and adds the index's statistics.
fn switch(core: &Core, store: &Store<'_>, on: &Online, d: &mut Derived<'_>) -> Result<()> {
    let def = core.catalog.schema().get(&on.index).cloned();
    let Some(def) = def.filter(|s| s.state == State::Populating) else {
        return Err(Error::NotFound(Missing::PopulatingIndex));
    };
    let t = tree_of(store, def.tree)?;
    let records = read_side(store, tree_of(store, def.side)?, &on.from, usize::MAX)?;
    let mut target = BatchTarget::new(*store, t);
    let delta = side::online_tail(
        &mut target,
        records.iter().map(|(_, op, k)| (*op, k.as_slice())),
    )?;
    let c = target.change();
    debug_assert_eq!(delta, c.added.len() as i64 - c.removed.len() as i64);
    d.stats
        .add(stat(def.graph, def.id, false), on.entries as i64);
    d.stats
        .add(stat(def.graph, def.id, true), on.distinct as i64);
    index_stats(&def, c.added.len(), c.removed.len(), &mut d.stats);
    for w in target.into_writes() {
        d.push(w, false)?;
    }
    Ok(())
}

/// The entries and distinct keys of index tree `tree` in its latest
/// committed state, by one ordered scan (TS-17 recount).
///
/// # Errors
///
/// Storage errors.
pub(crate) fn count(store: &Store<'_>, tree: Tree) -> Result<(u64, u64)> {
    let (mut entries, mut distinct) = (0u64, 0u64);
    let mut last: Option<Vec<u8>> = None;
    store.scan_prefix_stamped(tree, b"", |k, _, st| {
        if st.deleted == 0 {
            entries += 1;
            let p = prefix_of(k);
            if last.as_deref() != Some(p) {
                distinct += 1;
                last = Some(p.to_vec());
            }
        }
        true
    })?;
    Ok((entries, distinct))
}

/// The entry counts of every ONLINE index of the catalog cache, recounted
/// ([`crate::storage::graph::recount`]) through `store`: the index
/// statistics every commit keeps exact.
///
/// # Errors
///
/// Storage errors; [`Error::Corruption`] for a missing index tree.
pub(crate) fn recount(
    core: &Core,
    store: &Store<'_>,
    counts: &mut BTreeMap<StatKey, u64>,
) -> Result<()> {
    let defs: Vec<SchemaDef> = core.catalog.schema().values().cloned().collect();
    for def in defs
        .iter()
        .filter(|s| s.kind.is_index() && s.state == State::Online)
    {
        let (entries, _) = count(store, tree_of(store, def.tree)?)?;
        if entries > 0 {
            counts.insert(stat(def.graph, def.id, false), entries);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Distinct-key recounts (TS-17; module documentation).

/// The distinct keys of index tree `tree` as `tx`'s snapshot sees it: one
/// cursor pass through the buffer pool's ring ([`ScanMode::Bulk`]),
/// counting each key whose prefix ([`prefix_of`]) differs from the
/// previous key's. Memory: the cursor's leaf and one prefix.
///
/// # Errors
///
/// Errors of [`Transaction::cursor`] and of the cursor.
pub(crate) fn count_distinct(tx: &mut Transaction, tree: u64) -> Result<u64> {
    let tree = tx.tree(tree)?;
    let mut c = tx.cursor(tree, b"", None, ScanMode::Bulk)?;
    let mut last: Vec<u8> = Vec::new();
    let mut n = 0u64;
    while let Some((k, _)) = c.next()? {
        let p = prefix_of(k);
        if n == 0 || last != p {
            n += 1;
            last.clear();
            last.extend_from_slice(p);
        }
    }
    Ok(n)
}

/// Recounts the distinct keys of each ONLINE index that is due
/// ([`crate::catalog::stats::distinct_due`]), or of every ONLINE index
/// with `all`, each at a snapshot of its own ([`count_distinct`]), and
/// records the count with the update counter it saw
/// ([`crate::catalog::stats::Stats::set_distinct`]), unless the index was
/// dropped meanwhile. Returns the indexes recounted.
///
/// # Errors
///
/// Errors of [`Engine::begin`] and [`count_distinct`]; an index whose tree
/// a commit dropped meanwhile is skipped.
pub(crate) fn refresh_distinct(core: &Arc<Core>, all: bool) -> Result<usize> {
    let defs: Vec<SchemaDef> = core
        .catalog
        .schema()
        .values()
        .filter(|s| s.kind.is_index() && s.state == State::Online)
        .cloned()
        .collect();
    let due: Vec<SchemaDef> = {
        let st = core.catalog.stats();
        defs.into_iter()
            .filter(|s| {
                let updates = st.get(&StatKey::Updates {
                    graph: s.graph,
                    index: s.id,
                });
                all || crate::catalog::stats::distinct_due(
                    updates,
                    st.get(&stat(s.graph, s.id, false)),
                )
            })
            .collect()
    };
    let mut done = 0;
    for def in due {
        let updates = StatKey::Updates {
            graph: def.graph,
            index: def.id,
        };
        // Read before the snapshot: an update counted here and visible
        // to the snapshot is counted once.
        let seen = core.catalog.stats().get(&updates);
        let engine = Engine::handle(core.clone());
        let mut tx = engine.begin(Isolation::Snapshot)?;
        let r = count_distinct(&mut tx, def.tree);
        tx.abort();
        let n = match r {
            Ok(n) => n,
            Err(Error::TreeDropped(_)) => continue,
            Err(e) => return Err(e),
        };
        // At most two new statistics, charged before they are recorded
        // (TS-08 Caches).
        let grant = core.pool.reserve(2 * crate::catalog::stats::STAT_ENTRY)?;
        // The statistics latch first, then the definitions: a commit that
        // drops the index changes the definitions, then the statistics
        // (`Effects::publish`), so the count is never recorded for an index
        // whose statistics are gone.
        let mut st = core.catalog.stats();
        let before = st.entries();
        if core
            .catalog
            .schema()
            .get(&def.id)
            .is_some_and(|s| s.state == State::Online)
        {
            st.set_distinct(def.graph, def.id, n, seen);
            done += 1;
        }
        let delta = crate::catalog::stats::entries_delta(before, st.entries());
        drop(st);
        core.catalog.charge.settle(Some(grant), delta);
    }
    Ok(done)
}

impl Engine {
    /// Recounts the distinct keys of every ONLINE index now
    /// ([`refresh_distinct`]), for tests that compare them.
    ///
    /// # Errors
    ///
    /// As [`refresh_distinct`].
    #[cfg(test)]
    pub(crate) fn refresh_distinct(&self) -> Result<usize> {
        refresh_distinct(&self.core_arc(), true)
    }
}

/// The index-against-data check of TS-12 (storage.md: "each entry of an
/// ONLINE index matches a record with the indexed values, and each record
/// that an ONLINE index of its graph covers has its entry there"), over
/// the latest committed state, under the commit latch the caller holds:
/// one scan of the element tree probing the index for each key the
/// record gives, and one scan of the index probing the record of each
/// live entry. Both directions are exact and hold one entry at a time, as
/// SQLite's `integrity_check` probes each index for each row (R-SQLITE @
/// `97048e9` `src/pragma.c:2072-2095`) and oxigraph's `validate` probes in
/// one direction after comparing counts (R-OXIGRAPH @ `fda6793`
/// `lib/oxigraph/src/storage/rocksdb.rs:894-1005`). POPULATING indexes
/// are not compared.
///
/// # Errors
///
/// Storage errors.
/// Whether ONLINE index `def`, with element tree `elements` and tree `t`,
/// passes both directions of [`check`], decided with one scan of each tree
/// and no point lookup; `false` means it may not, and
/// [`check_index_exact`] then compares it entry by entry to report each
/// problem.
///
/// The element scan fingerprints the keys each live record needs
/// ([`index_keys`], each once per record), the index scan the live
/// entries. Every key ends with its element's identifier, so equal
/// fingerprints mean the two key sets are equal ([`Fingerprint`]): every
/// live record has each of its entries, and every live entry is a key its
/// element's live record needs, which are the two directions of
/// [`check`]. It holds one record and its keys at a time.
#[cfg(test)]
fn index_is_clean(store: &Store<'_>, def: &SchemaDef, elements: Tree, t: Tree) -> Result<bool> {
    Ok(indexes_are_clean(store, elements, &[(def, t)])?[0])
}

/// The fingerprint pass of [`check`] for every index `(def, t)` of
/// `defs`, whose elements are all in tree `elements` (one graph, one
/// entity): one scan of
/// `elements` for all of them, each record decoded once, then one scan of
/// each index tree. A record that does not decode makes every one of them
/// unclean, as it makes each alone.
///
/// PERF: one element scan per element tree, not per index (rmp #221
/// FINDING: with the 8 key indexes of Portal BASE dev, `record::decode`
/// made 32 M allocations per check).
fn indexes_are_clean(
    store: &Store<'_>,
    elements: Tree,
    defs: &[(&SchemaDef, Tree)],
) -> Result<Vec<bool>> {
    let mut clean = true;
    let mut want = vec![Fingerprint::default(); defs.len()];
    let Some(entity) = defs.first().map(|(d, _)| d.entity) else {
        return Ok(Vec::new());
    };
    debug_assert!(defs.iter().all(|(d, _)| d.entity == entity));
    // PERF: the element's keys in buffers kept across elements, not a
    // vector per key (rmp #221 FINDING: 7.3 M allocations per check).
    let (mut buf, mut ends, mut order) = (Vec::new(), Vec::new(), Vec::new());
    store.scan_prefix_stamped(elements, b"", |k, rec, st| {
        if st.deleted != 0 {
            return true;
        }
        let (Some(id), Some(el)) = (element_of(k), decode_element(entity, rec)) else {
            clean = false;
            return false;
        };
        for ((def, _), want) in defs.iter().zip(want.iter_mut()) {
            index_keys_into(def, id, &el, &mut buf, &mut ends);
            let key = |i: usize| &buf[if i == 0 { 0 } else { ends[i - 1] }..ends[i]];
            order.clear();
            order.extend(0..ends.len());
            order.sort_unstable_by(|&a, &b| key(a).cmp(key(b)));
            order.dedup_by(|a, b| key(*a) == key(*b));
            for &i in &order {
                want.add_bytes(key(i));
            }
        }
        true
    })?;
    if !clean {
        return Ok(vec![false; defs.len()]);
    }
    let mut out = Vec::with_capacity(defs.len());
    for ((_, t), want) in defs.iter().zip(want) {
        let mut have = Fingerprint::default();
        store.scan_prefix_stamped(*t, b"", |key, _, st| {
            if st.deleted == 0 {
                have.add_bytes(key);
            }
            true
        })?;
        out.push(want == have);
    }
    Ok(out)
}

pub(crate) fn check(core: &Core, store: &Store<'_>, push: &mut dyn FnMut(String)) -> Result<()> {
    let all: Vec<SchemaDef> = core.catalog.schema().values().cloned().collect();
    let defs: Vec<&SchemaDef> = all
        .iter()
        .filter(|s| s.kind.is_index() && s.state == State::Online)
        .collect();
    // Each index's element tree and tree, or the problem that ends its
    // check.
    let mut found: Vec<std::result::Result<(Tree, Tree), String>> = Vec::with_capacity(defs.len());
    for def in &defs {
        found.push(match element_tree(core, def.graph, def.entity)? {
            None => Err(format!(
                "index {}: its graph {} is missing",
                def.id, def.graph
            )),
            Some(elements) => match store.tree(def.tree)? {
                None => Err(format!(
                    "index {}: its tree {} is missing",
                    def.id, def.tree
                )),
                Some(t) => Ok((elements, t)),
            },
        });
    }
    // The fast pass, one element scan per element tree for all its
    // indexes ([`indexes_are_clean`]).
    let mut clean: Vec<Option<bool>> = vec![None; defs.len()];
    for i in 0..defs.len() {
        let (Ok((elements, _)), None) = (&found[i], clean[i]) else {
            continue;
        };
        let group: Vec<(usize, Tree)> = (i..defs.len())
            .filter_map(|j| match &found[j] {
                Ok((e, t)) if e.id() == elements.id() => Some((j, *t)),
                _ => None,
            })
            .collect();
        let pairs: Vec<(&SchemaDef, Tree)> = group.iter().map(|&(j, t)| (defs[j], t)).collect();
        let r = indexes_are_clean(store, *elements, &pairs)?;
        for (&(j, _), c) in group.iter().zip(r) {
            clean[j] = Some(c);
        }
    }
    // Problems in definition order, as one index at a time reports them.
    for (i, def) in defs.iter().enumerate() {
        match &found[i] {
            Err(m) => push(m.clone()),
            Ok((elements, t)) => {
                if clean[i] != Some(true) {
                    check_index_exact(store, def, *elements, *t, push)?;
                }
            }
        }
    }
    Ok(())
}

/// The two directions of [`check`] for ONLINE index `def`, entry by
/// entry, reporting each problem: one scan of its element tree probes the
/// index for each key a live record needs, and one scan of its tree
/// probes the record of each live entry.
fn check_index_exact(
    store: &Store<'_>,
    def: &SchemaDef,
    elements: Tree,
    t: Tree,
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let mut err = None;
    let mut v = Vec::new();
    store.scan_prefix_stamped(elements, b"", |k, rec, st| {
        if st.deleted != 0 {
            return true;
        }
        let (Some(id), Some(el)) = (element_of(k), decode_element(def.entity, rec)) else {
            push(format!("index {}: malformed record {k:?}", def.id));
            return true;
        };
        for key in index_keys(def, id, &el) {
            match store.get_stamped(t, &key, &mut v) {
                Ok(Some(s)) if s.deleted == 0 => {}
                Ok(_) => push(format!(
                    "index {}: element {id} has no entry {key:?}",
                    def.id
                )),
                Err(e) => {
                    err = Some(e);
                    return false;
                }
            }
        }
        true
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    store.scan_prefix_stamped(t, b"", |key, _, st| {
        if st.deleted != 0 {
            return true;
        }
        let Some(id) = element_of_key(key) else {
            push(format!("index {}: malformed key {key:?}", def.id));
            return true;
        };
        match committed_element(store, elements, def.entity, &element_key(id), &mut v) {
            Ok(Some(el)) if index_keys(def, id, &el).iter().any(|k| k == key) => {}
            Ok(_) => push(format!(
                "index {}: entry {key:?} matches no record of element {id}",
                def.id
            )),
            Err(e) => {
                err = Some(e);
                return false;
            }
        }
        true
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The transaction API: definitions, reads, constraint locks, drops.

impl Transaction {
    /// Definition `id` of `graph` as the snapshot sees it.
    ///
    /// # Errors
    ///
    /// Errors of [`Transaction::get`]; [`Error::Corruption`] for a
    /// malformed entry.
    pub(crate) fn schema_def(&mut self, graph: u64, id: u64) -> Result<Option<SchemaDef>> {
        let t = self.tree(CATALOG_TREE)?;
        let k = schema_key(graph, id);
        match self.get(t, &k)? {
            None => Ok(None),
            Some(v) => SchemaDef::decode(&k, &v)
                .map(Some)
                .ok_or_else(|| Error::Corruption("malformed index definition".into())),
        }
    }

    /// Every definition of `graph` the snapshot sees, by identifier.
    ///
    /// # Errors
    ///
    /// As [`Transaction::schema_def`].
    pub(crate) fn schema_defs(&mut self, graph: u64) -> Result<Vec<SchemaDef>> {
        let t = self.tree(CATALOG_TREE)?;
        let mut out = Vec::new();
        let mut bad = false;
        self.scan_prefix(t, &graph_prefix(graph), |k, v| {
            match SchemaDef::decode(k, v) {
                Some(s) => out.push(s),
                None => bad = true,
            }
            true
        })?;
        if bad {
            return Err(Error::Corruption("malformed index definition".into()));
        }
        Ok(out)
    }

    /// Index `id` of `g`, if the snapshot sees it ONLINE, and its tree.
    fn online_index(&mut self, g: &Graph, id: u64) -> Result<(SchemaDef, Tree)> {
        match self.schema_def(g.id, id)? {
            Some(def) if def.kind.is_index() && def.state == State::Online => {
                let t = self.tree(def.tree)?;
                Ok((def, t))
            }
            _ => Err(Error::NotFound(Missing::OnlineIndex)),
        }
    }

    /// The elements of index `id` of graph `g` whose keys, without the
    /// index's own prefix (its identifier; none for a lookup index), lie
    /// in `[lo, hi)`, `hi` `None` for the end of the index, in key order:
    /// the index entries the snapshot sees, with this transaction's record
    /// changes applied. The range is recorded as a read (TS-15).
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the snapshot does not see the index ONLINE;
    /// errors of [`Transaction::cursor`].
    #[cfg(test)]
    pub(crate) fn index_scan(
        &mut self,
        g: &Graph,
        id: u64,
        lo: &[u8],
        hi: Option<&[u8]>,
    ) -> Result<Vec<u64>> {
        self.index_scan_chunk(g, id, lo, hi, usize::MAX, &mut None)
            .map(|(v, _)| v)
    }

    /// The elements of index `id` of graph `g` whose keys, without the
    /// index's own prefix (its identifier; none for a lookup index), lie
    /// in `[lo, hi)`, `hi` `None` for the end of the index, in key order,
    /// reading at most `limit` keys, committed and own-write ones together,
    /// so at most `limit` elements (rmp #212): the index entries the
    /// snapshot sees, with this transaction's record changes applied, up
    /// to the last key read, and the key (without the index's prefix) to
    /// resume from, `None` when the range is done (rmp #45). The range
    /// read is recorded as a read (TS-15).
    ///
    /// The committed entries come from one cursor ([`Transaction::cursor`]),
    /// which holds one leaf. This transaction's record changes are applied
    /// once per scan, not once per chunk (TS-18 Own writes, design D2,
    /// gap m5): the first call derives into `own` the index keys its
    /// changed elements give now ([`OwnKeys`]); every call leaves out the
    /// committed entries of those elements, found by a point lookup in the
    /// write set, and merges the derived keys of its chunk in key order.
    /// The caller keeps `own` for the scan's later chunks.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the snapshot does not see the index ONLINE;
    /// errors of [`Transaction::cursor`].
    pub(crate) fn index_scan_chunk(
        &mut self,
        g: &Graph,
        id: u64,
        lo: &[u8],
        hi: Option<&[u8]>,
        limit: usize,
        own: &mut Option<OwnKeys>,
    ) -> Result<(Vec<u64>, Option<Vec<u8>>)> {
        let (def, t) = self.online_index(g, id)?;
        let prefix = def.key_prefix();
        let flo = [&prefix[..], lo].concat();
        let fhi = match hi {
            Some(h) => Some([&prefix[..], h].concat()),
            None => crate::tx::conflict::Interval::prefix(&prefix).hi,
        };
        let elements = match def.entity {
            Entity::Node => g.nodes,
            Entity::Edge => g.edges,
        };
        if own.is_none() {
            match self.merging(|tx| tx.own_keys(&def, elements)) {
                Ok(keys) => *own = Some(keys),
                Err(e) => return Err(self.abort_with(e)),
            }
        }
        let own = own.as_ref().expect("derived above");
        let core = self.engine().core_arc();
        let mut derived = match self.merging(|_| own.added.cursor(&flo, &core.pool)) {
            Ok(d) => d,
            Err(e) => return Err(self.abort_with(e)),
        };
        // The next derived key in the range, `None` past its end.
        let mut next_derived = || -> Result<Option<Vec<u8>>> {
            Ok(derived
                .next()?
                .map(|(k, _)| k.to_vec())
                .filter(|d| fhi.as_deref().is_none_or(|h| d.as_slice() < h)))
        };
        let mut head = next_derived()?;
        let mut out = Vec::new();
        let mut resume = None;
        // The keys consumed from both sources, merged in key order: a
        // derived key equal to a committed one is one key (the same
        // element, changed, so its committed entry is left out). Counting
        // both bounds the chunk at `limit` elements even when every key is
        // derived (rmp #212: 2 000 keys inserted earlier in the same
        // transaction made one 2 000-element chunk).
        let mut n = 0usize;
        let mut c = self.cursor(t, &flo, fhi.as_deref(), ScanMode::Normal)?;
        let mut committed: Option<Vec<u8>> = None;
        let mut exhausted = false;
        while n < limit {
            if committed.is_none() && !exhausted {
                committed = c.next()?.map(|(k, _)| k.to_vec());
                exhausted = committed.is_none();
            }
            let k = match (&head, &committed) {
                (None, None) => break,
                (Some(d), Some(k)) if d.as_slice() < k.as_slice() => None,
                (Some(_), None) => None,
                (_, Some(_)) => committed.take(),
            };
            let key = match k {
                Some(k) => {
                    let e = element_of_key(&k);
                    let changed = match e {
                        Some(e) if own.changed => c.writes(elements, &element_key(e))?,
                        _ => false,
                    };
                    if head.as_deref() == Some(k.as_slice()) {
                        // Its derived key replaces it.
                        head = next_derived()?;
                        out.extend(e);
                    } else if !changed {
                        out.extend(e);
                    }
                    k
                }
                None => {
                    let d = head.take().expect("a derived key is next");
                    out.extend(element_of_key(&d));
                    head = next_derived()?;
                    d
                }
            };
            n += 1;
            if n >= limit {
                let mut r = key;
                r.push(0);
                resume = Some(r);
            }
        }
        drop(c);
        let resume = resume.map(|r| r[prefix.len()..].to_vec());
        Ok((out, resume))
    }

    /// The keys of index `def` that this transaction's record changes of
    /// `elements` give now, in the index's whole key space: the own-write
    /// part of an index scan (TS-18 Own writes). It
    /// reads the write set only; the committed versions are not needed,
    /// since the scan leaves out the committed entries of every changed
    /// element.
    fn own_keys(&self, def: &SchemaDef, elements: Tree) -> Result<OwnKeys> {
        let core = self.engine().core_arc();
        let mut budget = Quota::new(&core.pool, crate::tx::ws_quota(core.accountant.cap()));
        let mut added = SpillMap::new(self.engine().spill_dir(crate::storage::spill::OP_KIND));
        let mut changed = false;
        let mut c = self.writes.cursor(elements.id(), &[], &core.pool)?;
        while let Some((_, k, value)) = c.next()? {
            changed = true;
            let Some(eid) = element_of(k) else { continue };
            let Some(v) = value else { continue };
            let el = decode_element(def.entity, v)
                .ok_or_else(|| Error::Corruption("malformed record in a write set".into()))?;
            for key in index_keys(def, eid, &el) {
                added.insert(&key, &[], &mut budget)?;
            }
        }
        drop(c);
        Ok(OwnKeys {
            added,
            _charge: budget.into_reservation(),
            changed,
        })
    }

    /// A search of point index `id` of graph `g` for the elements whose
    /// property is a point at most `radius` from `center`
    /// ([`spatial::distance`], FR-TYPE-005), read by
    /// [`Transaction::within_chunk`]: the Hilbert ranges covering
    /// [`spatial::distance_boxes`], merged where they meet, so that no
    /// element is read twice.
    ///
    /// # Errors
    ///
    /// As [`Transaction::index_scan_chunk`]; [`Error::InvalidArgument`] if `id`
    /// is not a point index.
    pub(crate) fn within_scan(
        &mut self,
        g: &Graph,
        id: u64,
        center: &Point,
        radius: f64,
    ) -> Result<WithinScan> {
        let (def, _) = self.online_index(g, id)?;
        if def.kind != SchemaKind::Point {
            return Err(Error::InvalidArgument("not a point index"));
        }
        let mut all: Vec<(u64, u64)> = spatial::distance_boxes(center, radius)
            .iter()
            .flat_map(|(lo, hi)| spatial::box_ranges(lo, hi).unwrap_or_default())
            .collect();
        all.sort_unstable();
        let mut ranges: Vec<(u64, u64)> = Vec::with_capacity(all.len());
        for (a, b) in all {
            match ranges.last_mut() {
                Some(last) if a <= last.1.saturating_add(1) => last.1 = last.1.max(b),
                _ => ranges.push((a, b)),
            }
        }
        Ok(WithinScan {
            index: id,
            tree: match def.entity {
                Entity::Node => g.nodes,
                Entity::Edge => g.edges,
            },
            entity: def.entity,
            prop: def.props[0],
            center: *center,
            radius,
            ranges,
            next: 0,
            resume: None,
            own: None,
        })
    }

    /// Appends to `out` the next elements of `scan` and their distances, in
    /// no order, reading at most `limit` index keys, at least one: the
    /// candidates of a Hilbert range, recorded as a read, filtered by the
    /// exact distance of the record the snapshot sees. Returns whether the
    /// search goes on; a chunk may append nothing and still go on.
    ///
    /// # Errors
    ///
    /// As [`Transaction::index_scan_chunk`].
    pub(crate) fn within_chunk(
        &mut self,
        g: &Graph,
        scan: &mut WithinScan,
        limit: usize,
        out: &mut Vec<(u64, f64)>,
    ) -> Result<bool> {
        let Some(&(a, b)) = scan.ranges.get(scan.next) else {
            return Ok(false);
        };
        let srid = scan.center.srid().code().to_be_bytes();
        let from = match scan.resume.take() {
            Some(r) => r,
            None => [&srid[..], &a.to_be_bytes()].concat(),
        };
        let to = match b.checked_add(1) {
            Some(n) => Some([&srid[..], &n.to_be_bytes()].concat()),
            None => crate::tx::conflict::Interval::prefix(&srid).hi,
        };
        let (ids, resume) = self.index_scan_chunk(
            g,
            scan.index,
            &from,
            to.as_deref(),
            limit.max(1),
            &mut scan.own,
        )?;
        if resume.is_none() {
            scan.next += 1;
        }
        scan.resume = resume;
        for e in ids {
            let Some(v) = self.get(scan.tree, &element_key(e))? else {
                continue;
            };
            let el = decode_element(scan.entity, &v)
                .ok_or_else(|| Error::Corruption("malformed record".into()))?;
            if let Some(Value::Point(p)) = prop(&el.props, scan.prop)
                && let Some(d) = spatial::distance(&scan.center, p).filter(|d| *d <= scan.radius)
            {
                out.push((e, d));
            }
        }
        Ok(scan.next < scan.ranges.len())
    }

    /// Every element of a search ([`Transaction::within_scan`]), ascending.
    ///
    /// # Errors
    ///
    /// As [`Transaction::within_scan`].
    #[cfg(test)]
    pub(crate) fn index_within(
        &mut self,
        g: &Graph,
        id: u64,
        center: &Point,
        radius: f64,
    ) -> Result<Vec<u64>> {
        let mut scan = self.within_scan(g, id, center, radius)?;
        let mut out = Vec::new();
        // Small chunks, so that a range takes several.
        while self.within_chunk(g, &mut scan, 7, &mut out)? {}
        let mut ids: Vec<u64> = out.into_iter().map(|(e, _)| e).collect();
        ids.sort_unstable();
        Ok(ids)
    }

    /// The write-time part of uniqueness and node-key constraints (TS-18,
    /// TS-15 unique value): for each such constraint of the latest
    /// committed catalog that covers element `id` of `g` with tokens and
    /// properties `el`, takes the X lock on `(constraint, value)`, then
    /// fails if the owned index's latest committed state holds the value
    /// for another element that this transaction has not written. Holding
    /// the lock, a writer of the same value waits until this transaction
    /// ends and then checks again, as PostgreSQL's `_bt_check_unique` waits
    /// for the inserter of a conflicting entry and then rechecks (R-PG @
    /// `1f22453` `src/backend/access/nbtree/nbtinsert.c:411, 584-599`).
    /// An exempt element ([`exempt_from_unique`]) takes no lock.
    ///
    /// # Errors
    ///
    /// [`Error::ConstraintViolation`], which does not abort the
    /// transaction; errors of [`Transaction::lock_resource`].
    pub(crate) fn unique_values(
        &mut self,
        g: &Graph,
        entity: Entity,
        id: u64,
        el: &Element,
    ) -> Result<()> {
        let pairs: Vec<(SchemaDef, SchemaDef)> = {
            let cache = self.engine().core().catalog.schema();
            cache
                .values()
                .filter(|c| {
                    c.graph == g.id
                        && c.entity == entity
                        && c.kind.owns_index()
                        && el.tokens.contains(&c.token)
                })
                .filter_map(|c| cache.get(&c.link).map(|ix| (c.clone(), ix.clone())))
                .collect()
        };
        let elements = match entity {
            Entity::Node => g.nodes,
            Entity::Edge => g.edges,
        };
        for (c, ix) in pairs {
            if exempt_from_unique(&c, el) {
                continue;
            }
            let Some(value) = values(&c, el) else {
                continue;
            };
            self.lock_resource(
                Resource::Unique {
                    constraint: c.id,
                    value: value.as_slice().into(),
                },
                Mode::X,
            )?;
            let store = self.engine().store();
            let t = match tree_of(&store, ix.tree) {
                Ok(t) => t,
                Err(e) => return Err(self.abort_with(e)),
            };
            let prefix = [&ix.id.to_be_bytes()[..], &value].concat();
            let mut other = false;
            let mut failed = None;
            let r = store.scan_prefix_stamped(t, &prefix, |k, _, st| {
                if st.deleted == 0
                    && k.len() == prefix.len() + 8
                    && let Some(e) = element_of_key(k)
                {
                    other = e != id
                        && match self.writes.contains(elements.id(), &element_key(e)) {
                            Ok(own) => !own,
                            Err(x) => {
                                failed = Some(x);
                                true
                            }
                        };
                }
                !other
            });
            if let Some(e) = r.err().or(failed) {
                return Err(self.abort_with(e));
            }
            if other {
                return Err(Error::ConstraintViolation(Violation::ValueInUse));
            }
        }
        Ok(())
    }

    /// Drops index or constraint `id` of graph `graph`: its definition gets
    /// a delete stamp, and its trees, and a constraint's owned index with
    /// its tree, are dropped with it. A POPULATING index's build stops
    /// when it sees the definition gone. Returns whether the snapshot saw
    /// it.
    ///
    /// The drop supersedes a build's ONLINE commit (TS-18 step 6; rmp
    /// #160): if the only change committed to the definition after the
    /// snapshot is that switch (the same definition, ONLINE, without side
    /// tree), the drop deletes it as it is then and does not drop the side
    /// tree, which the switch dropped. A drop that holds the definition's
    /// key first makes the switch fail and the build stop.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for an index that a constraint owns, which
    /// is dropped with the constraint; [`Error::Serialization`] when a
    /// concurrent transaction made any other change to the definition after
    /// the snapshot; the errors of [`Transaction::delete`] and
    /// [`Transaction::drop_tree`].
    pub(crate) fn drop_schema(&mut self, graph: u64, id: u64) -> Result<bool> {
        self.check_active()?;
        let Some(def) = self.schema_def(graph, id)? else {
            return Ok(false);
        };
        if def.kind.is_index() && def.link != 0 {
            return Err(Error::InvalidArgument(
                "an index that a constraint owns is dropped with the constraint",
            ));
        }
        let mut all = vec![def.clone()];
        if def.kind.owns_index()
            && let Some(ix) = self.schema_def(graph, def.link)?
        {
            all.push(ix);
        }
        let t = self.tree(CATALOG_TREE)?;
        for d in all {
            let key = schema_key(graph, d.id);
            let switched = SchemaDef {
                state: State::Online,
                side: 0,
                ..d.clone()
            };
            let latest = self.lock_key_accepting(t, &key, |v| {
                d.state == State::Populating
                    && SchemaDef::decode(&key, v).is_some_and(|l| l == switched)
            })?;
            // The switch dropped the side tree.
            let side = if latest.is_some() { 0 } else { d.side };
            self.delete(t, &key)?;
            if def.kind.is_index() {
                // An index drop alone: its definition key fails no
                // serializable reader; its trees' directory keys still do
                // (TS-15 Index drop, rmp #169).
                self.dropped_definitions.push(key.into());
            }
            for tree in [d.tree, side] {
                if tree != 0 {
                    let tr = self.tree(tree)?;
                    self.drop_tree(tr)?;
                }
            }
        }
        Ok(true)
    }

    /// Drops every index and constraint of graph `graph` (a graph drop,
    /// [`crate::catalog`]).
    ///
    /// # Errors
    ///
    /// As [`Transaction::drop_schema`].
    pub(crate) fn drop_graph_schema(&mut self, graph: u64) -> Result<()> {
        for d in self.schema_defs(graph)? {
            if !(d.kind.is_index() && d.link != 0) {
                self.drop_schema(graph, d.id)?;
            }
        }
        Ok(())
    }

    /// Checks that graph `graph` exists at the snapshot and takes the S
    /// lock on its name, so that it is not dropped before this
    /// transaction ends ([`crate::catalog`] Graph types in use).
    pub(crate) fn lock_graph(&mut self, graph: u64) -> Result<Graph> {
        let Some(o) = self.object(graph)? else {
            return Err(Error::NotFound(Missing::Graph));
        };
        if o.kind != Kind::Graph {
            return Err(Error::NotFound(Missing::Graph));
        }
        let t = self.tree(CATALOG_TREE)?;
        self.lock_key(t, &name_key(o.parent, &o.name), Mode::S)?;
        self.graph(graph)
    }
}

/// Validates the shape of a definition (FR-IDX-001, FR-IDX-002).
fn validate(
    engine: &Engine,
    kind: &SchemaKind,
    entity: Entity,
    token: u64,
    props: &[u64],
) -> Result<()> {
    let tokens = &engine.core().catalog.tokens;
    if fits(kind, entity, token, props, |id| tokens.kind(id)) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(
            "an index or constraint of this kind cannot have these tokens or properties",
        ))
    }
}

/// Whether an index or constraint of `kind` on `entity` can have `token`
/// and `props`, whose kinds `kind_of` gives.
pub(crate) fn fits(
    kind: &SchemaKind,
    entity: Entity,
    token: u64,
    props: &[u64],
    kind_of: impl Fn(u64) -> Option<TokenKind>,
) -> bool {
    let n = props.len();
    let shape = match kind {
        SchemaKind::Lookup => n == 0 && token == 0,
        SchemaKind::Range | SchemaKind::Unique => (1..=MAX_PROPERTIES).contains(&n),
        SchemaKind::NodeKey => entity == Entity::Node && (1..=MAX_PROPERTIES).contains(&n),
        SchemaKind::Point | SchemaKind::Exists | SchemaKind::Type(_) => n == 1,
    };
    let distinct = props.iter().collect::<HashSet<_>>().len() == n;
    let token_ok = *kind == SchemaKind::Lookup
        || kind_of(token)
            == Some(match entity {
                Entity::Node => TokenKind::Label,
                Entity::Edge => TokenKind::EdgeType,
            });
    let props_ok = props
        .iter()
        .all(|&p| kind_of(p) == Some(TokenKind::PropertyKey));
    shape && distinct && token_ok && props_ok
}
