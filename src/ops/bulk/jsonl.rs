//! JSON Lines (TS-26 Export layouts; FR-IMP-006; rmp #59).
//!
//! **Layout**, as APOC writes it (R-APOC @ `e52bc20`
//! `core/src/main/java/apoc/export/json/JsonFormatSerializer.java:37-116`,
//! Apache-2.0, `Copyright (c) "Neo4j" Neo4j Sweden AB [http://neo4j.com]`;
//! notice in `LICENSE-APACHE`; the layout is ported): one object per node,
//! `{"type": "node", "id", "labels", "properties"}`, and per edge,
//! `{"type": "relationship", "id", "label", "properties", "start",
//! "end"}`; `id` is a JSON string; `start` and `end` are `{"id",
//! "labels"}`; `labels` and `properties` are left out when empty, as
//! APOC does. The object of an undirected edge also has `"directed":
//! false`, which APOC's layout has not; an edge without the key is
//! directed. Import reads only the `id` of `start` and `end`; APOC also
//! writes the `properties` of those nodes there. Any other key at one of
//! these places makes the line invalid (22N05; rmp #457).
//!
//! **Values** (TS-26 table): a boolean, an integer, a finite float, a
//! string and a list of BOOLEAN, INTEGER, FLOAT, STRING, a temporal
//! instant or POINT are JSON values (an array's elements by the same
//! rules); every other value, a non-finite float among them, is a tagged
//! object `{"$lpg_type": <type name>, "$value": <lexical form>}`. Every
//! JSON object in a value position is read as a tagged object. A line with
//! an object that holds one key twice is invalid (22N05; rmp #452): the
//! reader would keep the last value and lose the other. A JSON
//! `null` property value is invalid (22004); an integer outside the `i64`
//! range is invalid (22003), also where serde_json would read it as a
//! rounded float ([`shape_of`]); `-0` is the float that serde_json reads
//! (TS-26).
//!
//! The reader reads its file twice, nodes first, then edges (TS-26
//! Records); each line is one `serde_json::from_slice` call. The memory of
//! a long line is charged to the cap before it is parsed ([`json_counts`];
//! rmp #387).

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};

use super::ExportSummary;
use super::export::{ContentsMap, EdgeOut, NodeOut, Rows, each_edge_tx, each_node};
use super::files::{BUFFER, Reader, RecordMemory, SMALL_TEXT, TEXT_COPIES, Writer, io_error};
use super::model::{
    EdgeIn, Invalid, NodeIn, Pos, Sink, Source, give, lexical_error, nested_memory,
};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::Storage;
use crate::storage::engine::Engine;
use crate::storage::graph::Graph;
use crate::storage::pool::Pool;
use crate::sync::Arc;
use crate::tx::Transaction;
use crate::types::Value;
use crate::types::lexical::{Contents, NoContents, TypeName, lexical_with, parse};

const TYPE: &str = "$lpg_type";
const VALUE: &str = "$value";

/// Whether a list of element type `t` is a JSON array (TS-26 table).
fn array_element(t: &TypeName) -> bool {
    matches!(
        t,
        TypeName::Boolean
            | TypeName::Integer
            | TypeName::Float
            | TypeName::String
            | TypeName::Date
            | TypeName::LocalTime
            | TypeName::ZonedTime
            | TypeName::LocalDateTime
            | TypeName::ZonedDateTime
            | TypeName::Point
    )
}

fn tagged(v: &Value, c: &dyn Contents) -> Json {
    let mut m = Map::new();
    m.insert(TYPE.into(), Json::String(TypeName::of(v).to_string()));
    m.insert(VALUE.into(), Json::String(lexical_with(v, c)));
    Json::Object(m)
}

/// The JSON form of `v` (module documentation).
pub(crate) fn to_json(v: &Value, c: &dyn Contents) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::from(*i),
        Value::Float(x) if x.is_finite() => {
            serde_json::Number::from_f64(*x).map_or_else(|| tagged(v, c), Json::Number)
        }
        Value::String(s) => Json::String(s.to_string()),
        Value::List(items) => match TypeName::of(v) {
            TypeName::List(Some(t)) if array_element(&t) => {
                Json::Array(items.iter().map(|i| to_json(i, c)).collect())
            }
            _ => tagged(v, c),
        },
        _ => tagged(v, c),
    }
}

/// The error of an integer outside the `i64` range.
fn wide() -> Error {
    Error::new(
        codes::C22003,
        "numeric value out of range: a JSON integer outside the 64-bit range",
    )
}

/// The value of the JSON form `j` (module documentation).
///
/// # Errors
///
/// 22004 for `null`, 22003 for an integer outside the `i64` range, 22N05
/// for an object that is not a tagged object or names an unknown type,
/// and the error of [`lexical_error`] for a lexical form that does not
/// read.
pub(crate) fn from_json(j: &Json) -> Result<Value, Error> {
    Ok(match j {
        Json::Null => {
            return Err(Error::new(
                codes::C22004,
                "null value not allowed: a JSON null property value",
            ));
        }
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if n.is_u64() {
                return Err(wide());
            } else {
                Value::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Json::String(s) => Value::string(s),
        Json::Array(items) => Value::List(
            items
                .iter()
                .map(from_json)
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        ),
        Json::Object(m) => {
            let (Some(Json::String(t)), Some(Json::String(text)), 2) =
                (m.get(TYPE), m.get(VALUE), m.len())
            else {
                return Err(super::invalid_input(
                    "a JSON object that is not a tagged object",
                ));
            };
            let t =
                TypeName::parse(t).ok_or_else(|| super::invalid_input("an unknown type name"))?;
            parse(&t, text).ok_or_else(|| lexical_error(&t))?
        }
    })
}

fn properties(props: &[(String, Value)], c: &dyn Contents) -> Json {
    Json::Object(
        props
            .iter()
            .map(|(k, v)| (k.clone(), to_json(v, c)))
            .collect(),
    )
}

fn labels_json(labels: &[String]) -> Json {
    Json::Array(labels.iter().map(|l| Json::String(l.clone())).collect())
}

/// The object of node `n` (APOC layout).
pub(crate) fn node_object(n: &NodeOut) -> Json {
    let mut m = Map::new();
    m.insert("type".into(), Json::String("node".into()));
    m.insert("id".into(), Json::String(n.id.to_string()));
    if !n.labels.is_empty() {
        m.insert("labels".into(), labels_json(&n.labels));
    }
    if !n.props.is_empty() {
        m.insert("properties".into(), properties(&n.props, &NoContents));
    }
    Json::Object(m)
}

/// The object of edge `e`, its endpoints with labels `start` and `end`
/// (APOC layout).
pub(crate) fn edge_object(e: &EdgeOut, start: &[String], end: &[String]) -> Json {
    let end_point = |id: u64, labels: &[String]| {
        let mut m = Map::new();
        m.insert("id".into(), Json::String(id.to_string()));
        if !labels.is_empty() {
            m.insert("labels".into(), labels_json(labels));
        }
        Json::Object(m)
    };
    let mut m = Map::new();
    m.insert("type".into(), Json::String("relationship".into()));
    m.insert("id".into(), Json::String(e.id.to_string()));
    m.insert("label".into(), Json::String(e.ty.clone()));
    if !e.props.is_empty() {
        m.insert("properties".into(), properties(&e.props, &NoContents));
    }
    if !e.directed {
        m.insert("directed".into(), Json::Bool(false));
    }
    m.insert("start".into(), end_point(e.src, start));
    m.insert("end".into(), end_point(e.dst, end));
    Json::Object(m)
}

fn line(w: &mut Writer, j: &Json) -> Result<(), Error> {
    serde_json::to_writer(&mut *w, j).map_err(|e| io_error(e.into()))?;
    w.write_all(b"\n").map_err(io_error)
}

/// Writes graph `g` as JSON Lines: its nodes, then its edges.
///
/// # Errors
///
/// Storage and I/O errors.
pub(crate) fn write_graph(
    engine: &Engine,
    tx: &mut Transaction,
    g: &Graph,
    w: &mut Writer,
    summary: &mut ExportSummary,
) -> Result<(), Error> {
    each_node(engine, tx, g, &mut |n| {
        summary.nodes += 1;
        line(w, &node_object(&n))
    })?;
    // The endpoints' labels, read per edge in the same snapshot.
    let label_names = |tx: &mut Transaction, id: u64| -> Result<Vec<String>, Error> {
        Ok(match tx.node(g, id)? {
            Some((labels, _)) => labels
                .into_iter()
                .filter_map(|t| engine.token_name(t).map(|(_, n)| n))
                .collect(),
            None => Vec::new(),
        })
    };
    each_edge_tx(engine, tx, g, &mut |tx, e| {
        let (s, t) = (label_names(tx, e.src)?, label_names(tx, e.dst)?);
        summary.edges += 1;
        line(w, &edge_object(&e, &s, &t))
    })
}

/// Writes the rows of a query result, one object per row, its keys the
/// result's columns (TS-26 Query results).
///
/// # Errors
///
/// The statement's errors; I/O errors.
pub(crate) fn write_rows(
    rows: &mut dyn Rows,
    w: &mut Writer,
    summary: &mut ExportSummary,
) -> Result<(), Error> {
    let columns = rows.columns();
    let mut contents = ContentsMap::default();
    while let Some(row) = rows.next_row(&mut contents)? {
        let m: Map<String, Json> = columns
            .iter()
            .zip(&row)
            .map(|(c, v)| (c.clone(), to_json(v, &contents)))
            .collect();
        line(w, &Json::Object(m))?;
        summary.rows += 1;
        contents = ContentsMap::default();
    }
    Ok(())
}

/// The callback of [`each_line`]: a line's number and its object, or an
/// invalid record.
pub(crate) type LineFn<'a> =
    dyn FnMut(u64, Result<Map<String, Json>, Invalid>) -> Result<(), Error> + 'a;

/// A JSON Lines input file.
pub(crate) struct Input<'s> {
    storage: &'s dyn Storage,
    location: PathBuf,
    name: Arc<str>,
    edge_type: Option<&'s str>,
    pool: &'s Pool,
}

impl<'s> Input<'s> {
    pub(crate) fn new(
        storage: &'s dyn Storage,
        location: &Path,
        file: &'s super::InputFile,
        pool: &'s Pool,
    ) -> Input<'s> {
        Input {
            storage,
            pool,
            location: location.to_path_buf(),
            name: Arc::from(&*file.name),
            edge_type: file.edge_type.as_deref(),
        }
    }

    /// Calls `f` with each non-empty line's number and object.
    fn lines(&self, f: &mut LineFn<'_>) -> Result<(), Error> {
        let r = Reader::open(self.storage, &self.location, &self.name)?;
        each_line(r, &self.name, Some(self.pool), f)
    }
}

/// Bytes charged per array item or object of a JSON line: the slots of the
/// parsed array and of the list value made from it, doubled as they grow.
/// A fixed estimate above what `tests::robust` measures.
const JSON_ITEM: u64 = 160;

/// Bytes charged per object field besides [`JSON_ITEM`]: its place in the
/// parsed map, its key, and the property and token names made from it.
const JSON_FIELD: u64 = 320;

/// The items and the fields of a JSON text: its `,`, `[` and `{`, and its
/// `:`, outside strings.
fn json_counts(text: &[u8]) -> (u64, u64) {
    let (mut items, mut fields) = (1u64, 0u64);
    let (mut string, mut escaped) = (false, false);
    for &b in text {
        if string {
            string = escaped || b != b'"';
            escaped = !escaped && b == b'\\';
            continue;
        }
        match b {
            b'"' => string = true,
            b',' | b'[' | b'{' => items += 1,
            b':' => fields += 1,
            _ => {}
        }
    }
    (items, fields)
}

/// The fields of every object in `j`, and whether it holds a float of
/// magnitude 2^63 or more. The fields are fewer than the text has
/// ([`json_counts`]) if an object of the text holds a key twice, as
/// [`Map`] keeps the last one. Such a float may be an integer of the text
/// ([`wide_integer`]). serde_json bounds the depth of `j` to 128.
fn shape_of(j: &Json) -> (u64, bool) {
    let sum = |(n, wide): (u64, bool), j: &Json| {
        let (m, w) = shape_of(j);
        (n + m, wide || w)
    };
    match j {
        Json::Array(a) => a.iter().fold((0, false), sum),
        Json::Object(m) => m.values().fold((m.len() as u64, false), sum),
        Json::Number(n) if n.is_f64() => {
            let x = n.as_f64().unwrap_or(f64::INFINITY);
            (0, x.abs() >= 9_223_372_036_854_775_808.0)
        }
        _ => (0, false),
    }
}

/// Whether the valid JSON `text` holds, outside strings, a number without
/// fraction or exponent that serde_json does not read as an integer: one
/// below -2^63 or above 2^64 - 1 (rmp #457).
fn wide_integer(text: &[u8]) -> bool {
    let number = |b: &u8| matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E');
    let mut at = 0;
    while let Some(&b) = text.get(at) {
        match b {
            b'"' => {
                at += 1;
                while text.get(at).is_some_and(|b| *b != b'"') {
                    at += if text[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
            }
            b'0'..=b'9' | b'-' => {
                let len = text[at..].iter().take_while(|b| number(b)).count();
                let n = std::str::from_utf8(&text[at..at + len]).unwrap_or("");
                let integer = !n.contains(['.', 'e', 'E']);
                if integer && n.parse::<i64>().is_err() && n.parse::<u64>().is_err() {
                    return true;
                }
                at += len;
            }
            _ => at += 1,
        }
    }
    false
}

/// The memory of the lists and records that the tagged objects of `j` hold
/// as text ([`nested_memory`]). serde_json bounds the depth of `j` to 128.
fn tagged_memory(j: &Json) -> u64 {
    match j {
        Json::Array(a) => a.iter().map(tagged_memory).sum(),
        Json::Object(m) => match (m.get(TYPE), m.get(VALUE)) {
            (Some(Json::String(t)), Some(Json::String(text))) => nested_memory(t, text),
            _ => m.values().map(tagged_memory).sum(),
        },
        _ => 0,
    }
}

/// Calls `f` with each non-empty line of `r` and its object, or an
/// invalid record for a line that is not a JSON object, holds an object
/// with a repeated key or holds an integer that serde_json rounds (the reader of [`Input`] and of the `jsonl_read` fuzz
/// target). A long line's memory is charged to `pool` as it is read, then
/// before it is parsed ([`json_counts`]).
pub(crate) fn each_line(
    mut r: impl BufRead,
    name: &Arc<str>,
    pool: Option<&Pool>,
    f: &mut LineFn<'_>,
) -> Result<(), Error> {
    let mut mem = RecordMemory::new(pool);
    let mut buf = Vec::new();
    let mut n = 0u64;
    loop {
        buf.clear();
        if buf.capacity() > 2 * BUFFER {
            buf = Vec::new();
        }
        mem.end();
        loop {
            let got = r
                .by_ref()
                .take(BUFFER as u64)
                .read_until(b'\n', &mut buf)
                .map_err(io_error)?;
            if got < BUFFER || buf.last() == Some(&b'\n') {
                break;
            }
            // The buffer doubles as it grows.
            mem.need(2 * (buf.len() + BUFFER) as u64)?;
        }
        if buf.is_empty() {
            return Ok(());
        }
        n += 1;
        let long = buf.len() > SMALL_TEXT;
        if buf.capacity() > 2 * BUFFER {
            buf.shrink_to_fit();
        }
        let text = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        if text.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let (items, fields) = json_counts(text);
        // The memory the line takes when it is parsed and converted.
        let memory = if long {
            TEXT_COPIES * text.len() as u64 + JSON_ITEM * items + JSON_FIELD * fields
        } else {
            0
        };
        mem.need(memory)?;
        let parsed = serde_json::from_slice::<Json>(text);
        if long && let Ok(j) = &parsed {
            mem.need(memory + tagged_memory(j))?;
        }
        let invalid = |id: Option<String>, e: Error| {
            Err(Invalid {
                file: name.clone(),
                pos: Pos::Line(n),
                id,
                space: String::new(),
                error: Box::new(e),
            })
        };
        let shape = parsed.as_ref().map_or((0, false), shape_of);
        let item = match parsed {
            Ok(Json::Object(_)) if shape.0 != fields => invalid(
                node_id(text),
                super::invalid_input("a line with a JSON object that holds one key twice"),
            ),
            Ok(Json::Object(_)) if shape.1 && wide_integer(text) => invalid(node_id(text), wide()),
            Ok(Json::Object(m)) => Ok(m),
            _ => invalid(
                None,
                super::invalid_input("a line that is not a JSON object"),
            ),
        };
        f(n, item)?;
    }
}

/// The text of the value of `key` in the JSON object `text`, if the object
/// itself holds the key exactly once. `None` for a text that is no object.
fn only<'t>(text: &'t [u8], key: &str) -> Option<&'t [u8]> {
    let (mut depth, mut at) = (0u32, 0);
    // Where the value of the key starts, and the value once it has ended.
    let (mut start, mut found) = (None, None);
    while let Some(&b) = text.get(at) {
        match b {
            b'"' => {
                let from = at;
                at += 1;
                while text.get(at).is_some_and(|b| *b != b'"') {
                    at += if text[at] == b'\\' { 2 } else { 1 };
                }
                let rest = text.get(at + 1..)?;
                let space = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
                if depth == 1
                    && rest.get(space) == Some(&b':')
                    && serde_json::from_slice::<String>(&text[from..=at]).is_ok_and(|k| k == key)
                {
                    if found.is_some() {
                        return None;
                    }
                    at += space + 1;
                    start = Some(at + 1);
                }
            }
            b'{' | b'[' => depth += 1,
            b',' | b'}' | b']' => {
                if depth == 1
                    && let Some(from) = start.take()
                {
                    found = Some(&text[from..at]);
                }
                depth = depth.saturating_sub(u32::from(b != b','));
            }
            _ => {}
        }
        at += 1;
    }
    found
}

/// The identifier of the node on the line `text`, a JSON object that is an
/// invalid record: none if it does not say once that it is a node and once
/// which, or if the identifier is an integer that serde_json
/// rounds.
fn node_id(text: &[u8]) -> Option<String> {
    let ty = only(text, "type")?;
    let id = only(text, "id").filter(|t| !wide_integer(t))?;
    if serde_json::from_slice::<Json>(ty).ok()? != "node" {
        return None;
    }
    id_of(serde_json::from_slice(id).ok().as_ref())
}

/// The identifier of a JSON `id` field: a string, or a number written as
/// text.
fn id_of(j: Option<&Json>) -> Option<String> {
    match j? {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Fails with 22N05 if `m` holds a key that is not one of `keys` (rmp
/// #457): its content would be lost.
fn check_keys(m: &Map<String, Json>, keys: &[&str]) -> Result<(), Error> {
    match m.keys().find(|k| !keys.contains(&k.as_str())) {
        None => Ok(()),
        Some(k) => {
            // A key may be as long as its line.
            let k: String = k.chars().take(64).collect();
            Err(super::invalid_input(&format!("the unknown key {k:?}")))
        }
    }
}

fn props_of(m: &Map<String, Json>) -> Result<Vec<(String, Value)>, Error> {
    match m.get("properties") {
        None => Ok(Vec::new()),
        Some(Json::Object(p)) => p
            .iter()
            .map(|(k, v)| Ok((k.clone(), from_json(v)?)))
            .collect(),
        Some(_) => Err(super::invalid_input(
            "properties that are not a JSON object",
        )),
    }
}

/// The node record of object `m` on line `n`.
pub(crate) fn node_of(name: &Arc<str>, n: u64, m: &Map<String, Json>) -> Result<NodeIn, Invalid> {
    let id = id_of(m.get("id"));
    let bad = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(n),
        id: id.clone(),
        space: String::new(),
        error: Box::new(e),
    };
    check_keys(m, &["type", "id", "labels", "properties"]).map_err(bad)?;
    // An edge could not name the node (rmp #459).
    if id.is_none() && m.contains_key("id") {
        let why = "a node identifier that is not a string or a number";
        return Err(bad(super::invalid_input(why)));
    }
    let labels = match m.get("labels") {
        None => Vec::new(),
        Some(Json::Array(a)) => a
            .iter()
            .map(|l| l.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| bad(super::invalid_input("a label that is not a string")))?,
        Some(_) => return Err(bad(super::invalid_input("labels that are not an array"))),
    };
    let props = props_of(m).map_err(bad)?;
    Ok(NodeIn {
        file: name.clone(),
        pos: Pos::Line(n),
        id: id.clone(),
        space: String::new(),
        labels,
        props,
    })
}

/// The edge record of object `m` on line `n`, of type `edge_type` if it has
/// no `label`.
pub(crate) fn edge_of(
    name: &Arc<str>,
    n: u64,
    m: &Map<String, Json>,
    edge_type: Option<&str>,
) -> Result<EdgeIn, Invalid> {
    let id = id_of(m.get("id"));
    let bad = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(n),
        id: id.clone(),
        space: String::new(),
        error: Box::new(e),
    };
    let keys = [
        "type",
        "id",
        "label",
        "directed",
        "properties",
        "start",
        "end",
    ];
    check_keys(m, &keys).map_err(bad)?;
    for end in ["start", "end"] {
        if let Some(Json::Object(o)) = m.get(end) {
            check_keys(o, &["id", "labels", "properties"]).map_err(bad)?;
        }
    }
    let end = |k: &str| match m.get(k) {
        Some(Json::Object(o)) => id_of(o.get("id")),
        _ => None,
    };
    let (Some(start), Some(stop)) = (end("start"), end("end")) else {
        return Err(bad(super::invalid_input(
            "an edge without start or end identifier",
        )));
    };
    let ty = match m.get("label") {
        Some(Json::String(ty)) => ty,
        Some(_) => {
            return Err(bad(super::invalid_input(
                "an edge whose label is not a string",
            )));
        }
        None => edge_type.ok_or_else(|| bad(super::invalid_input(super::NO_TYPE)))?,
    };
    let directed = match m.get("directed") {
        None => true,
        Some(Json::Bool(d)) => *d,
        Some(_) => {
            return Err(bad(super::invalid_input(
                "an edge whose directed key is no boolean",
            )));
        }
    };
    let props = props_of(m).map_err(bad)?;
    Ok(EdgeIn {
        file: name.clone(),
        pos: Pos::Line(n),
        id: id.clone(),
        start: (String::new(), start),
        end: (String::new(), stop),
        directed,
        ty: ty.to_owned(),
        props,
    })
}

/// The kind of object `m`: `Some(true)` for a node, `Some(false)` for an
/// edge, `None` otherwise.
fn kind(m: &Map<String, Json>) -> Option<bool> {
    match m.get("type")?.as_str()? {
        "node" => Some(true),
        "relationship" => Some(false),
        _ => None,
    }
}

impl Source for Input<'_> {
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error> {
        let name = self.name.clone();
        self.lines(&mut |n, item| match item {
            Err(inv) => f(Err(inv)),
            Ok(m) => match kind(&m) {
                Some(true) => give(f, node_of(&name, n, &m)),
                Some(false) => Ok(()),
                None => f(Err(Invalid::new(
                    &name,
                    Pos::Line(n),
                    None,
                    codes::C22N05,
                    "input failed validation: an object that is neither a node nor a relationship",
                ))),
            },
        })
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error> {
        let (name, ty) = (self.name.clone(), self.edge_type);
        self.lines(&mut |n, item| match item {
            Ok(m) if kind(&m) == Some(false) => give(f, edge_of(&name, n, &m, ty)),
            // Reported by the node pass.
            _ => Ok(()),
        })
    }
}

/// Reads `data` as a JSON Lines input, as an import does (the
/// `jsonl_read` fuzz target): never panics.
#[cfg(any(test, fuzzing))]
pub(crate) fn read_all(data: &[u8]) -> u64 {
    let name: Arc<str> = Arc::from("fuzz");
    let mut n = 0u64;
    let _ = each_line(data, &name, None, &mut |line, item| {
        if let Ok(m) = item {
            let ok = match kind(&m) {
                Some(true) => node_of(&name, line, &m).is_ok(),
                Some(false) => edge_of(&name, line, &m, None).is_ok(),
                None => false,
            };
            n += u64::from(ok);
        }
        Ok(())
    });
    n
}
