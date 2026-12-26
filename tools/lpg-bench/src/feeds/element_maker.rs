//! `ElementMaker`: batches of nodes and edges for write tasks (TS-30
//! Benchmark framework, Feeds; rmp #118), after Apache Lucene's
//! `DocMaker` and `ContentItemsSource` (`lucene/benchmark/src/java/org/
//! apache/lucene/benchmark/byTask/feeds/` @ `3d903e3`, Apache-2.0): the
//! next batch on demand, `source.forever` (restart at the end, Lucene's
//! `content.source.forever`, `ContentItemsSource.java:153`), the
//! exhaustion signal otherwise, and `ResetInputs`.
//!
//! Elements come from the synthetic source or from a dataset's CSV files,
//! read one record at a time: node tables first, then edge tables. A CSV
//! value is typed by its header field (TS-26): `long`, `int`, `short`,
//! `byte` → INT64; `double`, `float` → FLOAT64; `boolean`; `date`;
//! `localdatetime`; `string` or no type → STRING; `<type>[]` → a list split
//! on `;` (lpg's default array delimiter). An empty field sets no property.
//! A named `:ID` column is a property typed by the dataset's ID type. Any
//! other type fails with its name, never a guess.

use std::collections::BTreeMap;
use std::sync::Arc;

use lpg::Value;

use super::graph_source::{GraphSource, TableKind};
use super::synthetic::{EDGE_PROP, Sampler, edge_weight, node_props};
use super::{prop, required};
use crate::run::PerfRunData;
use crate::task::TaskError;

/// An edge endpoint: the node of `space` whose `key` property is `value`.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeEnd {
    /// The ID space (`:ID(Space)`).
    pub space: String,
    /// The node property holding the identifier.
    pub key: String,
    /// The identifier.
    pub value: Value,
}

/// A node to write.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRec {
    /// Its labels.
    pub labels: Vec<String>,
    /// Its properties.
    pub props: Vec<(String, Value)>,
}

/// An edge to write.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeRec {
    /// Its type.
    pub ty: String,
    /// Its start.
    pub start: EdgeEnd,
    /// Its end.
    pub end: EdgeEnd,
    /// Its properties.
    pub props: Vec<(String, Value)>,
}

/// A batch of elements.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Batch {
    /// Nodes.
    pub nodes: Vec<NodeRec>,
    /// Edges.
    pub edges: Vec<EdgeRec>,
}

impl Batch {
    /// Elements in the batch.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len() + self.edges.len()
    }

    /// Whether it holds no element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One element.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// A node.
    Node(NodeRec),
    /// An edge.
    Edge(EdgeRec),
}

/// The type of a CSV column.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Int,
    Float,
    Bool,
    Date,
    LocalDateTime,
    Str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Column {
    /// `name:ID(space)` (name may be empty).
    Id {
        name: String,
        space: String,
    },
    Start(String),
    End(String),
    Label,
    Type,
    Ignore,
    Prop {
        name: String,
        ty: Ty,
        array: bool,
    },
}

fn space_of(rest: &str) -> String {
    rest.strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or("")
        .to_owned()
}

/// Parses one header field (TS-26 header grammar).
fn column(field: &str) -> Result<Column, String> {
    let (name, ty) = match field.find(':') {
        Some(i) => (&field[..i], &field[i + 1..]),
        None => (field, ""),
    };
    if let Some(r) = ty.strip_prefix("ID") {
        return Ok(Column::Id {
            name: name.to_owned(),
            space: space_of(r),
        });
    }
    if let Some(r) = ty.strip_prefix("START_ID") {
        return Ok(Column::Start(space_of(r)));
    }
    if let Some(r) = ty.strip_prefix("END_ID") {
        return Ok(Column::End(space_of(r)));
    }
    match ty {
        "LABEL" => return Ok(Column::Label),
        "TYPE" => return Ok(Column::Type),
        "IGNORE" => return Ok(Column::Ignore),
        _ => {}
    }
    let (base, array) = match ty.strip_suffix("[]") {
        Some(b) => (b, true),
        None => (ty, false),
    };
    let t = match base.to_ascii_lowercase().as_str() {
        "long" | "int" | "short" | "byte" => Ty::Int,
        "double" | "float" => Ty::Float,
        "boolean" => Ty::Bool,
        "date" => Ty::Date,
        "localdatetime" => Ty::LocalDateTime,
        "" | "string" => Ty::Str,
        other => {
            return Err(format!(
                "header field {field:?}: type {other:?} is not supported by ElementMaker"
            ));
        }
    };
    Ok(Column::Prop {
        name: name.to_owned(),
        ty: t,
        array,
    })
}

fn scalar(text: &str, ty: &Ty) -> Result<Value, String> {
    Ok(match ty {
        Ty::Int => Value::Int(text.trim().parse().map_err(|e| format!("{text:?}: {e}"))?),
        Ty::Float => Value::Float(text.trim().parse().map_err(|e| format!("{text:?}: {e}"))?),
        Ty::Bool => Value::Bool(match text.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(format!("{text:?} is not a boolean")),
        }),
        Ty::Date => Value::Date(text.trim().parse().map_err(|e| format!("{text:?}: {e}"))?),
        Ty::LocalDateTime => {
            Value::LocalDateTime(text.trim().parse().map_err(|e| format!("{text:?}: {e}"))?)
        }
        Ty::Str => Value::String(Arc::from(text)),
    })
}

fn typed(text: &str, ty: &Ty, array: bool) -> Result<Value, String> {
    if array {
        let items: Vec<Value> = text
            .split(';')
            .map(|s| scalar(s, ty))
            .collect::<Result<_, _>>()?;
        Ok(Value::List(Arc::from(items)))
    } else {
        scalar(text, ty)
    }
}

fn id_value(text: &str, integer: bool) -> Result<Value, String> {
    if integer {
        Ok(Value::Int(
            text.trim()
                .parse()
                .map_err(|e| format!("ID {text:?}: {e}"))?,
        ))
    } else {
        Ok(Value::String(Arc::from(text)))
    }
}

/// A reader of a dataset's tables, one record at a time.
struct GraphReader {
    source: GraphSource,
    /// The key property of each ID space (from the named `:ID` columns).
    keys: BTreeMap<String, String>,
    /// Tables in reading order: nodes first.
    order: Vec<usize>,
    pos: usize,
    current: Option<(csv::Reader<std::fs::File>, Vec<Column>)>,
}

impl GraphReader {
    fn new(source: GraphSource) -> Result<GraphReader, String> {
        let mut keys = BTreeMap::new();
        for t in &source.tables {
            for f in &t.header {
                if let Column::Id { name, space } = column(f)?
                    && !name.is_empty()
                {
                    keys.insert(space, name);
                }
            }
        }
        let mut order: Vec<usize> = (0..source.tables.len())
            .filter(|&i| source.tables[i].rows > 0)
            .collect();
        order.sort_by_key(|&i| !matches!(source.tables[i].kind, TableKind::Nodes(_)));
        Ok(GraphReader {
            source,
            keys,
            order,
            pos: 0,
            current: None,
        })
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.current = None;
    }

    fn next(&mut self) -> Result<Option<Element>, String> {
        loop {
            if self.current.is_none() {
                let Some(&ti) = self.order.get(self.pos) else {
                    return Ok(None);
                };
                let t = &self.source.tables[ti];
                let path = self.source.dir.join(&t.file);
                let r = csv::ReaderBuilder::new()
                    .has_headers(true)
                    .from_path(&path)
                    .map_err(|e| format!("open {}: {e}", path.display()))?;
                let cols = t
                    .header
                    .iter()
                    .map(|f| column(f))
                    .collect::<Result<Vec<_>, _>>()?;
                self.current = Some((r, cols));
            }
            let ti = self.order[self.pos];
            let (r, cols) = self.current.as_mut().expect("opened above");
            let mut rec = csv::StringRecord::new();
            let more = r
                .read_record(&mut rec)
                .map_err(|e| format!("read {}: {e}", self.source.tables[ti].file))?;
            if !more {
                self.current = None;
                self.pos += 1;
                continue;
            }
            let t = &self.source.tables[ti];
            let what = |e: String| {
                format!(
                    "{} line {}: {e}",
                    t.file,
                    rec.position().map_or(0, csv::Position::line)
                )
            };
            let mut props = Vec::new();
            let mut labels = Vec::new();
            let (mut start, mut end, mut ty) = (None, None, None);
            for (col, text) in cols.iter().zip(rec.iter()) {
                match col {
                    Column::Id { name, .. } => {
                        if !name.is_empty() && !text.is_empty() {
                            props.push((
                                name.clone(),
                                id_value(text, self.source.integer_ids).map_err(what)?,
                            ));
                        }
                    }
                    Column::Start(s) | Column::End(s) => {
                        let key = self.keys.get(s).ok_or_else(|| {
                            what(format!(
                                "ID space {s:?} has no named `:ID` column to match endpoints by"
                            ))
                        })?;
                        let e = EdgeEnd {
                            space: s.clone(),
                            key: key.clone(),
                            value: id_value(text, self.source.integer_ids).map_err(what)?,
                        };
                        if matches!(col, Column::Start(_)) {
                            start = Some(e);
                        } else {
                            end = Some(e);
                        }
                    }
                    Column::Label => {
                        labels.extend(text.split(';').filter(|l| !l.is_empty()).map(str::to_owned))
                    }
                    Column::Type => {
                        if !text.is_empty() {
                            ty = Some(text.to_owned());
                        }
                    }
                    Column::Ignore => {}
                    Column::Prop {
                        name,
                        ty: t2,
                        array,
                    } => {
                        if !text.is_empty() {
                            props.push((name.clone(), typed(text, t2, *array).map_err(what)?));
                        }
                    }
                }
            }
            return Ok(Some(match &t.kind {
                TableKind::Nodes(l) => {
                    let mut all = l.clone();
                    all.extend(labels);
                    Element::Node(NodeRec { labels: all, props })
                }
                TableKind::Edges(default_ty) => Element::Edge(EdgeRec {
                    ty: ty.unwrap_or_else(|| default_ty.clone()),
                    start: start.ok_or_else(|| what("no :START_ID column".to_owned()))?,
                    end: end.ok_or_else(|| what("no :END_ID column".to_owned()))?,
                    props,
                }),
            }));
        }
    }
}

/// The synthetic generator's state.
struct SyntheticGen {
    nodes: u64,
    edges: u64,
    types: u32,
    skew: f64,
    seed: u64,
    /// `synthetic.props`: typed properties on nodes and edges.
    props: bool,
    next_node: u64,
    next_edge: u64,
    sampler: Sampler,
}

impl SyntheticGen {
    fn reset(&mut self) {
        self.next_node = 0;
        self.next_edge = 0;
        self.sampler = Sampler::new(self.nodes, self.skew, self.seed);
    }

    fn next(&mut self) -> Option<Element> {
        let end = |v: u64| EdgeEnd {
            space: "N".to_owned(),
            key: "id".to_owned(),
            value: Value::Int(i64::try_from(v).unwrap_or(i64::MAX)),
        };
        if self.next_node < self.nodes {
            let id = self.next_node;
            self.next_node += 1;
            let mut props = vec![(
                "id".to_owned(),
                Value::Int(i64::try_from(id).unwrap_or(i64::MAX)),
            )];
            if self.props {
                props.extend(node_props(self.seed, id));
            }
            return Some(Element::Node(NodeRec {
                labels: vec!["N".to_owned()],
                props,
            }));
        }
        if self.next_edge < self.edges {
            let index = self.next_edge;
            self.next_edge += 1;
            let (s, e, t) = self.sampler.edge(self.types);
            return Some(Element::Edge(EdgeRec {
                ty: format!("T{t}"),
                start: end(s),
                end: end(e),
                props: if self.props {
                    vec![(
                        EDGE_PROP.0.to_owned(),
                        Value::Float(edge_weight(self.seed, index)),
                    )]
                } else {
                    Vec::new()
                },
            }));
        }
        None
    }
}

enum Inner {
    Graph(GraphReader),
    Synthetic(SyntheticGen),
}

/// The element maker of a run.
pub struct ElementMaker {
    inner: Inner,
    batch: usize,
    forever: bool,
    /// An element read ahead by [`ElementMaker::next_batch_of`] and not
    /// returned yet.
    pending: Option<Element>,
    /// Times the source restarted at its end (`source.forever`).
    pub iterations: u64,
}

impl ElementMaker {
    /// Makes the element maker from `graph.source`, `batch.size`,
    /// `source.forever` (default `true`, Lucene) and, for
    /// `graph.source=synthetic`, the `synthetic.*` properties. Its seed is
    /// the stream `source/elements` of the static seed
    /// ([`PerfRunData::static_seed`]), so that every process of a
    /// comparison generates the same graph (rmp #207). A subgraph sample
    /// ([`super::subgraph`]) is read like a dataset.
    ///
    /// # Errors
    ///
    /// A missing or invalid property, or a missing dataset (fatal).
    pub fn from_config(run: &PerfRunData) -> Result<ElementMaker, TaskError> {
        let batch: usize = required(run, "batch.size")?
            .parse()
            .map_err(|e| TaskError::Fatal(format!("batch.size: {e}")))?;
        ElementMaker::with_batch(run, batch)
    }

    /// [`ElementMaker::from_config`] with `batch` elements per batch in
    /// place of `batch.size`: a private maker of a task that reads the
    /// source on its own (rmp #119 `TxImport`).
    ///
    /// # Errors
    ///
    /// As [`ElementMaker::from_config`].
    pub fn with_batch(run: &PerfRunData, batch: usize) -> Result<ElementMaker, TaskError> {
        let spec = super::scaled_source(run)?;
        if batch == 0 {
            return Err(TaskError::Fatal("batch.size must be at least 1".to_owned()));
        }
        let forever = prop(run, "source.forever", true)?;
        let inner = if spec == "synthetic" {
            let nodes: u64 = required(run, "synthetic.nodes")?
                .parse()
                .map_err(|e| TaskError::Fatal(format!("synthetic.nodes: {e}")))?;
            let edges: u64 = required(run, "synthetic.edges")?
                .parse()
                .map_err(|e| TaskError::Fatal(format!("synthetic.edges: {e}")))?;
            let types: u32 = required(run, "synthetic.types")?
                .parse()
                .map_err(|e| TaskError::Fatal(format!("synthetic.types: {e}")))?;
            let skew: f64 = required(run, "synthetic.skew")?
                .parse()
                .map_err(|e| TaskError::Fatal(format!("synthetic.skew: {e}")))?;
            if edges > 0 && nodes < 2 {
                return Err(TaskError::Fatal(
                    "synthetic.nodes must be at least 2 when synthetic.edges > 0 (no self-loops)"
                        .to_owned(),
                ));
            }
            if types == 0 || !skew.is_finite() || skew < 0.0 {
                return Err(TaskError::Fatal(
                    "synthetic.types must be ≥ 1 and synthetic.skew a finite number ≥ 0".to_owned(),
                ));
            }
            let seed = crate::seeds::stream_seed(run.static_seed()?, "source/elements");
            Inner::Synthetic(SyntheticGen {
                nodes,
                edges,
                types,
                skew,
                seed,
                props: prop(run, "synthetic.props", false)?,
                next_node: 0,
                next_edge: 0,
                sampler: Sampler::new(nodes, skew, seed),
            })
        } else {
            let src = super::subgraph::resolve(run, &spec)?;
            Inner::Graph(GraphReader::new(src).map_err(TaskError::Fatal)?)
        };
        Ok(ElementMaker {
            inner,
            batch,
            forever,
            pending: None,
            iterations: 0,
        })
    }

    /// `ResetInputs`: the source starts again from its first element.
    pub fn reset(&mut self) {
        self.iterations = 0;
        self.pending = None;
        match &mut self.inner {
            Inner::Graph(g) => g.reset(),
            Inner::Synthetic(s) => s.reset(),
        }
    }

    fn next_element(&mut self) -> Result<Option<Element>, TaskError> {
        if let Some(e) = self.pending.take() {
            return Ok(Some(e));
        }
        match &mut self.inner {
            Inner::Graph(g) => g.next().map_err(TaskError::Fatal),
            Inner::Synthetic(s) => Ok(s.next()),
        }
    }

    /// The next batch of `batch.size` elements. At the end of the source a
    /// partial batch is returned; then, with `source.forever`, the source
    /// restarts, otherwise [`TaskError::NoMoreData`] ends `: *`.
    ///
    /// # Errors
    ///
    /// [`TaskError::NoMoreData`], or a malformed record (fatal).
    pub fn next_batch(&mut self) -> Result<Batch, TaskError> {
        let mut b = Batch::default();
        let mut restarted = false;
        while b.len() < self.batch {
            match self.next_element()? {
                Some(Element::Node(n)) => b.nodes.push(n),
                Some(Element::Edge(e)) => b.edges.push(e),
                None => {
                    if !b.is_empty() {
                        break;
                    }
                    if !self.forever || restarted {
                        // An empty source cannot restart into elements.
                        return Err(TaskError::NoMoreData);
                    }
                    self.reset_keep_iterations();
                    restarted = true;
                }
            }
        }
        Ok(b)
    }

    /// The next batch of at most `batch.size` elements of one kind, nodes
    /// when `nodes`, else edges: the batch ends where the source turns to
    /// the other kind. `None` when the next element is of the other kind;
    /// it stays for the next call. The source restarts at its end and
    /// signals exhaustion as [`ElementMaker::next_batch`] does.
    ///
    /// # Errors
    ///
    /// As [`ElementMaker::next_batch`].
    pub fn next_batch_of(&mut self, nodes: bool) -> Result<Option<Batch>, TaskError> {
        let mut b = Batch::default();
        let mut restarted = false;
        while b.len() < self.batch {
            match self.next_element()? {
                Some(e) => {
                    let is_node = matches!(e, Element::Node(_));
                    if is_node != nodes {
                        self.pending = Some(e);
                        if b.is_empty() {
                            return Ok(None);
                        }
                        break;
                    }
                    match e {
                        Element::Node(n) => b.nodes.push(n),
                        Element::Edge(x) => b.edges.push(x),
                    }
                }
                None => {
                    if !b.is_empty() {
                        break;
                    }
                    if !self.forever || restarted {
                        return Err(TaskError::NoMoreData);
                    }
                    self.reset_keep_iterations();
                    restarted = true;
                }
            }
        }
        Ok(Some(b))
    }

    fn reset_keep_iterations(&mut self) {
        let it = self.iterations + 1;
        self.reset();
        self.iterations = it;
    }
}
