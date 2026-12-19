//! The LDBC Graphalytics kernels (TS-30 Benchmark framework, Suites,
//! `graphalytics/`; rmp #127).
//!
//! **Origin.** Ported from lpg's `src/test_support/datasets/graphalytics.rs`
//! (rmp #111; lpg's own code, MIT), which is `cfg(test)`: the reader of a
//! graph's `.properties` file and of its reference outputs, the calls of
//! lpg's routines that compute each kernel's Graphalytics definition, and
//! the three validation rules. Those port ldbc_graphalytics_docs @
//! `c0f8927` (Apache-2.0, `tex/definition.tex:33-36, 238-239, 325,
//! 463-467`) and ldbc/ldbc_graphalytics @ `7b8bde7` (Apache-2.0,
//! `graphalytics-core/.../validation/rule/MatchLongValidationRule.java`,
//! `EquivalenceValidationRule.java`, `EpsilonValidationRule.java:31-40`,
//! `LongVertexValidator.java:66-74`).
//!
//! **Task** `GraphalyticsKernel(kernel)`, `kernel` one of `bfs`, `cdlp`,
//! `lcc`, `pr`, `sssp`, `wcc`, on the graph of `graph.source=
//! graphalytics:<graph>` loaded by `BulkImport` or `TxImport` (vertices
//! `(:V {id})`, edges `[:E {weight}]`):
//!
//! * `setup`, unmeasured, once per task: the graph's `.properties` and
//!   reference output `<graph>-<KERNEL>` from the extracted archive in
//!   `LPG_DATASETS_DIR/prepared/extract/`, the vertex map, the source node
//!   of BFS and SSSP;
//! * `do_logic`, measured: one `CALL` of the kernel's routine with the
//!   `.properties` parameters and `concurrency` from the property of that
//!   name (default 1); records are the result rows;
//! * `tear_down`, unmeasured: the result per vertex against the reference
//!   output by the kernel's rule (exact for BFS and CDLP, equivalence for
//!   WCC, `|r − s| ≤ 10⁻⁴·|r|` for PR, LCC and SSSP); a difference is
//!   fatal. Then the result's digest is a check key per graph and kernel,
//!   without `concurrency`: rmp #111 measured equal outputs at
//!   `concurrency` 1, 2 and 4 on every graph (TEST 1568), so a difference
//!   between rounds is an unstable result.
//!
//! **Prefix samples** (rmp #211). On `graph.source=graphalytics:<graph>:
//! prefix(n=…)` ([`crate::feeds::subgraph`]) the reference output holds
//! only for some vertices, and only those are compared: the BFS-prefix
//! vertices for BFS, the SSSP-prefix vertices for SSSP, the vertices whose
//! every edge is in the sample for LCC. PR, CDLP and WCC are not compared
//! with the reference; their digest check (equal results across rounds and
//! processes, luceneutil `verifySame`) is their only check. The run log
//! states, per kernel, how many vertices were compared. The check key names
//! the sample, so samples of different sizes never share one.
//!
//! `GraphalyticsKernel(kernel, project)` and `GraphalyticsKernel(kernel,
//! phases=R)` run rmp #120's `AlgorithmProject` (the projection build
//! alone) and `AlgorithmPhases` (one projection, *R* computations) with the
//! same routine and configuration, built from the `.properties` file at
//! setup (the source node as a `gql:` value); their checks are those tasks'
//! own (a checksum per configuration, equal at every `concurrency`).
//!
//! Every kernel matches its reference on every graph that lists it (rmp
//! #111 TEST 1568, `semantics: 'GRAPHALYTICS'` for PR, CDLP and LCC; rmp
//! #145 to #147). A graph whose `.properties` does not list the kernel has
//! no reference output, and the task fails at setup, naming the graph.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lpg::{Parameters, Value};

use super::{extract_dirs, fatal, record, source_part, text};
use crate::digest::{fmix64, murmur3};
use crate::task::{CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// What a `GraphalyticsKernel` measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The `CALL` and the check against the reference.
    Run,
    /// `AlgorithmProject` of the same routine and configuration.
    Project,
    /// `AlgorithmPhases` with this many computations.
    Phases(u64),
}

/// The BFS value of an unreachable vertex (`tex/definition.tex:238-239`).
const UNREACHABLE: i64 = i64::MAX;

/// The epsilon of the epsilon rule (`tex/definition.tex:467`).
const EPSILON: f64 = 1e-4;

/// The vertex label and edge type of a loaded Graphalytics graph.
const LABEL: &str = "V";
const TYPE: &str = "E";

/// What a graph's `.properties` file states.
#[derive(Debug, Clone, PartialEq)]
struct GraphProps {
    name: String,
    directed: bool,
    algorithms: Vec<String>,
    bfs_source: Option<u64>,
    cdlp_iterations: Option<u64>,
    pr_damping: Option<f64>,
    pr_iterations: Option<u64>,
    sssp_source: Option<u64>,
}

/// Parses the `.properties` text of graph `name` (`graph.<name>.<key> =
/// value` lines; #111 `parse_properties`).
fn parse_properties(name: &str, text: &str) -> Result<GraphProps, String> {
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
    let num = |k: &str| -> Result<Option<u64>, String> {
        get(k)
            .map(|v| {
                v.parse()
                    .map_err(|e| format!("{name}.properties: {}: {e}", key(k)))
            })
            .transpose()
    };
    let directed = match get("directed") {
        Some("true") => true,
        Some("false") => false,
        v => return Err(format!("{name}.properties: directed = {v:?}")),
    };
    Ok(GraphProps {
        name: name.to_owned(),
        directed,
        algorithms: get("algorithms")
            .ok_or_else(|| format!("{name}.properties: no {}", key("algorithms")))?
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

/// A reference or actual output: a value per vertex.
#[derive(Debug, Clone, PartialEq)]
enum Output {
    /// BFS, CDLP, WCC.
    Ints(BTreeMap<u64, i64>),
    /// PR, LCC, SSSP; unreachable is `f64::INFINITY`.
    Floats(BTreeMap<u64, f64>),
}

impl Output {
    /// A digest of the values in vertex order, floats by their bits.
    fn digest(&self) -> String {
        let mut h = 0u64;
        let mut n = 0u64;
        let mut add = |v: u64, x: u64| {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&v.to_le_bytes());
            b[8..].copy_from_slice(&x.to_le_bytes());
            h = fmix64(h.rotate_left(29) ^ murmur3(&b));
            n += 1;
        };
        match self {
            Output::Ints(m) => m.iter().for_each(|(v, x)| add(*v, x.cast_unsigned())),
            Output::Floats(m) => m.iter().for_each(|(v, x)| add(*v, x.to_bits())),
        }
        format!("vertices={n} {h:016x}")
    }
}

/// `o` on the vertices of `keep` only (a prefix sample's comparison).
fn restricted(o: &Output, keep: &BTreeSet<u64>) -> Output {
    match o {
        Output::Ints(m) => Output::Ints(
            m.iter()
                .filter(|(v, _)| keep.contains(v))
                .map(|(v, x)| (*v, *x))
                .collect(),
        ),
        Output::Floats(m) => Output::Floats(
            m.iter()
                .filter(|(v, _)| keep.contains(v))
                .map(|(v, x)| (*v, *x))
                .collect(),
        ),
    }
}

/// Parses a reference output (`<vertex> <value>` per line; #111
/// `parse_output`).
fn parse_output(text: &str, floats: bool, what: &str) -> Result<Output, String> {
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

/// The vertex count and identifier checks that precede every rule.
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
fn check_exact(expected: &BTreeMap<u64, i64>, actual: &BTreeMap<u64, i64>) -> Result<(), String> {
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

/// The equivalence rule (WCC): two vertices share a reference label
/// exactly when they share an output label.
fn check_equivalence(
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

/// Whether `s` matches reference `r` under the epsilon rule.
fn epsilon_match(r: f64, s: f64) -> bool {
    match (r.is_infinite(), s.is_infinite()) {
        (true, true) => r == s,
        (true, false) | (false, true) => false,
        (false, false) => (r - s).abs() <= EPSILON * r.abs(),
    }
}

/// The epsilon rule (PR, LCC, SSSP).
fn check_epsilon(expected: &BTreeMap<u64, f64>, actual: &BTreeMap<u64, f64>) -> Result<(), String> {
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
            "{} vertices differ beyond epsilon {EPSILON}; first: vertex {v}: expected {r:e}, \
             actual {s:e}",
            bad.len()
        )),
    }
}

/// A Graphalytics kernel and the lpg routine that computes it (#111
/// `Kernel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kernel {
    /// ALG-013 `gds.unweightedShortestPaths.stream`: `totalCost` is the
    /// depth.
    Bfs,
    /// ALG-083 `gds.wcc.stream`.
    Wcc,
    /// ALG-014 `gds.allShortestPaths.dijkstra.stream`.
    Sssp,
    /// ALG-121 `gds.localClusteringCoefficient.stream`, `GRAPHALYTICS`.
    Lcc,
    /// ALG-042 `gds.pageRank.stream`, `GRAPHALYTICS`.
    Pr,
    /// ALG-063 `gds.labelPropagation.stream`, `GRAPHALYTICS`.
    Cdlp,
}

impl Kernel {
    fn parse(s: &str) -> Option<Kernel> {
        Some(match s {
            "bfs" => Kernel::Bfs,
            "wcc" => Kernel::Wcc,
            "sssp" => Kernel::Sssp,
            "lcc" => Kernel::Lcc,
            "pr" => Kernel::Pr,
            "cdlp" => Kernel::Cdlp,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Kernel::Bfs => "bfs",
            Kernel::Wcc => "wcc",
            Kernel::Sssp => "sssp",
            Kernel::Lcc => "lcc",
            Kernel::Pr => "pr",
            Kernel::Cdlp => "cdlp",
        }
    }

    /// The suffix of its reference output file.
    fn suffix(self) -> &'static str {
        match self {
            Kernel::Bfs => "BFS",
            Kernel::Wcc => "WCC",
            Kernel::Sssp => "SSSP",
            Kernel::Lcc => "LCC",
            Kernel::Pr => "PR",
            Kernel::Cdlp => "CDLP",
        }
    }

    fn floats(self) -> bool {
        matches!(self, Kernel::Sssp | Kernel::Lcc | Kernel::Pr)
    }
}

/// Checks `actual` against `expected` under `kernel`'s rule.
fn check(kernel: Kernel, expected: &Output, actual: &Output) -> Result<(), String> {
    match (kernel, expected, actual) {
        (Kernel::Bfs | Kernel::Cdlp, Output::Ints(e), Output::Ints(a)) => check_exact(e, a),
        (Kernel::Wcc, Output::Ints(e), Output::Ints(a)) => check_equivalence(e, a),
        (Kernel::Sssp | Kernel::Lcc | Kernel::Pr, Output::Floats(e), Output::Floats(a)) => {
            check_epsilon(e, a)
        }
        _ => Err(format!("{kernel:?}: outputs of different kinds")),
    }
}

/// The graph name of `graph.source=graphalytics:<graph>`; the directory of
/// its extracted archive.
pub(crate) fn graph_dir(datasets: &Path, graph: &str) -> Result<PathBuf, TaskError> {
    let found: Vec<PathBuf> = extract_dirs(datasets)
        .into_iter()
        .filter(|d| d.join(format!("{graph}.properties")).is_file())
        .collect();
    super::exactly_one(
        found,
        &format!("the Graphalytics graph {graph} ({graph}.properties)"),
        &crate::feeds::graph_source::prepare_command("graphalytics", graph),
    )
}

/// What one task keeps across its runs.
struct Prepared {
    /// The check key's graph: the graph name, or the prefix sample's
    /// source (`graphalytics:<graph>:prefix(n=…)`).
    source: String,
    /// Whether the result is compared with the reference output: always
    /// for a whole graph; on a prefix sample only for BFS, SSSP and LCC
    /// (rmp #211).
    reference: bool,
    /// On a prefix sample, the vertices the comparison covers.
    restrict: Option<BTreeSet<u64>>,
    kernel: Kernel,
    /// `CALL … YIELD … RETURN …`.
    gql: String,
    /// The routine and its configuration as rmp #120's algorithm task
    /// parameters: `<routine>, key=value, …`.
    algo_params: String,
    /// The configuration without `concurrency`.
    config: Vec<(&'static str, Value)>,
    /// Element identifier to Graphalytics identifier.
    ids: HashMap<u64, u64>,
    expected: Output,
}

/// `GraphalyticsKernel(kernel[, project|phases=R])` (module
/// documentation).
struct GraphalyticsKernel {
    kernel: Kernel,
    mode: Mode,
    prepared: Option<Arc<Prepared>>,
    /// The source `prepared` was made for ([`source_key`]): a change by
    /// round or by `SetProp` makes it again (rmp #129 FINDING).
    prepared_for: String,
    last: Option<Vec<Vec<Value>>>,
    /// The `AlgorithmProject` or `AlgorithmPhases` task of the other modes.
    inner: Option<Box<dyn PerfTask>>,
}

/// The source as the current round resolves it: the scaled
/// `graph.source`, and for a prefix sample the base graph with the size
/// read in this round, as `graphalytics:kgs:prefix(n=2000)` (a by-round
/// `n` names a property). Two rounds with different sizes are two
/// sources: a kernel prepared for one must not check the other's result,
/// and their result checks must not share a key (rmp #129 FINDING: a
/// by-round prefix size failed with "no vertex has element 956").
fn source_key(run: &crate::run::PerfRunData) -> Result<String, TaskError> {
    let spec = crate::feeds::scaled_source(run)?;
    match crate::feeds::subgraph::parse(&spec) {
        Some(Ok(sp)) if sp.method == crate::feeds::subgraph::Method::Prefix => {
            let cfg = run.config();
            let n = sp.n_in(&cfg, cfg.round()).map_err(fatal)?;
            Ok(format!("{}:prefix(n={n})", sp.base.trim()))
        }
        _ => Ok(spec),
    }
}

/// Reads the graph's inputs; `full` also reads the reference output and the
/// vertex map, which only the checked `CALL` needs.
fn prepare(ctx: &TaskCtx<'_>, kernel: Kernel, full: bool) -> Result<Prepared, TaskError> {
    let run = ctx.run;
    let spec = crate::feeds::scaled_source(run)?;
    let prefix = match crate::feeds::subgraph::parse(&spec) {
        Some(Ok(sp)) if sp.method == crate::feeds::subgraph::Method::Prefix => Some(sp),
        _ => None,
    };
    let graph = match &prefix {
        Some(sp) => sp
            .base
            .strip_prefix("graphalytics:")
            .unwrap_or(&sp.base)
            .trim()
            .to_owned(),
        None => source_part(run, "graphalytics")?,
    };
    let dir = graph_dir(run.datasets_dir(), &graph)?;
    let ptext = std::fs::read_to_string(dir.join(format!("{graph}.properties")))
        .map_err(|e| fatal(format!("{graph}.properties: {e}")))?;
    let props = parse_properties(&graph, &ptext).map_err(fatal)?;
    if !props.algorithms.iter().any(|a| a == kernel.name()) {
        return Err(fatal(format!(
            "graph {graph} lists the kernels {:?} in its .properties, not {}: it has no reference \
             output for it",
            props.algorithms,
            kernel.name()
        )));
    }
    // On a prefix sample, the vertices whose reference output holds
    // (feeds::subgraph module documentation), or none.
    let (reference, restrict) = match &prefix {
        None => (true, None),
        Some(_) => {
            let sets = crate::feeds::subgraph::prefix_sets(run, &spec)?
                .ok_or_else(|| fatal(format!("{spec}: the prefix sample was not built")))?;
            let keep = match kernel {
                Kernel::Bfs => Some(sets.bfs.clone()),
                Kernel::Sssp => Some(sets.sssp.clone().ok_or_else(|| {
                    fatal(format!("{spec}: {graph} lists no SSSP reference order"))
                })?),
                Kernel::Lcc => Some(sets.interior.clone()),
                Kernel::Pr | Kernel::Cdlp | Kernel::Wcc => None,
            };
            if full {
                run.log(&match &keep {
                    Some(k) => format!(
                        "Graphalytics {} on {spec}: the reference output is compared on {} of its \
                         {} vertices (the {}); the result is also checked for equality across runs",
                        kernel.suffix(),
                        k.len(),
                        sets.all.len(),
                        match kernel {
                            Kernel::Bfs => "BFS-prefix vertices",
                            Kernel::Sssp => "SSSP-prefix vertices",
                            _ => "vertices whose every edge is in the sample",
                        }
                    ),
                    None => format!(
                        "Graphalytics {} on {spec}: not compared with the reference output, \
                         which holds for the whole graph only; the result is checked for equality \
                         across runs only (verifySame)",
                        kernel.suffix()
                    ),
                });
            }
            (keep.is_some(), keep)
        }
    };
    let rpath = dir.join(format!("{graph}-{}", kernel.suffix()));
    let expected = if full && reference {
        let rtext = std::fs::read_to_string(&rpath)
            .map_err(|e| fatal(format!("{}: {e}", rpath.display())))?;
        let e =
            parse_output(&rtext, kernel.floats(), &rpath.display().to_string()).map_err(fatal)?;
        match &restrict {
            Some(k) => restricted(&e, k),
            None => e,
        }
    } else {
        Output::Ints(BTreeMap::new())
    };
    let s = super::session(run)?;
    let vrows = if full {
        super::rows(
            run,
            &s,
            &format!("MATCH (v:{LABEL}) RETURN v, v.id AS vid"),
            Parameters::new(),
        )?
        .1
    } else {
        Vec::new()
    };
    let mut ids = HashMap::with_capacity(vrows.len());
    for r in &vrows {
        match (&r[0], &r[1]) {
            (Value::Node(e), Value::Int(v)) => {
                ids.insert(*e, v.cast_unsigned());
            }
            other => return Err(fatal(format!("{graph}: a vertex row {other:?}"))),
        }
    }
    let node_of = |vid: u64| -> Result<Value, TaskError> {
        let p = Parameters::from([("vid".to_owned(), Value::Int(vid.cast_signed()))]);
        let (_, r) = super::rows(
            run,
            &s,
            &format!("MATCH (v:{LABEL} {{id: $vid}}) RETURN v"),
            p,
        )?;
        r.first()
            .map(|r| r[0].clone())
            .ok_or_else(|| fatal(format!("{graph}: no vertex {vid}")))
    };
    let orientation = text(if props.directed {
        "NATURAL"
    } else {
        "UNDIRECTED"
    });
    let mut config: Vec<(&'static str, Value)> = vec![
        ("nodeLabels", Value::List(vec![text(LABEL)].into())),
        ("relationshipTypes", Value::List(vec![text(TYPE)].into())),
    ];
    let need = |v: Option<u64>, what: &str| -> Result<u64, TaskError> {
        v.ok_or_else(|| fatal(format!("{graph}.properties: no {what}")))
    };
    let mut source = None;
    let (call, yields) = match kernel {
        Kernel::Bfs => {
            let src = need(props.bfs_source, "bfs.source-vertex")?;
            source = Some(src);
            config.push(("sourceNode", node_of(src)?));
            config.push(("orientation", orientation));
            (
                "gds.unweightedShortestPaths.stream",
                "targetNode, totalCost",
            )
        }
        Kernel::Sssp => {
            let src = need(props.sssp_source, "sssp.source-vertex")?;
            source = Some(src);
            config.push(("sourceNode", node_of(src)?));
            config.push(("orientation", orientation));
            config.push(("relationshipWeightProperty", text("weight")));
            (
                "gds.allShortestPaths.dijkstra.stream",
                "targetNode, totalCost",
            )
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
            let it = need(props.pr_iterations, "pr.num-iterations")?;
            let d = props
                .pr_damping
                .ok_or_else(|| fatal(format!("{graph}.properties: no pr.damping-factor")))?;
            config.push(("maxIterations", Value::Int(it.cast_signed())));
            config.push(("dampingFactor", Value::Float(d)));
            config.push(("semantics", text("GRAPHALYTICS")));
            config.push(("orientation", orientation));
            ("gds.pageRank.stream", "nodeId, score")
        }
        Kernel::Cdlp => {
            let it = need(props.cdlp_iterations, "cdlp.max-iterations")?;
            config.push(("maxIterations", Value::Int(it.cast_signed())));
            config.push(("semantics", text("GRAPHALYTICS")));
            // Graphalytics counts in- and out-neighbours
            // (`definition.tex:283`) and starts each label at the vertex
            // identifier.
            config.push(("orientation", text("UNDIRECTED")));
            config.push(("seedProperty", text("id")));
            ("gds.labelPropagation.stream", "nodeId, communityId")
        }
    };
    let mut algo_params = call.to_owned();
    for (k, v) in &config {
        let text = match (*k, v) {
            ("sourceNode", _) => format!(
                "gql:MATCH (v:{LABEL} {{id: {}}}) RETURN v",
                source.expect("BFS and SSSP have a source")
            ),
            (_, Value::List(l)) if l.len() == 1 => match &l[0] {
                Value::String(s) => s.to_string(),
                o => return Err(fatal(format!("{graph}: a list element {o:?}"))),
            },
            (_, Value::String(s)) => s.to_string(),
            (_, Value::Int(i)) => i.to_string(),
            (_, Value::Float(x)) => format!("{x:?}"),
            (_, o) => return Err(fatal(format!("{graph}: a configuration value {o:?}"))),
        };
        algo_params.push_str(&format!(", {k}={text}"));
    }
    Ok(Prepared {
        source: if prefix.is_some() {
            source_key(run)?
        } else {
            props.name
        },
        reference,
        restrict,
        kernel,
        gql: format!("CALL {call}($config) YIELD {yields} RETURN {yields}"),
        algo_params,
        config,
        ids,
        expected,
    })
}

/// The output per Graphalytics vertex of the kernel's rows (#111
/// `run_kernel`).
fn output(p: &Prepared, rows: &[Vec<Value>]) -> Result<Output, String> {
    let vid = |v: &Value| -> Result<u64, String> {
        match v {
            Value::Int(e) => p
                .ids
                .get(&e.cast_unsigned())
                .copied()
                .ok_or_else(|| format!("no vertex has element {e}")),
            Value::Node(e) => p
                .ids
                .get(e)
                .copied()
                .ok_or_else(|| format!("no vertex has element {e}")),
            other => Err(format!("a node column {other:?}")),
        }
    };
    let float = |v: &Value| match v {
        Value::Float(x) => Ok(*x),
        other => Err(format!("a float column {other:?}")),
    };
    match p.kernel {
        Kernel::Bfs => {
            let mut out: BTreeMap<u64, i64> = p.ids.values().map(|v| (*v, UNREACHABLE)).collect();
            for r in rows {
                #[allow(clippy::cast_possible_truncation)]
                out.insert(vid(&r[0])?, float(&r[1])? as i64);
            }
            Ok(Output::Ints(out))
        }
        Kernel::Sssp => {
            let mut out: BTreeMap<u64, f64> = p.ids.values().map(|v| (*v, f64::INFINITY)).collect();
            for r in rows {
                out.insert(vid(&r[0])?, float(&r[1])?);
            }
            Ok(Output::Floats(out))
        }
        Kernel::Wcc | Kernel::Cdlp => {
            let mut out = BTreeMap::new();
            for r in rows {
                let Value::Int(l) = r[1] else {
                    return Err(format!("a label {:?}", r[1]));
                };
                out.insert(vid(&r[0])?, l);
            }
            Ok(Output::Ints(out))
        }
        Kernel::Lcc | Kernel::Pr => {
            let mut out = BTreeMap::new();
            for r in rows {
                out.insert(vid(&r[0])?, float(&r[1])?);
            }
            Ok(Output::Floats(out))
        }
    }
}

impl PerfTask for GraphalyticsKernel {
    fn check_items(&self) -> Vec<CheckItem> {
        vec![CheckItem::NotCheckable {
            what: format!("the {:?} kernel's CALL", self.kernel),
            reason: "its configuration and source vertex come from the dataset's \
                     <graph>.properties"
                .to_owned(),
        }]
    }

    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let key = source_key(ctx.run)?;
        if self.prepared.is_none() || self.prepared_for != key {
            self.prepared = Some(Arc::new(prepare(ctx, self.kernel, self.mode == Mode::Run)?));
            self.prepared_for = key;
            // The other modes' task holds the parameters of the old source.
            self.inner = None;
        }
        let (name, extra) = match self.mode {
            Mode::Run => return Ok(()),
            Mode::Project => ("AlgorithmProject", String::new()),
            Mode::Phases(r) => ("AlgorithmPhases", format!(", computes={r}")),
        };
        if self.inner.is_none() {
            let p = self.prepared.as_ref().expect("just set");
            let spec = TaskSpec {
                name: name.to_owned(),
                params: Some(format!("{}{extra}", p.algo_params)),
                prefix: None,
                line: 0,
            };
            self.inner = Some(Registry::builtin().make(&spec).map_err(fatal)?);
        }
        self.inner.as_mut().expect("just set").setup(ctx)
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        if let Some(inner) = self.inner.as_mut() {
            return inner.do_logic(ctx);
        }
        let run = ctx.run;
        let p = Arc::clone(self.prepared.as_ref().expect("set in setup"));
        let concurrency: i64 = run
            .config()
            .get("concurrency", 1i64)
            .map_err(|e| fatal(e.to_string()))?;
        let mut config = p.config.clone();
        config.push(("concurrency", Value::Int(concurrency)));
        let params = Parameters::from([("config".to_owned(), record(config))]);
        let s = super::session(run)?;
        let (_, rows) = super::rows(run, &s, &p.gql, params)?;
        let n = rows.len() as u64;
        self.last = Some(rows);
        Ok(n)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if let Some(inner) = self.inner.as_mut() {
            return inner.tear_down(ctx);
        }
        let Some(rows) = self.last.take() else {
            return Ok(());
        };
        let p = Arc::clone(self.prepared.as_ref().expect("set in setup"));
        let what = format!("Graphalytics {} on {}", p.kernel.suffix(), p.source);
        let out = output(&p, &rows).map_err(|e| fatal(format!("WRONG RESULT: {what}: {e}")))?;
        if p.reference {
            let compared = match &p.restrict {
                Some(k) => restricted(&out, k),
                None => out.clone(),
            };
            check(p.kernel, &p.expected, &compared).map_err(|e| {
                fatal(format!(
                    "WRONG RESULT: {what} differs from the reference: {e}"
                ))
            })?;
        }
        ctx.check(
            &format!("graphalytics:{}:{}", p.source, p.kernel.name()),
            &out.digest(),
        )
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(GraphalyticsKernel {
            kernel: self.kernel,
            mode: self.mode,
            prepared: self.prepared.clone(),
            prepared_for: self.prepared_for.clone(),
            last: None,
            inner: None,
        })
    }
}

/// Registers `GraphalyticsKernel`.
pub fn register(r: &mut Registry) {
    r.register("GraphalyticsKernel", |s: &TaskSpec| {
        let p = s
            .params
            .as_deref()
            .ok_or("GraphalyticsKernel needs (bfs|cdlp|lcc|pr|sssp|wcc[, project|phases=R])")?;
        let mut parts = p.split(',').map(str::trim);
        let k = parts.next().unwrap_or("");
        let kernel = Kernel::parse(k).ok_or_else(|| {
            format!("GraphalyticsKernel: unknown kernel {k:?} (bfs, cdlp, lcc, pr, sssp, wcc)")
        })?;
        let mode = match parts.next() {
            None => Mode::Run,
            Some("project") => Mode::Project,
            Some(m) => match m.strip_prefix("phases=").map(|r| r.trim().parse::<u64>()) {
                Some(Ok(r)) if r >= 1 => Mode::Phases(r),
                _ => {
                    return Err(format!(
                        "GraphalyticsKernel: unknown mode {m:?} (project, phases=R with R >= 1)"
                    ));
                }
            },
        };
        if let Some(extra) = parts.next() {
            return Err(format!(
                "GraphalyticsKernel: unexpected parameter {extra:?}"
            ));
        }
        Ok(Box::new(GraphalyticsKernel {
            kernel,
            mode,
            prepared: None,
            prepared_for: String::new(),
            last: None,
            inner: None,
        }) as Box<dyn PerfTask>)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_and_rules() {
        let p = parse_properties(
            "g",
            "graph.g.directed = false\ngraph.g.algorithms = bfs, pr\ngraph.g.bfs.source-vertex = 3\n\
             graph.g.pr.damping-factor = 0.85\ngraph.g.pr.num-iterations = 10\n",
        )
        .unwrap();
        assert_eq!(p.algorithms, ["bfs", "pr"]);
        assert_eq!((p.bfs_source, p.pr_iterations), (Some(3), Some(10)));
        let e = BTreeMap::from([(1, 5), (2, 5), (3, 7)]);
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 0), (3, 1)])).is_ok());
        assert!(check_equivalence(&e, &BTreeMap::from([(1, 0), (2, 1), (3, 1)])).is_err());
        assert!(epsilon_match(1.0, 1.0 + 0.5e-4) && !epsilon_match(1.0, 1.0 + 2e-4));
        assert!(epsilon_match(f64::INFINITY, f64::INFINITY) && !epsilon_match(f64::INFINITY, 1.0));
        let o = parse_output("1 0.5\n2 infinity\n", true, "x").unwrap();
        assert_eq!(
            o,
            Output::Floats(BTreeMap::from([(1, 0.5), (2, f64::INFINITY)]))
        );
    }
}
