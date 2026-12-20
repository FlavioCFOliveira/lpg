//! Result checksums and the graph digest (TS-30 Benchmark framework,
//! Correctness; rmp #119, #120).
//!
//! * [`murmur3`] and [`fmix64`]: those of [`crate::seeds`] (MurmurHash3,
//!   public domain), the hash of the sprint 9 digest.
//! * [`RowDigest`]: the checksum of a result, as luceneutil checks each
//!   query's hits (`src/main/perf/SearchPerfTest.java:743-778` @
//!   `0617f58`, Apache-2.0): a digest of the rows in order, or of the
//!   multiset of rows when the query has no `ORDER BY`; floats by their
//!   bits.
//! * [`GraphDigest`]: the equivalence oracle of sprint 9 (rmp #108; lpg
//!   `src/test_support/datasets/ingest.rs` `GraphDigest`, `DigestBuilder`,
//!   `put`, `put_props`), **ported exactly**: that code is `cfg(test)` and
//!   reads the graph through crate internals (`Engine`, `each_node`,
//!   `each_edge`, `types::lexical::annotated`), so it cannot be included by
//!   path. The port reads the graph through the public API instead: a
//!   JSON Lines export of the graph (`Session::export`, TS-26), whose
//!   values are JSON values or tagged objects `{"$lpg_type", "$value"}`
//!   holding the type name and the lexical form. [`annotated`] rebuilds
//!   lpg's `<type name>:<lexical form>` text from them, as lpg's
//!   `types::lexical::annotated` writes it (`float_text`, `quote`,
//!   `write_element`, `TypeName::of` of lists, ported), so the digest is
//!   the one sprint 9 computes for the same graph. The export is read by
//!   typed `serde` visitors over borrowed text, in batches of lines on
//!   every available thread ([`graph_digest_of_jsonl_with`], rmp #217);
//!   the digest is the one the `serde_json::Value` reading gave.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use lpg::Value;
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

pub use crate::seeds::{fmix64, murmur3};

/// Folds `hashes` in order, as the sprint 9 digest folds its sorted
/// element hashes.
fn fold(hashes: impl Iterator<Item = u64>) -> u64 {
    hashes.fold(0u64, |d, h| fmix64(d.rotate_left(29) ^ h))
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

/// Appends the encoding of `v` to `out`: a tag byte and the value, floats
/// by their bits, every variable-length part with its length, so that no
/// two values give the same bytes. Temporal values use their lexical
/// text (jiff's ISO 8601 `Display`), which is exact.
pub fn encode_value(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(0),
        Value::Bool(b) => {
            out.push(1);
            out.push(u8::from(*b));
        }
        Value::Int(i) => {
            out.push(2);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Value::Float(x) => {
            out.push(3);
            out.extend_from_slice(&x.to_bits().to_le_bytes());
        }
        Value::Node(id) => {
            out.push(4);
            out.extend_from_slice(&id.to_le_bytes());
        }
        Value::Edge(id) => {
            out.push(5);
            out.extend_from_slice(&id.to_le_bytes());
        }
        Value::Date(d) => {
            out.push(6);
            put_bytes(out, d.to_string().as_bytes());
        }
        Value::LocalTime(t) => {
            out.push(7);
            put_bytes(out, t.to_string().as_bytes());
        }
        Value::LocalDateTime(t) => {
            out.push(8);
            put_bytes(out, t.to_string().as_bytes());
        }
        Value::ZonedTime(z) => {
            out.push(9);
            put_bytes(out, z.time().to_string().as_bytes());
            out.extend_from_slice(&z.offset_seconds().to_le_bytes());
        }
        Value::ZonedDateTime(z) => {
            out.push(10);
            put_bytes(out, z.zoned().to_string().as_bytes());
            put_bytes(out, z.zone_name().unwrap_or("").as_bytes());
        }
        Value::YearToMonth(m) => {
            out.push(11);
            out.extend_from_slice(&m.to_le_bytes());
        }
        Value::DayToSecond(d) => {
            out.push(12);
            out.extend_from_slice(&d.seconds().to_le_bytes());
            out.extend_from_slice(&d.nanos().to_le_bytes());
        }
        Value::String(s) => {
            out.push(13);
            put_bytes(out, s.as_bytes());
        }
        Value::Bytes(b) => {
            out.push(14);
            put_bytes(out, b);
        }
        Value::List(items) => {
            out.push(15);
            out.extend_from_slice(&(items.len() as u64).to_le_bytes());
            for i in items.iter() {
                encode_value(i, out);
            }
        }
        Value::Record(fields) => {
            out.push(16);
            out.extend_from_slice(&(fields.len() as u64).to_le_bytes());
            for (k, v) in fields.iter() {
                put_bytes(out, k.as_bytes());
                encode_value(v, out);
            }
        }
        Value::Path(ids) => {
            out.push(17);
            out.extend_from_slice(&(ids.len() as u64).to_le_bytes());
            for id in ids.iter() {
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
        Value::Point(p) => {
            out.push(18);
            out.extend_from_slice(&p.srid().code().to_le_bytes());
            out.extend_from_slice(&(p.coords().len() as u64).to_le_bytes());
            for c in p.coords() {
                out.extend_from_slice(&c.to_bits().to_le_bytes());
            }
        }
    }
}

/// The hash of one result row.
#[must_use]
pub fn row_hash(row: &[Value]) -> u64 {
    let mut b = Vec::with_capacity(16 * row.len());
    b.extend_from_slice(&(row.len() as u64).to_le_bytes());
    for v in row {
        encode_value(v, &mut b);
    }
    murmur3(&b)
}

/// Whether a GQL text orders its result: it holds `ORDER BY` outside
/// quoted literals (case-insensitive). A query without it has no defined
/// row order, so its checksum is the multiset digest.
#[must_use]
pub fn orders_rows(gql: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut plain = String::with_capacity(gql.len());
    for c in gql.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, c) => plain.push(c.to_ascii_uppercase()),
        }
    }
    let words: Vec<&str> = plain.split_whitespace().collect();
    words.windows(2).any(|w| w[0] == "ORDER" && w[1] == "BY")
}

/// The checksum of a result (module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowDigest {
    ordered: bool,
    rows: u64,
    in_order: u64,
    hashes: Vec<u64>,
}

impl RowDigest {
    /// An empty digest: of the rows in order when `ordered`, else of their
    /// multiset.
    #[must_use]
    pub fn new(ordered: bool) -> RowDigest {
        RowDigest {
            ordered,
            rows: 0,
            in_order: 0,
            hashes: Vec::new(),
        }
    }

    /// Adds a row.
    pub fn add(&mut self, row: &[Value]) {
        let h = row_hash(row);
        self.rows += 1;
        if self.ordered {
            self.in_order = fmix64(self.in_order.rotate_left(29) ^ h);
        } else {
            self.hashes.push(h);
        }
    }

    /// Rows added.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// The checksum text: `rows=<n> ordered|multiset <hex>`.
    #[must_use]
    pub fn finish(mut self) -> String {
        let d = if self.ordered {
            self.in_order
        } else {
            self.hashes.sort_unstable();
            fold(self.hashes.iter().copied())
        };
        let kind = if self.ordered { "ordered" } else { "multiset" };
        format!("rows={} {kind} {d:016x}", self.rows)
    }
}

/// Whether `actual` (a [`RowDigest::finish`] text) matches `expected`: a
/// row count `rows=N` or a checksum (its hexadecimal digest, or the whole
/// text).
#[must_use]
pub fn matches_expected(actual: &str, expected: &str) -> bool {
    let e = expected.trim();
    if let Some(n) = e.strip_prefix("rows=")
        && !n.contains(' ')
    {
        return actual.split(' ').next() == Some(e);
    }
    actual == e || actual.rsplit(' ').next() == Some(e.trim_start_matches("0x"))
}

/// The content of a graph that the sprint 9 equivalence oracle compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphDigest {
    /// Nodes.
    pub nodes: u64,
    /// Edges.
    pub edges: u64,
    /// Nodes per label; a node counts once for each of its labels.
    pub labels: BTreeMap<String, u64>,
    /// Edges per type.
    pub types: BTreeMap<String, u64>,
    /// A digest of every node's and edge's content, in sorted order.
    pub digest: u64,
}

impl GraphDigest {
    /// The text recorded as a result check.
    #[must_use]
    pub fn text(&self) -> String {
        let map = |m: &BTreeMap<String, u64>| {
            m.iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "nodes={} edges={} labels={{{}}} types={{{}}} digest={:016x}",
            self.nodes,
            self.edges,
            map(&self.labels),
            map(&self.types),
            self.digest
        )
    }
}

/// `put` of the sprint 9 digest: `text` with its length.
fn put(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u64).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// `put_props` of the sprint 9 digest: the properties sorted by name, each
/// value in its annotated form.
fn put_props(out: &mut Vec<u8>, props: &[(String, String)]) {
    let mut sorted: Vec<&(String, String)> = props.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
    for (k, v) in sorted {
        put(out, k);
        put(out, v);
    }
}

/// `DigestBuilder` of the sprint 9 digest, over annotated property texts.
#[derive(Debug, Default)]
pub struct DigestBuilder {
    labels: BTreeMap<String, u64>,
    types: BTreeMap<String, u64>,
    node_hashes: Vec<u64>,
    edge_hashes: Vec<u64>,
}

impl DigestBuilder {
    /// Adds a node; returns its content hash.
    pub fn node<L: AsRef<str>>(&mut self, labels: &[L], props: &[(String, String)]) -> u64 {
        let mut sorted: Vec<&str> = labels.iter().map(AsRef::as_ref).collect();
        sorted.sort_unstable();
        let mut line = vec![b'N'];
        line.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
        for l in sorted {
            put(&mut line, l);
            match self.labels.get_mut(l) {
                Some(n) => *n += 1,
                None => {
                    self.labels.insert(l.to_owned(), 1);
                }
            }
        }
        put_props(&mut line, props);
        let h = murmur3(&line);
        self.node_hashes.push(h);
        h
    }

    /// Adds an edge between the nodes of content hashes `start` and `end`.
    pub fn edge(&mut self, start: u64, end: u64, ty: &str, props: &[(String, String)]) {
        let mut line = vec![b'E'];
        put(&mut line, ty);
        put_props(&mut line, props);
        line.extend_from_slice(&start.to_le_bytes());
        line.extend_from_slice(&end.to_le_bytes());
        match self.types.get_mut(ty) {
            Some(n) => *n += 1,
            None => {
                self.types.insert(ty.to_owned(), 1);
            }
        }
        self.edge_hashes.push(murmur3(&line));
    }

    /// Adds everything `other` holds: the digest does not depend on the
    /// order elements are added in, since its hashes are sorted.
    pub fn merge(&mut self, other: DigestBuilder) {
        for (k, n) in other.labels {
            *self.labels.entry(k).or_default() += n;
        }
        for (k, n) in other.types {
            *self.types.entry(k).or_default() += n;
        }
        self.node_hashes.extend(other.node_hashes);
        self.edge_hashes.extend(other.edge_hashes);
    }

    /// The digest: node hashes sorted, then edge hashes sorted, folded.
    #[must_use]
    pub fn finish(mut self) -> GraphDigest {
        self.node_hashes.sort_unstable();
        self.edge_hashes.sort_unstable();
        GraphDigest {
            nodes: self.node_hashes.len() as u64,
            edges: self.edge_hashes.len() as u64,
            labels: self.labels,
            types: self.types,
            digest: fold(self.node_hashes.iter().chain(&self.edge_hashes).copied()),
        }
    }
}

/// lpg's `float_text` (TS-21): `NaN`, `Infinity`, `-Infinity`, or Rust's
/// shortest round-trip `Debug` text.
#[must_use]
pub fn float_text(x: f64) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        format!("{x:?}")
    }
}

/// lpg's `quote` (TS-21): `\` as `\\`, the quote as `\<q>`, U+0000-U+001F,
/// U+FFFE and U+FFFF as `\uXXXX`.
pub fn quote(s: &str, q: char, out: &mut String) {
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            '\u{0}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(q);
}

/// Whether a type name is written bare inside a list (lpg
/// `TypeName::self_describing`).
fn self_describing(t: &str) -> bool {
    matches!(
        t,
        "BOOLEAN" | "INTEGER" | "FLOAT" | "STRING" | "BYTES" | "RECORD"
    ) || t.starts_with("LIST<")
}

// ---------------------------------------------------------------------
// The typed reading of a JSON Lines export (rmp #217).
//
// Each line is read by `serde` visitors into borrowed values (no
// `serde_json::Value` tree). A field is kept as it is found, its faults
// deferred, so that a line gives the same result and the same first error
// as the `serde_json::Value` reading it replaces: an object keeps the last
// of duplicate keys (`serde_json::Map`), and a field the pass does not use
// is never a fault. The `Value` reading is kept as the reference of the
// differential test (`tests/framework/b217_digest.rs`).
// ---------------------------------------------------------------------

/// A JSON string borrowed from the line when it holds no escape.
type Text<'a> = Cow<'a, str>;

/// A scalar of the export: what lpg `ops/bulk/jsonl.rs` `to_json` writes,
/// or `Bad` for a value it never writes (null, an integer beyond `i64`,
/// an untagged object, a list inside a list).
#[derive(Debug)]
enum Scalar<'a> {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Text<'a>),
    Tagged(Text<'a>, Text<'a>),
    Bad,
}

/// A property value: a scalar or a list of scalars.
#[derive(Debug)]
enum PVal<'a> {
    One(Scalar<'a>),
    List(Vec<Scalar<'a>>),
}

/// Reads and drops every element of a sequence.
fn drain_seq<'de, A: SeqAccess<'de>>(mut a: A) -> Result<(), A::Error> {
    while a.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

/// Reads and drops every entry of a map.
fn drain_map<'de, A: MapAccess<'de>>(mut a: A) -> Result<(), A::Error> {
    while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

/// A JSON string as [`Text`], `None` for any other JSON value.
struct StrOrNot<'a>(Option<Text<'a>>);

impl<'de> Deserialize<'de> for StrOrNot<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrOrNot<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Self::Value, E> {
                Ok(StrOrNot(Some(Cow::Borrowed(s))))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(StrOrNot(Some(Cow::Owned(s.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, s: String) -> Result<Self::Value, E> {
                Ok(StrOrNot(Some(Cow::Owned(s))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrOrNot(None))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(StrOrNot(None))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(StrOrNot(None))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(StrOrNot(None))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrOrNot(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<Self::Value, A::Error> {
                drain_seq(a).map(|()| StrOrNot(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Self::Value, A::Error> {
                drain_map(a).map(|()| StrOrNot(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// [`PVal`] of a property value (`list == false`) or a [`Scalar`] of a
/// list element (`list == true`, where a list is `Bad`).
struct PValSeed {
    list: bool,
}

impl<'de> DeserializeSeed<'de> for PValSeed {
    type Value = PVal<'de>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<PVal<'de>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for PValSeed {
    type Value = PVal<'de>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E: de::Error>(self, b: bool) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Bool(b)))
    }
    fn visit_i64<E: de::Error>(self, i: i64) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Int(i)))
    }
    fn visit_u64<E: de::Error>(self, u: u64) -> Result<PVal<'de>, E> {
        // `serde_json::Number::as_i64`; beyond it the `Value` reading
        // refuses the value (`is_u64`).
        Ok(PVal::One(i64::try_from(u).map_or(Scalar::Bad, Scalar::Int)))
    }
    fn visit_f64<E: de::Error>(self, x: f64) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Float(x)))
    }
    fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Str(Cow::Borrowed(s))))
    }
    fn visit_str<E: de::Error>(self, s: &str) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Str(Cow::Owned(s.to_owned()))))
    }
    fn visit_string<E: de::Error>(self, s: String) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Str(Cow::Owned(s))))
    }
    fn visit_unit<E: de::Error>(self) -> Result<PVal<'de>, E> {
        Ok(PVal::One(Scalar::Bad))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<PVal<'de>, A::Error> {
        if self.list {
            return drain_seq(a).map(|()| PVal::One(Scalar::Bad));
        }
        let mut items = Vec::with_capacity(a.size_hint().unwrap_or(0));
        while let Some(v) = a.next_element_seed(PValSeed { list: true })? {
            items.push(match v {
                PVal::One(s) => s,
                PVal::List(_) => Scalar::Bad,
            });
        }
        Ok(PVal::List(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<PVal<'de>, A::Error> {
        // A tagged value is an object of exactly the two keys `$lpg_type`
        // and `$value`, both strings; the last of duplicate keys counts.
        let mut keys: Vec<Text<'de>> = Vec::with_capacity(2);
        let (mut ty, mut value) = (None, None);
        while let Some(k) = a.next_key::<StrOrNot<'de>>()? {
            // A JSON object key is always a string.
            let k = k.0.unwrap_or_default();
            match &*k {
                "$lpg_type" => ty = a.next_value::<StrOrNot<'de>>()?.0,
                "$value" => value = a.next_value::<StrOrNot<'de>>()?.0,
                _ => {
                    a.next_value::<IgnoredAny>()?;
                }
            }
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        Ok(PVal::One(match (ty, value, keys.len()) {
            (Some(t), Some(v), 2) => Scalar::Tagged(t, v),
            _ => Scalar::Bad,
        }))
    }
}

/// The `properties` field: missing, an object of values (the last of
/// duplicate names), or another JSON value.
#[derive(Debug, Default)]
enum Props<'a> {
    #[default]
    Missing,
    Map(BTreeMap<Text<'a>, PVal<'a>>),
    NotObject,
}

impl<'de> Deserialize<'de> for Props<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Props<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Props<'de>, A::Error> {
                let mut m = BTreeMap::new();
                while let Some(k) = a.next_key::<StrOrNot<'de>>()? {
                    let v = a.next_value_seed(PValSeed { list: false })?;
                    m.insert(k.0.unwrap_or_default(), v);
                }
                Ok(Props::Map(m))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Props<'de>, E> {
                Ok(Props::NotObject)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<Props<'de>, A::Error> {
                drain_seq(a).map(|()| Props::NotObject)
            }
        }
        d.deserialize_any(V)
    }
}

/// The `labels` field: missing, an array (`None` for an element that is
/// not a string), or another JSON value (`Err`).
#[derive(Debug, Default)]
enum Labels<'a> {
    #[default]
    Missing,
    Array(Vec<Option<Text<'a>>>),
    NotArray,
}

impl<'de> Deserialize<'de> for Labels<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Labels<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Labels<'de>, A::Error> {
                let mut v = Vec::with_capacity(a.size_hint().unwrap_or(0));
                while let Some(l) = a.next_element::<StrOrNot<'de>>()? {
                    v.push(l.0);
                }
                Ok(Labels::Array(v))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Labels<'de>, E> {
                Ok(Labels::NotArray)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Labels<'de>, E> {
                Ok(Labels::NotArray)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Labels<'de>, E> {
                Ok(Labels::NotArray)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Labels<'de>, E> {
                Ok(Labels::NotArray)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Labels<'de>, E> {
                Ok(Labels::NotArray)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Labels<'de>, E> {
                // `null` is a JSON value: present, not an array.
                Ok(Labels::NotArray)
            }
            fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Labels<'de>, A::Error> {
                drain_map(a).map(|()| Labels::NotArray)
            }
        }
        d.deserialize_any(V)
    }
}

/// The `id` of an edge's `start` or `end`: `None` when the field is not an
/// object or its `id` is missing or not a string (`Value::get("id")`).
struct EndId<'a>(Option<Text<'a>>);

impl<'de> Deserialize<'de> for EndId<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EndId<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<EndId<'de>, A::Error> {
                let mut id = None;
                while let Some(k) = a.next_key::<StrOrNot<'de>>()? {
                    if k.0.as_deref() == Some("id") {
                        id = a.next_value::<StrOrNot<'de>>()?.0;
                    } else {
                        a.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(EndId(id))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_unit<E: de::Error>(self) -> Result<EndId<'de>, E> {
                Ok(EndId(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<EndId<'de>, A::Error> {
                drain_seq(a).map(|()| EndId(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// One line of the export; `object == false` for a JSON value that is not
/// an object. Every field is the last of its duplicates.
#[derive(Debug, Default)]
struct Line<'a> {
    object: bool,
    ty: Option<Text<'a>>,
    id: Option<Text<'a>>,
    labels: Labels<'a>,
    props: Props<'a>,
    label: Option<Text<'a>>,
    start: Option<Text<'a>>,
    end: Option<Text<'a>>,
}

impl<'de> Deserialize<'de> for Line<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Line<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Line<'de>, A::Error> {
                let mut l = Line {
                    object: true,
                    ..Line::default()
                };
                while let Some(k) = a.next_key::<StrOrNot<'de>>()? {
                    match k.0.as_deref().unwrap_or_default() {
                        "type" => l.ty = a.next_value::<StrOrNot<'de>>()?.0,
                        "id" => l.id = a.next_value::<StrOrNot<'de>>()?.0,
                        "labels" => l.labels = a.next_value()?,
                        "properties" => l.props = a.next_value()?,
                        "label" => l.label = a.next_value::<StrOrNot<'de>>()?.0,
                        "start" => l.start = a.next_value::<EndId<'de>>()?.0,
                        "end" => l.end = a.next_value::<EndId<'de>>()?.0,
                        _ => {
                            a.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(l)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<Line<'de>, E> {
                Ok(Line::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<Line<'de>, A::Error> {
                drain_seq(a).map(|()| Line::default())
            }
        }
        d.deserialize_any(V)
    }
}

/// The type name and lexical form of a scalar (`json_scalar` of the
/// `Value` reading); `None` for [`Scalar::Bad`].
fn scalar_text(s: &Scalar<'_>) -> Option<(Text<'static>, String)> {
    Some(match s {
        Scalar::Bool(b) => (
            Cow::Borrowed("BOOLEAN"),
            if *b { "TRUE" } else { "FALSE" }.into(),
        ),
        Scalar::Int(i) => (Cow::Borrowed("INTEGER"), i.to_string()),
        Scalar::Float(x) => (Cow::Borrowed("FLOAT"), float_text(*x)),
        Scalar::Str(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            quote(s, '\'', &mut out);
            (Cow::Borrowed("STRING"), out)
        }
        Scalar::Tagged(t, v) => (Cow::Owned(t.to_string()), v.to_string()),
        Scalar::Bad => return None,
    })
}

/// lpg's `annotated` text, `<type name>:<lexical form>`, of a property
/// value as a JSON Lines export writes it (module documentation).
fn annotated_of(v: &PVal<'_>) -> Result<String, String> {
    match v {
        PVal::List(items) => {
            let mut elems = Vec::with_capacity(items.len());
            for i in items {
                elems.push(
                    scalar_text(i).ok_or_else(|| format!("an unexpected list element {i:?}"))?,
                );
            }
            let ty = match elems.first() {
                Some((first, _)) if first != "NULL" && elems.iter().all(|(t, _)| t == first) => {
                    format!("LIST<{first}>")
                }
                _ => "LIST<ANY>".to_owned(),
            };
            let mut out = format!("{ty}:[");
            for (i, (t, lex)) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if self_describing(t) {
                    out.push_str(lex);
                } else {
                    let _ = write!(out, "{t} ");
                    quote(lex, '\'', &mut out);
                }
            }
            out.push(']');
            Ok(out)
        }
        PVal::One(s) => {
            let (t, lex) =
                scalar_text(s).ok_or_else(|| format!("an unexpected property value {s:?}"))?;
            Ok(format!("{t}:{lex}"))
        }
    }
}

/// The annotated properties of a line, sorted by name.
fn props_of(p: &Props<'_>) -> Result<Vec<(String, String)>, String> {
    match p {
        Props::Missing => Ok(Vec::new()),
        Props::Map(m) => m
            .iter()
            .map(|(k, v)| Ok((k.to_string(), annotated_of(v)?)))
            .collect(),
        Props::NotObject => Err("`properties` is not an object".into()),
    }
}

fn id_text(v: Option<&Text<'_>>) -> Result<String, String> {
    v.map(|s| s.to_string())
        .ok_or_else(|| "an element id is not a JSON string".into())
}

/// Bytes of the export per batch of lines handed to a worker.
const BATCH_BYTES: usize = 1 << 20;

/// Lines of the export, whole lines of about [`BATCH_BYTES`].
struct Batch {
    /// Its rank in the file.
    seq: u64,
    /// The 0-based number of its first line.
    first_line: u64,
    /// The file offset of its first byte.
    offset: u64,
    bytes: Vec<u8>,
}

/// What a worker makes of a batch in the node pass.
#[derive(Default)]
struct NodeOut {
    /// Node identifiers and content hashes, in line order.
    ids: Vec<(String, u64)>,
    /// Whether the batch holds a relationship line.
    has_edges: bool,
}

/// The lines of `bytes` with their 0-based numbers from `first`, as
/// `BufRead::lines` splits them (`\n`, then a trailing `\r`), each checked
/// as UTF-8.
fn lines_of<'b>(
    bytes: &'b [u8],
    first: u64,
    file: &'b Path,
) -> impl Iterator<Item = (u64, Result<&'b str, String>)> + 'b {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let empty = bytes.is_empty();
    body.split(|b| *b == b'\n')
        .take(if empty { 0 } else { usize::MAX })
        .zip(first..)
        .map(move |(l, n)| {
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            (
                n,
                std::str::from_utf8(l).map_err(|_| {
                    format!(
                        "read {}: stream did not contain valid UTF-8",
                        file.display()
                    )
                }),
            )
        })
}

/// Parses one non-blank line; checks the object and its element type.
fn parse_line<'l>(
    line: &'l str,
    at: &dyn Fn(String) -> String,
) -> Result<(bool, Line<'l>), String> {
    let l: Line<'l> = serde_json::from_str(line).map_err(|e| at(e.to_string()))?;
    if !l.object {
        return Err(at("not an object".into()));
    }
    let node = match l.ty.as_deref() {
        Some("node") => true,
        Some("relationship") => false,
        t => return Err(at(format!("unknown element type {t:?}"))),
    };
    Ok((node, l))
}

/// The node pass over one batch: every line checked, every node hashed
/// into `b`.
fn node_batch(batch: &Batch, file: &Path, b: &mut DigestBuilder) -> Result<NodeOut, String> {
    let mut out = NodeOut::default();
    for (n, line) in lines_of(&batch.bytes, batch.first_line, file) {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let at = |e: String| format!("{} line {}: {e}", file.display(), n + 1);
        let (node, l) = parse_line(line, &at)?;
        if !node {
            out.has_edges = true;
            continue;
        }
        let labels: Vec<&str> = match &l.labels {
            Labels::Missing => Vec::new(),
            Labels::Array(a) => a
                .iter()
                .map(|x| {
                    x.as_deref()
                        .ok_or_else(|| at("a label is not a string".into()))
                })
                .collect::<Result<_, _>>()?,
            Labels::NotArray => return Err(at("`labels` is not an array".into())),
        };
        let props = props_of(&l.props).map_err(at)?;
        let h = b.node(&labels, &props);
        out.ids.push((id_text(l.id.as_ref()).map_err(at)?, h));
    }
    Ok(out)
}

/// The edge pass over one batch: every edge hashed into `b`.
fn edge_batch(
    batch: &Batch,
    file: &Path,
    hash_of: &HashMap<String, u64>,
    b: &mut DigestBuilder,
) -> Result<(), String> {
    for (n, line) in lines_of(&batch.bytes, batch.first_line, file) {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let at = |e: String| format!("{} line {}: {e}", file.display(), n + 1);
        let (node, l) = parse_line(line, &at)?;
        if node {
            continue;
        }
        let end_id = |k: &str, v: Option<&Text<'_>>| {
            id_text(v).and_then(|id| {
                hash_of
                    .get(&id)
                    .copied()
                    .ok_or_else(|| format!("{k} node {id} is not in the export"))
            })
        };
        let (s, e) = (
            end_id("start", l.start.as_ref()).map_err(at)?,
            end_id("end", l.end.as_ref()).map_err(at)?,
        );
        let ty = l
            .label
            .as_deref()
            .ok_or_else(|| at("an edge without `label`".into()))?;
        let props = props_of(&l.props).map_err(at)?;
        b.edge(s, e, ty, &props);
    }
    Ok(())
}

/// Reads `file` from `offset` (line `first_line`) into batches of whole
/// lines, sent to `tx` in order; stops when the receivers are gone.
fn read_batches(
    file: &Path,
    offset: u64,
    first_line: u64,
    tx: &std::sync::mpsc::SyncSender<Batch>,
) -> Result<(), String> {
    use std::io::{BufRead as _, Seek as _};
    let err = |e: std::io::Error| format!("read {}: {e}", file.display());
    let mut f = std::fs::File::open(file).map_err(|e| format!("open {}: {e}", file.display()))?;
    f.seek(std::io::SeekFrom::Start(offset)).map_err(err)?;
    let mut r = std::io::BufReader::with_capacity(BATCH_BYTES, f);
    let (mut seq, mut line, mut at) = (0u64, first_line, offset);
    loop {
        let mut bytes = Vec::with_capacity(BATCH_BYTES + 4096);
        let mut lines = 0u64;
        while bytes.len() < BATCH_BYTES {
            if r.read_until(b'\n', &mut bytes).map_err(err)? == 0 {
                break;
            }
            lines += 1;
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let len = bytes.len() as u64;
        let b = Batch {
            seq,
            first_line: line,
            offset: at,
            bytes,
        };
        if tx.send(b).is_err() {
            return Ok(());
        }
        seq += 1;
        line += lines;
        at += len;
    }
}

/// Runs `work` on `workers` threads over the batches of `file` from
/// `offset`, and `apply` on the main thread over their results in file
/// order. The first error in file order is returned: a batch after a
/// failed one is not worked on. Each worker's builder is returned.
fn over_batches<T: Send>(
    file: &Path,
    offset: u64,
    first_line: u64,
    workers: usize,
    work: &(dyn Fn(&Batch, &mut DigestBuilder) -> Result<T, String> + Sync),
    mut apply: impl FnMut(&Batch, T),
) -> Result<Vec<DigestBuilder>, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    let workers = workers.max(1);
    // At most this many batches read ahead of the workers.
    let (btx, brx) = mpsc::sync_channel::<Batch>(2 * workers);
    let brx = std::sync::Mutex::new(brx);
    let (rtx, rrx) = mpsc::channel::<(Batch, Result<T, String>)>();
    // The rank of the first failed batch; later batches are skipped.
    let failed = AtomicU64::new(u64::MAX);
    std::thread::scope(|sc| {
        let reader = sc.spawn(move || read_batches(file, offset, first_line, &btx));
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let rtx = rtx.clone();
            let (brx, failed) = (&brx, &failed);
            handles.push(sc.spawn(move || {
                let mut b = DigestBuilder::default();
                loop {
                    let next = brx
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                    let Ok(batch) = next else { break };
                    // Relaxed: only a hint to skip work; results are
                    // applied in order on the main thread.
                    if batch.seq > failed.load(Ordering::Relaxed) {
                        continue;
                    }
                    let r = work(&batch, &mut b);
                    if r.is_err() {
                        failed.fetch_min(batch.seq, Ordering::Relaxed);
                    }
                    if rtx.send((batch, r)).is_err() {
                        break;
                    }
                }
                b
            }));
        }
        drop(rtx);
        // Results in file order: a batch is applied once every earlier
        // batch was; an error stops the application.
        let mut pending: BTreeMap<u64, (Batch, Result<T, String>)> = BTreeMap::new();
        let mut next = 0u64;
        let mut first_err: Option<String> = None;
        for (batch, r) in rrx {
            if first_err.is_some() {
                continue;
            }
            pending.insert(batch.seq, (batch, r));
            while let Some((batch, r)) = pending.remove(&next) {
                match r {
                    Ok(t) => apply(&batch, t),
                    Err(e) => {
                        first_err = Some(e);
                        failed.fetch_min(next, Ordering::Relaxed);
                        break;
                    }
                }
                next += 1;
            }
            if first_err.is_some() {
                // Drop the read-ahead so that the reader stops.
                pending.clear();
                while brx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .try_recv()
                    .is_ok()
                {}
            }
        }
        // A worker that panicked loses its hashes: an error, never a
        // digest of part of the graph.
        let builders: Result<Vec<DigestBuilder>, String> = handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "a digest worker panicked".to_owned()))
            .collect();
        let read = reader
            .join()
            .unwrap_or_else(|_| Err("the export reader panicked".into()));
        match (first_err, read) {
            (Some(e), _) | (None, Err(e)) => Err(e),
            (None, Ok(())) => builders,
        }
    })
}

/// The sprint 9 digest of the graph exported in JSON Lines to `file`
/// ([`graph_digest_of_jsonl_with`] on every available thread).
///
/// # Errors
///
/// As [`graph_digest_of_jsonl_with`].
pub fn graph_digest_of_jsonl(file: &Path) -> Result<GraphDigest, String> {
    let workers = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    graph_digest_of_jsonl_with(file, workers)
}

/// The sprint 9 digest of the graph exported in JSON Lines to `file`, on
/// `workers` threads: nodes in a first pass, edges in a second, so that
/// each edge finds the content hashes of its endpoints. Each pass reads
/// the file in batches of whole lines, parsed and hashed in parallel; the
/// digest sorts the hashes, so it does not depend on the order they are
/// made in, and node identifiers are mapped in file order. The edge pass
/// starts at the first batch that holds a relationship line (lines before
/// it were checked by the node pass). The digest is the one the
/// `serde_json::Value` reading gave (rmp #217): 442 s on one thread for
/// the full Portal BASE export, 88 % of its allocations.
///
/// # Errors
///
/// The file cannot be read, or holds a line the export never writes: the
/// first such line in file order.
pub fn graph_digest_of_jsonl_with(file: &Path, workers: usize) -> Result<GraphDigest, String> {
    let mut hash_of: HashMap<String, u64> = HashMap::new();
    let mut edges_from: Option<(u64, u64)> = None;
    let nodes = over_batches(
        file,
        0,
        0,
        workers,
        &|batch, b| node_batch(batch, file, b),
        |batch, out: NodeOut| {
            for (id, h) in out.ids {
                hash_of.insert(id, h);
            }
            if out.has_edges && edges_from.is_none() {
                edges_from = Some((batch.offset, batch.first_line));
            }
        },
    )?;
    let edges = match edges_from {
        None => Vec::new(),
        Some((offset, line)) => over_batches(
            file,
            offset,
            line,
            workers,
            &|batch, b| edge_batch(batch, file, &hash_of, b),
            |_, ()| {},
        )?,
    };
    let mut all = DigestBuilder::default();
    for b in nodes.into_iter().chain(edges) {
        all.merge(b);
    }
    Ok(all.finish())
}
