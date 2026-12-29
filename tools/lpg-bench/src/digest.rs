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
//!   holding the type name and the lexical form. `write_annotated`
//!   rebuilds lpg's `<type name>:<lexical form>` text from them, as lpg's
//!   `types::lexical::annotated` writes it (`float_text`, `quote`,
//!   `write_element`, `TypeName::of` of lists, ported), so the digest is
//!   the one sprint 9 computes for the same graph. The export is read by
//!   typed `serde` visitors over borrowed text, in batches of lines on
//!   every available thread (rmp #217); the digest is the one the
//!   `serde_json::Value` reading gave.
//! * [`JsonlDigest`], [`ExportSink`] and [`SinkStorage`] (rmp #268): the
//!   export is digested as lpg writes it, one parse of each line, with no
//!   file; [`graph_digest_of_jsonl_with`] feeds a file to the same
//!   stream.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lpg::Value;
use lpg::storage::{Storage, StorageFile};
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
        // A duration of months alone and one of seconds alone keep the
        // digests they had before rmp #451.
        Value::Duration(d)
            if (d.days(), d.seconds(), d.nanos()) == (0, 0, 0) && d.months() != 0 =>
        {
            out.push(11);
            out.extend_from_slice(&d.months().to_le_bytes());
        }
        Value::Duration(d) if (d.months(), d.days()) == (0, 0) => {
            out.push(12);
            out.extend_from_slice(&d.seconds().to_le_bytes());
            out.extend_from_slice(&d.nanos().to_le_bytes());
        }
        Value::Duration(d) => {
            out.push(20);
            for n in [d.months(), d.days(), d.seconds()] {
                out.extend_from_slice(&n.to_le_bytes());
            }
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
        Value::Graph(id) => {
            out.push(21);
            out.extend_from_slice(&id.to_le_bytes());
        }
        // Its rows have no order: their hashes are sorted.
        Value::Table(t) => {
            out.push(22);
            out.extend_from_slice(&(t.columns().len() as u64).to_le_bytes());
            for c in t.columns() {
                put_bytes(out, c.as_bytes());
            }
            let mut rows: Vec<u64> = t
                .rows()
                .map(|r| row_hash(&r.expect("the rows of a binding table are readable")))
                .collect();
            rows.sort_unstable();
            out.extend_from_slice(&(rows.len() as u64).to_le_bytes());
            for r in rows {
                out.extend_from_slice(&r.to_le_bytes());
            }
        }
        // A wide integer, a decimal or a wide float: its exact text, after
        // which of them it is.
        Value::Numeric(n) => {
            out.push(23);
            out.push(if n.is_integer() {
                0
            } else if n.is_float() {
                1
            } else {
                2
            });
            put_bytes(out, n.to_string().as_bytes());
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
        // The distinct keys are exactly those two when both were seen and
        // no other was (rmp #268: no vector of keys per value).
        let (mut ty, mut value, mut other) = (None, None, false);
        while let Some(k) = a.next_key::<StrOrNot<'de>>()? {
            // A JSON object key is always a string.
            let k = k.0.unwrap_or_default();
            match &*k {
                "$lpg_type" => ty = a.next_value::<StrOrNot<'de>>()?.0,
                "$value" => value = a.next_value::<StrOrNot<'de>>()?.0,
                _ => {
                    other = true;
                    a.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(PVal::One(match (ty, value, other) {
            (Some(t), Some(v), false) => Scalar::Tagged(t, v),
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

// ---------------------------------------------------------------------
// The digest of an export as a stream (rmp #268).
//
// The export's bytes are cut into batches of whole lines as they arrive
// ([`JsonlDigest::feed`]); each batch is parsed once, by the caller's
// thread when the whole export fits in one batch, else by a pool of
// workers started at the first full batch. A worker hashes each node into
// its own builder (content hashes do not depend on identifiers) and turns
// each edge into the bytes of its hash line without its endpoints. The
// batches are applied in stream order: node identifiers are mapped, and
// each edge is hashed once both endpoints are known, or deferred until
// the end of the stream when one is not yet. The bytes hashed are those
// of [`DigestBuilder::node`] and [`DigestBuilder::edge`], so the digest is
// the one the two-pass file reading gave (rmp #217), and the first fault
// is the same line: a node-pass fault (any line that does not parse, or a
// node's fault) before any edge fault, each first in stream order.
// ---------------------------------------------------------------------

/// Bytes of the export per batch of lines handed to a worker.
const BATCH_BYTES: usize = 1 << 20;

/// Appends the lexical form of a scalar (`json_scalar` of the `Value`
/// reading) and returns its type name; `None` for [`Scalar::Bad`].
fn write_scalar<'s>(s: &'s Scalar<'_>, out: &mut String) -> Option<&'s str> {
    Some(match s {
        Scalar::Bool(b) => {
            out.push_str(if *b { "TRUE" } else { "FALSE" });
            "BOOLEAN"
        }
        Scalar::Int(i) => {
            let _ = write!(out, "{i}");
            "INTEGER"
        }
        Scalar::Float(x) => {
            if x.is_nan() || x.is_infinite() {
                out.push_str(&float_text(*x));
            } else {
                let _ = write!(out, "{x:?}");
            }
            "FLOAT"
        }
        Scalar::Str(s) => {
            quote(s, '\'', out);
            "STRING"
        }
        Scalar::Tagged(t, v) => {
            out.push_str(v);
            t
        }
        Scalar::Bad => return None,
    })
}

/// The type name of a scalar, as [`write_scalar`] returns it.
fn scalar_type<'s>(s: &'s Scalar<'_>) -> Option<&'s str> {
    Some(match s {
        Scalar::Bool(_) => "BOOLEAN",
        Scalar::Int(_) => "INTEGER",
        Scalar::Float(_) => "FLOAT",
        Scalar::Str(_) => "STRING",
        Scalar::Tagged(t, _) => t,
        Scalar::Bad => return None,
    })
}

/// Appends lpg's `annotated` text, `<type name>:<lexical form>`, of a
/// property value as a JSON Lines export writes it (module documentation).
fn write_annotated(v: &PVal<'_>, out: &mut String) -> Result<(), String> {
    match v {
        PVal::List(items) => {
            let mut first: Option<&str> = None;
            let mut same = true;
            for i in items {
                let t =
                    scalar_type(i).ok_or_else(|| format!("an unexpected list element {i:?}"))?;
                match first {
                    None => first = Some(t),
                    Some(f) => same &= f == t,
                }
            }
            match first {
                Some(f) if f != "NULL" && same => {
                    let _ = write!(out, "LIST<{f}>:[");
                }
                _ => out.push_str("LIST<ANY>:["),
            }
            for (n, i) in items.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                match i {
                    // Only a tagged value has a type that is not
                    // self-describing: its lexical form is quoted.
                    Scalar::Tagged(t, v) if !self_describing(t) => {
                        let _ = write!(out, "{t} ");
                        quote(v, '\'', out);
                    }
                    _ => {
                        write_scalar(i, out);
                    }
                }
            }
            out.push(']');
            Ok(())
        }
        PVal::One(s) => {
            let t = scalar_type(s).ok_or_else(|| format!("an unexpected property value {s:?}"))?;
            out.push_str(t);
            out.push(':');
            write_scalar(s, out);
            Ok(())
        }
    }
}

/// Appends `put_props` of the annotated properties of a line: their
/// count, then each name and annotated value with its length, by name
/// (the map's order is the byte order of the names, `put_props`'s sort).
fn write_props(p: &Props<'_>, out: &mut Vec<u8>, text: &mut String) -> Result<(), String> {
    match p {
        Props::Missing => {
            out.extend_from_slice(&0u64.to_le_bytes());
            Ok(())
        }
        Props::Map(m) => {
            out.extend_from_slice(&(m.len() as u64).to_le_bytes());
            for (k, v) in m {
                put(out, k);
                text.clear();
                write_annotated(v, text)?;
                put(out, text);
            }
            Ok(())
        }
        Props::NotObject => Err("`properties` is not an object".into()),
    }
}

fn id_text(v: Option<&Text<'_>>) -> Result<String, String> {
    v.map(|s| s.to_string())
        .ok_or_else(|| "an element id is not a JSON string".into())
}

/// An edge of a batch, its endpoints not yet resolved.
struct EdgeOut {
    /// Its 1-based line number.
    line: u64,
    start: Result<String, String>,
    end: Result<String, String>,
    /// The bytes of its hash line before the endpoints' hashes
    /// ([`DigestBuilder::edge`]), or its first fault after the endpoints'.
    body: Result<Vec<u8>, String>,
}

/// What a batch gives.
#[derive(Default)]
struct BatchOut {
    /// Node line numbers, identifiers and content hashes, in line order.
    nodes: Vec<(u64, String, u64)>,
    edges: Vec<EdgeOut>,
    /// The batch's first node-pass fault, as the error text.
    fault: Option<String>,
}

/// A worker's builder and reused buffers.
#[derive(Default)]
struct Hasher {
    b: DigestBuilder,
    line: Vec<u8>,
    text: String,
}

/// The lines of `bytes` with their 1-based numbers from `first + 1`, as
/// `BufRead::lines` splits them (`\n`, then a trailing `\r`), each checked
/// as UTF-8.
fn lines_of<'b>(
    bytes: &'b [u8],
    first: u64,
    name: &'b Path,
) -> impl Iterator<Item = (u64, Result<&'b str, String>)> + 'b {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let empty = bytes.is_empty();
    body.split(|b| *b == b'\n')
        .take(if empty { 0 } else { usize::MAX })
        .zip(first + 1..)
        .map(move |(l, n)| {
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            (
                n,
                std::str::from_utf8(l).map_err(|_| {
                    format!(
                        "read {}: stream did not contain valid UTF-8",
                        name.display()
                    )
                }),
            )
        })
}

/// Parses and hashes one batch of whole lines whose first line follows
/// line `first`. Stops at the first node-pass fault.
fn hash_batch(bytes: &[u8], first: u64, name: &Path, h: &mut Hasher) -> BatchOut {
    let mut out = BatchOut::default();
    for (n, line) in lines_of(bytes, first, name) {
        let at = |e: String| format!("{} line {n}: {e}", name.display());
        let r = line.and_then(|line| {
            if line.trim().is_empty() {
                return Ok(());
            }
            let l: Line<'_> = serde_json::from_str(line).map_err(|e| at(e.to_string()))?;
            if !l.object {
                return Err(at("not an object".into()));
            }
            match l.ty.as_deref() {
                Some("node") => hash_node(n, l, h, &mut out).map_err(at),
                Some("relationship") => {
                    out.edges.push(edge_out(n, &l, h));
                    Ok(())
                }
                t => Err(at(format!("unknown element type {t:?}"))),
            }
        });
        if let Err(e) = r {
            out.fault = Some(e);
            break;
        }
    }
    out
}

/// [`DigestBuilder::node`] of a node line, with its checks in the order
/// of the two-pass reading: labels, properties, identifier.
fn hash_node(n: u64, mut l: Line<'_>, h: &mut Hasher, out: &mut BatchOut) -> Result<(), String> {
    let labels = match &mut l.labels {
        Labels::Missing => &mut [][..],
        Labels::Array(a) => {
            if a.iter().any(Option::is_none) {
                return Err("a label is not a string".into());
            }
            a.sort_unstable_by(|x, y| x.as_deref().cmp(&y.as_deref()));
            &mut a[..]
        }
        Labels::NotArray => return Err("`labels` is not an array".into()),
    };
    h.line.clear();
    h.line.push(b'N');
    h.line
        .extend_from_slice(&(labels.len() as u64).to_le_bytes());
    for l in labels.iter() {
        let l = l.as_deref().unwrap_or_default();
        put(&mut h.line, l);
        match h.b.labels.get_mut(l) {
            Some(c) => *c += 1,
            None => {
                h.b.labels.insert(l.to_owned(), 1);
            }
        }
    }
    write_props(&l.props, &mut h.line, &mut h.text)?;
    let id = id_text(l.id.as_ref())?;
    let hash = murmur3(&h.line);
    h.b.node_hashes.push(hash);
    out.nodes.push((n, id, hash));
    Ok(())
}

/// An edge line's endpoints and the bytes of its hash line before them;
/// its type is counted when those bytes are whole.
fn edge_out(n: u64, l: &Line<'_>, h: &mut Hasher) -> EdgeOut {
    let body = (|| {
        let ty = l
            .label
            .as_deref()
            .ok_or_else(|| "an edge without `label`".to_owned())?;
        let mut line = Vec::with_capacity(64);
        line.push(b'E');
        put(&mut line, ty);
        write_props(&l.props, &mut line, &mut h.text)?;
        match h.b.types.get_mut(ty) {
            Some(c) => *c += 1,
            None => {
                h.b.types.insert(ty.to_owned(), 1);
            }
        }
        Ok(line)
    })();
    EdgeOut {
        line: n,
        start: id_text(l.start.as_ref()),
        end: id_text(l.end.as_ref()),
        body,
    }
}

/// The batches applied in stream order (module section documentation).
#[derive(Default)]
struct Applier {
    /// Node identifier: content hash, and whether a hashed edge used it.
    hash_of: HashMap<String, (u64, bool)>,
    /// Edge hashes.
    edges: DigestBuilder,
    /// Edges whose endpoint was not yet in the stream, in stream order.
    deferred: Vec<EdgeOut>,
    /// The first node-pass fault.
    fault: Option<String>,
    /// The first edge fault: its line and text.
    edge_fault: Option<(u64, String)>,
}

impl Applier {
    fn apply(&mut self, out: BatchOut, name: &Path) {
        if self.fault.is_some() {
            return;
        }
        for (n, id, h) in out.nodes {
            match self.hash_of.get_mut(&id) {
                // A later node of the same identifier replaces the
                // earlier one, as the two-pass reading's map does; an
                // edge already hashed with the earlier one cannot be.
                Some(v) if v.1 && v.0 != h => {
                    self.fault = Some(format!(
                        "{} line {n}: node {id} appears again after an edge that names it: \
                         the digest of a stream needs unique node identifiers",
                        name.display()
                    ));
                    return;
                }
                Some(v) => v.0 = h,
                None => {
                    self.hash_of.insert(id, (h, false));
                }
            }
        }
        for e in out.edges {
            if let Some(e) = self.resolve(e, false, name) {
                self.deferred.push(e);
            }
        }
        if let Some(f) = out.fault {
            self.fault = Some(f);
        }
    }

    /// Hashes `e` when its endpoints are known; returns it when one is
    /// not and `last` is false; records its fault.
    fn resolve(&mut self, e: EdgeOut, last: bool, name: &Path) -> Option<EdgeOut> {
        if self.edge_fault.as_ref().is_some_and(|f| f.0 < e.line) {
            // A fault on an earlier line is the result.
            return None;
        }
        let mut fault = |k: &str, id: &Result<String, String>| -> Result<Option<u64>, String> {
            let id = id.as_ref().map_err(Clone::clone)?;
            match self.hash_of.get_mut(id) {
                Some(v) => {
                    v.1 = true;
                    Ok(Some(v.0))
                }
                None if last => Err(format!("{k} node {id} is not in the export")),
                None => Ok(None),
            }
        };
        let ends = fault("start", &e.start).and_then(|s| match s {
            Some(s) => fault("end", &e.end).map(|t| t.map(|t| (s, t))),
            None => Ok(None),
        });
        let r = ends.and_then(|ends| match (ends, &e.body) {
            (None, _) => Ok(None),
            (Some(_), Err(f)) => Err(f.clone()),
            (Some(st), Ok(_)) => Ok(Some(st)),
        });
        match r {
            Ok(None) => Some(e),
            Ok(Some((s, t))) => {
                if let Ok(mut line) = e.body {
                    line.extend_from_slice(&s.to_le_bytes());
                    line.extend_from_slice(&t.to_le_bytes());
                    self.edges.edge_hashes.push(murmur3(&line));
                }
                None
            }
            Err(f) => {
                self.edge_fault =
                    Some((e.line, format!("{} line {}: {f}", name.display(), e.line)));
                None
            }
        }
    }

    /// Resolves the deferred edges and returns the edge hashes, or the
    /// first fault.
    fn finish(mut self, name: &Path) -> Result<DigestBuilder, String> {
        if let Some(f) = self.fault {
            return Err(f);
        }
        for e in std::mem::take(&mut self.deferred) {
            self.resolve(e, true, name);
        }
        match self.edge_fault {
            Some((_, f)) => Err(f),
            None => Ok(self.edges),
        }
    }
}

/// A batch handed to a worker: its rank in the stream, the number of the
/// line before it, and its bytes.
type Job = (u64, u64, Vec<u8>);

/// The workers of a stream digest: batches in, results out, each with its
/// rank in the stream. A worker is started for each batch handed on until
/// there are `max` of them, so a stream of two batches uses one or two
/// threads, not every available one.
struct Pool {
    tx: Option<std::sync::mpsc::SyncSender<Job>>,
    brx: Arc<Mutex<std::sync::mpsc::Receiver<Job>>>,
    rtx: std::sync::mpsc::Sender<(u64, BatchOut)>,
    rx: std::sync::mpsc::Receiver<(u64, BatchOut)>,
    handles: Vec<std::thread::JoinHandle<DigestBuilder>>,
    max: usize,
    name: PathBuf,
    /// Results that arrived before an earlier batch's.
    pending: BTreeMap<u64, BatchOut>,
    /// The rank of the next batch to apply.
    next: u64,
}

impl Pool {
    fn new(max: usize, name: &Path) -> Pool {
        use std::sync::mpsc;
        // At most this many batches wait for a worker; the stream's writer
        // waits beyond it.
        let (tx, brx) = mpsc::sync_channel::<Job>(2 * max);
        let (rtx, rx) = mpsc::channel::<(u64, BatchOut)>();
        Pool {
            tx: Some(tx),
            brx: Arc::new(Mutex::new(brx)),
            rtx,
            rx,
            handles: Vec::new(),
            max,
            name: name.to_path_buf(),
            pending: BTreeMap::new(),
            next: 0,
        }
    }

    /// Hands a batch on, starting a worker if fewer than `max` run.
    fn send(&mut self, seq: u64, first: u64, bytes: Vec<u8>) -> Result<(), String> {
        if self.handles.len() < self.max {
            let (brx, rtx, name) = (Arc::clone(&self.brx), self.rtx.clone(), self.name.clone());
            let i = self.handles.len();
            let h = std::thread::Builder::new()
                .name(format!(
                    "{}digest-{i}",
                    crate::probes::offcpu::HELPER_PREFIX
                ))
                .spawn(move || {
                    // The digest is framework work (rmp #287): its
                    // allocations are counted aside.
                    let _fw = crate::probes::alloc::framework();
                    let mut h = Hasher::default();
                    loop {
                        let next = brx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok((seq, first, bytes)) = next else { break };
                        let out = hash_batch(&bytes, first, &name, &mut h);
                        if rtx.send((seq, out)).is_err() {
                            break;
                        }
                    }
                    h.b
                })
                .map_err(|e| format!("start a digest worker: {e}"))?;
            self.handles.push(h);
        }
        match &self.tx {
            Some(tx) => tx
                .send((seq, first, bytes))
                .map_err(|_| "the digest workers stopped".to_owned()),
            None => Err("the digest workers stopped".to_owned()),
        }
    }

    /// Applies, in stream order, every result that can be applied now.
    fn drain(&mut self, a: &mut Applier, name: &Path, wait: bool) {
        loop {
            while let Some(out) = self.pending.remove(&self.next) {
                a.apply(out, name);
                self.next += 1;
            }
            let r = if wait {
                self.rx.recv().ok()
            } else {
                self.rx.try_recv().ok()
            };
            match r {
                Some((seq, out)) => {
                    self.pending.insert(seq, out);
                }
                None => return,
            }
        }
    }

    /// Waits for every batch and returns the workers' builders.
    fn finish(mut self, a: &mut Applier, name: &Path) -> Result<Vec<DigestBuilder>, String> {
        drop(self.tx.take());
        // The workers hold the only other senders: the results end when
        // the last worker does.
        let (rtx, _) = std::sync::mpsc::channel();
        drop(std::mem::replace(&mut self.rtx, rtx));
        self.drain(a, name, true);
        let mut builders = Vec::with_capacity(self.handles.len());
        for h in std::mem::take(&mut self.handles) {
            // A worker that panicked loses its hashes: an error, never a
            // digest of part of the graph.
            builders.push(
                h.join()
                    .map_err(|_| "a digest worker panicked".to_owned())?,
            );
        }
        if !self.pending.is_empty() {
            return Err("a digest worker stopped before its batch".to_owned());
        }
        Ok(builders)
    }
}

/// The sprint 9 digest of a JSON Lines export read as a stream (rmp #268;
/// module section documentation): [`JsonlDigest::feed`] the export's
/// bytes in order, then [`JsonlDigest::finish`].
pub struct JsonlDigest {
    /// The export's name, in fault texts.
    name: PathBuf,
    workers: usize,
    /// Bytes after the last whole line handed on.
    pending: Vec<u8>,
    /// Lines handed on so far.
    lines: u64,
    /// Batches handed on so far.
    seq: u64,
    pool: Option<Pool>,
    /// The caller's builder, for batches parsed on its thread.
    own: Hasher,
    applier: Applier,
    /// A fault of the pool itself (a worker that could not start).
    broken: Option<String>,
}

impl JsonlDigest {
    /// A digest of the export named `name` (in fault texts), parsed on up
    /// to `workers` threads once it outgrows one batch.
    #[must_use]
    pub fn new(name: &Path, workers: usize) -> JsonlDigest {
        JsonlDigest {
            name: name.to_path_buf(),
            workers: workers.max(1),
            pending: Vec::new(),
            lines: 0,
            seq: 0,
            pool: None,
            own: Hasher::default(),
            applier: Applier::default(),
            broken: None,
        }
    }

    /// Takes the next bytes of the export.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        if self.pending.len() >= BATCH_BYTES
            && let Some(cut) = self.pending.iter().rposition(|b| *b == b'\n')
        {
            let tail = self.pending.split_off(cut + 1);
            let batch = std::mem::replace(&mut self.pending, tail);
            self.hand_on(batch, false);
        }
    }

    /// Parses `batch` (whole lines; the last batch may end without a
    /// newline) on this thread or in the pool.
    fn hand_on(&mut self, batch: Vec<u8>, last: bool) {
        let first = self.lines;
        self.lines += batch.iter().filter(|b| **b == b'\n').count() as u64;
        let seq = self.seq;
        self.seq += 1;
        if self.workers > 1 && self.pool.is_none() && !last {
            self.pool = Some(Pool::new(self.workers, &self.name));
        }
        match &mut self.pool {
            Some(p) => {
                if let Err(e) = p.send(seq, first, batch)
                    && self.broken.is_none()
                {
                    self.broken = Some(e);
                }
                p.drain(&mut self.applier, &self.name, false);
            }
            None => {
                let out = hash_batch(&batch, first, &self.name, &mut self.own);
                self.applier.apply(out, &self.name);
            }
        }
    }

    /// The digest of every byte fed.
    ///
    /// # Errors
    ///
    /// The first line in stream order the export never writes (as
    /// [`graph_digest_of_jsonl_with`]), or a worker that failed.
    pub fn finish(mut self) -> Result<GraphDigest, String> {
        if !self.pending.is_empty() {
            let batch = std::mem::take(&mut self.pending);
            self.hand_on(batch, true);
        }
        let mut all = std::mem::take(&mut self.own.b);
        if let Some(p) = self.pool.take() {
            for b in p.finish(&mut self.applier, &self.name)? {
                all.merge(b);
            }
        }
        if let Some(e) = self.broken {
            return Err(e);
        }
        all.merge(self.applier.finish(&self.name)?);
        Ok(all.finish())
    }
}

/// The sprint 9 digest of the graph exported in JSON Lines to `file`
/// ([`graph_digest_of_jsonl_with`] on every available thread).
///
/// # Errors
///
/// As [`graph_digest_of_jsonl_with`].
pub fn graph_digest_of_jsonl(file: &Path) -> Result<GraphDigest, String> {
    graph_digest_of_jsonl_with(file, available_workers())
}

/// The threads a digest parses on: every available one.
fn available_workers() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// The sprint 9 digest of the graph exported in JSON Lines to `file`, on
/// up to `workers` threads: the file read once, as a stream
/// ([`JsonlDigest`]). Each edge finds the content hashes of its endpoints
/// wherever they are in the file; the digest sorts the hashes, so it does
/// not depend on the order they are made in. The digest is the one the
/// `serde_json::Value` reading gave (rmp #217).
///
/// # Errors
///
/// The file cannot be read, or holds a line the export never writes: the
/// first such line in file order (any line that does not parse, or a
/// node's fault, before an edge's fault).
pub fn graph_digest_of_jsonl_with(file: &Path, workers: usize) -> Result<GraphDigest, String> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(file).map_err(|e| format!("open {}: {e}", file.display()))?;
    let mut d = JsonlDigest::new(file, workers);
    let mut buf = vec![0u8; BATCH_BYTES];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => d.feed(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("read {}: {e}", file.display())),
        }
    }
    d.finish()
}

// ---------------------------------------------------------------------
// The export straight into the digest (rmp #268).
//
// lpg writes an export through the database's `Storage` (TS-26 Export
// files: a temporary file, `sync_data`, `rename_noreplace`, `sync_dir` of
// the location). [`SinkStorage`] wraps the run's storage: in a location
// registered by [`ExportSink::register`], the file the export creates is
// a [`JsonlDigest`] fed by its writes, nothing is written to any file
// system, and the location itself need not exist. Every other path goes
// to the wrapped storage unchanged. A location registered by
// [`ExportSink::register_discarding`] takes the export's bytes and keeps
// none (rmp #287): the `GraphDigest` task measures lpg's export into it,
// then digests a second export after its window. The digest's work, on
// lpg's writing thread and on the digest workers, allocates in the
// framework's account ([`crate::probes::alloc::framework`]).
// ---------------------------------------------------------------------

/// One registered location and its stream.
struct Sink {
    dir: PathBuf,
    /// The file name the export is asked to write.
    name: String,
    workers: usize,
    /// Whether the export's bytes are discarded instead of digested.
    discard: bool,
    /// The stream, once the export created its file; `None` before.
    state: Mutex<SinkState>,
}

#[derive(Default)]
enum SinkState {
    #[default]
    Waiting,
    Open {
        /// The stream; `None` in a discarding location.
        digest: Option<Box<JsonlDigest>>,
        /// Bytes fed so far: the next write's offset.
        len: u64,
    },
    Taken,
}

/// The registered locations (few: one per digest in progress).
static SINKS: Mutex<Vec<Arc<Sink>>> = Mutex::new(Vec::new());
/// How many are registered: the storage calls skip the lock when none is.
static SINKS_ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The sink of the location `dir`, if registered.
fn sink_of(dir: Option<&Path>) -> Option<Arc<Sink>> {
    // Acquire: pairs with the release of `register`, so that a location
    // registered before the export started is seen.
    if SINKS_ACTIVE.load(Ordering::Acquire) == 0 {
        return None;
    }
    let dir = dir?;
    SINKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|s| s.dir == dir)
        .cloned()
}

/// A location whose export is digested as it is written (module section
/// documentation): register it, export into it through a database whose
/// storage is a [`SinkStorage`], then [`ExportSink::finish`]. Dropping it
/// unregisters the location.
pub struct ExportSink {
    sink: Arc<Sink>,
}

impl ExportSink {
    /// Registers `dir` (which need not exist, and must be used by nothing
    /// else) for an export of one file named `name`, digested on up to
    /// every available thread.
    #[must_use]
    pub fn register(dir: &Path, name: &str) -> ExportSink {
        ExportSink::register_as(dir, name, false)
    }

    /// Registers `dir` as [`ExportSink::register`] does, for an export
    /// whose bytes are counted and discarded ([`ExportSink::discarded`]):
    /// no digest, no file (rmp #287). It starts no digest worker, so it
    /// asks the system for no thread count (rmp #297).
    #[must_use]
    pub fn register_discarding(dir: &Path, name: &str) -> ExportSink {
        ExportSink::register_as(dir, name, true)
    }

    fn register_as(dir: &Path, name: &str, discard: bool) -> ExportSink {
        let sink = Arc::new(Sink {
            dir: dir.to_path_buf(),
            name: name.to_owned(),
            // rmp #297: `available_parallelism` reads the cgroup files; a
            // discarding sink never uses the count.
            workers: if discard { 1 } else { available_workers() },
            discard,
            state: Mutex::new(SinkState::Waiting),
        });
        SINKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&sink));
        SINKS_ACTIVE.fetch_add(1, Ordering::Release);
        ExportSink { sink }
    }

    /// The digest of the export written into the location.
    ///
    /// # Errors
    ///
    /// No export wrote into the location (its database's storage is not a
    /// [`SinkStorage`]), or the digest's errors ([`JsonlDigest::finish`]).
    pub fn finish(self) -> Result<GraphDigest, String> {
        let state = std::mem::replace(
            &mut *self
                .sink
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            SinkState::Taken,
        );
        match state {
            SinkState::Open {
                digest: Some(d), ..
            } => d.finish(),
            SinkState::Open { digest: None, .. } => Err(format!(
                "the location {} discards its export: it has no digest",
                self.sink.dir.display()
            )),
            SinkState::Waiting | SinkState::Taken => Err(format!(
                "no export reached the digest of {}: the database's storage is not a SinkStorage",
                self.sink.dir.display()
            )),
        }
    }

    /// The bytes the export wrote into a location of
    /// [`ExportSink::register_discarding`].
    ///
    /// # Errors
    ///
    /// No export wrote into the location (its database's storage is not a
    /// [`SinkStorage`]).
    pub fn discarded(&self) -> Result<u64, String> {
        match &*self
            .sink
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            SinkState::Open { len, .. } => Ok(*len),
            SinkState::Waiting | SinkState::Taken => Err(format!(
                "no export reached {}: the database's storage is not a SinkStorage",
                self.sink.dir.display()
            )),
        }
    }
}

impl Drop for ExportSink {
    fn drop(&mut self) {
        let mut sinks = SINKS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = sinks.iter().position(|s| Arc::ptr_eq(s, &self.sink)) {
            sinks.swap_remove(i);
            SINKS_ACTIVE.fetch_sub(1, Ordering::Release);
        }
    }
}

/// A [`lpg::storage::Storage`] that digests exports into the locations of
/// [`ExportSink`]s and forwards every other call to `inner` (module
/// section documentation).
pub struct SinkStorage {
    inner: Arc<dyn Storage>,
}

impl SinkStorage {
    /// `inner` behind the export sinks. A task's logic calls it, so its
    /// allocation is counted as the framework's (rmp #328).
    #[must_use]
    pub fn wrap(inner: Arc<dyn Storage>) -> Arc<dyn Storage> {
        let _fw = crate::probes::alloc::framework();
        Arc::new(SinkStorage { inner })
    }
}

fn unsupported(what: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("{what} in a digest sink"),
    )
}

impl Storage for SinkStorage {
    fn open(&self, path: &Path) -> std::io::Result<Box<dyn StorageFile>> {
        if sink_of(path.parent()).is_some() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.inner.open(path)
    }

    fn create(&self, path: &Path) -> std::io::Result<Box<dyn StorageFile>> {
        let Some(sink) = sink_of(path.parent()) else {
            return self.inner.create(path);
        };
        let _fw = crate::probes::alloc::framework();
        let mut st = sink.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*st, SinkState::Waiting) {
            return Err(unsupported("a second file"));
        }
        *st = SinkState::Open {
            digest: (!sink.discard)
                .then(|| Box::new(JsonlDigest::new(&sink.dir.join(&sink.name), sink.workers))),
            len: 0,
        };
        drop(st);
        Ok(Box::new(SinkFile { sink }))
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        if sink_of(path.parent()).is_some() {
            // An export that failed removes its file: the stream's digest
            // is then never asked for (the export's error is).
            return Ok(());
        }
        self.inner.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if sink_of(from.parent()).is_some() {
            return Ok(());
        }
        self.inner.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if sink_of(from.parent()).is_some() {
            return Ok(());
        }
        self.inner.rename_noreplace(from, to)
    }

    fn list(&self, dir: &Path) -> std::io::Result<Vec<std::ffi::OsString>> {
        if sink_of(Some(dir)).is_some() {
            return Ok(Vec::new());
        }
        self.inner.list(dir)
    }

    fn create_dir(&self, path: &Path) -> std::io::Result<()> {
        self.inner.create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        if sink_of(Some(dir)).is_some() {
            return Ok(());
        }
        self.inner.sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> std::io::Result<Box<dyn lpg::storage::StorageLock>> {
        self.inner.try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> std::io::Result<u64> {
        self.inner.available_space(dir)
    }

    fn allows_temp_locations(&self) -> bool {
        self.inner.allows_temp_locations()
    }
}

/// The file an export writes into a sink: its writes feed the stream.
struct SinkFile {
    sink: Arc<Sink>,
}

impl StorageFile for SinkFile {
    fn read_at(&self, _: &mut [u8], _: u64) -> std::io::Result<usize> {
        Err(unsupported("a read"))
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()> {
        // Called on lpg's writing thread; the digest's work is the
        // framework's (rmp #287).
        let _fw = crate::probes::alloc::framework();
        let mut st = self
            .sink
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &mut *st {
            SinkState::Open { digest, len } if *len == offset => {
                if let Some(d) = digest {
                    d.feed(buf);
                }
                *len += buf.len() as u64;
                Ok(())
            }
            SinkState::Open { .. } => Err(unsupported("a write that does not append")),
            SinkState::Waiting | SinkState::Taken => Err(unsupported("a write after the digest")),
        }
    }

    fn sync_data(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn set_len(&self, len: u64) -> std::io::Result<()> {
        if self.len()? == len {
            Ok(())
        } else {
            Err(unsupported("a length change"))
        }
    }

    fn len(&self) -> std::io::Result<u64> {
        match &*self
            .sink
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            SinkState::Open { len, .. } => Ok(*len),
            SinkState::Waiting | SinkState::Taken => Ok(0),
        }
    }

    fn reserve(&self, _: u64, _: u64) -> std::io::Result<()> {
        // Nothing is stored, so nothing can run out of space.
        Ok(())
    }
}
