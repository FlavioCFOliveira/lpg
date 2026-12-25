//! Record of the statements the tests run (rmp #470): what each statement
//! was asked and what it answered, for a comparison with Neo4j
//! (`tools/expected-values/`).
//!
//! With `LPG_STATEMENT_LOG=<directory>`, each statement writes one JSON
//! line to `<directory>/<process id>.jsonl`: its text and parameters, the
//! session graph before it, the columns, rows and counters it gave or the
//! GQLSTATUS it failed with, and the graph after a write. A line holds all
//! that is needed to run the statement again elsewhere, in any order; a
//! graph is written once and then named by its number. The tests pass, so
//! what they assert is what is recorded, and what they do not assert is
//! recorded as well.
//!
//! A graph of more than [`MAX_ELEMENTS`] elements or [`MAX_BYTES`] is not
//! written: the line then has no graph. A statement that is not read to its end, or whose
//! text, parameters or rows take more than [`MAX_BYTES`], is not written.
//!
//! Without the variable nothing is read or written.

use std::collections::hash_map::{DefaultHasher, Entry};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::hash::Hasher as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde_json::{Value as Json, json};

use crate::error::Error;
use crate::index::SchemaKind;
use crate::query::binder::SessionCtx;
use crate::query::exec::{Counters, Params};
use crate::storage::graph::{decode_edge, element_of};
use crate::tx::Transaction;
use crate::types::spatial::{Point, Srid};
use crate::types::{Value, lexical, record, temporal};

/// The most nodes, and the most edges, of a graph that is written.
const MAX_ELEMENTS: usize = 1_500;

/// The most bytes of a graph, and of the text, the parameters or the rows
/// of a statement, that are written: the tests of the memory bounds give
/// far larger ones.
const MAX_BYTES: usize = 1 << 20;

/// The file of this process, and the number of each graph and the lines
/// already in it.
struct Log {
    file: File,
    graphs: HashMap<(u64, u64), usize>,
    seen: HashSet<(u64, u64)>,
}

fn log() -> Option<&'static Mutex<Log>> {
    static LOG: OnceLock<Option<Mutex<Log>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("LPG_STATEMENT_LOG")?);
        std::fs::create_dir_all(&dir).expect("create LPG_STATEMENT_LOG");
        let file = File::options()
            .create(true)
            .append(true)
            .open(dir.join(format!("{}.jsonl", std::process::id())))
            .expect("open the statement log");
        Some(Mutex::new(Log {
            file,
            graphs: HashMap::new(),
            seen: HashSet::new(),
        }))
    })
    .as_ref()
}

/// 128 bits that stand for `text`, so that the log keeps none in memory.
fn digest(text: &str) -> (u64, u64) {
    let of = |salt: u8| {
        let mut h = DefaultHasher::new();
        h.write_u8(salt);
        h.write(text.as_bytes());
        h.finish()
    };
    (of(0), of(1))
}

/// Takes the size of `v` from `left`; whether it fits. It stops at the
/// first part that does not fit: a value of parts that it shares with
/// itself is exponentially larger than the memory it takes.
fn fits(v: &Value, left: &mut usize) -> bool {
    let own = 8 + match v {
        Value::String(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Path(p) => 8 * p.len(),
        _ => 0,
    };
    let Some(rest) = left.checked_sub(own) else {
        return false;
    };
    *left = rest;
    match v {
        Value::List(l) => l.iter().all(|x| fits(x, left)),
        Value::Record(r) => r.iter().all(|(_, x)| fits(x, left)),
        // A recording has no form for them.
        Value::Graph(_) | Value::Table(_) | Value::Numeric(_) => false,
        _ => true,
    }
}

/// A value as tagged JSON; an element is its identifier.
pub(crate) fn encode(v: &Value) -> Json {
    let text = |tag: &str| json!({ tag: temporal::format(v) });
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!({"int": i.to_string()}),
        Value::Float(f) => json!({"float": lexical::float_text(*f)}),
        Value::String(s) => json!(&**s),
        Value::Bytes(b) => json!({"bytes": b.iter().fold(String::new(), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })}),
        Value::List(l) => Json::Array(l.iter().map(encode).collect()),
        Value::Record(r) => {
            json!({"record": r.iter().map(|(k, v)| json!([&**k, encode(v)])).collect::<Vec<_>>()})
        }
        Value::Node(id) => json!({"node": id}),
        Value::Edge(id) => json!({"edge": id}),
        Value::Path(ids) => json!({"path": &**ids}),
        Value::Point(p) => json!({"point": [
            p.srid().code(),
            p.coords().iter().map(|c| lexical::float_text(*c)).collect::<Vec<_>>(),
        ]}),
        Value::Date(_) => text("date"),
        Value::LocalTime(_) => text("localtime"),
        Value::LocalDateTime(_) => text("localdatetime"),
        Value::ZonedTime(_) => text("time"),
        Value::ZonedDateTime(_) => text("datetime"),
        Value::Duration(_) => text("duration"),
        // A statement or a graph with one is not recorded (`fits`).
        Value::Graph(_) | Value::Table(_) | Value::Numeric(_) => {
            unreachable!("a value without a recorded form")
        }
    }
}

/// The graph `id` of `tx` as JSON text: nodes, edges and constraints.
/// `None` when it is too large or cannot be read.
fn graph(tx: &mut Transaction, id: u64) -> Option<String> {
    let g = tx.graph(id).ok()?;
    let closed = crate::query::exec::graph_type_of(tx, id).ok()?.is_some();
    let (mut raw_nodes, mut raw_edges) = (Vec::new(), Vec::new());
    for (tree, out) in [(g.nodes, &mut raw_nodes), (g.edges, &mut raw_edges)] {
        tx.scan_prefix(tree, b"", |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            out.len() <= MAX_ELEMENTS
        })
        .ok()?;
        if out.len() > MAX_ELEMENTS {
            return None;
        }
    }
    let defs = tx.schema_defs(id).ok()?;
    let name = |t: u64| tx.engine().token_name(t).map(|(_, n)| n);
    let props = |ps: Vec<(u64, Value)>| -> Option<Json> {
        let mut out = serde_json::Map::new();
        for (k, v) in ps {
            // Only a value without a recorded form does not fit.
            if !fits(&v, &mut { usize::MAX }) {
                return None;
            }
            out.insert(name(k)?.to_string(), encode(&v));
        }
        Some(Json::Object(out))
    };
    let mut nodes = Vec::new();
    for (k, v) in raw_nodes {
        let (labels, ps) = record::decode(&v)?;
        let mut labels = labels
            .into_iter()
            .map(|l| name(l).map(|n| n.to_string()))
            .collect::<Option<Vec<_>>>()?;
        labels.sort();
        nodes.push(json!([element_of(&k)?, labels, props(ps)?]));
    }
    let mut edges = Vec::new();
    for (k, v) in raw_edges {
        let e = decode_edge(&v)?;
        let ty = name(e.ty)?.to_string();
        edges.push(json!([element_of(&k)?, e.src, e.dst, ty, props(e.props)?]));
    }
    let mut constraints: Vec<String> = Vec::new();
    for d in defs {
        if d.kind.is_index() {
            continue;
        }
        let kind = match d.kind {
            SchemaKind::Unique => "unique",
            SchemaKind::NodeKey => "key",
            SchemaKind::Exists => "exists",
            _ => "type",
        };
        let props: Vec<_> = d.props.iter().filter_map(|&p| name(p)).collect();
        constraints.push(format!(
            "{kind} {:?} {:?} {props:?}",
            d.entity,
            name(d.token)
        ));
    }
    constraints.sort();
    let all = json!({"nodes": nodes, "edges": edges, "constraints": constraints, "closed": closed});
    let all = all.to_string();
    (all.len() <= MAX_BYTES).then_some(all)
}

/// The record of a statement that runs.
pub(crate) struct Recording {
    session_graph: u64,
    head: serde_json::Map<String, Json>,
    before: Option<String>,
    rows: Vec<Json>,
    /// The bytes that the rows may still take; `None` once they were more.
    left: Option<usize>,
}

impl Recording {
    /// The record of `text`, about to run in `tx`; `None` when nothing is
    /// recorded.
    pub(crate) fn begin(
        text: &str,
        tx: &mut Transaction,
        session: &SessionCtx,
        params: &Params,
    ) -> Option<Box<Recording>> {
        log()?;
        let mut left = MAX_BYTES;
        if !tx.is_active() || text.len() > MAX_BYTES || !params.values().all(|v| fits(v, &mut left))
        {
            return None;
        }
        let mut head = serde_json::Map::new();
        // A runner that gives each test a process names it on the command
        // line; the statement may run on another thread than the test's.
        let test = std::env::args().skip(1).find(|a| a.contains("::"));
        let test = test.unwrap_or_else(|| std::thread::current().name().unwrap_or("").to_string());
        head.insert("test".into(), json!(test));
        head.insert("text".into(), json!(text));
        let default = session.current_graph == crate::catalog::DEFAULT_GRAPH_ID;
        head.insert("default_graph".into(), json!(default));
        let params: serde_json::Map<String, Json> =
            params.iter().map(|(k, v)| (k.clone(), encode(v))).collect();
        head.insert("params".into(), Json::Object(params));
        Some(Box::new(Recording {
            session_graph: session.current_graph,
            head,
            before: graph(tx, session.current_graph),
            rows: Vec::new(),
            left: Some(MAX_BYTES),
        }))
    }

    /// Keeps the rows of one batch, up to [`MAX_BYTES`].
    pub(crate) fn rows<'a>(&mut self, rows: impl Iterator<Item = &'a [Value]>) {
        for r in rows {
            let Some(left) = &mut self.left else { return };
            if !r.iter().all(|v| fits(v, left)) {
                self.left = None;
                self.rows = Vec::new();
                return;
            }
            self.rows.push(Json::Array(r.iter().map(encode).collect()));
        }
    }

    /// The statement ended: writes its line.
    pub(crate) fn finish(
        mut self,
        tx: &mut Transaction,
        columns: &[&str],
        c: Counters,
        wrote: bool,
    ) {
        if self.left.is_none() {
            return;
        }
        let after = wrote.then(|| graph(tx, self.session_graph)).flatten();
        self.head.insert("columns".into(), json!(columns));
        self.head
            .insert("rows".into(), Json::Array(std::mem::take(&mut self.rows)));
        self.head.insert(
            "counters".into(),
            json!({
                "nodes_created": c.nodes_created, "nodes_deleted": c.nodes_deleted,
                "edges_created": c.edges_created, "edges_deleted": c.edges_deleted,
                "properties_set": c.properties_set, "labels_added": c.labels_added,
                "labels_removed": c.labels_removed, "catalog_updates": c.catalog_updates,
            }),
        );
        self.write(after);
    }

    /// The statement failed with `e`: writes its line.
    pub(crate) fn failed(mut self, e: &Error) {
        self.head.insert("error".into(), json!(e.code()));
        self.head.insert("message".into(), json!(e.to_string()));
        self.write(None);
    }

    fn write(mut self, after: Option<String>) {
        let Some(log) = log() else { return };
        let mut log = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = String::new();
        for (field, state) in [("graph", self.before.take()), ("after", after)] {
            let Some(state) = state else { continue };
            let next = log.graphs.len();
            let n = match log.graphs.entry(digest(&state)) {
                Entry::Occupied(e) => *e.get(),
                Entry::Vacant(e) => {
                    let _ = writeln!(out, "{{\"id\":{next},\"state\":{state}}}");
                    *e.insert(next)
                }
            };
            self.head.insert(field.into(), json!(n));
        }
        let line = Json::Object(self.head).to_string();
        if log.seen.insert(digest(&line)) {
            out.push_str(&line);
            out.push('\n');
        }
        log.file
            .write_all(out.as_bytes())
            .expect("write the statement log");
    }
}

/// Runs the statements of the file `LPG_STATEMENTS`, one JSON object
/// `{"setup": [text, …], "text": text, "params": {name: value}}`, a value
/// `{"float": text}` or `{"point": [srid, [text, …]]}`,
/// per line, the first and the last optional, each in an empty graph
/// after its set-up, so that they are recorded: how the script records the
/// expressions of its grid.
#[test]
#[ignore = "a tool of tools/expected-values/; needs LPG_STATEMENTS"]
fn record_the_statements_of_a_file() {
    use crate::query::exec::{collect, run};
    use crate::tx::Isolation;

    let file = std::env::var_os("LPG_STATEMENTS").expect("LPG_STATEMENTS names a file");
    let (_dir, e) = crate::tx::tests::db();
    let session = SessionCtx::new(super::OWNER);
    for line in std::fs::read_to_string(file).expect("read it").lines() {
        let case: Json = serde_json::from_str(line).expect("a JSON line");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for s in case["setup"].as_array().into_iter().flatten() {
            let mut c = run(s.as_str().unwrap(), &mut tx, &session, &Params::new()).unwrap();
            collect(&mut c, &mut tx).unwrap();
        }
        let float = |v: &Json| lexical::parse_float(v.as_str()?);
        let value = |v: &Json| -> Option<Value> {
            let Some(p) = v.get("point") else {
                return float(&v["float"]).map(Value::Float);
            };
            let srid = Srid::from_code(u32::try_from(p[0].as_u64()?).ok()?)?;
            let coords: Option<Vec<f64>> = p[1].as_array()?.iter().map(float).collect();
            Point::new(srid, &coords?).map(|p| Value::Point(p.into()))
        };
        let params: Params = case["params"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), value(v).expect("a float or a point")))
            .collect();
        let text = case["text"].as_str().expect("a text");
        if let Ok(mut c) = run(text, &mut tx, &session, &params) {
            let _ = collect(&mut c, &mut tx);
        }
        tx.abort();
    }
}
