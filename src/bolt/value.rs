//! Values and PackStream structures (TS-22 Values).
//!
//! [`encode`] writes a [`Value`] and never converts one with loss: what the
//! version cannot carry is an `UnsupportedType` from 6.0 and an error
//! before (FR-BOLT-005). [`Reader::data`] reads any value a server sends,
//! as [`Data`]; [`Reader::parameter`] reads one a client sends, which must
//! be a [`Value`].
//!
//! Structures: <https://neo4j.com/docs/bolt/current/bolt/structure-semantics/>,
//! read 2026-12-24, and the bytes of Neo4j 2026.09.0 (rmp #509).

use std::collections::HashMap;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{Span, Timestamp};

use super::Component;
use super::packstream::{self as ps, Item, Reader};
use super::{Version, WireError};
use crate::sync::Arc;
use crate::types::limits;
use crate::types::{
    IsoDuration, Point, Srid, Value, ZonedDateTime, ZonedTime, nanos_of_day, temporal,
};

const NODE: u8 = 0x4E;
const RELATIONSHIP: u8 = 0x52;
const UNBOUND_RELATIONSHIP: u8 = 0x72;
const PATH: u8 = 0x50;
const DATE: u8 = 0x44;
const TIME: u8 = 0x54;
const LOCAL_TIME: u8 = 0x74;
const DATE_TIME: u8 = 0x49;
const DATE_TIME_ZONE_ID: u8 = 0x69;
const LOCAL_DATE_TIME: u8 = 0x64;
const DURATION: u8 = 0x45;
const POINT_2D: u8 = 0x58;
const POINT_3D: u8 = 0x59;
const VECTOR: u8 = 0x56;
const UNSUPPORTED: u8 = 0x3F;

const SECOND: i64 = 1_000_000_000;
const DAY: i64 = 86_400;
const EPOCH: Date = Date::constant(1970, 1, 1);

/// The content of the nodes and edges that a batch of rows returns, which
/// the endpoint read from the statement's transaction.
pub(crate) trait Contents {
    /// The node `id`, `None` when it is deleted.
    fn node(&self, id: u64) -> Option<NodeContent<'_>>;
    /// The edge `id`, `None` when it is deleted.
    fn edge(&self, id: u64) -> Option<EdgeContent<'_>>;
}

/// What a `Node` structure holds besides the identifiers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NodeContent<'a> {
    pub(crate) labels: &'a [Arc<str>],
    pub(crate) properties: &'a [(Arc<str>, Value)],
}

/// What a `Relationship` structure holds besides the identifiers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EdgeContent<'a> {
    pub(crate) kind: &'a str,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) properties: &'a [(Arc<str>, Value)],
}

/// Appends `v` for a connection of `version`, with the elements it names
/// read from `contents`. A parameter has none: a graph element in it is an
/// error, since it cannot be a parameter, and so is a value that only an
/// `UnsupportedType` could stand for.
///
/// `max` is the most bytes that `v` may append. A value holds an element by
/// its identifier and a shared part once, and the message holds the content
/// at each occurrence, so a small value can be a very large message.
///
/// # Errors
///
/// [`WireError::Unsendable`] for a value that the version cannot carry,
/// [`WireError::TooLarge`] for one of more than `max` bytes; `out` is then
/// as before the call.
pub(crate) fn encode(
    out: &mut Vec<u8>,
    v: &Value,
    version: Version,
    contents: Option<&dyn Contents>,
    max: usize,
) -> Result<(), WireError> {
    let start = out.len();
    let done = Encoder {
        end: start.saturating_add(max),
        out,
        version,
        contents,
    }
    .value(v);
    if done.is_err() {
        out.truncate(start);
    }
    done
}

struct Encoder<'a> {
    out: &'a mut Vec<u8>,
    /// The length that `out` may reach.
    end: usize,
    version: Version,
    contents: Option<&'a dyn Contents>,
}

impl<'a> Encoder<'a> {
    fn contents(&self) -> Result<&'a dyn Contents, WireError> {
        self.contents
            .ok_or(WireError::Unsendable("a graph element as a parameter"))
    }

    /// Checks that `n` more bytes fit, before something that takes at least
    /// as many is written. Heads and numbers, of a few bytes, are written
    /// first and checked with what follows them.
    fn fits(&self, n: usize) -> Result<(), WireError> {
        if n > self
            .end
            .checked_sub(self.out.len())
            .ok_or(WireError::TooLarge)?
        {
            return Err(WireError::TooLarge);
        }
        Ok(())
    }

    fn string(&mut self, s: &str) -> Result<(), WireError> {
        self.fits(s.len())?;
        ps::string(self.out, s)
    }

    /// The head of a list, whose `n` elements take at least a byte each.
    fn list(&mut self, n: usize) -> Result<(), WireError> {
        self.fits(n)?;
        ps::list(self.out, n)
    }

    fn ints(&mut self, tag: u8, fields: &[i64]) {
        ps::structure(self.out, tag, fields.len() as u8);
        for &f in fields {
            ps::int(self.out, f);
        }
    }

    fn value(&mut self, v: &Value) -> Result<(), WireError> {
        match v {
            Value::Null => ps::null(self.out),
            Value::Bool(b) => ps::bool(self.out, *b),
            Value::Int(i) => ps::int(self.out, *i),
            Value::Float(f) => ps::float(self.out, *f),
            Value::Numeric(n) => {
                let (name, what) = if n.is_integer() {
                    ("INTEGER", "an integer outside the 64-bit range")
                } else if n.is_float() {
                    ("FLOAT", "a float that 64 bits do not hold")
                } else {
                    ("DECIMAL", "a decimal")
                };
                self.unsupported(name, what)?;
            }
            Value::String(s) => self.string(s)?,
            Value::Bytes(b) => {
                self.fits(b.len())?;
                ps::bytes(self.out, b)?;
            }
            Value::List(l) => {
                self.list(l.len())?;
                for x in l.iter() {
                    self.value(x)?;
                }
            }
            Value::Record(r) => self.fields(r)?,
            Value::Node(id) => {
                let content = self.contents()?.node(*id);
                self.node(*id, content)?;
            }
            Value::Edge(id) => {
                let content = self.contents()?.edge(*id);
                self.edge(*id, content)?;
            }
            Value::Path(p) => self.path(p)?,
            Value::Date(d) => self.ints(DATE, &[days(*d)]),
            Value::LocalTime(t) => self.ints(LOCAL_TIME, &[nanos_of_day(*t)]),
            Value::ZonedTime(z) => {
                self.ints(TIME, &[nanos_of_day(z.time), i64::from(z.offset)]);
            }
            Value::LocalDateTime(dt) => {
                let nanos = nanos_of_day(dt.time());
                let seconds = days(dt.date()) * DAY + nanos / SECOND;
                self.ints(LOCAL_DATE_TIME, &[seconds, nanos % SECOND]);
            }
            Value::ZonedDateTime(z) => self.zoned(z)?,
            Value::Duration(d) => self.ints(
                DURATION,
                &[d.months(), d.days(), d.seconds(), i64::from(d.nanos())],
            ),
            Value::Graph(_) => self.unsupported("GRAPH", "a graph reference")?,
            Value::Table(_) => self.unsupported("BINDING TABLE", "a binding table")?,
            Value::Point(p) => {
                let (tag, c) = match p.srid() {
                    Srid::Cartesian2D | Srid::Wgs84_2D => (POINT_2D, p.coords()),
                    Srid::Cartesian3D | Srid::Wgs84_3D => (POINT_3D, p.coords()),
                };
                ps::structure(self.out, tag, 1 + c.len() as u8);
                ps::int(self.out, i64::from(p.srid().code()));
                for &x in c {
                    ps::float(self.out, x);
                }
            }
        }
        self.fits(0)
    }

    /// A value `what` of type `name`, which no version of Bolt carries: the
    /// structure that says so, or an error where the version has none and in a
    /// parameter, since a server takes that structure for no value.
    fn unsupported(&mut self, name: &str, what: &'static str) -> Result<(), WireError> {
        if !self.version.has_vector() || self.contents.is_none() {
            return Err(WireError::Unsendable(what));
        }
        ps::structure(self.out, UNSUPPORTED, 4);
        self.string(name)?;
        // No version can carry it.
        ps::int(self.out, 255);
        ps::int(self.out, 255);
        ps::map(self.out, 1)?;
        self.string("message")?;
        self.string(what)
    }

    fn zoned(&mut self, z: &ZonedDateTime) -> Result<(), WireError> {
        if z.kept.is_some() {
            // `DateTimeZoneId` has no offset, so the receiver would compute
            // another one and hold another value.
            return self.unsupported(
                "ZONED DATETIME",
                "a zoned date-time whose stored offset is not its zone's",
            );
        }
        let (seconds, nanos) = instant(z.zoned.timestamp());
        if let Some(name) = z.zone_name() {
            ps::structure(self.out, DATE_TIME_ZONE_ID, 3);
            ps::int(self.out, seconds);
            ps::int(self.out, nanos);
            self.string(name)
        } else {
            let offset = i64::from(z.zoned.offset().seconds());
            self.ints(DATE_TIME, &[seconds, nanos, offset]);
            Ok(())
        }
    }

    fn fields(&mut self, r: &[(Arc<str>, Value)]) -> Result<(), WireError> {
        self.fits(r.len().saturating_mul(2))?;
        ps::map(self.out, r.len())?;
        for (name, v) in r {
            self.string(name)?;
            self.value(v)?;
        }
        Ok(())
    }

    fn element_id(&mut self, id: u64) -> Result<(), WireError> {
        self.string(&id.to_string())
    }

    fn node(&mut self, id: u64, content: Option<NodeContent<'_>>) -> Result<(), WireError> {
        let NodeContent { labels, properties } = content.unwrap_or(NodeContent {
            labels: &[],
            properties: &[],
        });
        ps::structure(self.out, NODE, 4);
        ps::int(self.out, id.cast_signed());
        self.list(labels.len())?;
        for l in labels {
            self.string(l)?;
        }
        self.fields(properties)?;
        self.element_id(id)
    }

    fn edge(&mut self, id: u64, content: Option<EdgeContent<'_>>) -> Result<(), WireError> {
        ps::structure(self.out, RELATIONSHIP, 8);
        ps::int(self.out, id.cast_signed());
        let ends = content.map(|c| (c.start, c.end));
        ps::int(self.out, ends.map_or(-1, |e| e.0.cast_signed()));
        ps::int(self.out, ends.map_or(-1, |e| e.1.cast_signed()));
        self.kind_and_fields(content)?;
        self.element_id(id)?;
        if let Some((start, end)) = ends {
            self.element_id(start)?;
            self.element_id(end)
        } else {
            self.string("")?;
            self.string("")
        }
    }

    fn kind_and_fields(&mut self, content: Option<EdgeContent<'_>>) -> Result<(), WireError> {
        self.string(content.map_or("", |c| c.kind))?;
        self.fields(content.map_or(&[], |c| c.properties))
    }

    /// `[node, edge, node, ...]` as the distinct nodes, the distinct edges,
    /// and for each step the index of its edge, from 1 and negative
    /// against its direction, and the index of its node, from 0.
    fn path(&mut self, p: &[u64]) -> Result<(), WireError> {
        fn distinct(ids: impl Iterator<Item = u64>) -> (Vec<u64>, HashMap<u64, i64>) {
            let (mut order, mut at) = (Vec::new(), HashMap::new());
            for id in ids {
                at.entry(id).or_insert_with(|| {
                    order.push(id);
                    order.len() as i64 - 1
                });
            }
            (order, at)
        }
        let contents = self.contents()?;
        // The steps alone take two bytes each: checked before the elements
        // are indexed.
        self.fits(p.len())?;
        let (nodes, node_at) = distinct(p.iter().copied().step_by(2));
        let (edges, edge_at) = distinct(p.iter().copied().skip(1).step_by(2));
        ps::structure(self.out, PATH, 3);
        self.list(nodes.len())?;
        for &id in &nodes {
            self.node(id, contents.node(id))?;
        }
        self.list(edges.len())?;
        for &id in &edges {
            ps::structure(self.out, UNBOUND_RELATIONSHIP, 4);
            ps::int(self.out, id.cast_signed());
            self.kind_and_fields(contents.edge(id))?;
            self.element_id(id)?;
        }
        self.list(p.len() - 1)?;
        for step in p.windows(3).step_by(2) {
            let index = edge_at[&step[1]] + 1;
            let forward = contents.edge(step[1]).is_some_and(|e| e.start == step[0]);
            ps::int(self.out, if forward { index } else { -index });
            ps::int(self.out, node_at[&step[2]]);
        }
        Ok(())
    }
}

/// The days from 1970-01-01 to `d`.
fn days(d: Date) -> i64 {
    // `Date - Date` is a span of days, as every span between two dates
    // whose largest unit is not set.
    i64::from((d - EPOCH).get_days())
}

/// The seconds, rounded down, and the nanoseconds after them.
fn instant(ts: Timestamp) -> (i64, i64) {
    // jiff gives both the sign of the instant.
    let nanos = i64::from(ts.subsec_nanosecond());
    if nanos < 0 {
        (ts.as_second() - 1, nanos + SECOND)
    } else {
        (ts.as_second(), nanos)
    }
}

/// A value that a server sends: a [`Value`], or one that lpg has no
/// [`Value`] for. A list or a dictionary that holds only values is one
/// itself.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Data {
    /// A value of lpg.
    Value(Value),
    /// A list with an element that is not a [`Data::Value`].
    List(Vec<Data>),
    /// A dictionary with a value that is not a [`Data::Value`].
    Map(Vec<(Arc<str>, Data)>),
    /// A node with its content.
    Node(Box<Node>),
    /// An edge with its content.
    Edge(Box<Edge>),
    /// A path with the content of its elements.
    Path(Box<Path>),
    /// A UUID, from 6.1.
    Uuid([u8; 16]),
    /// A vector, from 6.0.
    Vector(Vector),
    /// The place of a value that the server could not send, from 6.0.
    Unsupported(Box<Unsupported>),
}

/// A node that a server sent. A deleted one has no labels and no
/// properties.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Node {
    /// The legacy integer identifier.
    pub id: i64,
    /// The identifier.
    pub element_id: Arc<str>,
    /// The labels.
    pub labels: Vec<Arc<str>>,
    /// The properties.
    pub properties: Vec<(Arc<str>, Data)>,
}

/// An edge that a server sent. A deleted one has an empty type, and no end
/// nodes: -1 and empty identifiers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Edge {
    /// The legacy integer identifier.
    pub id: i64,
    /// The identifier.
    pub element_id: Arc<str>,
    /// The type.
    pub kind: Arc<str>,
    /// The properties.
    pub properties: Vec<(Arc<str>, Data)>,
    /// The legacy identifier and the identifier of the start node.
    pub start: (i64, Arc<str>),
    /// The same of the end node.
    pub end: (i64, Arc<str>),
}

/// A path that a server sent. Each distinct element is held once, however
/// often the path passes it, so its size is bounded by the message's.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Path {
    /// The distinct nodes, at least one. The path starts at the first.
    pub nodes: Vec<Node>,
    /// The distinct edges, with the end nodes the steps give them.
    pub edges: Vec<Edge>,
    /// The steps, in order.
    pub steps: Vec<PathStep>,
}

/// A step of a [`Path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PathStep {
    /// The index of the edge in [`Path::edges`].
    pub edge: usize,
    /// Whether the step follows the edge's direction.
    pub forward: bool,
    /// The index of the node after the edge in [`Path::nodes`].
    pub node: usize,
}

/// A vector of numbers of one type.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Vector {
    /// 8-bit integers.
    Int8(Vec<i8>),
    /// 16-bit integers.
    Int16(Vec<i16>),
    /// 32-bit integers.
    Int32(Vec<i32>),
    /// 64-bit integers.
    Int64(Vec<i64>),
    /// 32-bit floats.
    Float32(Vec<f32>),
    /// 64-bit floats.
    Float64(Vec<f64>),
}

/// What a server says of a value that it could not send.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unsupported {
    /// The name of its type.
    pub name: Arc<str>,
    /// The lowest version of Bolt that carries it: major and minor.
    pub minimum: (i64, i64),
    /// More about it.
    pub message: Option<Arc<str>>,
}

const RANGE_TIME: WireError = WireError::Range(Component::Time);
const RANGE_DATE: WireError = WireError::Range(Component::Date);

/// The bytes of the counters of an `Arc`.
const ARC: usize = 16;

/// The elements that a container reserves at its head. An announced size is
/// only bounded by the bytes that are left, and nested lists can all
/// announce the same ones, so more is reserved as elements arrive.
const FIRST: usize = 1024;

/// Appends `v` to a vector that will hold `n` elements. It doubles when it
/// is full, but never beyond `n`.
fn push<T>(to: &mut Vec<T>, v: T, n: usize) {
    if to.len() == to.capacity() {
        to.reserve_exact(to.len().max(1).min(n.saturating_sub(to.len())));
    }
    to.push(v);
}

impl Reader<'_> {
    /// The next value, as a parameter of a statement.
    ///
    /// # Errors
    ///
    /// As [`Reader::data`]; [`WireError::Unsupported`] for a value that is
    /// not a [`Value`].
    pub(crate) fn parameter(&mut self) -> Result<Value, WireError> {
        let mut data = self.data()?;
        loop {
            // The first value inside `data` that is not a `Value`.
            let what = match data {
                Data::Value(v) => return Ok(v),
                Data::List(l) => {
                    data = l
                        .into_iter()
                        .find(|x| !matches!(x, Data::Value(_)))
                        .expect("a list of values is a value");
                    continue;
                }
                Data::Map(m) => {
                    data = m
                        .into_iter()
                        .map(|(_, x)| x)
                        .find(|x| !matches!(x, Data::Value(_)))
                        .expect("a dictionary of values is a value");
                    continue;
                }
                Data::Node(_) => "a node",
                Data::Edge(_) => "a relationship",
                Data::Path(_) => "a path",
                Data::Uuid(_) => "a UUID",
                Data::Vector(_) => "a vector",
                Data::Unsupported(_) => "an UnsupportedType",
            };
            return Err(WireError::Unsupported(what));
        }
    }

    /// The next value.
    ///
    /// # Errors
    ///
    /// As [`Reader::item`]; for a structure that the version does not have,
    /// [`WireError::Unsupported`]; for a value that a [`Value`] cannot hold,
    /// [`WireError::Range`]; for a key twice, [`WireError::RepeatedKey`].
    pub(crate) fn data(&mut self) -> Result<Data, WireError> {
        self.charge(size_of::<Data>())?;
        self.data_at(0)
    }

    /// The next value, inside `levels` lists and dictionaries of its value.
    /// The caller has counted the value itself; this counts what it points
    /// to.
    fn data_at(&mut self, levels: usize) -> Result<Data, WireError> {
        let v = match self.item()? {
            Item::Null => Value::Null,
            Item::Bool(b) => Value::Bool(b),
            Item::Int(i) => Value::Int(i),
            Item::Float(f) => Value::Float(f),
            Item::Bytes(b) => {
                self.shared(b.len())?;
                Value::Bytes(Arc::from(b))
            }
            Item::String(s) => Value::String(self.owned(s)?),
            Item::Uuid(u) => return Ok(Data::Uuid(u)),
            Item::List(n) => return self.list(n, levels + 1),
            Item::Map(n) => return self.map(n, levels + 1),
            Item::Struct(tag, n) => {
                self.enter()?;
                let v = self.structure(tag, n)?;
                self.leave();
                return Ok(v);
            }
        };
        Ok(Data::Value(v))
    }

    /// Counts an `Arc` slice of `n` bytes: two counters, and the bytes up
    /// to a multiple of its alignment.
    fn shared(&mut self, n: usize) -> Result<(), WireError> {
        self.charge(ARC + n.next_multiple_of(8))
    }

    /// Counts a value of type `T` in a box, and makes it.
    fn boxed<T>(&mut self, v: T) -> Result<Box<T>, WireError> {
        self.charge(size_of::<T>())?;
        Ok(Box::new(v))
    }

    /// A zoned date-time in its box. [`limits::measure`] counts 96 bytes,
    /// more than it has.
    fn zoned(&mut self, z: ZonedDateTime) -> Result<Box<ZonedDateTime>, WireError> {
        self.charge(96usize.saturating_sub(size_of::<ZonedDateTime>()))?;
        self.boxed(z)
    }

    /// A string to keep, its bytes counted.
    fn owned(&mut self, s: &str) -> Result<Arc<str>, WireError> {
        self.shared(s.len())?;
        Ok(Arc::from(s))
    }

    /// A vector for the `n` elements of a container, filled by [`push`].
    /// They are counted twice, for while the vector moves as it grows or
    /// is copied into a slice; [`Reader::settle`] gives one back.
    fn room<T>(&mut self, n: usize) -> Result<Vec<T>, WireError> {
        self.charge(n.saturating_mul(2 * size_of::<T>()))?;
        Ok(Vec::with_capacity(n.min(FIRST)))
    }

    /// Ends the filling of a [`Reader::room`] of `n` elements.
    fn settle<T>(&mut self, n: usize) {
        self.refund(n * size_of::<T>());
    }

    fn level(&mut self, levels: usize) -> Result<(), WireError> {
        if levels > limits::MAX_DEPTH {
            return Err(WireError::Limit("the levels of a value"));
        }
        self.enter()
    }

    fn list(&mut self, n: usize, levels: usize) -> Result<Data, WireError> {
        self.level(levels)?;
        self.charge(ARC)?;
        let mut values: Vec<Value> = self.room(n)?;
        let mut mixed: Vec<Data> = Vec::new();
        for _ in 0..n {
            match self.data_at(levels)? {
                Data::Value(v) if mixed.is_empty() => push(&mut values, v, n),
                d => {
                    if mixed.is_empty() {
                        mixed = self.room(n)?;
                        for v in std::mem::take(&mut values) {
                            push(&mut mixed, Data::Value(v), n);
                        }
                        self.refund(2 * n * size_of::<Value>());
                    }
                    push(&mut mixed, d, n);
                }
            }
        }
        self.leave();
        Ok(if mixed.is_empty() {
            let list = Value::List(values.into());
            self.settle::<Value>(n);
            Data::Value(list)
        } else {
            self.settle::<Data>(n);
            Data::List(mixed)
        })
    }

    fn map(&mut self, n: usize, levels: usize) -> Result<Data, WireError> {
        self.level(levels)?;
        self.charge(ARC)?;
        let mut values: Vec<(Arc<str>, Value)> = self.room(n)?;
        let mut mixed: Vec<(Arc<str>, Data)> = Vec::new();
        for _ in 0..n {
            let key = self.string()?;
            let key = self.owned(key)?;
            match self.data_at(levels)? {
                Data::Value(v) if mixed.is_empty() => push(&mut values, (key, v), n),
                d => {
                    if mixed.is_empty() {
                        mixed = self.room(n)?;
                        for (k, v) in std::mem::take(&mut values) {
                            push(&mut mixed, (k, Data::Value(v)), n);
                        }
                        self.refund(2 * n * size_of::<(Arc<str>, Value)>());
                    }
                    push(&mut mixed, (key, d), n);
                }
            }
        }
        self.leave();
        let repeats = if mixed.is_empty() {
            limits::repeats(values.iter().map(|(k, _)| &**k))
        } else {
            limits::repeats(mixed.iter().map(|(k, _)| &**k))
        };
        if repeats {
            return Err(WireError::RepeatedKey);
        }
        Ok(if mixed.is_empty() {
            let record = Value::Record(values.into());
            self.settle::<(Arc<str>, Value)>(n);
            Data::Value(record)
        } else {
            self.settle::<(Arc<str>, Data)>(n);
            Data::Map(mixed)
        })
    }

    /// The structure `tag` of `n` fields, whose head was read.
    fn structure(&mut self, tag: u8, n: usize) -> Result<Data, WireError> {
        let extended = self.version().has_vector();
        let fields = match tag {
            DATE | LOCAL_TIME => 1,
            TIME | LOCAL_DATE_TIME => 2,
            DATE_TIME | DATE_TIME_ZONE_ID | POINT_2D | PATH => 3,
            DURATION | POINT_3D | NODE => 4,
            RELATIONSHIP => 8,
            VECTOR if extended => 2,
            UNSUPPORTED if extended => 4,
            _ => return Err(WireError::Unsupported("a structure with this tag")),
        };
        if n != fields {
            return Err(WireError::Fields);
        }
        let v = match tag {
            NODE => {
                let v = self.node()?;
                return Ok(Data::Node(self.boxed(v)?));
            }
            RELATIONSHIP => {
                let v = self.edge()?;
                return Ok(Data::Edge(self.boxed(v)?));
            }
            PATH => {
                let v = self.path()?;
                return Ok(Data::Path(self.boxed(v)?));
            }
            VECTOR => return Ok(Data::Vector(self.vector()?)),
            UNSUPPORTED => {
                let v = self.unsupported()?;
                return Ok(Data::Unsupported(self.boxed(v)?));
            }
            DATE => Value::Date(date(self.int()?)?),
            LOCAL_TIME => Value::LocalTime(time(self.int()?)?),
            TIME => Value::ZonedTime(ZonedTime {
                time: time(self.int()?)?,
                offset: offset(self.int()?)?.seconds(),
            }),
            LOCAL_DATE_TIME => {
                let (seconds, nanos) = carried(self.int()?, self.int()?)?;
                let day = date(seconds.div_euclid(DAY))?;
                let time = time(seconds.rem_euclid(DAY) * SECOND + nanos)?;
                Value::LocalDateTime(DateTime::from_parts(day, time))
            }
            DATE_TIME => {
                let ts = timestamp(self.int()?, self.int()?)?;
                let z = ZonedDateTime::with_offset(ts, offset(self.int()?)?);
                Value::ZonedDateTime(self.zoned(z)?)
            }
            DATE_TIME_ZONE_ID => {
                let ts = timestamp(self.int()?, self.int()?)?;
                let name = self.string()?;
                // The name of the zone and not another spelling of it, as
                // Neo4j requires: the value would hold another name.
                let zone = temporal::zone(name)
                    .filter(|z| z.iana_name() == Some(name))
                    .ok_or(WireError::Range(Component::Zone))?;
                Value::ZonedDateTime(self.zoned(ZonedDateTime::new(ts.to_zoned(zone)))?)
            }
            DURATION => {
                let d = IsoDuration::new(self.int()?, self.int()?, self.int()?, self.int()?)
                    .ok_or(WireError::Range(Component::Duration))?;
                Value::Duration(self.boxed(d)?)
            }
            _ => {
                let srid = u32::try_from(self.int()?).ok().and_then(Srid::from_code);
                let srid = srid.ok_or(WireError::Range(Component::Srid))?;
                let mut coords = [0.0; 3];
                let coords = &mut coords[..n - 1];
                for c in coords.iter_mut() {
                    *c = self.float()?;
                }
                let p = Point::new(srid, coords).ok_or_else(|| no_point(srid, coords))?;
                Value::Point(self.boxed(p)?)
            }
        };
        Ok(Data::Value(v))
    }

    /// The dictionary of an element's properties.
    fn properties(&mut self) -> Result<Vec<(Arc<str>, Data)>, WireError> {
        let Item::Map(n) = self.item()? else {
            return Err(WireError::Type("a value that must be a dictionary"));
        };
        self.enter()?;
        let mut out: Vec<(Arc<str>, Data)> = self.room(n)?;
        for _ in 0..n {
            let entry = (self.owned_string()?, self.data_at(0)?);
            push(&mut out, entry, n);
        }
        self.leave();
        self.settle::<(Arc<str>, Data)>(n);
        if limits::repeats(out.iter().map(|(k, _)| &**k)) {
            return Err(WireError::RepeatedKey);
        }
        Ok(out)
    }

    fn owned_string(&mut self) -> Result<Arc<str>, WireError> {
        let s = self.string()?;
        self.owned(s)
    }

    /// A list whose elements `one` reads.
    fn elements<T>(
        &mut self,
        mut one: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let Item::List(n) = self.item()? else {
            return Err(WireError::Type("a value that must be a list"));
        };
        self.enter()?;
        let mut out = self.room(n)?;
        for _ in 0..n {
            push(&mut out, one(self)?, n);
        }
        self.leave();
        self.settle::<T>(n);
        Ok(out)
    }

    /// A structure `tag` of `fields` fields that `one` reads.
    fn exactly<T>(
        &mut self,
        tag: u8,
        fields: usize,
        one: impl FnOnce(&mut Self) -> Result<T, WireError>,
    ) -> Result<T, WireError> {
        if self.item()? != Item::Struct(tag, fields) {
            return Err(WireError::Malformed("a path of other structures"));
        }
        self.enter()?;
        let v = one(self)?;
        self.leave();
        Ok(v)
    }

    fn node(&mut self) -> Result<Node, WireError> {
        Ok(Node {
            id: self.int()?,
            labels: self.elements(Self::owned_string)?,
            properties: self.properties()?,
            element_id: self.owned_string()?,
        })
    }

    fn edge(&mut self) -> Result<Edge, WireError> {
        let (id, start, end) = (self.int()?, self.int()?, self.int()?);
        Ok(Edge {
            id,
            kind: self.owned_string()?,
            properties: self.properties()?,
            element_id: self.owned_string()?,
            start: (start, self.owned_string()?),
            end: (end, self.owned_string()?),
        })
    }

    fn path(&mut self) -> Result<Path, WireError> {
        const INDEX: WireError = WireError::Malformed("a path with an index of no element");
        let nodes = self.elements(|r| r.exactly(NODE, 4, Self::node))?;
        let nowhere: (i64, Arc<str>) = (-1, Arc::from(""));
        let mut edges = self.elements(|r| {
            r.exactly(UNBOUND_RELATIONSHIP, 4, |r| {
                Ok(Edge {
                    id: r.int()?,
                    kind: r.owned_string()?,
                    properties: r.properties()?,
                    element_id: r.owned_string()?,
                    start: nowhere.clone(),
                    end: nowhere.clone(),
                })
            })
        })?;
        let indices = self.elements(Self::int)?;
        let (pairs, odd) = indices.as_chunks::<2>();
        if nodes.is_empty() || !odd.is_empty() {
            return Err(INDEX);
        }
        let mut steps = self.room(pairs.len())?;
        let mut at = 0;
        for &[edge, node] in pairs {
            let index = usize::try_from(edge.unsigned_abs()).map_err(|_| INDEX)?;
            let step = PathStep {
                edge: index.checked_sub(1).ok_or(INDEX)?,
                forward: edge > 0,
                node: usize::try_from(node).map_err(|_| INDEX)?,
            };
            let e = edges.get_mut(step.edge).ok_or(INDEX)?;
            let next = nodes.get(step.node).ok_or(INDEX)?;
            let (start, end) = if step.forward {
                (&nodes[at], next)
            } else {
                (next, &nodes[at])
            };
            // The structure has no end nodes: the first step over the edge
            // gives them, as in the official drivers. A deleted edge, which
            // has no type, keeps none.
            if !e.kind.is_empty() && e.start.1.is_empty() {
                e.start = (start.id, Arc::clone(&start.element_id));
                e.end = (end.id, Arc::clone(&end.element_id));
            }
            at = step.node;
            push(&mut steps, step, pairs.len());
        }
        self.settle::<PathStep>(pairs.len());
        Ok(Path {
            nodes,
            edges,
            steps,
        })
    }

    fn vector(&mut self) -> Result<Vector, WireError> {
        const BAD: WireError = WireError::Malformed("a vector");
        fn all<const N: usize, T>(b: &[u8], one: fn([u8; N]) -> T) -> Result<Vec<T>, WireError> {
            let (parts, rest) = b.as_chunks::<N>();
            if !rest.is_empty() {
                return Err(BAD);
            }
            Ok(parts.iter().map(|p| one(*p)).collect())
        }
        let (Item::Bytes(kind), Item::Bytes(b)) = (self.item()?, self.item()?) else {
            return Err(BAD);
        };
        self.charge(b.len())?;
        Ok(match kind {
            [0xC8] => Vector::Int8(all(b, i8::from_be_bytes)?),
            [0xC9] => Vector::Int16(all(b, i16::from_be_bytes)?),
            [0xCA] => Vector::Int32(all(b, i32::from_be_bytes)?),
            [0xCB] => Vector::Int64(all(b, i64::from_be_bytes)?),
            [0xC6] => Vector::Float32(all(b, f32::from_be_bytes)?),
            [0xC1] => Vector::Float64(all(b, f64::from_be_bytes)?),
            _ => return Err(BAD),
        })
    }

    fn unsupported(&mut self) -> Result<Unsupported, WireError> {
        let name = self.owned_string()?;
        let minimum = (self.int()?, self.int()?);
        let message = self.properties()?.into_iter().find_map(|(k, v)| match v {
            Data::Value(Value::String(s)) if &*k == "message" => Some(s),
            _ => None,
        });
        Ok(Unsupported {
            name,
            minimum,
            message,
        })
    }
}

/// Why [`Point::new`] refuses `coords`.
fn no_point(srid: Srid, coords: &[f64]) -> WireError {
    WireError::Range(if coords.len() != srid.dims() {
        Component::Dimensions
    } else if coords.iter().all(|c| c.is_finite()) {
        Component::Latitude
    } else {
        Component::Coordinates
    })
}

/// The date `days` after 1970-01-01.
fn date(days: i64) -> Result<Date, WireError> {
    let span = Span::new().try_days(days).map_err(|_| RANGE_DATE)?;
    EPOCH.checked_add(span).map_err(|_| RANGE_DATE)
}

/// The time `nanos` after midnight.
fn time(nanos: i64) -> Result<Time, WireError> {
    if !(0..DAY * SECOND).contains(&nanos) {
        return Err(RANGE_TIME);
    }
    let seconds = nanos / SECOND;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Time::new(h as i8, m as i8, s as i8, (nanos % SECOND) as i32).map_err(|_| RANGE_TIME)
}

fn offset(seconds: i64) -> Result<Offset, WireError> {
    i32::try_from(seconds)
        .ok()
        .and_then(|s| Offset::from_seconds(s).ok())
        .ok_or(WireError::Range(Component::Offset))
}

/// `seconds` and `nanos` with the whole seconds of the nanoseconds moved to
/// the seconds, as Neo4j does.
fn carried(seconds: i64, nanos: i64) -> Result<(i64, i64), WireError> {
    let seconds = seconds
        .checked_add(nanos.div_euclid(SECOND))
        .ok_or(RANGE_DATE)?;
    Ok((seconds, nanos.rem_euclid(SECOND)))
}

fn timestamp(seconds: i64, nanos: i64) -> Result<Timestamp, WireError> {
    let (seconds, nanos) = carried(seconds, nanos)?;
    Timestamp::new(seconds, nanos as i32).map_err(|_| RANGE_DATE)
}
