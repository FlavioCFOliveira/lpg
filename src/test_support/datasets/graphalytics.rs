//! The LDBC Graphalytics pieces of the dataset suite (rmp #111; TS-30
//! Datasets): the converter of the `.v` and `.e` files, the reader of the
//! `.properties` file and of the reference outputs, the three validation
//! rules, and the calls of lpg's algorithm routines that compute
//! Graphalytics' definitions: BFS, WCC and SSSP by their default
//! definitions, PR, CDLP and LCC with `semantics: 'GRAPHALYTICS'` (rmp #145
//! to #147; rmp #111 DECISION, definition audit, and its FINDINGs on the
//! default definitions).
//!
//! **Format** (ldbc_graphalytics_docs @ `c0f8927`, Apache-2.0,
//! `tex/definition.tex:33-36`, measured on the 14 small graphs on
//! 2026-12-12): `<graph>.v` holds one vertex identifier per line; `<graph>.e`
//! one edge per line, `<source> <target>` and, for a weighted graph, a third
//! field, the weight. An undirected graph lists each edge once, smallest
//! identifier first. The files are named after the graph, not after the
//! `vertex-file` and `edge-file` properties: `test-sssp-undirected.properties`
//! names its `.v` file as its edge file (measured).
//!
//! **Graph in lpg.** Vertices are nodes of label `V` with the identifier as
//! property `id` (`--id-type=INTEGER`); edges are of type `E`, with property
//! `weight` (`FLOAT64`) when the graph is weighted. An undirected edge is one
//! stored edge; the routines read it in both directions with `orientation:
//! 'UNDIRECTED'` (TS-25 Orientation).
//!
//! **Rules** (`tex/definition.tex:463-467`; ldbc/ldbc_graphalytics @
//! `7b8bde7`, Apache-2.0, ported:
//! `graphalytics-core/src/main/java/science/atlarge/graphalytics/validation/`
//! `rule/MatchLongValidationRule.java`, `EquivalenceValidationRule.java`,
//! `EpsilonValidationRule.java:31-40`, and `LongVertexValidator.java:66-74`
//! for the vertex count and identifier checks that come first): exact for
//! BFS and CDLP, equivalence for WCC, `|r − s| ≤ 10⁻⁴·|r|` for PR, LCC and
//! SSSP, where two infinities match and one infinity does not. Unreachable
//! vertices are `9223372036854775807` for BFS and `infinity` for SSSP
//! (`tex/definition.tex:238-239, 325`).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use super::prepare::{Converter, Dedup, Rows, Table, TableKind};
use crate::ops::bulk::IdType;
use crate::types::Value;
use crate::{Parameters, Session};

/// The BFS value of an unreachable vertex (`tex/definition.tex:238-239`).
pub(crate) const UNREACHABLE: i64 = i64::MAX;

/// The epsilon of the epsilon rule (`tex/definition.tex:467`).
pub(crate) const EPSILON: f64 = 1e-4;

/// The node label of the vertices.
pub(crate) const LABEL: &str = "V";

/// The edge type of the edges.
pub(crate) const TYPE: &str = "E";

// ---------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------

/// What a graph's `.properties` file states (format above).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GraphProps {
    pub(crate) name: String,
    pub(crate) directed: bool,
    /// Whether the edges carry a `weight` (edge property `weight`).
    pub(crate) weighted: bool,
    pub(crate) vertices: u64,
    pub(crate) edges: u64,
    /// The algorithms with a reference output: `bfs`, `cdlp`, `lcc`, `pr`,
    /// `sssp`, `wcc`.
    pub(crate) algorithms: Vec<String>,
    pub(crate) bfs_source: Option<u64>,
    pub(crate) cdlp_iterations: Option<u64>,
    pub(crate) pr_damping: Option<f64>,
    pub(crate) pr_iterations: Option<u64>,
    pub(crate) sssp_source: Option<u64>,
}

/// Parses the `.properties` text of graph `name` (`key = value` lines,
/// `#` comments).
///
/// # Errors
///
/// A message naming the missing or invalid key.
pub(crate) fn parse_properties(name: &str, text: &str) -> Result<GraphProps, String> {
    let mut kv: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    let key = |k: &str| format!("graph.{name}.{k}");
    let get = |k: &str| kv.get(&key(k)).map(String::as_str);
    let need = |k: &str| get(k).ok_or_else(|| format!("{name}.properties: no {}", key(k)));
    let num = |k: &str| -> Result<Option<u64>, String> {
        get(k)
            .map(|v| {
                v.parse()
                    .map_err(|e| format!("{name}.properties: {}: {e}", key(k)))
            })
            .transpose()
    };
    let directed = match need("directed")? {
        "true" => true,
        "false" => false,
        v => return Err(format!("{name}.properties: directed = {v}")),
    };
    let weighted =
        get("edge-properties.names").is_some_and(|v| v.split(',').any(|p| p.trim() == "weight"));
    Ok(GraphProps {
        name: name.to_owned(),
        directed,
        weighted,
        vertices: num("meta.vertices")?
            .ok_or_else(|| format!("{name}.properties: no meta.vertices"))?,
        edges: num("meta.edges")?.ok_or_else(|| format!("{name}.properties: no meta.edges"))?,
        algorithms: need("algorithms")?
            .split(',')
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect(),
        bfs_source: num("bfs.source-vertex")?,
        cdlp_iterations: num("cdlp.max-iterations")?,
        pr_damping: get("pr.damping-factor")
            .map(|v| {
                v.parse()
                    .map_err(|e| format!("{name}.properties: pr.damping-factor: {e}"))
            })
            .transpose()?,
        pr_iterations: num("pr.num-iterations")?,
        sssp_source: num("sssp.source-vertex")?,
    })
}

// ---------------------------------------------------------------------
// Converter
// ---------------------------------------------------------------------

/// The converter of one graph's `.v` and `.e` files (one job per file).
pub(crate) struct GraphalyticsConverter {
    /// Whether the `.e` file has a weight column.
    pub(crate) weighted: bool,
}

/// A vertex identifier as written: an unsigned integer that fits lpg's
/// `INT64` identifiers (Graphalytics allows up to 2⁶⁴ − 1,
/// `tex/definition.tex:28`).
fn vertex(text: &str, what: &str) -> Result<String, String> {
    let v: u64 = text
        .parse()
        .map_err(|e| format!("{what}: vertex {text:?}: {e}"))?;
    if i64::try_from(v).is_err() {
        return Err(format!("{what}: vertex {v} exceeds INT64"));
    }
    Ok(text.to_owned())
}

impl Converter for GraphalyticsConverter {
    fn id(&self) -> String {
        format!(
            "ldbc-graphalytics-v1-{}",
            if self.weighted {
                "weighted"
            } else {
                "unweighted"
            }
        )
    }

    fn tables(&self) -> Vec<Table> {
        let mut edge_header = vec![":START_ID(V)".to_owned(), ":END_ID(V)".to_owned()];
        if self.weighted {
            edge_header.push("weight:double".to_owned());
        }
        vec![
            Table {
                name: "vertex".to_owned(),
                kind: TableKind::Nodes {
                    labels: vec![LABEL.to_owned()],
                },
                header: vec!["id:ID(V)".to_owned()],
                dedup: Dedup::Key(1),
            },
            Table {
                name: "edge".to_owned(),
                kind: TableKind::Edges {
                    ty: TYPE.to_owned(),
                },
                header: edge_header,
                // Graphalytics has no multi-edges (`definition.tex:28`);
                // every row is kept, as an importer keeps it.
                dedup: Dedup::None,
            },
        ]
    }

    fn id_type(&self) -> IdType {
        IdType::Integer
    }

    fn convert(&self, source: &Path, out: &mut Rows) -> Result<(), String> {
        use std::io::BufRead as _;
        let name = source.display().to_string();
        let file = std::fs::File::open(source).map_err(|e| format!("open {name}: {e}"))?;
        let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("");
        let width = if self.weighted { 3 } else { 2 };
        for (n, line) in std::io::BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|e| format!("read {name}: {e}"))?;
            let at = format!("{name}:{}", n + 1);
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            match ext {
                "v" => {
                    if fields.len() != 1 {
                        return Err(format!("{at}: {} fields in a vertex line", fields.len()));
                    }
                    out.push(0, vec![vertex(fields[0], &at)?]);
                }
                "e" => {
                    if fields.len() != width {
                        return Err(format!(
                            "{at}: {} fields in an edge line, expected {width}",
                            fields.len()
                        ));
                    }
                    let mut row = vec![vertex(fields[0], &at)?, vertex(fields[1], &at)?];
                    if self.weighted {
                        let w: f64 = fields[2]
                            .parse()
                            .map_err(|e| format!("{at}: weight {:?}: {e}", fields[2]))?;
                        if !w.is_finite() || w < 0.0 {
                            return Err(format!("{at}: weight {w} is not finite and non-negative"));
                        }
                        // The text as written: the importer parses it
                        // correctly rounded (FR-IMP-006).
                        row.push(fields[2].to_owned());
                    }
                    out.push(1, row);
                }
                _ => return Err(format!("{name}: neither a .v nor a .e file")),
            }
        }
        Ok(())
    }
}

/// Whether an extracted file of a graph's archive is one the converter
/// reads.
#[must_use]
pub(crate) fn is_graph_file(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()), Some("v" | "e"))
}

// ---------------------------------------------------------------------
// Reference outputs and rules
// ---------------------------------------------------------------------

/// A reference or actual output: a value per vertex.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Output {
    /// BFS, CDLP, WCC.
    Ints(BTreeMap<u64, i64>),
    /// PR, LCC, SSSP; unreachable is `f64::INFINITY`.
    Floats(BTreeMap<u64, f64>),
}

/// Parses a reference output (`<vertex> <value>` per line); `floats` for
/// PR, LCC and SSSP, whose `infinity` is `f64::INFINITY`.
///
/// # Errors
///
/// A message naming the line.
pub(crate) fn parse_output(text: &str, floats: bool, what: &str) -> Result<Output, String> {
    let mut ints = BTreeMap::new();
    let mut fl = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let at = || format!("{what}:{}", n + 1);
        let mut it = line.split_ascii_whitespace();
        let (Some(v), Some(x), None) = (it.next(), it.next(), it.next()) else {
            if line.trim().is_empty() {
                continue;
            }
            return Err(format!("{}: not `<vertex> <value>`", at()));
        };
        let v: u64 = v.parse().map_err(|e| format!("{}: vertex: {e}", at()))?;
        let dup = if floats {
            let x = if x == "infinity" {
                f64::INFINITY
            } else {
                x.parse::<f64>()
                    .map_err(|e| format!("{}: value: {e}", at()))?
            };
            fl.insert(v, x).is_some()
        } else {
            let x: i64 = x.parse().map_err(|e| format!("{}: value: {e}", at()))?;
            ints.insert(v, x).is_some()
        };
        if dup {
            return Err(format!("{}: vertex {v} twice", at()));
        }
    }
    Ok(if floats {
        Output::Floats(fl)
    } else {
        Output::Ints(ints)
    })
}

/// The vertex count and identifier checks that precede every rule
/// (`LongVertexValidator.java:66-74`).
fn same_vertices<A, B>(
    expected: &BTreeMap<u64, A>,
    actual: &BTreeMap<u64, B>,
) -> Result<(), String> {
    if expected.len() != actual.len() {
        return Err(format!(
            "{} vertices, the reference has {}",
            actual.len(),
            expected.len()
        ));
    }
    if let Some(v) = expected.keys().find(|v| !actual.contains_key(v)) {
        return Err(format!("vertex {v} of the reference has no value"));
    }
    Ok(())
}

/// The exact rule (BFS, CDLP).
///
/// # Errors
///
/// A message naming the first differing vertex, with the count of
/// differences.
pub(crate) fn check_exact(
    expected: &BTreeMap<u64, i64>,
    actual: &BTreeMap<u64, i64>,
) -> Result<(), String> {
    same_vertices(expected, actual)?;
    let bad: Vec<(&u64, &i64, i64)> = expected
        .iter()
        .filter_map(|(v, e)| {
            let a = actual[v];
            (a != *e).then_some((v, e, a))
        })
        .collect();
    match bad.first() {
        None => Ok(()),
        Some((v, e, a)) => Err(format!(
            "{} vertices differ; first: vertex {v}: expected {e}, actual {a}",
            bad.len()
        )),
    }
}

/// The equivalence rule (WCC): a vertex pair has equal labels in the
/// reference exactly when it has equal labels in the output, that is, the
/// label maps both ways are functions (`EquivalenceValidationRule.java`).
///
/// # Errors
///
/// A message naming a vertex whose label breaks the mapping.
pub(crate) fn check_equivalence(
    expected: &BTreeMap<u64, i64>,
    actual: &BTreeMap<u64, i64>,
) -> Result<(), String> {
    same_vertices(expected, actual)?;
    let mut e2a: HashMap<i64, (i64, u64)> = HashMap::new();
    let mut a2e: HashMap<i64, (i64, u64)> = HashMap::new();
    for (v, e) in expected {
        let a = actual[v];
        if let Some(&(a0, v0)) = e2a.get(e)
            && a0 != a
        {
            return Err(format!(
                "vertices {v0} and {v} share reference label {e} but have labels {a0} and {a}"
            ));
        }
        if let Some(&(e0, v0)) = a2e.get(&a)
            && e0 != *e
        {
            return Err(format!(
                "vertices {v0} and {v} share label {a} but have reference labels {e0} and {e}"
            ));
        }
        e2a.insert(*e, (a, *v));
        a2e.insert(a, (*e, *v));
    }
    Ok(())
}

/// Whether `s` matches reference `r` under the epsilon rule
/// (`EpsilonValidationRule.java:31-40`; `|r − s| ≤ ε|r|`).
#[must_use]
pub(crate) fn epsilon_match(r: f64, s: f64) -> bool {
    match (r.is_infinite(), s.is_infinite()) {
        (true, true) => r == s,
        (true, false) | (false, true) => false,
        (false, false) => (r - s).abs() <= EPSILON * r.abs(),
    }
}

/// The epsilon rule (PR, LCC, SSSP).
///
/// # Errors
///
/// A message naming the first differing vertex, with the count of
/// differences.
pub(crate) fn check_epsilon(
    expected: &BTreeMap<u64, f64>,
    actual: &BTreeMap<u64, f64>,
) -> Result<(), String> {
    same_vertices(expected, actual)?;
    let bad: Vec<(&u64, &f64, f64)> = expected
        .iter()
        .filter_map(|(v, r)| {
            let s = actual[v];
            (!epsilon_match(*r, s)).then_some((v, r, s))
        })
        .collect();
    match bad.first() {
        None => Ok(()),
        Some((v, r, s)) => Err(format!(
            "{} vertices differ beyond epsilon {EPSILON}; first: vertex {v}: expected {r:e}, actual {s:e}",
            bad.len()
        )),
    }
}

// ---------------------------------------------------------------------
// Kernels
// ---------------------------------------------------------------------

/// A Graphalytics kernel and the lpg routine that computes its reference
/// value (rmp #111 DECISION, definition audit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kernel {
    /// ALG-013 `gds.unweightedShortestPaths.stream` from the source: its
    /// `totalCost` is the BFS depth (ALG-001 `gds.bfs.stream` returns the
    /// visit order without depths).
    Bfs,
    /// ALG-083 `gds.wcc.stream`.
    Wcc,
    /// ALG-014 `gds.allShortestPaths.dijkstra.stream` from the source.
    Sssp,
    /// ALG-121 `gds.localClusteringCoefficient.stream` with `semantics:
    /// 'GRAPHALYTICS'` (directed neighbourhoods on a directed graph).
    Lcc,
    /// ALG-042 `gds.pageRank.stream` with `semantics: 'GRAPHALYTICS'` (sink
    /// redistribution, `num-iterations` updates).
    Pr,
    /// ALG-063 `gds.labelPropagation.stream` with `semantics:
    /// 'GRAPHALYTICS'` (synchronous rounds, smallest label on ties).
    Cdlp,
}

impl Kernel {
    /// The suffix of its reference output file (`<graph>-BFS`) and its
    /// name in the `algorithms` property, lower-cased.
    #[must_use]
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Kernel::Bfs => "BFS",
            Kernel::Wcc => "WCC",
            Kernel::Sssp => "SSSP",
            Kernel::Lcc => "LCC",
            Kernel::Pr => "PR",
            Kernel::Cdlp => "CDLP",
        }
    }

    /// Whether its output holds floats.
    #[must_use]
    pub(crate) fn floats(self) -> bool {
        matches!(self, Kernel::Sssp | Kernel::Lcc | Kernel::Pr)
    }
}

fn text(s: &str) -> Value {
    Value::String(Arc::from(s))
}

fn record(pairs: Vec<(&str, Value)>) -> Value {
    Value::Record(
        pairs
            .into_iter()
            .map(|(k, v)| (Arc::from(k), v))
            .collect::<Vec<_>>()
            .into(),
    )
}

/// Every row of `gql` on graph `graph`.
async fn rows(
    s: &Session,
    graph: &str,
    gql: &str,
    p: Parameters,
) -> Result<Vec<Vec<Value>>, String> {
    let text = format!("USE {graph} {gql}");
    let mut st = s
        .execute(&text, p)
        .await
        .map_err(|e| format!("{text}: {e}"))?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await.map_err(|e| format!("{text}: {e}"))? {
        out.push(r);
    }
    Ok(out)
}

/// The vertices of graph `graph`: element identifier to Graphalytics
/// identifier.
///
/// # Errors
///
/// The statement's error, or a row of another shape.
pub(crate) async fn vertices(s: &Session, graph: &str) -> Result<HashMap<u64, u64>, String> {
    let mut out = HashMap::new();
    for r in rows(
        s,
        graph,
        &format!("MATCH (v:{LABEL}) RETURN v, v.id AS vid"),
        Parameters::new(),
    )
    .await?
    {
        match (&r[0], &r[1]) {
            (Value::Node(e), Value::Int(v)) => {
                out.insert(*e, v.cast_unsigned());
            }
            other => return Err(format!("a vertex row {other:?}")),
        }
    }
    Ok(out)
}

/// The element of vertex `vid`.
async fn node_of(s: &Session, graph: &str, vid: u64) -> Result<Value, String> {
    let p = Parameters::from([("vid".to_owned(), Value::Int(vid.cast_signed()))]);
    let r = rows(
        s,
        graph,
        &format!("MATCH (v:{LABEL} {{id: $vid}}) RETURN v"),
        p,
    )
    .await?;
    r.first()
        .map(|r| r[0].clone())
        .ok_or_else(|| format!("no vertex {vid}"))
}

/// What a kernel run needs besides the graph.
#[derive(Debug, Clone)]
pub(crate) struct Run<'a> {
    pub(crate) props: &'a GraphProps,
    /// The common key `concurrency` (TS-25): 1, or the `RandomEnv` value.
    pub(crate) concurrency: i64,
    /// Element identifier to Graphalytics identifier ([`vertices`]).
    pub(crate) ids: &'a HashMap<u64, u64>,
}

/// Runs `kernel` on graph `graph` and returns its value per Graphalytics
/// vertex, in the reference output's terms: a BFS depth (unreachable
/// [`UNREACHABLE`]), a component or community label, an SSSP distance
/// (unreachable infinity), a coefficient or a rank.
///
/// # Errors
///
/// A missing parameter, the routine's error, or a row of another shape.
pub(crate) async fn run_kernel(
    s: &Session,
    graph: &str,
    kernel: Kernel,
    run: &Run<'_>,
) -> Result<Output, String> {
    let props = run.props;
    let orientation = text(if props.directed {
        "NATURAL"
    } else {
        "UNDIRECTED"
    });
    let mut config = vec![
        ("nodeLabels", Value::List(vec![text(LABEL)].into())),
        ("relationshipTypes", Value::List(vec![text(TYPE)].into())),
        ("concurrency", Value::Int(run.concurrency)),
    ];
    let (call, yields) = match kernel {
        Kernel::Bfs | Kernel::Sssp => {
            let src = if kernel == Kernel::Bfs {
                props.bfs_source
            } else {
                props.sssp_source
            };
            let src =
                src.ok_or_else(|| format!("{}: no {} source", props.name, kernel.suffix()))?;
            config.push(("sourceNode", node_of(s, graph, src).await?));
            config.push(("orientation", orientation));
            if kernel == Kernel::Sssp {
                config.push(("relationshipWeightProperty", text("weight")));
                (
                    "gds.allShortestPaths.dijkstra.stream",
                    "targetNode, totalCost",
                )
            } else {
                (
                    "gds.unweightedShortestPaths.stream",
                    "targetNode, totalCost",
                )
            }
        }
        Kernel::Wcc => ("gds.wcc.stream", "nodeId, componentId"),
        Kernel::Lcc => {
            config.push(("semantics", text("GRAPHALYTICS")));
            config.push(("orientation", orientation));
            (
                "gds.localClusteringCoefficient.stream",
                "nodeId, localClusteringCoefficient",
            )
        }
        Kernel::Pr => {
            let it = props.pr_iterations.ok_or("no pr.num-iterations")?;
            let d = props.pr_damping.ok_or("no pr.damping-factor")?;
            config.push((
                "maxIterations",
                Value::Int(i64::try_from(it).map_err(|e| e.to_string())?),
            ));
            config.push(("dampingFactor", Value::Float(d)));
            config.push(("semantics", text("GRAPHALYTICS")));
            config.push(("orientation", orientation));
            ("gds.pageRank.stream", "nodeId, score")
        }
        Kernel::Cdlp => {
            let it = props.cdlp_iterations.ok_or("no cdlp.max-iterations")?;
            config.push((
                "maxIterations",
                Value::Int(i64::try_from(it).map_err(|e| e.to_string())?),
            ));
            // Graphalytics counts in- and out-neighbours (`definition.tex:283`)
            // and starts each label at the vertex identifier.
            config.push(("semantics", text("GRAPHALYTICS")));
            config.push(("orientation", text("UNDIRECTED")));
            config.push(("seedProperty", text("id")));
            ("gds.labelPropagation.stream", "nodeId, communityId")
        }
    };
    let p = Parameters::from([("config".to_owned(), record(config))]);
    let gql = format!("CALL {call}($config) YIELD {yields} RETURN {yields}");
    let got = rows(s, graph, &gql, p).await?;
    let vid = |v: &Value| -> Result<u64, String> {
        match v {
            Value::Int(e) => run
                .ids
                .get(&e.cast_unsigned())
                .copied()
                .ok_or_else(|| format!("no vertex has element {e}")),
            other => Err(format!("a node column {other:?}")),
        }
    };
    match kernel {
        Kernel::Bfs => {
            let mut out: BTreeMap<u64, i64> = run.ids.values().map(|v| (*v, UNREACHABLE)).collect();
            for r in &got {
                let Value::Float(c) = r[1] else {
                    return Err(format!("a totalCost {:?}", r[1]));
                };
                out.insert(vid(&r[0])?, c as i64);
            }
            Ok(Output::Ints(out))
        }
        Kernel::Sssp => {
            let mut out: BTreeMap<u64, f64> =
                run.ids.values().map(|v| (*v, f64::INFINITY)).collect();
            for r in &got {
                let Value::Float(c) = r[1] else {
                    return Err(format!("a totalCost {:?}", r[1]));
                };
                out.insert(vid(&r[0])?, c);
            }
            Ok(Output::Floats(out))
        }
        Kernel::Wcc | Kernel::Cdlp => {
            let mut out = BTreeMap::new();
            for r in &got {
                let Value::Int(l) = r[1] else {
                    return Err(format!("a label {:?}", r[1]));
                };
                out.insert(vid(&r[0])?, l);
            }
            Ok(Output::Ints(out))
        }
        Kernel::Lcc | Kernel::Pr => {
            let mut out = BTreeMap::new();
            for r in &got {
                let Value::Float(x) = r[1] else {
                    return Err(format!("a score {:?}", r[1]));
                };
                out.insert(vid(&r[0])?, x);
            }
            Ok(Output::Floats(out))
        }
    }
}

/// Checks `actual` against `expected` under `kernel`'s rule.
///
/// # Errors
///
/// The rule's message, or a message for outputs of different kinds.
pub(crate) fn check(kernel: Kernel, expected: &Output, actual: &Output) -> Result<(), String> {
    match (kernel, expected, actual) {
        (Kernel::Bfs | Kernel::Cdlp, Output::Ints(e), Output::Ints(a)) => check_exact(e, a),
        (Kernel::Wcc, Output::Ints(e), Output::Ints(a)) => check_equivalence(e, a),
        (Kernel::Sssp | Kernel::Lcc | Kernel::Pr, Output::Floats(e), Output::Floats(a)) => {
            check_epsilon(e, a)
        }
        _ => Err(format!("{}: outputs of different kinds", kernel.suffix())),
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests on synthetic inputs (no Graphalytics content).

    use super::*;

    const PROPS: &str = "# a comment\n\
        graph.g.vertex-file = g.v\n\
        graph.g.edge-file = g.v\n\
        graph.g.meta.vertices = 3\n\
        graph.g.meta.edges = 2\n\
        graph.g.directed = false\n\
        graph.g.edge-properties.names = weight\n\
        graph.g.edge-properties.types = real\n\
        graph.g.algorithms = bfs, sssp\n\
        graph.g.bfs.source-vertex = 1\n\
        graph.g.sssp.weight-property = weight\n\
        graph.g.sssp.source-vertex = 2\n";

    #[test]
    fn properties_give_the_graph_and_its_parameters() {
        let p = parse_properties("g", PROPS).unwrap();
        assert!(!p.directed);
        assert!(p.weighted);
        assert_eq!((p.vertices, p.edges), (3, 2));
        assert_eq!(p.algorithms, vec!["bfs", "sssp"]);
        assert_eq!(
            (p.bfs_source, p.sssp_source, p.pr_iterations),
            (Some(1), Some(2), None)
        );
        assert!(parse_properties("h", PROPS).is_err());
    }

    #[test]
    fn outputs_parse_with_infinity() {
        let o = parse_output("1 0.0\n2 infinity\n", true, "t").unwrap();
        assert_eq!(
            o,
            Output::Floats(BTreeMap::from([(1, 0.0), (2, f64::INFINITY)]))
        );
        let o = parse_output("1 0\n2 9223372036854775807\n", false, "t").unwrap();
        assert_eq!(o, Output::Ints(BTreeMap::from([(1, 0), (2, UNREACHABLE)])));
        assert!(parse_output("1 0\n1 1\n", false, "t").is_err());
        assert!(parse_output("1\n", false, "t").is_err());
    }

    #[test]
    fn the_epsilon_rule_handles_zero_and_infinity() {
        assert!(epsilon_match(0.0, 0.0));
        assert!(!epsilon_match(0.0, 1e-12));
        assert!(epsilon_match(1.0, 1.0 + 0.9e-4));
        assert!(!epsilon_match(1.0, 1.0 + 1.1e-4));
        assert!(epsilon_match(f64::INFINITY, f64::INFINITY));
        assert!(!epsilon_match(f64::INFINITY, 1e300));
        assert!(!epsilon_match(5.0, f64::INFINITY));
    }

    #[test]
    fn the_equivalence_rule_accepts_renamings_only() {
        let e = BTreeMap::from([(1, 7), (2, 7), (3, 9)]);
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 0), (3, 1)])).is_ok());
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 1), (3, 1)])).is_err());
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 0), (3, 0)])).is_err());
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 0)])).is_err());
    }

    #[test]
    fn the_exact_rule_names_the_first_difference() {
        let e = BTreeMap::from([(1, 0), (2, 1)]);
        assert!(check_exact(&e, &e.clone()).is_ok());
        let err = check_exact(&e, &BTreeMap::from([(1, 0), (2, 2)])).unwrap_err();
        assert!(err.contains("vertex 2"), "{err}");
    }
}
