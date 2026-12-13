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
//!   the one sprint 9 computes for the same graph.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::BufRead as _;
use std::path::Path;

use lpg::Value;
use serde_json::Value as Json;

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
    pub fn node(&mut self, labels: &[String], props: &[(String, String)]) -> u64 {
        let mut sorted: Vec<&String> = labels.iter().collect();
        sorted.sort();
        let mut line = vec![b'N'];
        line.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
        for l in sorted {
            put(&mut line, l);
            *self.labels.entry(l.clone()).or_default() += 1;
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
        *self.types.entry(ty.to_owned()).or_default() += 1;
        self.edge_hashes.push(murmur3(&line));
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

/// The type name and lexical form of a JSON value of a JSON Lines export
/// (lpg `ops/bulk/jsonl.rs` `to_json`): `None` for a JSON value the export
/// never writes (null, an integer beyond `i64`, an untagged object).
fn json_scalar(j: &Json) -> Option<(String, String)> {
    Some(match j {
        Json::Bool(b) => ("BOOLEAN".into(), if *b { "TRUE" } else { "FALSE" }.into()),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                ("INTEGER".into(), i.to_string())
            } else if n.is_u64() {
                return None;
            } else {
                ("FLOAT".into(), float_text(n.as_f64()?))
            }
        }
        Json::String(s) => {
            let mut out = String::new();
            quote(s, '\'', &mut out);
            ("STRING".into(), out)
        }
        Json::Object(m) => match (m.get("$lpg_type"), m.get("$value"), m.len()) {
            (Some(Json::String(t)), Some(Json::String(v)), 2) => (t.clone(), v.clone()),
            _ => return None,
        },
        Json::Null | Json::Array(_) => return None,
    })
}

/// Whether a type name is written bare inside a list (lpg
/// `TypeName::self_describing`).
fn self_describing(t: &str) -> bool {
    matches!(
        t,
        "BOOLEAN" | "INTEGER" | "FLOAT" | "STRING" | "BYTES" | "RECORD"
    ) || t.starts_with("LIST<")
}

/// lpg's `annotated` text, `<type name>:<lexical form>`, of a property
/// value as a JSON Lines export writes it (module documentation).
///
/// # Errors
///
/// A JSON value the export never writes.
pub fn annotated(j: &Json) -> Result<String, String> {
    if let Json::Array(items) = j {
        let mut elems = Vec::with_capacity(items.len());
        for i in items {
            elems.push(json_scalar(i).ok_or_else(|| format!("an unexpected list element {i}"))?);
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
        return Ok(out);
    }
    let (t, lex) = json_scalar(j).ok_or_else(|| format!("an unexpected property value {j}"))?;
    Ok(format!("{t}:{lex}"))
}

fn props_of(o: &serde_json::Map<String, Json>) -> Result<Vec<(String, String)>, String> {
    match o.get("properties") {
        None => Ok(Vec::new()),
        Some(Json::Object(p)) => p
            .iter()
            .map(|(k, v)| Ok((k.clone(), annotated(v)?)))
            .collect(),
        Some(other) => Err(format!("`properties` is not an object: {other}")),
    }
}

fn id_of(v: Option<&Json>) -> Result<String, String> {
    match v {
        Some(Json::String(s)) => Ok(s.clone()),
        other => Err(format!("an element id is not a JSON string: {other:?}")),
    }
}

/// The sprint 9 digest of the graph exported in JSON Lines to `file`:
/// nodes in a first pass, edges in a second, so that each edge finds the
/// content hashes of its endpoints.
///
/// # Errors
///
/// The file cannot be read, or holds a line the export never writes.
pub fn graph_digest_of_jsonl(file: &Path) -> Result<GraphDigest, String> {
    let open = || {
        std::fs::File::open(file)
            .map(std::io::BufReader::new)
            .map_err(|e| format!("open {}: {e}", file.display()))
    };
    let mut b = DigestBuilder::default();
    let mut hash_of: HashMap<String, u64> = HashMap::new();
    for pass in 0..2 {
        for (n, line) in open()?.lines().enumerate() {
            let line = line.map_err(|e| format!("read {}: {e}", file.display()))?;
            if line.trim().is_empty() {
                continue;
            }
            let at = |e: String| format!("{} line {}: {e}", file.display(), n + 1);
            let j: Json = serde_json::from_str(&line).map_err(|e| at(e.to_string()))?;
            let o = j.as_object().ok_or_else(|| at("not an object".into()))?;
            match (o.get("type").and_then(Json::as_str), pass) {
                (Some("node"), 0) => {
                    let labels: Vec<String> = match o.get("labels") {
                        None => Vec::new(),
                        Some(Json::Array(a)) => a
                            .iter()
                            .map(|l| {
                                l.as_str()
                                    .map(str::to_owned)
                                    .ok_or_else(|| at("a label is not a string".into()))
                            })
                            .collect::<Result<_, _>>()?,
                        Some(_) => return Err(at("`labels` is not an array".into())),
                    };
                    let props = props_of(o).map_err(at)?;
                    let h = b.node(&labels, &props);
                    hash_of.insert(id_of(o.get("id")).map_err(at)?, h);
                }
                (Some("relationship"), 1) => {
                    let end_id = |k: &str| {
                        id_of(o.get(k).and_then(|e| e.get("id"))).and_then(|id| {
                            hash_of
                                .get(&id)
                                .copied()
                                .ok_or_else(|| format!("{k} node {id} is not in the export"))
                        })
                    };
                    let (s, e) = (end_id("start").map_err(at)?, end_id("end").map_err(at)?);
                    let ty = o
                        .get("label")
                        .and_then(Json::as_str)
                        .ok_or_else(|| at("an edge without `label`".into()))?;
                    let props = props_of(o).map_err(at)?;
                    b.edge(s, e, ty, &props);
                }
                (Some("node" | "relationship"), _) => {}
                (t, _) => return Err(at(format!("unknown element type {t:?}"))),
            }
        }
    }
    Ok(b.finish())
}
