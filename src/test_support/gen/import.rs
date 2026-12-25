//! Seeded import files in every bulk [`Format`], valid or with seeded
//! invalid records (TS-30 Generators; rmp #103).
//!
//! A generated graph ([`super::graph`]) is written with the encoders the
//! exporter uses (`src/ops/bulk/{csv,jsonl,graphml,dump}.rs`: CSV header
//! fields and fields, JSON Lines objects, the GraphML writer, the dump
//! writer and the TS-21 record encoding), so that a valid file is one the
//! importer must read back; no engine is involved, so a file is a pure
//! function of the generator. Invalid records (TS-26 Invalid records) are
//! then put among the valid ones at seeded positions, each with the
//! position and GQLSTATUS the import's report must give it:
//!
//! * a node whose input identifier repeats an earlier node's (22N05);
//! * an edge whose end node no node of the input has (22N05);
//! * a malformed record of the format: a CSV record whose field count
//!   differs from its header (22N05) or whose `uid:long` field is not an
//!   integer (22018); a JSON Lines line that is not an object (22N05); a
//!   GraphML element with data of no declared key (22N05); a native dump
//!   record with an unknown label token (22N05).
//!
//! Positions follow TS-26 Report: the line where a CSV or JSON Lines
//! record starts (the CSV reader counts every line feed,
//! `csv-core-0.1.13/src/reader.rs:665, 724`), the ordinal of a GraphML
//! `node` or `edge` element among both, and the block and record
//! ordinals of a native dump record.

use std::path::{Path, PathBuf};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::graph::Graph;
use crate::catalog::TokenKind;
use crate::ops::bulk::dump::{DumpCatalog, DumpWriter, Scope};
use crate::ops::bulk::export::{Analysis, EdgeOut, NodeOut};
use crate::ops::bulk::graphml::GraphWriter;
use crate::ops::bulk::{Format, ImportRequest, ImportTarget, InputFile};
use crate::types::lexical::NoContents;

/// Every bulk format.
pub(crate) const FORMATS: [Format; 4] = [
    Format::Csv,
    Format::JsonLines,
    Format::GraphMl,
    Format::Dump,
];

/// What makes a record invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InvalidKind {
    /// A node with an earlier node's input identifier.
    DuplicateId,
    /// An edge whose end node the input does not have.
    UnknownEndpoint,
    /// A record the format's reader rejects.
    Malformed,
    /// A CSV `uid:long` field that is not an integer.
    BadInteger,
}

impl InvalidKind {
    /// Its name, as the coverage tests count it.
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            InvalidKind::DuplicateId => "duplicate identifier",
            InvalidKind::UnknownEndpoint => "unknown endpoint",
            InvalidKind::Malformed => "malformed record",
            InvalidKind::BadInteger => "bad integer field",
        }
    }
}

/// An invalid record of a generated file, with what the report must say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InvalidRecord {
    /// Why it is invalid.
    pub(crate) kind: InvalidKind,
    /// The file that holds it.
    pub(crate) file: String,
    /// Its position, as the report's `record` field writes it.
    pub(crate) record: serde_json::Value,
    /// The GQLSTATUS of its report line.
    pub(crate) gqlstatus: &'static str,
}

/// The files of one import.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ImportFiles {
    /// The format.
    pub(crate) format: Format,
    /// Each file's name and bytes.
    pub(crate) files: Vec<(String, Vec<u8>)>,
    /// The invalid records, nodes first, each section in file order.
    pub(crate) invalid: Vec<InvalidRecord>,
    /// The valid nodes and edges: what an import that skips the invalid
    /// records adds.
    pub(crate) nodes: u64,
    pub(crate) edges: u64,
}

impl ImportFiles {
    /// Writes the files into `dir`.
    ///
    /// # Panics
    ///
    /// If a write fails.
    pub(crate) fn write_to(&self, dir: &Path) {
        for (name, bytes) in &self.files {
            std::fs::write(dir.join(name), bytes)
                .unwrap_or_else(|e| panic!("write {}: {e}", dir.join(name).display()));
        }
    }

    /// The request importing these files from `dir` into the graph at
    /// `graph`, with the report `report` in `dir`.
    #[must_use]
    pub(crate) fn request(
        &self,
        graph: &str,
        dir: impl Into<PathBuf>,
        report: &str,
    ) -> ImportRequest {
        match self.format {
            Format::Csv => ImportRequest::csv(
                graph,
                dir,
                vec![InputFile::new(&self.files[0].0)],
                vec![InputFile::new(&self.files[1].0)],
                report,
            ),
            f => ImportRequest::new(
                f,
                ImportTarget::Graph(graph.to_owned()),
                dir,
                &self.files[0].0,
                report,
            ),
        }
    }
}

/// One record of a section, in file order.
#[derive(Debug, Clone, Copy)]
enum Entry {
    /// Node `i` of the graph, or edge `i`.
    Valid(usize),
    /// Invalid record `n` of kind `k`; for a duplicate, the node it copies.
    Bad(InvalidKind, usize, usize),
}

/// The input identifier of node `i`.
fn node_id(i: usize) -> u64 {
    i as u64 + 1
}

/// Identifiers no valid record uses: of an invalid node, of an unknown
/// end node, of an invalid edge.
const BAD_NODE: u64 = 1_000_000;
const MISSING: u64 = 2_000_000;
const BAD_EDGE: u64 = 3_000_000;

fn node_out(g: &Graph, i: usize) -> NodeOut {
    NodeOut {
        id: node_id(i),
        labels: g.0[i].labels.clone(),
        props: g.0[i].props.clone(),
    }
}

fn edge_out(g: &Graph, i: usize) -> EdgeOut {
    let e = &g.1[i];
    EdgeOut {
        id: i as u64 + 1,
        src: node_id(e.src),
        dst: node_id(e.dst),
        ty: e.ty.clone(),
        directed: e.directed,
        props: e.props.clone(),
    }
}

/// The file names of `format` with stem `stem`.
fn names(format: Format, stem: &str) -> Vec<String> {
    match format {
        Format::Csv => vec![format!("{stem}-nodes.csv"), format!("{stem}-edges.csv")],
        Format::JsonLines => vec![format!("{stem}.jsonl")],
        Format::GraphMl => vec![format!("{stem}.graphml")],
        Format::Dump => vec![format!("{stem}.dump")],
    }
}

/// The files of `g` in `format`, named after `stem`, with `invalid`
/// invalid records of kinds drawn uniformly among those that fit the
/// format and the graph (a duplicate and an unknown endpoint need a
/// node), at seeded positions.
///
/// # Panics
///
/// If an encoder fails: the graph holds a name a format cannot carry.
pub(crate) fn import_files(
    rng: &mut ChaCha8Rng,
    format: Format,
    g: &Graph,
    stem: &str,
    invalid: usize,
) -> ImportFiles {
    let mut nodes: Vec<Entry> = (0..g.0.len()).map(Entry::Valid).collect();
    let mut edges: Vec<Entry> = (0..g.1.len()).map(Entry::Valid).collect();
    for n in 0..invalid {
        let mut kinds = vec![InvalidKind::Malformed];
        if !g.0.is_empty() {
            kinds.push(InvalidKind::DuplicateId);
            kinds.push(InvalidKind::UnknownEndpoint);
            if format == Format::Csv {
                kinds.push(InvalidKind::BadInteger);
            }
        }
        let kind = kinds[rng.random_range(0..kinds.len())];
        match kind {
            InvalidKind::DuplicateId => {
                let of = rng.random_range(0..g.0.len());
                let after = nodes
                    .iter()
                    .position(|e| matches!(e, Entry::Valid(i) if *i == of))
                    .expect("the copied node is in the section");
                let at = rng.random_range(after + 1..=nodes.len());
                nodes.insert(at, Entry::Bad(kind, n, of));
            }
            InvalidKind::UnknownEndpoint => {
                let at = rng.random_range(0..=edges.len());
                let from = rng.random_range(0..g.0.len());
                edges.insert(at, Entry::Bad(kind, n, from));
            }
            InvalidKind::Malformed | InvalidKind::BadInteger => {
                let at = rng.random_range(0..=nodes.len());
                nodes.insert(at, Entry::Bad(kind, n, 0));
            }
        }
    }
    let names = names(format, stem);
    let mut out = ImportFiles {
        format,
        files: Vec::new(),
        invalid: Vec::new(),
        nodes: g.0.len() as u64,
        edges: g.1.len() as u64,
    };
    match format {
        Format::Csv => csv_files(g, &nodes, &edges, &names, &mut out),
        Format::JsonLines => jsonl_file(g, &nodes, &edges, &names[0], &mut out),
        Format::GraphMl => graphml_file(g, &nodes, &edges, &names[0], &mut out),
        Format::Dump => dump_file(g, &nodes, &edges, &names[0], &mut out),
    }
    out
}

fn analysis(g: &Graph) -> Analysis {
    let mut a = Analysis::default();
    for i in 0..g.0.len() {
        a.node(&node_out(g, i));
    }
    for i in 0..g.1.len() {
        a.edge(&edge_out(g, i));
    }
    a
}

fn lines_before(bytes: &[u8]) -> u64 {
    1 + bytes.iter().filter(|&&b| b == b'\n').count() as u64
}

fn bad(kind: InvalidKind, file: &str, record: serde_json::Value) -> InvalidRecord {
    InvalidRecord {
        kind,
        file: file.to_owned(),
        record,
        gqlstatus: if kind == InvalidKind::BadInteger {
            "22018"
        } else {
            "22N05"
        },
    }
}

fn csv_files(g: &Graph, nodes: &[Entry], edges: &[Entry], names: &[String], out: &mut ImportFiles) {
    use crate::ops::bulk::csv::{field, header_field, kind_of, labels_field, labels_header};
    let a = analysis(g);
    let columns = |m: &std::collections::BTreeMap<String, crate::ops::bulk::export::Seen>| {
        m.iter()
            .map(|(n, s)| {
                let k = kind_of(s);
                let h = header_field(n, &k).expect("a portable property key");
                (n.clone(), k, h)
            })
            .collect::<Vec<_>>()
    };
    let (node_cols, edge_cols) = (columns(&a.node), columns(&a.edge));
    let props = |p: &[(String, crate::types::Value)], cols: &[(String, _, String)]| {
        cols.iter()
            .map(|(name, kind, _)| match p.iter().find(|(k, _)| k == name) {
                Some((_, v)) => field(v, kind, &NoContents),
                None => String::new(),
            })
            .collect::<Vec<String>>()
    };
    let writer = || {
        ::csv::WriterBuilder::new()
            .flexible(true)
            .from_writer(Vec::new())
    };
    let mut w = writer();
    let mut head = vec![":ID".to_owned(), labels_header(&a).to_owned()];
    head.extend(node_cols.iter().map(|(_, _, h)| h.clone()));
    w.write_record(&head).expect("write to memory");
    for e in nodes {
        w.flush().expect("write to memory");
        let line = lines_before(w.get_ref());
        let rec: Vec<String> = match *e {
            Entry::Valid(i) | Entry::Bad(InvalidKind::DuplicateId, _, i) => {
                let n = &g.0[i];
                let mut r = vec![node_id(i).to_string(), labels_field(&n.labels, &a)];
                r.extend(props(&n.props, &node_cols));
                r
            }
            Entry::Bad(InvalidKind::BadInteger, k, _) => {
                let mut r = vec![(BAD_NODE + k as u64).to_string(), String::new()];
                r.extend(node_cols.iter().map(|(name, _, _)| {
                    if name == "uid" {
                        "x".to_owned()
                    } else {
                        String::new()
                    }
                }));
                r
            }
            Entry::Bad(_, k, _) => vec![(BAD_NODE + k as u64).to_string()],
        };
        if let Entry::Bad(kind, _, _) = *e {
            out.invalid.push(bad(kind, &names[0], line.into()));
        }
        w.write_record(&rec).expect("write to memory");
    }
    out.files
        .push((names[0].clone(), w.into_inner().expect("flush to memory")));
    let mut w = writer();
    let mut head = vec![
        ":START_ID".to_owned(),
        ":END_ID".to_owned(),
        ":TYPE".to_owned(),
    ];
    let undirected = g.1.iter().any(|e| !e.directed);
    if undirected {
        head.push(":DIRECTED:lpg:BOOLEAN".to_owned());
    }
    head.extend(edge_cols.iter().map(|(_, _, h)| h.clone()));
    w.write_record(&head).expect("write to memory");
    for e in edges {
        w.flush().expect("write to memory");
        let line = lines_before(w.get_ref());
        let rec: Vec<String> = match *e {
            Entry::Valid(i) => {
                let ed = &g.1[i];
                let mut r = vec![
                    node_id(ed.src).to_string(),
                    node_id(ed.dst).to_string(),
                    ed.ty.clone(),
                ];
                if undirected {
                    r.push(if ed.directed { "" } else { "FALSE" }.to_owned());
                }
                r.extend(props(&ed.props, &edge_cols));
                r
            }
            Entry::Bad(kind, k, from) => {
                out.invalid.push(bad(kind, &names[1], line.into()));
                let mut r = vec![
                    node_id(from).to_string(),
                    (MISSING + k as u64).to_string(),
                    "R".to_owned(),
                ];
                r.extend(undirected.then(String::new));
                r.extend(edge_cols.iter().map(|_| String::new()));
                r
            }
        };
        w.write_record(&rec).expect("write to memory");
    }
    out.files
        .push((names[1].clone(), w.into_inner().expect("flush to memory")));
}

fn jsonl_file(g: &Graph, nodes: &[Entry], edges: &[Entry], name: &str, out: &mut ImportFiles) {
    use crate::ops::bulk::jsonl::{edge_object, node_object};
    let mut b: Vec<u8> = Vec::new();
    let line = |b: &mut Vec<u8>, j: &serde_json::Value| {
        serde_json::to_writer(&mut *b, j).expect("write to memory");
        b.push(b'\n');
    };
    for e in nodes {
        let at = lines_before(&b);
        match *e {
            Entry::Valid(i) => line(&mut b, &node_object(&node_out(g, i))),
            Entry::Bad(kind, _, i) => {
                out.invalid.push(bad(kind, name, at.into()));
                match kind {
                    InvalidKind::DuplicateId => line(&mut b, &node_object(&node_out(g, i))),
                    _ => line(&mut b, &serde_json::json!([])),
                }
            }
        }
    }
    for e in edges {
        let at = lines_before(&b);
        match *e {
            Entry::Valid(i) => {
                let ed = &g.1[i];
                line(
                    &mut b,
                    &edge_object(&edge_out(g, i), &g.0[ed.src].labels, &g.0[ed.dst].labels),
                );
            }
            Entry::Bad(kind, k, from) => {
                out.invalid.push(bad(kind, name, at.into()));
                let e = EdgeOut {
                    id: BAD_EDGE + k as u64,
                    src: node_id(from),
                    dst: MISSING + k as u64,
                    ty: "R".to_owned(),
                    directed: true,
                    props: Vec::new(),
                };
                line(&mut b, &edge_object(&e, &[], &[]));
            }
        }
    }
    out.files.push((name.to_owned(), b));
}

/// Splits a GraphML document into its head, its elements (each ending
/// with `</node>\n` or `</edge>\n`; element text escapes `<`, so neither
/// appears inside one) and its tail.
fn split_graphml(doc: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>, Vec<u8>) {
    // Of a graph of directed or of undirected edges.
    let open = b"directed\">\n";
    let head_end = doc
        .windows(open.len())
        .position(|w| w == open)
        .expect("the graph element")
        + open.len();
    let mut elements = Vec::new();
    let mut at = head_end;
    loop {
        let next = [&b"</node>\n"[..], &b"</edge>\n"[..]]
            .iter()
            .filter_map(|t| {
                doc[at..]
                    .windows(t.len())
                    .position(|w| w == *t)
                    .map(|p| at + p + t.len())
            })
            .min();
        match next {
            Some(end) => {
                elements.push(doc[at..end].to_vec());
                at = end;
            }
            None => break,
        }
    }
    (doc[..head_end].to_vec(), elements, doc[at..].to_vec())
}

fn graphml_file(g: &Graph, nodes: &[Entry], edges: &[Entry], name: &str, out: &mut ImportFiles) {
    let a = analysis(g);
    let mut doc: Vec<u8> = Vec::new();
    {
        let mut w = GraphWriter::start(&mut doc, &a).expect("a name GraphML carries");
        for i in 0..g.0.len() {
            w.node(&node_out(g, i)).expect("a name GraphML carries");
        }
        for i in 0..g.1.len() {
            w.edge(&edge_out(g, i)).expect("a name GraphML carries");
        }
        w.finish().expect("write to memory");
    }
    let (head, elements, tail) = split_graphml(&doc);
    assert_eq!(
        elements.len(),
        g.0.len() + g.1.len(),
        "one element per record"
    );
    let mut b = head;
    let mut ordinal = 0u64;
    for e in nodes {
        ordinal += 1;
        match *e {
            Entry::Valid(i) => b.extend_from_slice(&elements[i]),
            Entry::Bad(kind, k, i) => {
                out.invalid.push(bad(kind, name, ordinal.into()));
                match kind {
                    InvalidKind::DuplicateId => b.extend_from_slice(&elements[i]),
                    _ => b.extend_from_slice(
                        format!(
                            "<node id=\"n{}\"><data key=\"no-such-key\">1</data></node>\n",
                            BAD_NODE + k as u64
                        )
                        .as_bytes(),
                    ),
                }
            }
        }
    }
    for e in edges {
        ordinal += 1;
        match *e {
            Entry::Valid(i) => b.extend_from_slice(&elements[g.0.len() + i]),
            Entry::Bad(kind, k, from) => {
                out.invalid.push(bad(kind, name, ordinal.into()));
                b.extend_from_slice(
                    format!(
                        "<edge id=\"e{}\" source=\"n{}\" target=\"n{}\"><data key=\"label\">R</data></edge>\n",
                        BAD_EDGE + k as u64,
                        node_id(from),
                        MISSING + k as u64
                    )
                    .as_bytes(),
                );
            }
        }
    }
    b.extend_from_slice(&tail);
    out.files.push((name.to_owned(), b));
}

/// Reads a varint (`src/storage/btree/node.rs`, `put_varint`).
fn varint(b: &[u8], at: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let byte = b[*at];
        *at += 1;
        v |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return v;
        }
        shift += 7;
    }
}

/// The block and record ordinals of a native dump record.
type DumpPos = (u64, u64);

/// The block and record ordinals of each node record, then of each edge
/// record, of dump `b`, in file order (`src/ops/bulk/dump.rs` layout).
fn dump_positions(b: &[u8]) -> (Vec<DumpPos>, Vec<DumpPos>) {
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    let mut at = crate::ops::bulk::dump::HEADER;
    let mut ordinal = 0;
    while at < b.len() {
        ordinal += 1;
        let kind = b[at];
        let len = u32::from_le_bytes(b[at + 1..at + 5].try_into().expect("4 bytes")) as usize;
        let payload = &b[at + 5..at + 5 + len];
        at += 9 + len;
        if kind != 2 && kind != 3 {
            continue;
        }
        let mut p = 0;
        varint(payload, &mut p);
        let mut i = 0;
        while p < payload.len() {
            i += 1;
            for _ in 0..if kind == 2 { 1 } else { 4 } {
                varint(payload, &mut p);
            }
            let n = varint(payload, &mut p) as usize;
            p += n;
            if kind == 2 {
                nodes.push((ordinal, i));
            } else {
                edges.push((ordinal, i));
            }
        }
    }
    (nodes, edges)
}

fn dump_file(g: &Graph, nodes: &[Entry], edges: &[Entry], name: &str, out: &mut ImportFiles) {
    use crate::storage::graph::{EdgeEnds, UNDIRECTED};
    use crate::types::record::encode;
    let mut catalog = DumpCatalog::default();
    let mut ids: std::collections::BTreeMap<(u8, String), u64> = std::collections::BTreeMap::new();
    let mut token = |catalog: &mut DumpCatalog, kind: TokenKind, n: &str| -> u64 {
        let key = (kind as u8, n.to_owned());
        if let Some(&id) = ids.get(&key) {
            return id;
        }
        let id = ids.len() as u64 + 1;
        ids.insert(key, id);
        catalog.tokens.push((id, kind, n.to_owned()));
        id
    };
    let mut node_recs = Vec::new();
    for n in &g.0 {
        let labels: Vec<u64> = n
            .labels
            .iter()
            .map(|l| token(&mut catalog, TokenKind::Label, l))
            .collect();
        let props: Vec<(u64, crate::types::Value)> = n
            .props
            .iter()
            .map(|(k, v)| (token(&mut catalog, TokenKind::PropertyKey, k), v.clone()))
            .collect();
        let mut r = Vec::new();
        encode(&labels, &props, &mut r).expect("a record of a generated node");
        node_recs.push(r);
    }
    let mut edge_recs = Vec::new();
    for e in &g.1 {
        let ty = token(&mut catalog, TokenKind::EdgeType, &e.ty);
        let props: Vec<(u64, crate::types::Value)> = e
            .props
            .iter()
            .map(|(k, v)| (token(&mut catalog, TokenKind::PropertyKey, k), v.clone()))
            .collect();
        let mut r = Vec::new();
        encode(&[], &props, &mut r).expect("a record of a generated edge");
        edge_recs.push((ty, r));
    }
    let r_type = token(&mut catalog, TokenKind::EdgeType, "R");
    let mut b: Vec<u8> = Vec::new();
    {
        let mut w = DumpWriter::new(&mut b, Scope::Graph, &catalog).expect("write to memory");
        for e in nodes {
            match *e {
                Entry::Valid(i) | Entry::Bad(InvalidKind::DuplicateId, _, i) => {
                    w.node(0, node_id(i), &node_recs[i])
                        .expect("write to memory");
                }
                Entry::Bad(_, k, _) => {
                    let mut r = Vec::new();
                    encode(&[u64::from(u32::MAX)], &[], &mut r).expect("a small record");
                    w.node(0, BAD_NODE + k as u64, &r).expect("write to memory");
                }
            }
        }
        for e in edges {
            match *e {
                Entry::Valid(i) => {
                    let ed = &g.1[i];
                    let (ty, r) = &edge_recs[i];
                    // The direction is the mark of the type, the ends ascend.
                    let ends = EdgeEnds::new(node_id(ed.src), node_id(ed.dst), *ty, ed.directed);
                    let ty = if ed.directed { *ty } else { *ty | UNDIRECTED };
                    w.edge(0, i as u64 + 1, (ends.src, ends.dst, ty), r)
                        .expect("write to memory");
                }
                Entry::Bad(_, k, from) => {
                    let mut r = Vec::new();
                    encode(&[], &[], &mut r).expect("a small record");
                    w.edge(
                        0,
                        BAD_EDGE + k as u64,
                        (node_id(from), MISSING + k as u64, r_type),
                        &r,
                    )
                    .expect("write to memory");
                }
            }
        }
        w.finish(&[]).expect("write to memory");
    }
    let (node_pos, edge_pos) = dump_positions(&b);
    let pos = |p: (u64, u64)| serde_json::json!([p.0, p.1]);
    for (e, p) in nodes.iter().zip(&node_pos) {
        if let Entry::Bad(kind, _, _) = *e {
            out.invalid.push(bad(kind, name, pos(*p)));
        }
    }
    for (e, p) in edges.iter().zip(&edge_pos) {
        if let Entry::Bad(kind, _, _) = *e {
            out.invalid.push(bad(kind, name, pos(*p)));
        }
    }
    out.files.push((name.to_owned(), b));
}
