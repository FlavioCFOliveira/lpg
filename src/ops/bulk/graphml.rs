//! GraphML (TS-26 Export layouts; FR-IMP-001, FR-IMP-006; rmp #59).
//!
//! **Layout**: APOC's GraphML layout without its non-standard attributes
//! (R-APOC @ `e52bc20`
//! `core/src/main/java/apoc/export/graphml/XmlGraphMLWriter.java:129-170`,
//! Apache-2.0, `Copyright (c) "Neo4j" Neo4j Sweden AB [http://neo4j.com]`;
//! notice in `LICENSE-APACHE`; the layout is ported): one `<key>` per
//! property name and element kind; node labels only in the data key
//! `labels`, written `:A:B`, and the edge type only in the data key
//! `label`. Neither has an escape, as in APOC (rmp #456): labels of which
//! one holds `:` or is empty are written as a `LIST<STRING>`, with the lpg
//! type attribute on the `<data>`. `<node>` and `<edge>` carry
//! no `labels` or `label` attribute, which the GraphML 1.0 schema rejects.
//!
//! **Types** (TS-26 table): a uniform boolean, integer, finite float or
//! string property has `attr.type` `boolean`, `long`, `double` or
//! `string`; any other uniform property is `attr.type="string"` with the
//! lpg type attribute on its `<key>`; a mixed property is
//! `attr.type="string"` with the type attribute on each `<data>`. The
//! attribute is `type` in the namespace `https://crates.io/crates/lpg/graphml`
//! ([`LPG_NS`]), declared by the extension schema `graphml-lpg.xsd` and
//! `graphml-lpg-type.xsd` beside this file (TS-26 item B). A reader that
//! ignores it reads a string.
//!
//! **XML characters** (W3C XML 1.0 §2.2 `Char`): a string value that holds
//! a character XML excludes is written annotated as `STRING` in its
//! escaped lexical form; a label, edge type or property name that holds
//! one fails the export (22N11). `\r` is written `&#13;` (quick-xml
//! `escape`), and the reader applies XML 1.0 end-of-line handling.
//!
//! **Reader**: the key table, `attr.type` mapping, `<default>`, boolean
//! literals and empty `<data>` are ported from NetworkX's
//! `readwrite/graphml.py` (3.7, lines 436-500 and 1001-1093). NetworkX is
//! distributed under the 3-clause BSD licence:
//!
//! > Copyright (c) 2004-2026, NetworkX Developers
//! > Aric Hagberg <hagberg@lanl.gov>
//! > Dan Schult <dschult@colgate.edu>
//! > Pieter Swart <swart@lanl.gov>
//! > All rights reserved.
//! >
//! > Redistribution and use in source and binary forms, with or without
//! > modification, are permitted provided that the following conditions
//! > are met:
//! >
//! >   * Redistributions of source code must retain the above copyright
//! >     notice, this list of conditions and the following disclaimer.
//! >
//! >   * Redistributions in binary form must reproduce the above copyright
//! >     notice, this list of conditions and the following disclaimer in the
//! >     documentation and/or other materials provided with the
//! >     distribution.
//! >
//! >   * Neither the name of the NetworkX Developers nor the names of its
//! >     contributors may be used to endorse or promote products derived
//! >     from this software without specific prior written permission.
//! >
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! > "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! > LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
//! > A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
//! > OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! > SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
//! > LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
//! > DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
//! > THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
//! > (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
//! > OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//!
//! **Direction** (rmp #580): the `directed` attribute of an edge, else the
//! `edgedefault` of its graph, says whether it is directed. A graph whose
//! edges are all undirected is written with `edgedefault="undirected"`,
//! which NetworkX reads as an undirected graph; one with edges of both kinds with
//! `edgedefault="directed"` and `directed="false"` on each undirected edge.
//!
//! **Refusals** (rmp #458): an element with two values of one property is an
//! invalid record. A
//! document that nests a graph, or holds a hyperedge, a port, markup inside
//! a `<data>` or two keys of one identifier, or that ends early, fails the
//! import, as does one whose root is no `graphml` element. So does whatever
//! else would be left out without notice: an element GraphML does not have
//! there, a text outside the data, a key after its use, an internal DTD
//! subset (rmp #464). TS-26 lists what is ignored.
//!
//! The file is read twice, nodes first, then edges: GraphML allows an edge
//! before its nodes, and NetworkX reads every node before any edge
//! (`readwrite/graphml.py:902-960`).
//!
//! **Bounds.** The memory of the element being read and of the key table
//! is charged to the cap ([`Metered`]; rmp #387), and the data elements
//! that `<default>`s stand for are bounded by the text read
//! ([`MAX_EXPANSION`]; rmp #399).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use quick_xml::events::Event;
use quick_xml::events::attributes::Attributes;
use quick_xml::name::ResolveResult;

use super::ExportSummary;
use super::export::{Analysis, ContentsMap, EdgeOut, NodeOut, Rows, Seen};
use super::files::{BUFFER, ITEM, Metered, Reader, SMALL_TEXT, TEXT_COPIES, Writer, io_error};
use super::model::{
    CHECK_EVERY, EdgeIn, Invalid, NodeIn, Pos, Sink, Source, give, lexical_error, nested_memory,
};
use crate::error::Error;
use crate::storage::Storage;
use crate::storage::btree::node::put_varint;
use crate::storage::engine::Engine;
use crate::storage::pool::Pool;
use crate::sync::Arc;
use crate::types::Value;
use crate::types::lexical::{TypeName, float_text, lexical, parse};

/// The GraphML namespace.
pub(crate) const GRAPHML_NS: &str = "http://graphml.graphdrawing.org/xmlns";
/// The namespace of lpg's type attribute (TS-26).
pub(crate) const LPG_NS: &str = "https://crates.io/crates/lpg/graphml";

/// Whether XML 1.0 `Char` excludes `c` (§2.2).
pub(crate) fn xml_excluded(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}')
}

/// `s` escaped for XML text content: `&`, `<`, `>`, `'`, `"` and `\r`.
fn text(s: &str) -> Cow<'_, str> {
    quick_xml::escape::escape(s)
}

/// `s` escaped for an attribute value: as [`text`], and tab and line feed
/// as character references, which attribute-value normalisation would
/// otherwise turn into spaces (XML 1.0 §3.3.3).
fn attr(s: &str) -> String {
    text(s).replace('\t', "&#9;").replace('\n', "&#10;")
}

/// How a key's values are written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyKind {
    /// A GraphML `attr.type`.
    Native(&'static str),
    /// `attr.type="string"`, the type attribute on the key.
    Typed(TypeName),
    /// `attr.type="string"`, the type attribute on each value.
    Mixed,
}

fn key_kind(s: &Seen) -> KeyKind {
    match s.uniform() {
        Some(TypeName::Boolean) => KeyKind::Native("boolean"),
        Some(TypeName::Integer) if !s.wide_integer => KeyKind::Native("long"),
        Some(TypeName::Float) if !s.non_finite => KeyKind::Native("double"),
        Some(TypeName::String) => KeyKind::Native("string"),
        Some(t) => KeyKind::Typed(t.clone()),
        None => KeyKind::Mixed,
    }
}

/// Fails with 22N11 if `name` holds a character XML excludes.
fn check_name(what: &str, name: &str) -> Result<(), Error> {
    if name.chars().any(xml_excluded) {
        return Err(super::invalid_argument(&format!(
            "the {what} {name:?} holds a character XML 1.0 excludes"
        )));
    }
    Ok(())
}

/// The `<data>` of `labels`, not empty: `:A:B`, or typed when a label
/// is empty or holds `:` (TS-26).
fn labels_data(labels: &[String]) -> String {
    if labels.iter().any(|l| l.is_empty() || l.contains(':')) {
        let typed = super::export::labels_lexical(labels);
        return format!(
            "<data key=\"labels\" lpg:type=\"LIST&lt;STRING&gt;\">{}</data>",
            text(&typed)
        );
    }
    let plain: String = labels.iter().flat_map(|l| [":", l]).collect();
    format!("<data key=\"labels\">{}</data>", text(&plain))
}

/// Writes a GraphML document: its keys, then nodes and edges.
pub(crate) struct GraphWriter<'w> {
    w: &'w mut dyn Write,
    /// The graph's `edgedefault`: directed.
    directed: bool,
    node_keys: BTreeMap<String, (String, KeyKind)>,
    edge_keys: BTreeMap<String, (String, KeyKind)>,
}

fn put(w: &mut dyn Write, s: &str) -> Result<(), Error> {
    w.write_all(s.as_bytes()).map_err(io_error)
}

impl<'w> GraphWriter<'w> {
    /// Writes the header and the keys of the properties `a` lists.
    ///
    /// # Errors
    ///
    /// 22N11 for a property name XML cannot hold; I/O errors.
    /// It writes to any [`Write`]: an export's file, or the bytes
    /// of a generated import file (`src/test_support/gen/import.rs`).
    pub(crate) fn start(w: &'w mut dyn Write, a: &Analysis) -> Result<GraphWriter<'w>, Error> {
        put(
            w,
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<graphml xmlns=\"{GRAPHML_NS}\" \
                 xmlns:lpg=\"{LPG_NS}\">\n<key id=\"labels\" for=\"node\" attr.name=\"labels\" \
                 attr.type=\"string\"/>\n<key id=\"label\" for=\"edge\" attr.name=\"label\" \
                 attr.type=\"string\"/>\n"
            ),
        )?;
        let mut n = 0usize;
        let mut keys = |props: &BTreeMap<String, Seen>, domain: &str, w: &mut dyn Write| {
            let mut out = BTreeMap::new();
            for (name, seen) in props {
                check_name("property name", name)?;
                let id = format!("k{n}");
                n += 1;
                let kind = key_kind(seen);
                let (ty, lpg) = match &kind {
                    KeyKind::Native(t) => (*t, String::new()),
                    KeyKind::Typed(t) => {
                        ("string", format!(" lpg:type=\"{}\"", attr(&t.to_string())))
                    }
                    KeyKind::Mixed => ("string", String::new()),
                };
                put(
                    w,
                    &format!(
                        "<key id=\"{id}\" for=\"{domain}\" attr.name=\"{}\" attr.type=\"{ty}\"{lpg}/>\n",
                        attr(name)
                    ),
                )?;
                out.insert(name.clone(), (id, kind));
            }
            Ok::<_, Error>(out)
        };
        let node_keys = keys(&a.node, "node", w)?;
        let edge_keys = keys(&a.edge, "edge", w)?;
        let directed = a.directed || !a.undirected;
        let default = if directed { "directed" } else { "undirected" };
        put(w, &format!("<graph id=\"G\" edgedefault=\"{default}\">\n"))?;
        Ok(GraphWriter {
            w,
            directed,
            node_keys,
            edge_keys,
        })
    }

    fn data(&mut self, keys: bool, name: &str, v: &Value) -> Result<(), Error> {
        let map = if keys {
            &self.node_keys
        } else {
            &self.edge_keys
        };
        let Some((id, kind)) = map.get(name) else {
            return Err(crate::api::internal("a property without a GraphML key"));
        };
        let (ty, body): (Option<String>, String) = match kind {
            KeyKind::Native("boolean") => (
                None,
                if v == &Value::Bool(true) {
                    "true"
                } else {
                    "false"
                }
                .into(),
            ),
            KeyKind::Native("long") | KeyKind::Native("double") => (
                None,
                match v {
                    Value::Float(x) => float_text(*x),
                    v => lexical(v),
                },
            ),
            KeyKind::Native(_) => match v {
                Value::String(s) if s.chars().any(xml_excluded) => {
                    (Some("STRING".into()), lexical(v))
                }
                Value::String(s) => (None, s.to_string()),
                v => (Some(TypeName::of(v).to_string()), lexical(v)),
            },
            KeyKind::Typed(_) => (None, lexical(v)),
            KeyKind::Mixed => (Some(TypeName::of(v).to_string()), lexical(v)),
        };
        let id = id.clone();
        let lpg = ty.map_or_else(String::new, |t| format!(" lpg:type=\"{}\"", attr(&t)));
        put(
            self.w,
            &format!("<data key=\"{id}\"{lpg}>{}</data>", text(&body)),
        )
    }

    /// Writes node `n`.
    ///
    /// # Errors
    ///
    /// 22N11 for a label XML cannot hold; I/O errors.
    pub(crate) fn node(&mut self, n: &NodeOut) -> Result<(), Error> {
        put(self.w, &format!("<node id=\"n{}\">", n.id))?;
        if !n.labels.is_empty() {
            for l in &n.labels {
                check_name("label", l)?;
            }
            put(self.w, &labels_data(&n.labels))?;
        }
        for (k, v) in &n.props {
            self.data(true, k, v)?;
        }
        put(self.w, "</node>\n")
    }

    /// Writes edge `e`.
    ///
    /// # Errors
    ///
    /// 22N11 for an edge type XML cannot hold; I/O errors.
    pub(crate) fn edge(&mut self, e: &EdgeOut) -> Result<(), Error> {
        check_name("edge type", &e.ty)?;
        put(
            self.w,
            &format!(
                "<edge id=\"e{}\" source=\"n{}\" target=\"n{}\"{}><data key=\"label\">{}</data>",
                e.id,
                e.src,
                e.dst,
                match e.directed {
                    d if d == self.directed => "",
                    true => " directed=\"true\"",
                    false => " directed=\"false\"",
                },
                text(&e.ty)
            ),
        )?;
        for (k, v) in &e.props {
            self.data(false, k, v)?;
        }
        put(self.w, "</edge>\n")
    }

    /// Writes the end of the document.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub(crate) fn finish(self) -> Result<(), Error> {
        put(self.w, "</graph>\n</graphml>\n")
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// The sort record of the properties `props`: their names, then the TS-21
/// record encoding of their values.
fn encode_props(props: &[(String, Value)], out: &mut Vec<u8>) -> Result<(), Error> {
    put_varint(out, props.len() as u64);
    for (k, _) in props {
        put_bytes(out, k.as_bytes());
    }
    let values: Vec<(u64, Value)> = props
        .iter()
        .enumerate()
        .map(|(i, (_, v))| (i as u64, v.clone()))
        .collect();
    crate::types::record::encode(&[], &values, out)
        .map_err(|_| super::invalid_argument("a value too large to export"))
}

/// A reader of the sort records [`write_rows`] writes.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn varint(&mut self) -> u64 {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.b[self.at];
            self.at += 1;
            v |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return v;
            }
            shift += 7;
        }
    }

    fn string(&mut self) -> String {
        let n = self.varint() as usize;
        let s = String::from_utf8_lossy(&self.b[self.at..self.at + n]).into_owned();
        self.at += n;
        s
    }

    fn props(&mut self) -> Vec<(String, Value)> {
        let n = self.varint() as usize;
        let names: Vec<String> = (0..n).map(|_| self.string()).collect();
        let (_, values) =
            crate::types::record::decode(&self.b[self.at..]).expect("encoded by the export");
        names
            .into_iter()
            .zip(values)
            .map(|(k, (_, v))| (k, v))
            .collect()
    }
}

/// Writes the nodes and edges a query result holds, also inside paths,
/// lists and records, and leaves out its other values (TS-26 Query
/// results). They are sorted first, which removes duplicates and puts the
/// nodes before the edges, and their keys are typed on the way.
///
/// # Errors
///
/// The statement's errors; as [`GraphWriter`].
pub(crate) fn write_rows(
    engine: &Engine,
    rows: &mut dyn Rows,
    w: &mut Writer,
    summary: &mut ExportSummary,
) -> Result<(), Error> {
    let memory =
        (engine.core().accountant.cap() / 64).clamp(crate::storage::sort::MIN_MEMORY, 16 << 20);
    let mut sort = engine.sorter(memory)?;
    let mut a = Analysis::default();
    let mut contents = ContentsMap::default();
    while let Some(row) = rows.next_row(&mut contents)? {
        let (mut ns, mut es) = (Vec::new(), Vec::new());
        for v in &row {
            super::export::elements(v, &mut ns, &mut es);
        }
        for id in ns {
            let (labels, props) = crate::types::lexical::Contents::node(&contents, id);
            let n = NodeOut { id, labels, props };
            a.node(&n);
            let mut b = Vec::new();
            put_varint(&mut b, n.labels.len() as u64);
            for l in &n.labels {
                put_bytes(&mut b, l.as_bytes());
            }
            encode_props(&n.props, &mut b)?;
            let mut k = vec![0u8];
            k.extend_from_slice(&id.to_be_bytes());
            sort.push(&k, &b)?;
        }
        for id in es {
            let Some((ty, src, dst, directed, props)) = contents.edges.get(&id) else {
                continue;
            };
            let (ty, src, dst, directed) = (ty.to_string(), *src, *dst, *directed);
            let props = super::export::with_names(props);
            let e = EdgeOut {
                id,
                src,
                dst,
                directed,
                ty,
                props,
            };
            a.edge(&e);
            let mut b = Vec::new();
            put_bytes(&mut b, e.ty.as_bytes());
            put_varint(&mut b, src);
            put_varint(&mut b, dst);
            put_varint(&mut b, u64::from(directed));
            encode_props(&e.props, &mut b)?;
            let mut k = vec![1u8];
            k.extend_from_slice(&id.to_be_bytes());
            sort.push(&k, &b)?;
        }
        contents = ContentsMap::default();
    }
    let mut gw = GraphWriter::start(w, &a)?;
    let mut sorted = sort.finish()?;
    let mut last: Option<Vec<u8>> = None;
    while let Some((k, v)) = sorted.next_record()? {
        if last.as_deref() == Some(k) {
            continue;
        }
        last = Some(k.to_vec());
        let id = u64::from_be_bytes(k[1..].try_into().expect("8 bytes"));
        let mut c = Cur { b: v, at: 0 };
        if k[0] == 0 {
            let n = c.varint() as usize;
            let labels = (0..n).map(|_| c.string()).collect();
            let props = c.props();
            gw.node(&NodeOut { id, labels, props })?;
            summary.nodes += 1;
        } else {
            let ty = c.string();
            let (src, dst) = (c.varint(), c.varint());
            let directed = c.varint() != 0;
            let props = c.props();
            gw.edge(&EdgeOut {
                id,
                src,
                dst,
                directed,
                ty,
                props,
            })?;
            summary.edges += 1;
        }
    }
    gw.finish()
}

// ---------------------------------------------------------------------------
// Import.

/// A `<key>` of the file read.
#[derive(Debug, Clone)]
struct Key {
    name: String,
    /// NetworkX's `attr.type`, `string` when absent.
    ty: String,
    /// The lpg type attribute of the key.
    lpg: Option<String>,
    /// The `<default>` value.
    default: Option<String>,
    /// Whether its `for` names nodes, and edges: both for `all` and
    /// without the attribute.
    domain: [bool; 2],
}

impl Key {
    /// Whether the key is one of the elements asked: edges, or nodes.
    fn is_for(&self, edge: bool) -> bool {
        self.domain[usize::from(edge)]
    }
}

/// The keys of the file read so far.
#[derive(Debug, Default)]
struct Keys {
    /// The keys of each identifier: APOC gives one identifier to a key for
    /// nodes and to another for edges.
    by_id: HashMap<String, Vec<Key>>,
    /// The identifiers of the keys with a default, in order: each element
    /// asks for these, not for every key.
    defaults: BTreeSet<String>,
}

impl Keys {
    /// Adds key `id`; `false` if there is one of that identifier for the
    /// same elements, which the data would name as well.
    #[must_use]
    fn insert(&mut self, id: String, k: Key) -> bool {
        if k.default.is_some() {
            self.defaults.insert(id.clone());
        }
        let same = self.by_id.entry(id).or_default();
        let free = !same
            .iter()
            .any(|s| s.is_for(false) && k.is_for(false) || s.is_for(true) && k.is_for(true));
        same.push(k);
        free
    }

    /// The key `id` for edges or for nodes, else for other elements.
    fn get(&self, id: &str, edge: bool) -> Option<&Key> {
        let same = self.by_id.get(id)?;
        same.iter().find(|k| k.is_for(edge)).or(same.first())
    }

    /// The keys with a default whose data `el` lacks, by identifier.
    fn defaulted<'k>(&'k self, el: &Element) -> impl Iterator<Item = (&'k str, &'k Key, &'k str)> {
        let has: HashSet<&str> = if self.defaults.is_empty() {
            HashSet::new()
        } else {
            el.data.iter().map(|(key, _, _)| key.as_str()).collect()
        };
        self.defaults
            .iter()
            .filter(move |id| !has.contains(id.as_str()))
            .filter_map(|id| {
                let k = self.get(id, el.edge).filter(|k| k.is_for(el.edge))?;
                Some((id.as_str(), k, k.default.as_deref()?))
            })
    }
}

/// An element being read: a node or an edge.
#[derive(Debug, Default)]
struct Element {
    edge: bool,
    /// Its graph and its place ([`Pos::Ordinal`]).
    graph: u64,
    ordinal: u64,
    id: Option<String>,
    source: Option<String>,
    target: Option<String>,
    /// Whether an edge is directed.
    directed: bool,
    /// The `labels` attribute of a node.
    labels: Option<String>,
    /// The `label` attribute of an edge.
    label: Option<String>,
    /// `(key id, lpg type attribute, text)` of each `<data>`.
    data: Vec<(String, Option<String>, String)>,
    /// Why the element is an invalid record, found before its end.
    fault: Option<&'static str>,
}

/// Bytes charged per `<data>` of an element besides its text: its key
/// identifier, type attribute and text, and the property made from it, in
/// vectors and sets that double as they grow. A fixed estimate above what
/// `tests::robust` measures.
const DATA_MEMORY: u64 = 640;

/// The most a document may expand: the text read plus the `<data>`
/// elements that defaults stand for, over the text read. GraphML gives a
/// default to every element without that data, so a small document can ask
/// for a database thousands of times its size (rmp #399). The two bounds
/// are expat's defaults against the same attack through entities,
/// `(direct + indirect) / direct` at most 100 once the sum reaches 8 MiB
/// (libexpat, MIT, `expat/lib/internal.h`,
/// `EXPAT_BILLION_LAUGHS_ATTACK_PROTECTION_*_DEFAULT`; the reference
/// manual, `XML_SetBillionLaughsAttackProtectionMaximumAmplification`).
const MAX_EXPANSION: u64 = 100;

/// The expanded size from which [`MAX_EXPANSION`] applies.
const EXPANSION_THRESHOLD: u64 = 8 << 20;

/// What the parser is inside.
enum Inside {
    Nothing,
    Key(String, Key),
    Default(String, Key, String),
    Element(Element),
    Data(Element, String, Option<String>, String),
}

fn malformed(e: impl std::fmt::Display) -> Error {
    let _ = e;
    super::invalid_input("a malformed GraphML document")
}

/// The error of file `name`, whose root element is not that of a GraphML
/// document: no element in it would be read (rmp #459).
fn not_graphml(name: &str) -> Error {
    super::invalid_input(&format!(
        "the root element of {name:?} is not graphml in the namespace {GRAPHML_NS} or in none"
    ))
}

/// Checks the XML declaration `d` of file `name` (XML 1.0 §2.8). `quick_xml`
/// reads every document as UTF-8 and gives the declaration as it is, so the
/// text of another encoding would be read as other text (rmp #463).
///
/// # Errors
///
/// 22N05 for an encoding other than UTF-8 and US-ASCII, and for a
/// declaration that is not well-formed.
fn check_declaration(name: &str, d: &str) -> Result<(), Error> {
    let bad = || malformed("the XML declaration");
    let mut versioned = false;
    // In this order, each at most once.
    let mut parts = ["version", "encoding", "standalone"].into_iter();
    for a in Attributes::new(d, "xml".len()) {
        let a = a.map_err(malformed)?;
        let v = &*a.value;
        let ok = match parts.find(|p| *p == a.key.as_ref()) {
            Some("version") => {
                versioned = true;
                v.strip_prefix("1.")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }
            Some("encoding") => {
                if !["UTF-8", "US-ASCII"]
                    .iter()
                    .any(|e| v.eq_ignore_ascii_case(e))
                {
                    let v: String = v.chars().take(40).collect();
                    return Err(super::invalid_input(&format!(
                        "the encoding {v:?} of {name:?} is not UTF-8 or US-ASCII"
                    )));
                }
                true
            }
            Some(_) => matches!(v, "yes" | "no"),
            None => false,
        };
        if !ok {
            return Err(bad());
        }
    }
    if versioned { Ok(()) } else { Err(bad()) }
}

/// The error of a failed `quick_xml` read: 50N00 for an I/O failure of
/// the input, as for the other formats (TS-26: storage full or any other
/// I/O failure), and 22N05 for every other kind, which the document's
/// content causes (rmp #140).
fn xml_error(e: quick_xml::Error) -> Error {
    match e {
        quick_xml::Error::Io(io) => io_error(
            std::sync::Arc::try_unwrap(io)
                .unwrap_or_else(|shared| std::io::Error::new(shared.kind(), shared.to_string())),
        ),
        other => malformed(other),
    }
}

/// Whether a resolved name is in the GraphML namespace, or in none.
fn graphml(ns: &ResolveResult<'_>) -> bool {
    match ns {
        ResolveResult::Bound(n) => n.as_ref() == GRAPHML_NS,
        ResolveResult::Unbound => true,
        ResolveResult::Unknown(_) => false,
    }
}

/// Reads a GraphML document from `r`, calling `node` and `edge` for each
/// element in document order, with the key table read so far.
/// The callback of [`parse_document`]: the key table and an element.
type ElementFn<'a> = dyn FnMut(&Keys, Element) -> Result<(), Error> + 'a;

/// Fails once the import is stopped.
type Check<'a> = &'a dyn Fn() -> Result<(), Error>;

/// An element's labels, edge type and properties.
type Decoded = (Vec<String>, Option<String>, Vec<(String, Value)>);

/// The bytes of the `<data>` elements that the defaults of `keys` stand for
/// in `el`: `<data key="` identifier `">` text `</data>` for each key with
/// a default whose data `el` lacks.
fn defaulted_bytes(keys: &Keys, el: &Element) -> u64 {
    keys.defaulted(el)
        .map(|(id, _, text)| id.len() + text.len() + 20)
        .sum::<usize>() as u64
}

/// Whether an edge is directed, by its `directed` attribute, an XML Schema
/// boolean, or, without one, as the edges of its graph are; an error for an
/// edge that is an invalid record.
fn edge_directed(attribute: Option<&str>, by_default: bool) -> Result<bool, &'static str> {
    match attribute {
        None => Ok(by_default),
        Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(_) => Err("an edge whose directed attribute is no boolean"),
    }
}

/// Why an element with an undeclared prefix is refused.
const UNDECLARED: &str = "a namespace prefix that is not declared";

/// Why an element that is, or has an attribute, where no reader of
/// namespaces looks for GraphML's or lpg's is refused (rmp #464).
const MISNAMED: &str = "an element or attribute whose namespace is not the one of its name";

/// Whether the document type declaration `d` has an internal subset, `[`
/// outside the quoted identifiers (XML 1.0 §2.8). `quick_xml` does not read
/// it, so the attribute defaults it declares would be lost (rmp #464).
fn has_internal_subset(d: &str) -> bool {
    let mut quote = None;
    d.bytes().any(|b| {
        match quote {
            Some(q) if q == b => quote = None,
            None if matches!(b, b'"' | b'\'') => quote = Some(b),
            _ => {}
        }
        quote.is_none() && b == b'['
    })
}

fn parse_document(
    r: impl BufRead,
    name: &str,
    pool: Option<&Pool>,
    check: Check<'_>,
    on: &mut ElementFn<'_>,
) -> Result<(), Error> {
    let mut reader = quick_xml::NsReader::from_reader(Metered::new(r, pool));
    reader.config_mut().expand_empty_elements = true;
    // `<!-- a <node/> <!-- b -->` is no comment, and would hide the node.
    reader.config_mut().check_comments = true;
    let mut buf = Vec::new();
    let mut keys = Keys::default();
    let mut inside = Inside::Nothing;
    let mut ordinal = 0u64;
    // The graphs begun.
    let mut graphs = 0u64;
    // Whether the root element was read, and is in a namespace.
    let mut root = false;
    let mut bound = false;
    // Whether nothing was read yet but a byte order mark, which the reader
    // takes away.
    let mut start = true;
    // The open elements that are not read, one inside the other.
    let mut passed = 0u64;
    // The graph's `edgedefault`. The edges of a graph without the attribute
    // are directed.
    let mut edges_directed = true;
    // The bytes of each open start tag, which the reader keeps until the
    // element ends: its name and its namespaces. The reader refuses more
    // than 65 535 open elements.
    let mut open: Vec<u64> = Vec::new();
    // Memory of the element being read besides its text.
    let mut parts = 0u64;
    // Memory and text of the defaults an element may take, and the text
    // they have stood for.
    let mut defaults = 0u64;
    let mut expanded = 0u64;
    loop {
        let (ns, ev) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(xml_error)?;
        let in_graphml = graphml(&ns);
        let in_none = matches!(ns, ResolveResult::Unbound);
        // Why the element cannot be read.
        let mut bad = matches!(ns, ResolveResult::Unknown(_)).then_some(UNDECLARED);
        // It borrows the reader.
        drop(ns);
        match ev {
            Event::Eof => {
                return match inside {
                    Inside::Nothing if !root => Err(not_graphml(name)),
                    Inside::Nothing if open.is_empty() => Ok(()),
                    _ => Err(malformed("unexpected end")),
                };
            }
            Event::Start(e) => {
                if !root && !(in_graphml && e.local_name().as_ref() == "graphml") {
                    return Err(not_graphml(name));
                }
                if !root {
                    root = true;
                    bound = !in_none;
                } else if open.is_empty() {
                    return Err(malformed("an element after the root"));
                }
                // Whether the element is one of GraphML's that is read.
                let ours = in_graphml && passed == 0;
                if ours && in_none == bound {
                    bad = Some(MISNAMED);
                }
                let m = reader.get_mut();
                if e.len() > SMALL_TEXT {
                    // An attribute's entry in the table below.
                    let attrs = e.bytes().filter(|b| *b == b'=').count() as u64;
                    m.mem.need(TEXT_COPIES * m.record + ITEM * attrs)?;
                }
                // Three times: the reader's buffer of names doubles, and the
                // old one lives until the new one is filled.
                let tag = 3 * e.len() as u64;
                open.push(tag);
                m.mem.keep(tag);
                let local = e.local_name();
                let local = local.as_ref();
                // GraphML's own attributes, which have no prefix, and lpg's
                // type attribute (Namespaces in XML 1.0 §6.2). `y:id` is
                // another tool's (rmp #461).
                let mut attrs: HashMap<String, String> = HashMap::new();
                let mut lpg = None;
                for a in e.attributes() {
                    let a = a.map_err(malformed)?;
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(xml_error)?
                        .into_owned();
                    // `quick_xml` compares the name of a namespace as it is
                    // written, without its references.
                    if passed == 0
                        && a.key.as_namespace_binding().is_some()
                        && *a.value != *v
                        && [GRAPHML_NS, LPG_NS].contains(&&*v)
                    {
                        bad.get_or_insert(MISNAMED);
                    }
                    match reader.resolver().resolve_attribute(a.key) {
                        (ResolveResult::Unbound, an) => {
                            attrs.insert(an.as_ref().to_owned(), v);
                        }
                        (ResolveResult::Bound(n), an)
                            if n.as_ref() == LPG_NS
                                && an.as_ref() == "type"
                                && matches!(local, "key" | "data") =>
                        {
                            // Two prefixes of one namespace.
                            if lpg.replace(v).is_some() {
                                return Err(malformed("an attribute twice"));
                            }
                        }
                        // GraphML's own have no namespace, and lpg has no
                        // other.
                        (ResolveResult::Bound(n), _)
                            if ours && [GRAPHML_NS, LPG_NS].contains(&n.as_ref()) =>
                        {
                            bad.get_or_insert(MISNAMED);
                        }
                        (ResolveResult::Bound(_), _) => {}
                        (ResolveResult::Unknown(_), _) => bad = Some(UNDECLARED),
                    }
                }
                let get = |k: &str| attrs.get(k).cloned();
                let element = ours && matches!(local, "node" | "edge");
                inside = match (inside, in_graphml, local) {
                    (Inside::Data(..) | Inside::Default(..), _, _) => {
                        return Err(super::invalid_input(
                            "a GraphML data or default element with markup",
                        ));
                    }
                    // No reader can tell what it is (rmp #460, #461).
                    (Inside::Element(mut el), _, _) if bad.is_some() => {
                        el.fault = el.fault.or(bad);
                        passed += 1;
                        Inside::Element(el)
                    }
                    _ if bad.is_some() && !element => {
                        return Err(super::invalid_input(bad.unwrap_or(UNDECLARED)));
                    }
                    // A description, or an element of another namespace,
                    // which is another tool's extension: neither is read,
                    // nor what it holds.
                    (other, _, _) if passed > 0 || !in_graphml || local == "desc" => {
                        passed += 1;
                        other
                    }
                    // The elements before it had no use of it (rmp #464).
                    (Inside::Nothing, true, "key") if ordinal > 0 => {
                        return Err(super::invalid_input(
                            "a GraphML key after a node or an edge",
                        ));
                    }
                    (Inside::Nothing, true, "key") => {
                        let id = get("id").ok_or_else(|| malformed("key without id"))?;
                        let name = get("attr.name").ok_or_else(|| malformed("key without name"))?;
                        let ty = get("attr.type").unwrap_or_else(|| "string".into());
                        if !matches!(
                            ty.as_str(),
                            "string" | "int" | "integer" | "long" | "float" | "double" | "boolean"
                        ) {
                            return Err(super::invalid_input("an unknown GraphML attr.type"));
                        }
                        Inside::Key(
                            id,
                            Key {
                                name,
                                ty,
                                lpg,
                                default: None,
                                domain: match get("for").as_deref() {
                                    None | Some("all") => [true, true],
                                    Some("node") => [true, false],
                                    Some("edge") => [false, true],
                                    Some(
                                        "graphml" | "graph" | "hyperedge" | "port" | "endpoint",
                                    ) => [false, false],
                                    Some(_) => return Err(malformed("for")),
                                },
                            },
                        )
                    }
                    (Inside::Key(id, k), true, "default") if k.default.is_none() => {
                        Inside::Default(id, k, String::new())
                    }
                    (Inside::Key(..), _, _) => {
                        return Err(super::invalid_input(
                            "a GraphML key with two defaults or another element",
                        ));
                    }
                    (Inside::Nothing, true, "node" | "edge") => {
                        ordinal += 1;
                        let edge = local == "edge";
                        let directed = edge_directed(get("directed").as_deref(), edges_directed);
                        let fault = if bad.is_some() || !edge {
                            bad
                        } else if ["sourceport", "targetport"]
                            .iter()
                            .any(|p| attrs.contains_key(*p))
                        {
                            Some("an edge of a port, which lpg cannot store")
                        } else {
                            directed.err()
                        };
                        Inside::Element(Element {
                            edge,
                            // One that is a child of the root is in none.
                            graph: if open.len() == 2 { 0 } else { graphs },
                            ordinal,
                            id: get("id"),
                            source: get("source"),
                            target: get("target"),
                            directed: directed.unwrap_or(true),
                            labels: get("labels").filter(|l| !edge && !l.trim().is_empty()),
                            label: get("label").filter(|_| edge),
                            data: Vec::new(),
                            fault,
                        })
                    }
                    (Inside::Element(el), true, "data") => {
                        let key = get("key").ok_or_else(|| malformed("data without key"))?;
                        Inside::Data(el, key, lpg, String::new())
                    }
                    // The graph in a graph would end with its directedness.
                    (Inside::Nothing, true, "graph") if open.len() == 2 => {
                        graphs += 1;
                        edges_directed = match get("edgedefault").as_deref() {
                            None | Some("directed") => true,
                            Some("undirected") => false,
                            Some(_) => return Err(malformed("edgedefault")),
                        };
                        Inside::Nothing
                    }
                    // What lpg cannot hold is refused, not dropped (rmp
                    // #458): the reader would take the data of an element
                    // inside another as the data of the outer one.
                    (Inside::Element(_), _, _) => {
                        return Err(super::invalid_input(
                            "a GraphML node or edge with a nested graph, a port or another element",
                        ));
                    }
                    (Inside::Nothing, true, "hyperedge") => {
                        return Err(super::invalid_input("a GraphML hyperedge"));
                    }
                    // The root.
                    (Inside::Nothing, true, "graphml") if open.len() == 1 => Inside::Nothing,
                    // The data of the graph or of the document (TS-26).
                    (Inside::Nothing, true, "data") => {
                        passed += 1;
                        Inside::Nothing
                    }
                    // A locator names the graph's content elsewhere.
                    (Inside::Nothing, _, _) => {
                        return Err(super::invalid_input(
                            "a GraphML graph in a graph, a locator, a port or an unknown element",
                        ));
                    }
                };
            }
            Event::Decl(d) if start => check_declaration(name, &d)?,
            // Anywhere else, or spelt otherwise, it is no declaration, and
            // the name is reserved (XML 1.0 §2.6).
            Event::Decl(_) => return Err(malformed("an XML declaration not at the start")),
            Event::PI(p) if p.target().eq_ignore_ascii_case("xml") => {
                return Err(malformed("a processing instruction named xml"));
            }
            Event::DocType(d) if has_internal_subset(&d) => {
                return Err(super::invalid_input(&format!(
                    "the document type declaration of {name:?} has an internal subset, which lpg \
                     does not read"
                )));
            }
            Event::Text(t) => text_of(&t.xml10_content(), passed, &mut inside)?,
            Event::CData(t) => text_of(&t.xml10_content(), passed, &mut inside)?,
            Event::GeneralRef(r) => {
                let s = match r.resolve_char_ref().map_err(xml_error)? {
                    Some(c) => c.to_string(),
                    None => match r.xml10_content().as_ref() {
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "amp" => "&".into(),
                        "apos" => "'".into(),
                        "quot" => "\"".into(),
                        _ => return Err(malformed("an unknown entity")),
                    },
                };
                text_of(&s, passed, &mut inside)?;
            }
            Event::End(e) => {
                let m = reader.get_mut();
                m.mem.release(open.pop().unwrap_or(0));
                let local = e.local_name();
                inside = match (inside, local.as_ref()) {
                    (other, _) if passed > 0 => {
                        passed -= 1;
                        other
                    }
                    (Inside::Key(id, k), "key") => {
                        // The key stays, and each element may copy its name
                        // and default.
                        let kept = TEXT_COPIES * m.record + DATA_MEMORY;
                        m.mem.need(kept)?;
                        m.mem.keep(kept);
                        if let Some(d) = &k.default {
                            defaults += DATA_MEMORY
                                + TEXT_COPIES * (k.name.len() + d.len()) as u64
                                + k.lpg.as_deref().map_or(0, |t| nested_memory(t, d));
                        }
                        if !keys.insert(id, k) {
                            return Err(super::invalid_input(
                                "two GraphML keys of one identifier for the same elements",
                            ));
                        }
                        Inside::Nothing
                    }
                    (Inside::Default(id, mut k, text), "default") => {
                        k.default = Some(text);
                        Inside::Key(id, k)
                    }
                    (Inside::Element(el), "node" | "edge") if in_graphml => {
                        m.mem.need(TEXT_COPIES * m.record + parts + defaults)?;
                        parts = 0;
                        if defaults > 0 {
                            expanded += defaulted_bytes(&keys, &el);
                            let all = m.total + expanded;
                            if all >= EXPANSION_THRESHOLD && all / MAX_EXPANSION > m.total {
                                return Err(super::invalid_input(
                                    "GraphML defaults that expand the document more than 100 times",
                                ));
                            }
                        }
                        on(&keys, el)?;
                        Inside::Nothing
                    }
                    (Inside::Data(mut el, key, lpg, text), "data") => {
                        let ty = lpg
                            .as_deref()
                            .or_else(|| keys.get(&key, el.edge).and_then(|k| k.lpg.as_deref()));
                        // Before the next one is read: an element may have
                        // any number, of a few bytes of text each.
                        parts += DATA_MEMORY + ty.map_or(0, |t| nested_memory(t, &text));
                        m.mem.need(TEXT_COPIES * m.record + parts)?;
                        el.data.push((key, lpg, text));
                        if el.data.len() % CHECK_EVERY == 0 {
                            check()?;
                        }
                        Inside::Element(el)
                    }
                    (other, _) => other,
                };
            }
            _ => {}
        }
        start = false;
        buf.clear();
        if buf.capacity() > 2 * BUFFER {
            buf = Vec::new();
        }
        if matches!(inside, Inside::Nothing) {
            reader.get_mut().end();
        }
    }
}

/// Adds the text `s` to the data it is of. White space is no text anywhere
/// else, and nothing is in an element that is passed over.
///
/// # Errors
///
/// 22N05 for a text outside the elements, or in one that holds none (rmp
/// #464); in a node or an edge it is the element's fault.
fn text_of(s: &str, passed: u64, inside: &mut Inside) -> Result<(), Error> {
    const STRAY: &str = "a text outside the GraphML data and default elements";
    match inside {
        Inside::Default(_, _, t) | Inside::Data(_, _, _, t) => t.push_str(s),
        _ if passed > 0 || s.bytes().all(|b| b" \t\r\n".contains(&b)) => {}
        Inside::Element(el) => {
            el.fault.get_or_insert(STRAY);
        }
        _ => return Err(super::invalid_input(STRAY)),
    }
    Ok(())
}

/// The value of `text` under key `k`, with the data's own lpg type
/// attribute `lpg` (module documentation).
fn data_value(k: &Key, lpg: Option<&str>, text: &str) -> Result<Value, Error> {
    if let Some(t) = lpg.or(k.lpg.as_deref()) {
        let t = TypeName::parse(t).ok_or_else(|| super::invalid_input("an unknown type name"))?;
        return parse(&t, text).ok_or_else(|| lexical_error(&t));
    }
    let err = |t: TypeName| lexical_error(&t);
    Ok(match k.ty.as_str() {
        "boolean" => match text.to_ascii_lowercase().as_str() {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => return Err(err(TypeName::Boolean)),
        },
        "int" | "integer" | "long" => {
            Value::Int(text.trim().parse().map_err(|_| err(TypeName::Integer))?)
        }
        "float" | "double" => Value::Float(match text.trim() {
            "NaN" => f64::NAN,
            "Infinity" | "INF" | "inf" => f64::INFINITY,
            "-Infinity" | "-INF" | "-inf" => f64::NEG_INFINITY,
            // A number past the range of the type is no infinity (rmp #453).
            t => t
                .parse()
                .ok()
                .filter(|x: &f64| !x.is_infinite() || !t.contains(|c: char| c.is_ascii_digit()))
                .ok_or_else(|| err(TypeName::Float))?,
        }),
        _ => Value::string(text),
    })
}

/// The labels that a `labels` data holds: `:A:B`, every character but `:`
/// being text, or the list of a typed one ([`labels_data`]).
///
/// # Errors
///
/// 22N05 for a type attribute other than `LIST<STRING>`; 22018 for a text
/// that is not of that type.
fn read_labels(lpg: Option<&str>, text: &str) -> Result<Vec<String>, Error> {
    match lpg {
        None => Ok(text
            .strip_prefix(':')
            .unwrap_or(text)
            .split(':')
            .map(str::to_owned)
            .collect()),
        Some("LIST<STRING>") => super::export::parse_labels(text),
        Some(_) => Err(super::invalid_input("labels that are not a LIST<STRING>")),
    }
}

/// The edge type that a `label` data holds: its text, which has no type of
/// lpg's.
///
/// # Errors
///
/// 22N05 for one with the type attribute `lpg`.
fn edge_type(lpg: Option<&str>, text: &str) -> Result<String, Error> {
    match lpg {
        None => Ok(text.to_owned()),
        Some(_) => Err(super::invalid_input(
            "an edge type with an lpg type attribute",
        )),
    }
}

/// The type and properties of element `el` under `keys`: the special keys
/// `labels` (nodes) and `label` (edges), the other keys by name, and each
/// key's default for an element without that data. The labels of a node are
/// also those of its `labels` attribute. A value of the element
/// stays before the default of another key of the same name.
///
/// # Errors
///
/// The element's reason, two values of one property among them (rmp #458);
/// the error of `check`, which the caller must ask again: it is not the
/// element's.
fn decode(keys: &Keys, el: &Element, check: Check<'_>) -> Result<Decoded, Error> {
    let twice = || super::invalid_input("an element with two values of one key or property");
    // By its name too: another key may have the identifier (rmp #464).
    let label = if el.edge { "label" } else { "labels" };
    let special = |id: &str, k: &Key| id == label && k.name == label;
    // The labels as the data writes them, without a type.
    let mut plain = None;
    let mut labels = None;
    let mut ty = None;
    let mut props: Vec<(String, Value)> = Vec::new();
    let mut named: HashSet<&str> = HashSet::with_capacity(el.data.len());
    for (i, (id, lpg, text)) in el.data.iter().enumerate() {
        if i % CHECK_EVERY == CHECK_EVERY - 1 {
            check()?;
        }
        let k = keys
            .get(id, el.edge)
            .ok_or_else(|| super::invalid_input("a data element of no declared key"))?;
        let ty_of = lpg.as_deref().or(k.lpg.as_deref());
        let first = if !special(id, k) {
            props.push((k.name.clone(), data_value(k, lpg.as_deref(), text)?));
            named.insert(&k.name)
        } else if el.edge {
            ty.replace(edge_type(ty_of, text)?).is_none()
        } else {
            plain = ty_of.is_none().then_some(text);
            labels.replace(read_labels(ty_of, text)?).is_none()
        };
        if !first {
            return Err(twice());
        }
    }
    let given = named;
    // APOC writes the labels in this attribute and in the data, and reads
    // both (rmp #459). Most often the two are one text.
    if let Some(text) = &el.labels
        && !plain.is_some_and(|d| attribute_is(text, d))
    {
        let mut more = read_labels(None, text)?;
        let own = labels.get_or_insert_default();
        // The label of the data as the attribute has it is that label (rmp
        // #461).
        let written: HashSet<Cow<'_, str>> = own
            .iter()
            .flat_map(|l| [Cow::Borrowed(&**l), in_attribute(l)])
            .collect();
        more.retain(|l| !written.contains(&**l));
        drop(written);
        own.extend(more);
    }
    let mut defaulted: HashSet<&str> = HashSet::new();
    for (i, (id, k, text)) in keys.defaulted(el).enumerate() {
        if i % CHECK_EVERY == CHECK_EVERY - 1 {
            check()?;
        }
        if special(id, k) {
            if el.edge {
                ty = Some(edge_type(k.lpg.as_deref(), text)?);
            } else if labels.is_none() {
                labels = Some(read_labels(k.lpg.as_deref(), text)?);
            }
        } else if !given.contains(&*k.name) {
            if !defaulted.insert(&k.name) {
                return Err(twice());
            }
            props.push((k.name.clone(), data_value(k, None, text)?));
        }
    }
    Ok((labels.unwrap_or_default(), ty, props))
}

/// The node record of element `el` of file `name`.
fn node_record(
    name: &Arc<str>,
    keys: &Keys,
    el: &Element,
    check: Check<'_>,
) -> Result<NodeIn, Invalid> {
    let invalid = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Ordinal(el.graph, el.ordinal),
        id: el.id.clone(),
        space: String::new(),
        error: Box::new(e),
    };
    if let Some(why) = el.fault {
        return Err(invalid(super::invalid_input(why)));
    }
    let (labels, _, props) = decode(keys, el, check).map_err(invalid)?;
    Ok(NodeIn {
        file: name.clone(),
        pos: Pos::Ordinal(el.graph, el.ordinal),
        id: el.id.clone(),
        space: String::new(),
        labels,
        props,
    })
}

/// `s` as an XML reader gives it from an attribute that holds it as it is:
/// a tab or line break is a space (XML 1.0 §3.3.3). APOC writes a label and
/// an edge type so.
fn in_attribute(s: &str) -> Cow<'_, str> {
    if s.contains(['\t', '\n', '\r']) {
        s.replace(['\t', '\n', '\r'], " ").into()
    } else {
        s.into()
    }
}

/// Whether the value `a` of an attribute says the text `data` (rmp #460,
/// #461).
fn attribute_is(a: &str, data: &str) -> bool {
    a == data || a == in_attribute(data)
}

/// The edge record of element `el` of file `name`, of type `edge_type` if
/// neither its data nor the default of the key `label` gives one.
fn edge_record(
    name: &Arc<str>,
    keys: &Keys,
    el: &Element,
    edge_type: Option<&str>,
    check: Check<'_>,
) -> Result<EdgeIn, Invalid> {
    let invalid = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Ordinal(el.graph, el.ordinal),
        id: el.id.clone(),
        space: String::new(),
        error: Box::new(e),
    };
    if let Some(why) = el.fault {
        return Err(invalid(super::invalid_input(why)));
    }
    let (_, ty, props) = decode(keys, el, check).map_err(invalid)?;
    let (Some(s), Some(t)) = (&el.source, &el.target) else {
        return Err(invalid(super::invalid_input(
            "an edge without source or target",
        )));
    };
    let Some(ty) = ty.or_else(|| edge_type.map(str::to_owned)) else {
        return Err(invalid(super::invalid_input(super::NO_TYPE)));
    };
    if el.label.as_ref().is_some_and(|l| !attribute_is(l, &ty)) {
        return Err(invalid(super::invalid_input(
            "an edge whose label attribute is not its type",
        )));
    }
    Ok(EdgeIn {
        file: name.clone(),
        pos: Pos::Ordinal(el.graph, el.ordinal),
        id: el.id.clone(),
        start: (String::new(), s.clone()),
        end: (String::new(), t.clone()),
        directed: el.directed,
        ty,
        props,
    })
}

/// A GraphML input file.
pub(crate) struct Input<'s> {
    storage: &'s dyn Storage,
    location: PathBuf,
    name: Arc<str>,
    edge_type: Option<&'s str>,
    pool: &'s Pool,
    check: Check<'s>,
}

impl<'s> Input<'s> {
    pub(crate) fn new(
        storage: &'s dyn Storage,
        location: &Path,
        file: &'s super::InputFile,
        pool: &'s Pool,
        check: &'s dyn Fn() -> Result<(), Error>,
    ) -> Input<'s> {
        Input {
            storage,
            pool,
            check,
            location: location.to_path_buf(),
            name: Arc::from(&*file.name),
            edge_type: file.edge_type.as_deref(),
        }
    }
}

impl Source for Input<'_> {
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error> {
        let r = Reader::open(self.storage, &self.location, &self.name)?;
        let name = self.name.clone();
        let check = self.check;
        parse_document(r, &name, Some(self.pool), check, &mut |keys, el| {
            if el.edge {
                return Ok(());
            }
            let item = node_record(&name, keys, &el, check);
            check()?;
            give(f, item)
        })
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error> {
        let r = Reader::open(self.storage, &self.location, &self.name)?;
        let name = self.name.clone();
        let check = self.check;
        parse_document(r, &name, Some(self.pool), check, &mut |keys, el| {
            if !el.edge {
                return Ok(());
            }
            let item = edge_record(&name, keys, &el, self.edge_type, check);
            check()?;
            give(f, item)
        })
    }
}

/// Reads `data` as a GraphML document, as an import does (the
/// `graphml_read` fuzz target): never panics.
#[cfg(any(test, fuzzing))]
pub(crate) fn read_all(data: &[u8]) -> u64 {
    let name: Arc<str> = Arc::from("fuzz");
    let mut n = 0u64;
    let _ = parse_document(data, &name, None, &|| Ok(()), &mut |keys, el| {
        let ok = if el.edge {
            edge_record(&name, keys, &el, None, &|| Ok(())).is_ok()
        } else {
            node_record(&name, keys, &el, &|| Ok(())).is_ok()
        };
        n += u64::from(ok);
        Ok(())
    });
    n
}
