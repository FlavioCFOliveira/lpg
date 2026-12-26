//! Value type descriptors: the owned, normalised form of every GQL value
//! type (rmp #555; TS-21).
//!
//! A [`ValueType`] is a [`TypeKind`] and whether NULL belongs to it. The
//! binder makes one from the text of a type
//! (`src/query/binder/types.rs`), the catalog stores one per declared
//! property ([`ValueType::encode`]), and every site of a declared type
//! asks it for membership ([`ValueType::contains`]).
//!
//! * **Normal form.** Two spellings of one type give one descriptor:
//!   synonyms are gone, the fields of a record are sorted by name, `NULL
//!   NOT NULL` is `NOTHING`, and a union is flat, without a member that
//!   another one encompasses, sorted by precedence, and NULL belongs to
//!   the union as a whole ([`ValueType::union`]). [`fmt::Display`] writes
//!   it as GQL text that binds to the same type; a point type alone has no
//!   GQL spelling.
//! * **Membership** never converts: `'42'` is not an `INT`
//!   (`src/types/cast.rs` converts). A number belongs to every type of its
//!   kind that can hold it exactly, so `300` is not an `INT8`; a value
//!   carries no declared length, so a string belongs to `STRING(3)` by its
//!   own length. NULL belongs to every nullable type.
//! * **Precedence** (IW021) is the order of [`TypeKind`]'s variants, then
//!   the narrower type first ([`Ord`]).
//! * **Element reference types.** `(:Person {name :: STRING})` describes
//!   the elements that have at least its labels, and whose properties
//!   conform to those it names; an absent property is NULL. They read the
//!   element through [`Elements`].
//!
//! The structure (a kind with one nullability, sorted fields, flat unions,
//! the depth limit) and its membership test are ported from selene-db @
//! `19b39d1` (<https://github.com/jscott3201/selene-db>, Copyright 2026
//! Justin Scott, MIT OR Apache-2.0, see `LICENSE-APACHE`),
//! `crates/selene-core/src/{structural_type,structural_match,
//! type_assignment}.rs`. Adapted: lpg's values and numeric widths, types of
//! elements with labels and properties, unions that absorb their subtypes,
//! IW021's order, GQL text and a binary form. The membership of numbers by
//! range follows zu @ `a821319` (<https://github.com/tamnd/zu>,
//! Apache-2.0), `crates/zu-query/src/typed.rs` (`is_of`, `in_range`,
//! `fits_digits`).

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;

use super::decimal::{MAX_DIGITS, pow10};
use super::numeric::{Num, same_kind};
use super::wide_float::Format;
use super::{Value, lexical, limits};
use num_bigint::{BigInt, Sign};

use crate::error::Error;
use crate::query::graph_type::{GraphType, NodeType, Reader, string, varint};

/// The deepest nesting of a type, itself included.
pub(crate) const MAX_DEPTH: usize = limits::MAX_DEPTH;

/// The length of a type without a maximum.
pub(crate) const UNBOUNDED: u64 = u64::MAX;

/// The most characters, octets or elements a type can declare (IL013,
/// IL015).
pub(crate) const MAX_LENGTH: u64 = u32::MAX as u64;

/// The most decimal digits that the precision of an integer type declares
/// (IL011): those that INT256 or UINT256 holds whatever they are.
pub(crate) fn max_int_digits(signed: bool) -> u16 {
    if signed { 76 } else { 77 }
}

/// A binary exact numeric type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IntType {
    /// `false` for the unsigned types.
    pub(crate) signed: bool,
    /// The width: 8, 16, 32, 64, 128 or 256.
    pub(crate) bits: u16,
    /// The declared number of decimal digits, `INT(p)`.
    pub(crate) precision: Option<u16>,
}

/// The lengths a string type accepts: characters of a character string,
/// octets of a byte string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Length {
    /// The fewest.
    pub(crate) min: u64,
    /// The most; [`UNBOUNDED`] without a limit.
    pub(crate) max: u64,
    /// `CHAR(n)` and `BINARY(n)`: `min` and `max` are `n`, and an assigned
    /// value that is shorter is padded.
    pub(crate) fixed: bool,
}

impl Length {
    /// Every length.
    pub(crate) const ANY: Length = Length {
        min: 0,
        max: UNBOUNDED,
        fixed: false,
    };

    /// Whether a string of `n` characters or octets has an accepted length.
    pub(crate) fn accepts(self, n: u64) -> bool {
        self.min <= n && n <= self.max
    }

    fn within(self, o: Length) -> bool {
        o.min <= self.min && self.max <= o.max
    }
}

// The narrower type first (IW021): the smaller maximum, then the greater
// minimum, then the fixed length.
impl Ord for Length {
    fn cmp(&self, o: &Length) -> Ordering {
        (self.max, o.min, o.fixed).cmp(&(o.max, self.min, self.fixed))
    }
}

impl PartialOrd for Length {
    fn partial_cmp(&self, o: &Length) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for IntType {
    fn cmp(&self, o: &IntType) -> Ordering {
        let key = |t: &IntType| (t.bits, t.signed, t.precision.unwrap_or(u16::MAX));
        key(self).cmp(&key(o))
    }
}

impl PartialOrd for IntType {
    fn partial_cmp(&self, o: &IntType) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// The precision and scale of a decimal type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DecimalType {
    /// The most decimal digits.
    pub(crate) precision: u16,
    /// The digits after the point.
    pub(crate) scale: u16,
}

/// The labels and properties an element reference type requires.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct ElementType {
    /// The labels, or the edge type, that the element has.
    pub(crate) labels: BTreeSet<String>,
    /// The properties, sorted by name.
    pub(crate) props: Fields,
}

/// A closed edge reference type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EdgeRefType {
    /// The edge itself.
    pub(crate) edge: ElementType,
    /// Whether the edge is directed; `src` and `dst` of an undirected edge
    /// have no order.
    pub(crate) directed: bool,
    /// The source node.
    pub(crate) src: ElementType,
    /// The destination node.
    pub(crate) dst: ElementType,
}

/// Named types, sorted by name, each name once ([`fields`]).
pub(crate) type Fields = Vec<(String, ValueType)>;

/// A type without its nullability, in precedence order (IW021).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TypeKind {
    /// `NOTHING`: no value.
    Nothing,
    /// `NULL`: the null value alone.
    Null,
    /// `BOOL`.
    Bool,
    /// `STRING`, `CHAR`, `VARCHAR`.
    String(Length),
    /// `BYTES`, `BINARY`, `VARBINARY`.
    Bytes(Length),
    /// The binary exact numeric types.
    Int(IntType),
    /// `DECIMAL`; `None` for any precision and scale.
    Decimal(Option<DecimalType>),
    /// The approximate numeric types by width: 16, 32, 64, 128 or 256 bits.
    Float(u16),
    /// `DATE`.
    Date,
    /// `LOCAL TIME`.
    LocalTime,
    /// `ZONED TIME`.
    ZonedTime,
    /// `LOCAL DATETIME`.
    LocalDateTime,
    /// `ZONED DATETIME`.
    ZonedDateTime,
    /// `DURATION(YEAR TO MONTH)`.
    YearToMonth,
    /// `DURATION(DAY TO SECOND)`.
    DayToSecond,
    /// `DURATION` (rmp #451).
    Duration,
    /// A point (FR-TYPE-002), which GQL has no type name for.
    Point,
    /// A graph reference: of a closed type, or `ANY GRAPH`.
    Graph(Option<Box<GraphType>>),
    /// A binding table reference with these columns.
    Table(Fields),
    /// A node reference: of a closed type, or `ANY NODE`.
    Node(Option<Box<ElementType>>),
    /// An edge reference: of a closed type, or `ANY EDGE`.
    Edge(Option<Box<EdgeRefType>>),
    /// A record: with exactly these fields, or `ANY RECORD`.
    Record(Option<Fields>),
    /// `LIST<T>[n]`; [`UNBOUNDED`] without a maximum cardinality.
    List(Box<ValueType>, u64),
    /// `PATH`.
    Path,
    /// `T | U`: two members or more, none of them nullable, a union,
    /// `ANY`, or encompassed by another.
    Union(Vec<ValueType>),
    /// `PROPERTY VALUE`: every value a property can hold (IV011).
    Property,
    /// `ANY`: every value.
    Any,
}

/// A value type (module documentation).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ValueType {
    kind: TypeKind,
    nullable: bool,
}

/// Why no type can be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// Two fields have this name.
    Repeated(String),
    /// It nests deeper than [`MAX_DEPTH`].
    TooDeep,
}

/// What a test of an element reference reads from the graph.
pub(crate) trait Elements {
    /// Whether the node or edge `element` has every label of `labels`; an
    /// edge's label is its edge type.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn has_labels(&mut self, element: &Value, labels: &BTreeSet<String>) -> Result<bool, Error>;
    /// The property `name` of `element`; NULL if absent.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn property_named(&mut self, element: &Value, name: &str) -> Result<Value, Error>;
    /// The source and destination nodes of `edge`, or the two endpoints of
    /// an undirected one, and whether it is directed, if a graph holds it.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn ends(&mut self, edge: &Value) -> Result<Option<(u64, u64, bool)>, Error>;
    /// The closed type of the graph `id`; `None` for an open graph.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn graph_type(&mut self, id: u64) -> Result<Option<GraphType>, Error> {
        let _ = id;
        Ok(None)
    }
    /// Counts `bytes` of the rows of a binding table read to check them, and
    /// charges them until [`Elements::passed`].
    ///
    /// # Errors
    ///
    /// Those of the statement's memory and of its status check.
    fn passing(&mut self, bytes: u64) -> Result<(), Error> {
        let _ = bytes;
        Ok(())
    }
    /// Gives back `bytes` of [`Elements::passing`].
    fn passed(&mut self, bytes: u64) {
        let _ = bytes;
    }
}

/// No graph: no element conforms to a closed reference type.
struct NoElements;

impl Elements for NoElements {
    fn has_labels(&mut self, _: &Value, _: &BTreeSet<String>) -> Result<bool, Error> {
        Ok(false)
    }
    fn property_named(&mut self, _: &Value, _: &str) -> Result<Value, Error> {
        Ok(Value::Null)
    }
    fn ends(&mut self, _: &Value) -> Result<Option<(u64, u64, bool)>, Error> {
        Ok(None)
    }
}

/// `list` as the fields of a type: sorted by name.
///
/// # Errors
///
/// [`Invalid::Repeated`] for a name that occurs twice.
pub(crate) fn fields(mut list: Fields) -> Result<Fields, Invalid> {
    list.sort_by(|a, b| a.0.cmp(&b.0));
    match list.windows(2).find(|w| w[0].0 == w[1].0) {
        Some(w) => Err(Invalid::Repeated(w[0].0.clone())),
        None => Ok(list),
    }
}

impl From<TypeKind> for ValueType {
    /// The nullable type of `kind`, which is in normal form.
    fn from(kind: TypeKind) -> ValueType {
        ValueType {
            nullable: kind != TypeKind::Nothing,
            kind,
        }
    }
}

impl ValueType {
    /// `ANY`.
    pub(crate) const ANY: ValueType = ValueType {
        kind: TypeKind::Any,
        nullable: true,
    };

    /// The kind.
    pub(crate) fn kind(&self) -> &TypeKind {
        &self.kind
    }

    /// Whether NULL belongs to the type.
    pub(crate) fn is_nullable(&self) -> bool {
        self.nullable
    }

    /// The type `NOT NULL`; that of `NULL` is `NOTHING`.
    #[must_use]
    pub(crate) fn not_null(mut self) -> ValueType {
        if self.kind == TypeKind::Null {
            self.kind = TypeKind::Nothing;
        }
        self.nullable = false;
        self
    }

    /// The type with NULL; `NOTHING` becomes `NULL`.
    #[must_use]
    pub(crate) fn or_null(mut self) -> ValueType {
        if self.kind == TypeKind::Nothing {
            self.kind = TypeKind::Null;
        }
        self.nullable = true;
        self
    }

    /// The type of the values of `members`, in normal form (module
    /// documentation; Neo4j, "Type normalization"). It is also their common
    /// supertype (IW019): the member that encompasses the others, or their
    /// closed dynamic union.
    pub(crate) fn union(members: impl IntoIterator<Item = ValueType>) -> ValueType {
        let mut nullable = false;
        let mut flat: Vec<ValueType> = Vec::new();
        for m in members {
            nullable |= m.nullable;
            match m.kind {
                TypeKind::Union(inner) => flat.extend(inner),
                TypeKind::Nothing | TypeKind::Null => {}
                _ => flat.push(m.not_null()),
            }
        }
        flat.sort();
        flat.dedup();
        let mut kept: Vec<ValueType> = Vec::with_capacity(flat.len());
        for (i, t) in flat.iter().enumerate() {
            // Of two types that encompass each other, such as `CHAR(3)` and
            // `STRING(3, 3)`, the first stays.
            let absorbed = flat
                .iter()
                .enumerate()
                .any(|(j, o)| i != j && t.is_subtype_of(o) && (j < i || !o.is_subtype_of(t)));
            if !absorbed {
                kept.push(t.clone());
            }
        }
        let t = match kept.len() {
            0 => ValueType::from(TypeKind::Nothing),
            1 => kept.remove(0),
            _ => ValueType::from(TypeKind::Union(kept)).not_null(),
        };
        if nullable { t.or_null() } else { t }
    }

    /// Whether [`ValueType::contains`] can read an element: the type has a
    /// closed reference type.
    pub(crate) fn reads_content(&self) -> bool {
        match &self.kind {
            TypeKind::Node(t) => t.is_some(),
            TypeKind::Edge(t) => t.is_some(),
            TypeKind::List(t, _) => t.reads_content(),
            TypeKind::Union(ts) => ts.iter().any(ValueType::reads_content),
            TypeKind::Record(Some(fs)) | TypeKind::Table(fs) => {
                fs.iter().any(|(_, t)| t.reads_content())
            }
            _ => false,
        }
    }

    /// The type, if it nests no deeper than a type may.
    ///
    /// # Errors
    ///
    /// [`Invalid::TooDeep`].
    pub(crate) fn checked(self) -> Result<ValueType, Invalid> {
        if self.fits(MAX_DEPTH) {
            Ok(self)
        } else {
            Err(Invalid::TooDeep)
        }
    }

    /// Whether the type nests at most `levels` deep.
    fn fits(&self, levels: usize) -> bool {
        let Some(inner) = levels.checked_sub(1) else {
            return false;
        };
        let all = |fs: &Fields| fs.iter().all(|(_, t)| t.fits(inner));
        match &self.kind {
            TypeKind::List(t, _) => t.fits(inner),
            TypeKind::Union(ts) => ts.iter().all(|t| t.fits(inner)),
            TypeKind::Record(Some(fs)) | TypeKind::Table(fs) => all(fs),
            TypeKind::Node(Some(n)) => all(&n.props),
            TypeKind::Edge(Some(e)) => all(&e.edge.props) && all(&e.src.props) && all(&e.dst.props),
            TypeKind::Graph(Some(g)) => {
                g.nodes.iter().all(|n| all(&n.props)) && g.edges.iter().all(|e| all(&e.props))
            }
            _ => true,
        }
    }

    /// Whether a property can be declared with the type: every value of it
    /// is a property value (IV011) or NULL.
    pub(crate) fn is_property_type(&self) -> bool {
        match &self.kind {
            TypeKind::Graph(_)
            | TypeKind::Table(_)
            | TypeKind::Node(_)
            | TypeKind::Edge(_)
            | TypeKind::Record(_)
            | TypeKind::Path
            | TypeKind::Any => false,
            TypeKind::Union(ts) => ts.iter().all(ValueType::is_property_type),
            // A property holds a list of scalars of one type without NULL
            // (`exec::write`): the values tell, and `LIST<INT>` is the
            // common way to declare one.
            TypeKind::List(t, _) => match &t.kind {
                TypeKind::List(..) => false,
                TypeKind::Any => true,
                _ => t.is_property_type(),
            },
            _ => true,
        }
    }

    /// Whether every value of the type belongs to `o` too.
    pub(crate) fn is_subtype_of(&self, o: &ValueType) -> bool {
        use TypeKind as K;
        if self.kind == K::Nothing {
            return true;
        }
        if self.nullable && !o.nullable {
            return false;
        }
        match (&self.kind, &o.kind) {
            (K::Null, _) | (_, K::Any) => true,
            (K::Union(ts), _) => ts.iter().all(|t| t.is_subtype_of(o)),
            (_, K::Union(ts)) => {
                let bare = self.clone().not_null();
                ts.iter().any(|t| bare.is_subtype_of(t))
            }
            // A list that `LIST<PROPERTY VALUE>` or `LIST<INT>` describes
            // may hold NULL or values of several types, which a property
            // cannot.
            (K::List(t, _), K::Property) => {
                !t.nullable
                    && !matches!(t.kind, K::List(..) | K::Union(_) | K::Property | K::Any)
                    && t.is_property_type()
            }
            (_, K::Property) => self.is_property_type(),
            (K::String(a), K::String(b)) | (K::Bytes(a), K::Bytes(b)) => a.within(*b),
            (K::Int(a), K::Int(b)) => int_within(*a, *b),
            (K::Int(a), K::Decimal(b)) => {
                b.is_none_or(|b| int_digits(*a) <= b.precision.saturating_sub(b.scale))
            }
            (K::Decimal(_), K::Decimal(None)) => true,
            (K::Decimal(Some(a)), K::Decimal(Some(b))) => {
                a.scale <= b.scale
                    && a.precision.saturating_sub(a.scale) <= b.precision.saturating_sub(b.scale)
            }
            (K::Float(a), K::Float(b)) => a <= b,
            (K::YearToMonth | K::DayToSecond, K::Duration) => true,
            (K::List(a, m), K::List(b, n)) => m <= n && a.is_subtype_of(b),
            (K::Record(_), K::Record(None))
            | (K::Node(_), K::Node(None))
            | (K::Edge(_), K::Edge(None))
            | (K::Graph(_), K::Graph(None)) => true,
            (K::Graph(Some(a)), K::Graph(Some(b))) => a.same(b),
            (K::Record(Some(a)), K::Record(Some(b))) | (K::Table(a), K::Table(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((m, s), (n, t))| m == n && s.is_subtype_of(t))
            }
            (K::Node(Some(a)), K::Node(Some(b))) => a.is_subtype_of(b),
            (K::Edge(Some(a)), K::Edge(Some(b))) => {
                a.directed == b.directed
                    && a.edge.is_subtype_of(&b.edge)
                    && (a.src.is_subtype_of(&b.src) && a.dst.is_subtype_of(&b.dst)
                        || !a.directed
                            && a.src.is_subtype_of(&b.dst)
                            && a.dst.is_subtype_of(&b.src))
            }
            (a, b) => a == b,
        }
    }

    /// Whether `v`, a value that refers to no element, belongs to the type.
    /// A node or edge belongs to the open reference types alone.
    pub(crate) fn accepts(&self, v: &Value) -> bool {
        self.contains(v, &mut NoElements).unwrap_or(false)
    }

    /// Whether `v` belongs to the type.
    ///
    /// # Errors
    ///
    /// Those of `graph`.
    pub(crate) fn contains(&self, v: &Value, graph: &mut dyn Elements) -> Result<bool, Error> {
        use TypeKind as K;
        if matches!(v, Value::Null) {
            return Ok(self.nullable);
        }
        Ok(match (&self.kind, v) {
            (K::Any, _) => true,
            (K::Property, _) => is_property_value(v),
            (K::Union(ts), _) => {
                for t in ts {
                    if t.contains(v, graph)? {
                        return Ok(true);
                    }
                }
                false
            }
            (K::Bool, Value::Bool(_))
            | (K::Date, Value::Date(_))
            | (K::LocalTime, Value::LocalTime(_))
            | (K::ZonedTime, Value::ZonedTime(_))
            | (K::LocalDateTime, Value::LocalDateTime(_))
            | (K::ZonedDateTime, Value::ZonedDateTime(_))
            | (K::Duration, Value::Duration(_))
            | (K::Point, Value::Point(_))
            | (K::Path, Value::Path(_))
            | (K::Record(None), Value::Record(_))
            | (K::Node(None), Value::Node(_))
            | (K::Edge(None), Value::Edge(_)) => true,
            // The two GQL types are the durations of one half of the
            // components (rmp #451).
            (K::YearToMonth, Value::Duration(d)) => (d.days(), d.seconds(), d.nanos()) == (0, 0, 0),
            (K::DayToSecond, Value::Duration(d)) => d.months() == 0,
            (K::String(l), Value::String(s)) => {
                *l == Length::ANY || l.accepts(s.chars().count() as u64)
            }
            (K::Bytes(l), Value::Bytes(b)) => l.accepts(b.len() as u64),
            (K::Int(_) | K::Decimal(_) | K::Float(_), _) => number_belongs(&self.kind, v),
            (K::List(t, max), Value::List(items)) => {
                if items.len() as u64 > *max {
                    return Ok(false);
                }
                for x in items.iter() {
                    if !t.contains(x, graph)? {
                        return Ok(false);
                    }
                }
                true
            }
            (K::Record(Some(fs)), Value::Record(values)) => {
                if fs.len() != values.len() {
                    return Ok(false);
                }
                for (n, x) in values.iter() {
                    let Some(t) = field(fs, n) else {
                        return Ok(false);
                    };
                    if !t.contains(x, graph)? {
                        return Ok(false);
                    }
                }
                true
            }
            (K::Node(Some(t)), Value::Node(_)) => t.describes(v, graph)?,
            (K::Graph(None), Value::Graph(_)) => true,
            (K::Graph(Some(t)), Value::Graph(id)) => graph.graph_type(*id)?.is_some_and(|g| {
                ValueType::from(K::Graph(Some(Box::new(g))))
                    .is_subtype_of(&K::Graph(Some(t.clone())).into())
            }),
            (K::Table(fs), Value::Table(t)) => rows_belong(fs, t, graph)?,
            (K::Edge(Some(t)), Value::Edge(_)) => {
                if !t.edge.describes(v, graph)? {
                    return Ok(false);
                }
                let Some((a, b, directed)) = graph.ends(v)? else {
                    return Ok(false);
                };
                let (a, b) = (Value::Node(a), Value::Node(b));
                let mut joins = |a: &Value, b: &Value| -> Result<bool, Error> {
                    Ok(t.src.describes(a, graph)? && t.dst.describes(b, graph)?)
                };
                t.directed == directed && (joins(&a, &b)? || !directed && joins(&b, &a)?)
            }
            _ => false,
        })
    }
}

/// Whether `t` has the columns `fs`, and every value of a column has its
/// type.
fn rows_belong(
    fs: &Fields,
    t: &crate::sync::Arc<super::Table>,
    graph: &mut dyn Elements,
) -> Result<bool, Error> {
    let columns: Option<Vec<&ValueType>> = t.columns().iter().map(|c| field(fs, c)).collect();
    let Some(columns) = columns.filter(|c| c.len() == fs.len()) else {
        return Ok(false);
    };
    if columns
        .iter()
        .all(|t| t.nullable && matches!(t.kind, TypeKind::Any))
    {
        return Ok(true);
    }
    let mut rows = super::table::Reader::new(t.clone());
    let mut long = 0;
    let mut check = |graph: &mut dyn Elements| -> Result<bool, Error> {
        while let Some(rec) = rows.next(&mut |n| {
            long += n;
            graph.passing(n)
        })? {
            let built = super::record::row_built(rec).map_or(0, |b| b.bytes + 2 * b.copied);
            graph.passing(built)?;
            let row = super::record::decode_row(rec).ok_or_else(|| {
                crate::storage::error::Error::Corruption(
                    "a row of a binding table does not decode".into(),
                )
            })?;
            for (v, t) in row.iter().zip(&columns) {
                if !t.contains(v, graph)? {
                    graph.passed(built);
                    return Ok(false);
                }
            }
            drop(row);
            graph.passed(built);
        }
        Ok(true)
    };
    let r = check(graph);
    graph.passed(long);
    r
}

/// The type of the field `name` of `fs`.
pub(crate) fn field<'a>(fs: &'a Fields, name: &str) -> Option<&'a ValueType> {
    fs.binary_search_by(|(n, _)| n.as_str().cmp(name))
        .ok()
        .map(|i| &fs[i].1)
}

impl ElementType {
    fn is_subtype_of(&self, o: &ElementType) -> bool {
        o.labels.is_subset(&self.labels)
            && o.props.iter().all(|(n, t)| match field(&self.props, n) {
                Some(s) => s.is_subtype_of(t),
                // A property the type does not name can have any value.
                None => ValueType::from(TypeKind::Property).is_subtype_of(t),
            })
    }

    /// Whether the type describes the node or edge `el` (module
    /// documentation).
    ///
    /// # Errors
    ///
    /// Those of `graph`.
    pub(crate) fn describes(&self, el: &Value, graph: &mut dyn Elements) -> Result<bool, Error> {
        if !graph.has_labels(el, &self.labels)? {
            return Ok(false);
        }
        for (n, t) in &self.props {
            let v = graph.property_named(el, n)?;
            if !t.contains(&v, graph)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Whether a property can hold `v` (IV011): a scalar, or a list of scalars
/// of one type.
fn is_property_value(v: &Value) -> bool {
    lexical::is_property_value(v)
        && match v {
            Value::List(l) => l.iter().all(|x| same_kind(x, &l[0])),
            _ => true,
        }
}

/// Whether the number `v` belongs to the numeric type `k`. A decimal belongs
/// to the decimal types alone, an integer to them and the integer types.
fn number_belongs(k: &TypeKind, v: &Value) -> bool {
    match (k, v) {
        (TypeKind::Int(t), Value::Int(i)) => {
            let i = i128::from(*i);
            let width = u32::from(t.bits);
            let in_width = match t.signed {
                true => {
                    width >= 128 || (-(1i128 << (width - 1))..1i128 << (width - 1)).contains(&i)
                }
                false => i >= 0 && (width >= 127 || i < 1i128 << width),
            };
            in_width && t.precision.is_none_or(|p| fits_digits(i, p))
        }
        (TypeKind::Decimal(t), Value::Int(i)) => {
            t.is_none_or(|t| fits_digits(i128::from(*i), t.precision.saturating_sub(t.scale)))
        }
        (TypeKind::Float(bits), Value::Float(f)) => float_fits(*f, *bits),
        (k, Value::Numeric(n)) => match (k, &n.0) {
            // Outside INT64, so of 65 bits or more with the sign.
            (TypeKind::Int(t), Num::Int(n)) => {
                let width = u64::from(t.bits);
                let magnitude = n.magnitude();
                let bits = magnitude.bits();
                let in_width = match (t.signed, n.sign()) {
                    (false, Sign::Minus) => false,
                    (false, _) => bits <= width,
                    (true, Sign::Minus) => {
                        bits < width
                            || bits == width && magnitude.trailing_zeros() == Some(width - 1)
                    }
                    (true, _) => bits < width,
                };
                in_width && t.precision.is_none_or(|p| big_fits_digits(n, p))
            }
            (TypeKind::Decimal(t), Num::Int(n)) => big_fits_digits(
                n,
                t.map_or(MAX_DIGITS, |t| t.precision.saturating_sub(t.scale)),
            ),
            (TypeKind::Decimal(t), Num::Decimal(d)) => {
                t.is_none_or(|t| d.conforms(t.precision, t.scale))
            }
            (TypeKind::Float(128), Num::Float(w)) => w.fits(Format::B128),
            (TypeKind::Float(bits), Num::Float(_)) => *bits == 256,
            _ => false,
        },
        _ => false,
    }
}

/// [`fits_digits`] of an integer of any size.
fn big_fits_digits(n: &BigInt, digits: u16) -> bool {
    n.magnitude() < pow10(u32::from(digits)).magnitude()
}

/// Whether `n` has at most `digits` decimal digits.
fn fits_digits(n: i128, digits: u16) -> bool {
    match 10i128.checked_pow(u32::from(digits)) {
        Some(limit) => -limit < n && n < limit,
        // Every `i128` has fewer.
        None => true,
    }
}

/// Whether a binary floating point type of `bits` holds `f` exactly.
fn float_fits(f: f64, bits: u16) -> bool {
    if bits >= 64 || !f.is_finite() || f == 0.0 {
        return true;
    }
    if bits == 32 {
        return f64::from(f as f32) == f;
    }
    // binary16: 11 significant bits, exponents -14 to 15.
    let exponent = ((f.to_bits() >> 52) & 0x7FF) as i32 - 1023;
    let ulp = 2f64.powi(exponent.max(-14) - 10);
    exponent <= 15 && (f / ulp).fract() == 0.0
}

/// The most decimal digits a value of `t` has.
fn int_digits(t: IntType) -> u16 {
    // floor(bits × log10 2) + 1, of the bits without the sign.
    let bits = u32::from(t.bits) - u32::from(t.signed);
    let digits = (bits * 30_103 / 100_000 + 1) as u16;
    t.precision.map_or(digits, |p| p.min(digits))
}

/// Whether every value of `a` is one of `b`.
fn int_within(a: IntType, b: IntType) -> bool {
    let bits = |t: IntType| t.bits - u16::from(t.signed);
    // A precision makes the range smaller than the width does.
    let in_width = bits(a) <= bits(b)
        || a.precision
            .is_some_and(|p| u32::from(p) * 100_000 <= u32::from(bits(b)) * 30_103);
    in_width && (b.signed || !a.signed) && b.precision.is_none_or(|p| int_digits(a) <= p)
}

// The text (module documentation).

/// `name` as an identifier: bare if it can be, else delimited.
struct Ident<'a>(&'a str);

impl fmt::Display for Ident<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if crate::query::lexer::is_regular_identifier(self.0) {
            return f.write_str(self.0);
        }
        let mut quoted = String::new();
        lexical::quote(self.0, '"', &mut quoted);
        f.write_str(&quoted)
    }
}

/// `{a INT, b STRING}`.
fn write_fields(f: &mut fmt::Formatter<'_>, fs: &Fields) -> fmt::Result {
    f.write_str("{")?;
    for (i, (n, t)) in fs.iter().enumerate() {
        let comma = if i == 0 { "" } else { ", " };
        write!(f, "{comma}{} {t}", Ident(n))?;
    }
    f.write_str("}")
}

/// `:A&B {x INT}`.
fn write_filler<'a>(
    f: &mut fmt::Formatter<'_>,
    labels: impl Iterator<Item = &'a String>,
    props: &Fields,
) -> fmt::Result {
    let mut sep = ":";
    let mut any = false;
    for l in labels {
        write!(f, "{sep}{}", Ident(l))?;
        (sep, any) = ("&", true);
    }
    if !props.is_empty() {
        f.write_str(if any { " " } else { "" })?;
        write_fields(f, props)?;
    }
    Ok(())
}

impl fmt::Display for ElementType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_filler(f, self.labels.iter(), &self.props)
    }
}

/// The specification of `g`: `{(:A {x INT}), (:A)-[:R]->(:B)}`.
fn write_graph(f: &mut fmt::Formatter<'_>, g: &GraphType) -> fmt::Result {
    f.write_str("{")?;
    let mut sep = "";
    for n in &g.nodes {
        f.write_str(sep)?;
        if let Some(name) = &n.name {
            write!(f, "NODE TYPE {} ", Ident(name))?;
        }
        f.write_str("(")?;
        write_node(f, n, true)?;
        f.write_str(")")?;
        sep = ", ";
    }
    for e in &g.edges {
        f.write_str(sep)?;
        if let Some(name) = &e.name {
            write!(f, "EDGE TYPE {} ", Ident(name))?;
        }
        write_end(f, g, e.src)?;
        f.write_str(if e.directed { "-[" } else { "~[" })?;
        if e.implied.is_empty() {
            write_filler(f, std::iter::once(&e.label), &e.props)?;
        } else {
            write!(f, ":{} => ", Ident(&e.label))?;
            write_filler(f, e.implied.iter(), &e.props)?;
        }
        f.write_str(if e.directed { "]->" } else { "]~" })?;
        write_end(f, g, e.dst)?;
        sep = ", ";
    }
    f.write_str("}")
}

/// The text that a graph type definition has in GQL, its element types in the
/// order they are stored in; [`GraphType::normal`] sorts them.
impl fmt::Display for GraphType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_graph(f, self)
    }
}

/// The filler of the node type `n`: `:A => :B {x INT}`, or `:A&B {x INT}`
/// when its key label set is its whole label set.
fn write_node(f: &mut fmt::Formatter<'_>, n: &NodeType, props: bool) -> fmt::Result {
    let none = Vec::new();
    let props = if props { &n.props } else { &none };
    if n.key == n.labels {
        return write_filler(f, n.labels.iter(), props);
    }
    write_filler(f, n.key.iter(), &none)?;
    f.write_str(" => ")?;
    write_filler(f, n.labels.difference(&n.key), props)
}

/// The end of an edge type of `g` that is its node type `i`: the name of
/// that type, else its labels, with its properties when another node type
/// has these labels.
fn write_end(f: &mut fmt::Formatter<'_>, g: &GraphType, i: usize) -> fmt::Result {
    let n = &g.nodes[i];
    f.write_str("(")?;
    // A name is an alias here, which is a regular identifier.
    match &n.name {
        Some(name) if crate::query::lexer::is_regular_identifier(name) => f.write_str(name)?,
        _ => {
            let twins = g
                .nodes
                .iter()
                .filter(|o| o.key == n.key && o.labels == n.labels);
            write_node(f, n, twins.count() > 1)?;
        }
    }
    f.write_str(")")
}

/// A string type: `names` are those of a variable and of a fixed length.
fn write_length(f: &mut fmt::Formatter<'_>, names: [&str; 2], l: Length) -> fmt::Result {
    match (l.fixed, l.min, l.max) {
        (true, n, _) => write!(f, "{}({n})", names[1]),
        (false, 0, UNBOUNDED) => f.write_str(names[0]),
        (false, 0, max) => write!(f, "{}({max})", names[0]),
        (false, min, max) => write!(f, "{}({min}, {max})", names[0]),
    }
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use TypeKind as K;
        match &self.kind {
            K::Nothing => return f.write_str("NOTHING"),
            K::Null => return f.write_str("NULL"),
            // Its members carry the nullability: a union has no `NOT NULL`
            // of its own (`GQL.g4` `closedDynamicUnionType`).
            K::Union(ts) => {
                for (i, t) in ts.iter().enumerate() {
                    f.write_str(if i == 0 { "" } else { " | " })?;
                    if self.nullable {
                        write!(f, "{}", t.clone().or_null())?;
                    } else {
                        write!(f, "{t}")?;
                    }
                }
                return Ok(());
            }
            K::Bool => f.write_str("BOOL")?,
            K::String(l) => write_length(f, ["STRING", "CHAR"], *l)?,
            K::Bytes(l) => write_length(f, ["BYTES", "BINARY"], *l)?,
            K::Int(t) => {
                f.write_str(if t.signed { "INT" } else { "UINT" })?;
                match t.precision {
                    Some(p) => write!(f, "({p})")?,
                    None if t.signed && t.bits == 64 => {}
                    None => write!(f, "{}", t.bits)?,
                }
            }
            K::Decimal(None) => f.write_str("DECIMAL")?,
            K::Decimal(Some(t)) => write!(f, "DECIMAL({}, {})", t.precision, t.scale)?,
            K::Float(64) => f.write_str("FLOAT")?,
            K::Float(bits) => write!(f, "FLOAT{bits}")?,
            K::Date => f.write_str("DATE")?,
            K::LocalTime => f.write_str("LOCAL TIME")?,
            K::ZonedTime => f.write_str("ZONED TIME")?,
            K::LocalDateTime => f.write_str("LOCAL DATETIME")?,
            K::ZonedDateTime => f.write_str("ZONED DATETIME")?,
            K::YearToMonth => f.write_str("DURATION(YEAR TO MONTH)")?,
            K::DayToSecond => f.write_str("DURATION(DAY TO SECOND)")?,
            K::Duration => f.write_str("DURATION")?,
            K::Point => f.write_str("POINT")?,
            K::Graph(None) => f.write_str("ANY GRAPH")?,
            K::Graph(Some(g)) => {
                f.write_str("GRAPH ")?;
                write_graph(f, g)?;
            }
            K::Table(fs) => {
                f.write_str("TABLE ")?;
                write_fields(f, fs)?;
            }
            K::Node(None) => f.write_str("NODE")?,
            K::Node(Some(n)) => write!(f, "({n})")?,
            K::Edge(None) => f.write_str("EDGE")?,
            K::Edge(Some(e)) if e.directed => write!(f, "({})-[{}]->({})", e.src, e.edge, e.dst)?,
            K::Edge(Some(e)) => write!(f, "({})~[{}]~({})", e.src, e.edge, e.dst)?,
            K::Record(None) => f.write_str("RECORD")?,
            K::Record(Some(fs)) => {
                f.write_str("RECORD ")?;
                write_fields(f, fs)?;
            }
            K::List(t, max) => {
                write!(f, "LIST<{t}>")?;
                if *max != UNBOUNDED {
                    write!(f, "[{max}]")?;
                }
            }
            K::Path => f.write_str("PATH")?,
            K::Property => f.write_str("PROPERTY VALUE")?,
            K::Any => f.write_str("ANY")?,
        }
        if self.nullable {
            Ok(())
        } else {
            f.write_str(" NOT NULL")
        }
    }
}

// The binary form (storage format version 5, rmp #556): a tag byte, whose
// highest bit is NOT NULL, then what the kind declares. Counts, lengths and
// widths are LEB128 varints, an absent maximum is 2^64 - 1, a name is its
// length and its UTF-8 bytes. The tags 1 to 12 are the whole form of
// 0.1.0, and their bytes are the same.

const NOT_NULL: u8 = 0x80;

/// The kinds that a tag alone describes.
static PLAIN: [(u8, TypeKind); 20] = [
    (1, TypeKind::Bool),
    (
        2,
        TypeKind::Int(IntType {
            signed: true,
            bits: 64,
            precision: None,
        }),
    ),
    (3, TypeKind::Float(64)),
    (4, TypeKind::String(Length::ANY)),
    (5, TypeKind::Date),
    (6, TypeKind::LocalTime),
    (7, TypeKind::ZonedTime),
    (8, TypeKind::LocalDateTime),
    (9, TypeKind::ZonedDateTime),
    (10, TypeKind::YearToMonth),
    (11, TypeKind::DayToSecond),
    (12, TypeKind::Duration),
    (13, TypeKind::Bytes(Length::ANY)),
    (14, TypeKind::Point),
    (15, TypeKind::Null),
    (16, TypeKind::Nothing),
    (17, TypeKind::Path),
    (18, TypeKind::Property),
    (19, TypeKind::Any),
    (20, TypeKind::Decimal(None)),
];
/// The last tag of the form of 0.1.0.
const LAST_OLD: u8 = 12;
const INT: u8 = 32;
const DECIMAL: u8 = 33;
const FLOAT: u8 = 34;
const STRING: u8 = 35;
const BYTES: u8 = 36;
const LIST: u8 = 37;
const RECORD: u8 = 38;
const ANY_RECORD: u8 = 39;
const UNION: u8 = 40;
const NODE: u8 = 41;
const ANY_NODE: u8 = 42;
const EDGE: u8 = 43;
const ANY_EDGE: u8 = 44;
const GRAPH: u8 = 45;
const ANY_GRAPH: u8 = 46;
const TABLE: u8 = 47;

fn put_fields(out: &mut Vec<u8>, fs: &Fields) {
    varint(out, fs.len() as u64);
    for (n, t) in fs {
        string(out, n);
        t.encode(out);
    }
}

fn put_element(out: &mut Vec<u8>, t: &ElementType) {
    varint(out, t.labels.len() as u64);
    for l in &t.labels {
        string(out, l);
    }
    put_fields(out, &t.props);
}

/// Reads [`put_fields`]'s bytes.
fn read_fields(r: &mut Reader<'_>, depth: usize) -> Option<Fields> {
    let mut fs = Fields::new();
    for _ in 0..r.varint()? {
        let n = r.string()?;
        fs.push((n, ValueType::decode_at(r, depth)?));
    }
    fields(fs).ok()
}

fn read_element(r: &mut Reader<'_>, depth: usize) -> Option<ElementType> {
    let mut labels = BTreeSet::new();
    for _ in 0..r.varint()? {
        labels.insert(r.string()?);
    }
    Some(ElementType {
        labels,
        props: read_fields(r, depth)?,
    })
}

fn read_length(r: &mut Reader<'_>) -> Option<Length> {
    let fixed = match r.byte()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let (min, max) = (r.varint()?, r.varint()?);
    let valid = min <= MAX_LENGTH && is_maximum(max) && min <= max && (!fixed || min == max);
    valid.then_some(Length { min, max, fixed })
}

/// Whether a type can declare the maximum `n`. The arithmetic on lengths and
/// precisions relies on their limits, so no reader accepts others.
fn is_maximum(n: u64) -> bool {
    n <= MAX_LENGTH || n == UNBOUNDED
}

fn read_u16(r: &mut Reader<'_>) -> Option<u16> {
    u16::try_from(r.varint()?).ok()
}

impl ValueType {
    /// Whether the form of 0.1.0 has the type.
    pub(crate) fn is_in_first_form(&self) -> bool {
        self.nullable
            && PLAIN
                .iter()
                .any(|(tag, k)| *tag <= LAST_OLD && *k == self.kind)
    }

    /// Appends the binary form.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        use TypeKind as K;
        let flag = if self.nullable { 0 } else { NOT_NULL };
        if let Some((tag, _)) = PLAIN.iter().find(|(_, k)| *k == self.kind) {
            out.push(tag | flag);
            return;
        }
        let length = |out: &mut Vec<u8>, tag: u8, l: &Length| {
            out.extend([tag | flag, u8::from(l.fixed)]);
            varint(out, l.min);
            varint(out, l.max);
        };
        match &self.kind {
            K::Int(t) => {
                out.extend([INT | flag, u8::from(t.signed)]);
                varint(out, u64::from(t.bits));
                // 0 without a precision, which is 1 or more.
                varint(out, u64::from(t.precision.unwrap_or(0)));
            }
            K::Decimal(Some(t)) => {
                out.push(DECIMAL | flag);
                varint(out, u64::from(t.precision));
                varint(out, u64::from(t.scale));
            }
            K::Float(bits) => {
                out.push(FLOAT | flag);
                varint(out, u64::from(*bits));
            }
            K::String(l) => length(out, STRING, l),
            K::Bytes(l) => length(out, BYTES, l),
            K::List(t, max) => {
                out.push(LIST | flag);
                varint(out, *max);
                t.encode(out);
            }
            K::Record(None) => out.push(ANY_RECORD | flag),
            K::Record(Some(fs)) => {
                out.push(RECORD | flag);
                put_fields(out, fs);
            }
            K::Table(fs) => {
                out.push(TABLE | flag);
                put_fields(out, fs);
            }
            K::Union(ts) => {
                out.push(UNION | flag);
                varint(out, ts.len() as u64);
                for t in ts {
                    t.encode(out);
                }
            }
            K::Node(None) => out.push(ANY_NODE | flag),
            K::Node(Some(t)) => {
                out.push(NODE | flag);
                put_element(out, t);
            }
            K::Edge(None) => out.push(ANY_EDGE | flag),
            K::Edge(Some(t)) => {
                out.extend([EDGE | flag, u8::from(t.directed)]);
                put_element(out, &t.edge);
                put_element(out, &t.src);
                put_element(out, &t.dst);
            }
            K::Graph(None) => out.push(ANY_GRAPH | flag),
            K::Graph(Some(g)) => {
                out.push(GRAPH | flag);
                let b = g.encode();
                varint(out, b.len() as u64);
                out.extend_from_slice(&b);
            }
            // The kinds of `PLAIN`.
            K::Nothing
            | K::Null
            | K::Bool
            | K::Decimal(None)
            | K::Date
            | K::LocalTime
            | K::ZonedTime
            | K::LocalDateTime
            | K::ZonedDateTime
            | K::YearToMonth
            | K::DayToSecond
            | K::Duration
            | K::Point
            | K::Path
            | K::Property
            | K::Any => unreachable!("written as a tag"),
        }
    }

    /// Reads one type that may nest `depth` deep; `None` if it is malformed
    /// or nests deeper.
    pub(crate) fn decode_at(r: &mut Reader<'_>, depth: usize) -> Option<ValueType> {
        use TypeKind as K;
        let depth = depth.checked_sub(1)?;
        let b = r.byte()?;
        let tag = b & !NOT_NULL;
        let kind = match tag {
            INT => {
                let signed = match r.byte()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let bits = read_u16(r)?;
                let precision = Some(read_u16(r)?).filter(|p| *p != 0);
                if !matches!(bits, 8 | 16 | 32 | 64 | 128 | 256)
                    || precision.is_some_and(|p| p > max_int_digits(signed))
                {
                    return None;
                }
                K::Int(IntType {
                    signed,
                    bits,
                    precision,
                })
            }
            DECIMAL => {
                let (precision, scale) = (read_u16(r)?, read_u16(r)?);
                if !(1..=MAX_DIGITS).contains(&precision) || scale > precision {
                    return None;
                }
                K::Decimal(Some(DecimalType { precision, scale }))
            }
            FLOAT => match read_u16(r)? {
                bits @ (16 | 32 | 64 | 128 | 256) => K::Float(bits),
                _ => return None,
            },
            STRING => K::String(read_length(r)?),
            BYTES => K::Bytes(read_length(r)?),
            LIST => {
                let max = r.varint()?;
                if !is_maximum(max) {
                    return None;
                }
                K::List(Box::new(ValueType::decode_at(r, depth)?), max)
            }
            ANY_RECORD => K::Record(None),
            RECORD => K::Record(Some(read_fields(r, depth)?)),
            TABLE => K::Table(read_fields(r, depth)?),
            UNION => {
                let mut ts = Vec::new();
                for _ in 0..r.varint()? {
                    ts.push(ValueType::decode_at(r, depth)?);
                }
                match ValueType::union(ts.iter().cloned()).kind {
                    K::Union(u) if u == ts => K::Union(u),
                    _ => return None,
                }
            }
            ANY_NODE => K::Node(None),
            NODE => K::Node(Some(Box::new(read_element(r, depth)?))),
            ANY_EDGE => K::Edge(None),
            EDGE => {
                let directed = match r.byte()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                K::Edge(Some(Box::new(EdgeRefType {
                    directed,
                    edge: read_element(r, depth)?,
                    src: read_element(r, depth)?,
                    dst: read_element(r, depth)?,
                })))
            }
            ANY_GRAPH => K::Graph(None),
            GRAPH => {
                let n = usize::try_from(r.varint()?).ok()?;
                K::Graph(Some(Box::new(GraphType::decode_at(r.take(n)?, depth)?)))
            }
            _ => PLAIN.iter().find(|(t, _)| *t == tag)?.1.clone(),
        };
        let t = ValueType {
            kind,
            nullable: b & NOT_NULL == 0,
        };
        // `NOTHING` is never nullable, and `NULL` always.
        match (&t.kind, t.nullable) {
            (K::Nothing, true) | (K::Null, false) => None,
            _ => Some(t),
        }
    }
}
