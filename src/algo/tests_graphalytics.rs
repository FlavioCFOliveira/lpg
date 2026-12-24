//! rmp #145 to #147: the `semantics: 'GRAPHALYTICS'` opt-ins of ALG-042
//! PageRank, ALG-063 label propagation and ALG-121 local clustering
//! coefficient (`algorithm-entries.md` Entry notes).
//!
//! * **Models.** Each opt-in is compared on seeded random multigraphs
//!   (sinks, isolated nodes, reciprocal pairs, parallel edges and
//!   self-loops) with a model written from LDBC Graphalytics' definitions
//!   (ldbc_graphalytics_docs @ `c0f8927`, `tex/definition.tex:244-266,
//!   273-294, 296-321`) over a plain edge list, under each orientation, at
//!   `concurrency` 1 and a drawn value (bit-equal). PageRank is compared
//!   within `1e-10` relative (other summation order), the others exactly.
//! * **Graphalytics small graphs** (group `Datasets`, tier quick): each
//!   opt-in on the reference graphs of its kernel, under Graphalytics'
//!   validation rules (ldbc/ldbc_graphalytics @ `7b8bde7`,
//!   `EpsilonValidationRule.java:31-40` for PR and LCC, exact for CDLP),
//!   at `concurrency` 1 and the environment's.

use std::collections::{BTreeMap, BTreeSet};

use crate::test_support::algo::{drain, param, record, rows};
use crate::test_support::datasets::catalogue::Tier;
use crate::test_support::env::Suppress;
use crate::test_support::{TestContext, lpg_test};
use crate::types::Value;
use crate::{Parameters, Session, TransactionOptions};

/// A directed multigraph: vertex identifiers and edges between indexes.
struct Graph {
    ids: Vec<i64>,
    edges: Vec<(usize, usize)>,
}

/// A loaded graph: its label and type, and the element identifier of each
/// vertex index.
struct Loaded {
    label: String,
    ty: String,
    elements: Vec<u64>,
}

impl Loaded {
    /// The vertex index of each element identifier.
    fn index(&self) -> BTreeMap<i64, usize> {
        self.elements
            .iter()
            .enumerate()
            .map(|(i, e)| (e.cast_signed(), i))
            .collect()
    }
}

fn txt(s: &str) -> Value {
    Value::string(s)
}

/// Inserts `g` as nodes `:<label> {id}` and edges `:<ty>`.
async fn load(s: &Session, g: &Graph, label: &str, ty: &str) -> Loaded {
    let mut parts: Vec<String> = g
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| format!("(v{i}:{label} {{id: {id}}})"))
        .collect();
    parts.extend(
        g.edges
            .iter()
            .map(|(a, b)| format!("(v{a})-[:{ty}]->(v{b})")),
    );
    // The type exists also where the graph has no edge: an unknown name is
    // refused (rmp #480).
    parts.push(format!("(:Other)-[:{ty}]->(:Other)"));
    rows(
        s,
        &format!("INSERT {}", parts.join(", ")),
        Parameters::new(),
    )
    .await
    .unwrap();
    let by_id: BTreeMap<i64, u64> = rows(
        s,
        &format!("MATCH (n:{label}) RETURN n, n.id"),
        Parameters::new(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| match (&r[0], &r[1]) {
        (Value::Node(e), Value::Int(id)) => (*id, *e),
        _ => panic!("{r:?}"),
    })
    .collect();
    Loaded {
        label: label.to_owned(),
        ty: ty.to_owned(),
        elements: g.ids.iter().map(|id| by_id[id]).collect(),
    }
}

/// The configuration of a run on `l`: its label and type, `concurrency`
/// and `readConcurrency` (both `concurrency`: a run at 1 builds and
/// computes on one worker, FR-ALG-008) and `semantics: 'GRAPHALYTICS'`,
/// then `extra`, whose keys replace those.
fn config(l: &Loaded, concurrency: i64, extra: &[(&str, Value)]) -> Value {
    let mut pairs = vec![
        ("nodeLabels", txt(&l.label)),
        ("relationshipTypes", txt(&l.ty)),
        ("concurrency", Value::Int(concurrency)),
        ("readConcurrency", Value::Int(concurrency)),
        ("semantics", txt("GRAPHALYTICS")),
    ];
    for (k, v) in extra {
        // A key of `extra` replaces the same key above.
        pairs.retain(|(name, _)| name != k);
        pairs.push((k, v.clone()));
    }
    record(&pairs)
}

/// The rows of `proc` (`nodeId`, value) by vertex index, at `concurrency`
/// 1 and `c`, which must be bit-equal.
async fn run(s: &Session, proc: &str, l: &Loaded, c: i64, extra: &[(&str, Value)]) -> Vec<Value> {
    let call = format!("CALL {proc}($c)");
    let one = rows(s, &call, param("c", config(l, 1, extra)))
        .await
        .unwrap_or_else(|e| panic!("{proc} {extra:?}: {e}"));
    let many = rows(s, &call, param("c", config(l, c, extra)))
        .await
        .unwrap();
    assert_eq!(
        crate::test_support::algo::first_difference(&one, &many),
        None,
        "{proc} {extra:?}: concurrency 1 and {c} differ"
    );
    let index = l.index();
    let mut out = vec![Value::Null; l.elements.len()];
    for r in one {
        let Value::Int(e) = r[0] else {
            panic!("a nodeId {:?}", r[0])
        };
        out[index[&e]] = r[1].clone();
    }
    assert!(!out.contains(&Value::Null), "{proc}: a vertex has no row");
    out
}

/// The first row of the write mode `proc` on `l`, rolled back.
async fn write_row(s: &Session, proc: &str, l: &Loaded, extra: &[(&str, Value)]) -> Vec<Value> {
    let mut pairs = extra.to_vec();
    pairs.push(("writeProperty", txt("x")));
    let tx = s.begin(TransactionOptions::default()).await.unwrap();
    let row = drain(
        tx.execute(
            &format!("CALL {proc}($c)"),
            param("c", config(l, 1, &pairs)),
        )
        .await
        .unwrap(),
    )
    .await
    .unwrap()
    .remove(0);
    tx.rollback().await.unwrap();
    row
}

/// The orientations a run draws from, with the edges the model reads in
/// each: `NATURAL` as stored, `REVERSE` reversed, `UNDIRECTED` both ways
/// (a self-loop twice, as the projection lists it).
const ORIENTATIONS: [&str; 3] = ["NATURAL", "REVERSE", "UNDIRECTED"];

fn oriented(g: &Graph, orientation: &str) -> Vec<(usize, usize)> {
    match orientation {
        "NATURAL" => g.edges.clone(),
        "REVERSE" => g.edges.iter().map(|(a, b)| (*b, *a)).collect(),
        _ => g
            .edges
            .iter()
            .flat_map(|(a, b)| [(*a, *b), (*b, *a)])
            .collect(),
    }
}

/// A seeded random multigraph of 1 to 30 vertices with distinct
/// identifiers below 2^40 (exact as the `f64` of a seed property).
fn random_graph(ctx: &mut TestContext) -> Graph {
    let n = ctx.next_in(1usize..=30);
    let mut ids = BTreeSet::new();
    while ids.len() < n {
        ids.insert(ctx.next_in(0i64..1 << 40));
    }
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ctx.shuffle(&mut ids);
    let m = ctx.next_in(0..=3 * n);
    let mut edges = Vec::with_capacity(m);
    for _ in 0..m {
        let a = ctx.next_in(0..n);
        let b = if ctx.rarely() { a } else { ctx.next_in(0..n) };
        edges.push((a, b));
        if ctx.rarely() {
            // A parallel edge or the reverse edge.
            edges.push(if ctx.usually() { (b, a) } else { (a, b) });
        }
    }
    Graph { ids, edges }
}

/// A database of the environment for the comparisons: the cranky
/// accountant and the extreme caps would fail runs that the comparison
/// needs.
async fn session(ctx: &mut TestContext) -> (crate::Database, Session) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let db = ctx.new_database().await;
    let s = db
        .session(crate::test_support::OWNER, None, None)
        .await
        .unwrap();
    (db, s)
}

/// Graphalytics' PageRank (`definition.tex:244-266`) over `edges`: start
/// `1/n`, `updates` updates, sinks' mass spread over every vertex.
fn pr_model(n: usize, edges: &[(usize, usize)], d: f64, updates: u64) -> Vec<f64> {
    let nf = n as f64;
    let mut out = vec![0usize; n];
    for (a, _) in edges {
        out[*a] += 1;
    }
    let mut x = vec![1.0 / nf; n];
    for _ in 0..updates {
        let sinks: f64 = (0..n).filter(|v| out[*v] == 0).map(|v| x[v]).sum();
        let mut y = vec![(1.0 - d) / nf + d * sinks / nf; n];
        for (a, b) in edges {
            y[*b] += d * x[*a] / out[*a] as f64;
        }
        x = y;
    }
    x
}

/// Graphalytics' CDLP (`definition.tex:273-294`) over `edges`, each edge
/// a vote for its start from its end's label: synchronous, the most
/// frequent label, the smallest on a tie, a vertex without votes keeps
/// its label; stops after a round without change. Returns the labels,
/// the rounds run and whether the last changed nothing.
fn cdlp_model(start: &[i64], edges: &[(usize, usize)], rounds: u64) -> (Vec<i64>, u64, bool) {
    let mut label = start.to_vec();
    for round in 1..=rounds {
        let mut tally: Vec<BTreeMap<i64, usize>> = vec![BTreeMap::new(); label.len()];
        for (a, b) in edges {
            *tally[*a].entry(label[*b]).or_default() += 1;
        }
        let next: Vec<i64> = tally
            .iter()
            .zip(&label)
            .map(|(t, own)| {
                let max = t.values().copied().max().unwrap_or(0);
                // BTreeMap order: the first label of greatest count is
                // the smallest.
                t.iter().find(|(_, c)| **c == max).map_or(*own, |(l, _)| *l)
            })
            .collect();
        let changed = next != label;
        label = next;
        if !changed {
            return (label, round, true);
        }
    }
    (label, rounds, false)
}

/// Graphalytics' LCC (`definition.tex:296-321`) over `edges` read in the
/// run's orientation: `N(v)` the other vertices joined to `v` either
/// way, `t` the ordered pairs of `N(v)` joined by an edge, `t / (d (d −
/// 1))`, 0 below two neighbours.
fn lcc_model(n: usize, edges: &[(usize, usize)]) -> Vec<f64> {
    let mut nb = vec![BTreeSet::new(); n];
    let mut out = vec![BTreeSet::new(); n];
    for (a, b) in edges {
        if a != b {
            nb[*a].insert(*b);
            nb[*b].insert(*a);
            out[*a].insert(*b);
        }
    }
    (0..n)
        .map(|v| {
            let d = nb[v].len();
            if d < 2 {
                return 0.0;
            }
            let t: usize = nb[v]
                .iter()
                .map(|u| out[*u].intersection(&nb[v]).count())
                .sum();
            t as f64 / (d as f64 * (d as f64 - 1.0))
        })
        .collect()
}

fn floats(values: &[Value]) -> Vec<f64> {
    values
        .iter()
        .map(|v| match v {
            Value::Float(x) => *x,
            other => panic!("a float {other:?}"),
        })
        .collect()
}

fn ints(values: &[Value]) -> Vec<i64> {
    values
        .iter()
        .map(|v| match v {
            Value::Int(x) => *x,
            other => panic!("an integer {other:?}"),
        })
        .collect()
}

/// The GQLSTATUS of a run of `proc` with `extra` on `l`.
async fn error_code(s: &Session, proc: &str, l: &Loaded, extra: &[(&str, Value)]) -> String {
    let e = rows(
        s,
        &format!("CALL {proc}($c)"),
        param("c", config(l, 1, extra)),
    )
    .await
    .expect_err("refused");
    e.code().to_owned()
}

lpg_test! {
    /// rmp #145: on seeded random multigraphs under each orientation,
    /// PageRank with `semantics: 'GRAPHALYTICS'` equals the power-iteration
    /// model within 1e-10 relative, sums to 1, is bit-equal at two
    /// `concurrency` values, reports `ranIterations` = `maxIterations` and
    /// `didConverge` false; `'gds'` (any case) equals the default; a
    /// weight, `sourceNodes` or an unknown value fails with 22N11.
    async fn graphalytics_pagerank_equals_the_model(ctx) {
        let (db, s) = session(ctx).await;
        for case in 0..6 {
            let g = random_graph(ctx);
            let l = load(&s, &g, &format!("V{case}"), &format!("E{case}")).await;
            let orientation = *ctx.pick(&ORIENTATIONS);
            let d = ctx.next_in(0.0f64..0.95);
            let it = ctx.next_in(1i64..=30);
            let c = ctx.next_in(2i64..=8);
            let extra = [
                ("orientation", txt(orientation)),
                ("dampingFactor", Value::Float(d)),
                ("maxIterations", Value::Int(it)),
            ];
            let got = floats(&run(&s, "gds.pageRank.stream", &l, c, &extra).await);
            let want = pr_model(g.ids.len(), &oriented(&g, orientation), d, it.cast_unsigned());
            for (v, (a, b)) in got.iter().zip(&want).enumerate() {
                assert!(
                    (a - b).abs() <= 1e-10 * b.abs(),
                    "case {case} {orientation} d {d} it {it}: vertex {v} lpg {a:e}, model {b:e}"
                );
            }
            let sum: f64 = got.iter().sum();
            assert!((sum - 1.0).abs() <= 1e-9, "case {case}: ranks sum to {sum}");
            let row = write_row(&s, "gds.pageRank.write", &l, &extra).await;
            assert_eq!((&row[0], &row[1]), (&Value::Int(it), &Value::Bool(false)), "case {case}");
            // The default is GDS's formula, with or without the key.
            let base = [
                ("nodeLabels", txt(&l.label)),
                ("relationshipTypes", txt(&l.ty)),
                ("orientation", txt(orientation)),
            ];
            let mut named = base.to_vec();
            named.push(("semantics", txt("gds")));
            let call = "CALL gds.pageRank.stream($c)";
            let default = rows(&s, call, param("c", record(&base))).await.unwrap();
            let explicit = rows(&s, call, param("c", record(&named))).await.unwrap();
            assert_eq!(crate::test_support::algo::first_difference(&default, &explicit), None);
            if case == 0 {
                let src = Value::List(vec![Value::Node(l.elements[0])].into());
                for bad in [
                    ("sourceNodes", src),
                    ("relationshipWeightProperty", txt("w")),
                    ("semantics", txt("graphalytic")),
                ] {
                    assert_eq!(error_code(&s, "gds.pageRank.stream", &l, std::slice::from_ref(&bad)).await, "22N11", "{bad:?}");
                }
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// rmp #146: on seeded random multigraphs under each orientation,
    /// label propagation with `semantics: 'GRAPHALYTICS'` equals the
    /// synchronous model exactly (labels from `seedProperty` or the
    /// element identifier, output unrenumbered), with its `ranIterations`
    /// and `didConverge`, bit-equal at two `concurrency` values; a weight
    /// fails with 22N11.
    async fn graphalytics_label_propagation_equals_the_model(ctx) {
        let (db, s) = session(ctx).await;
        for case in 0..6 {
            let g = random_graph(ctx);
            let l = load(&s, &g, &format!("V{case}"), &format!("E{case}")).await;
            let orientation = *ctx.pick(&ORIENTATIONS);
            let it = ctx.next_in(1i64..=12);
            let c = ctx.next_in(2i64..=8);
            let seeded = ctx.usually();
            let mut extra = vec![
                ("orientation", txt(orientation)),
                ("maxIterations", Value::Int(it)),
            ];
            let start: Vec<i64> = if seeded {
                extra.push(("seedProperty", txt("id")));
                g.ids.clone()
            } else {
                l.elements.iter().map(|e| e.cast_signed()).collect()
            };
            let got = ints(&run(&s, "gds.labelPropagation.stream", &l, c, &extra).await);
            let (want, ran, converged) = cdlp_model(&start, &oriented(&g, orientation), it.cast_unsigned());
            assert_eq!(got, want, "case {case} {orientation} it {it} seeded {seeded}");
            let row = write_row(&s, "gds.labelPropagation.write", &l, &extra).await;
            assert_eq!(
                (&row[0], &row[1]),
                (&Value::Int(ran.cast_signed()), &Value::Bool(converged)),
                "case {case}"
            );
            if case == 0 {
                for bad in [("relationshipWeightProperty", txt("w")), ("nodeWeightProperty", txt("w"))] {
                    assert_eq!(error_code(&s, "gds.labelPropagation.stream", &l, std::slice::from_ref(&bad)).await, "22N11", "{bad:?}");
                }
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// rmp #147: on seeded random multigraphs under each orientation, the
    /// local clustering coefficient with `semantics: 'GRAPHALYTICS'` equals
    /// the directed model exactly, bit-equal at two `concurrency` values;
    /// under `UNDIRECTED` it equals the default coefficient on every
    /// vertex without a self-loop; `triangleCountProperty` fails with
    /// 22N11.
    async fn graphalytics_clustering_equals_the_model(ctx) {
        let (db, s) = session(ctx).await;
        for case in 0..6 {
            let g = random_graph(ctx);
            let l = load(&s, &g, &format!("V{case}"), &format!("E{case}")).await;
            let orientation = *ctx.pick(&ORIENTATIONS);
            let c = ctx.next_in(2i64..=8);
            let extra = [("orientation", txt(orientation))];
            let proc = "gds.localClusteringCoefficient.stream";
            let got = floats(&run(&s, proc, &l, c, &extra).await);
            let want = lcc_model(g.ids.len(), &oriented(&g, orientation));
            assert_eq!(got, want, "case {case} {orientation}");
            if orientation == "UNDIRECTED" {
                let r = record(&[("nodeLabels", txt(&l.label)), ("relationshipTypes", txt(&l.ty))]);
                let index = l.index();
                let looped: BTreeSet<usize> = g.edges.iter().filter(|(a, b)| a == b).map(|e| e.0).collect();
                for row in rows(&s, &format!("CALL {proc}($c)"), param("c", r)).await.unwrap() {
                    let (Value::Int(e), Value::Float(x)) = (&row[0], &row[1]) else { panic!("{row:?}") };
                    let v = index[e];
                    if !looped.contains(&v) {
                        assert_eq!(*x, got[v], "case {case}: vertex {v}, GDS semantics");
                    }
                }
            }
            if case == 0 {
                let bad = ("triangleCountProperty", txt("t"));
                assert_eq!(error_code(&s, proc, &l, &[bad]).await, "22N11");
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}

// ---------------------------------------------------------------------
// The Graphalytics small graphs
// ---------------------------------------------------------------------

/// The text of `member` of the cached archive `archive` (`zstd -dc |
/// tar -xO`: no file is written).
fn member(archive: &std::path::Path, member: &str) -> String {
    let mut zstd = std::process::Command::new("zstd")
        .args(["-dcq"])
        .arg(archive)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run zstd");
    let out = std::process::Command::new("tar")
        .args(["-xO", member])
        .stdin(zstd.stdout.take().expect("zstd stdout"))
        .output()
        .expect("run tar");
    let z = zstd.wait().expect("wait for zstd");
    assert!(
        out.status.success() && z.success(),
        "tar -xO {member} of {}",
        archive.display()
    );
    String::from_utf8(out.stdout).expect("UTF-8")
}

/// The value of property `key` of graph `name` in its `.properties` text.
fn property<'a>(text: &'a str, name: &str, key: &str) -> Option<&'a str> {
    let want = format!("graph.{name}.{key}");
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == want).then(|| v.trim())
    })
}

/// The reference output `<graph>-<KERNEL>`: vertex identifier, value.
fn reference(text: &str) -> BTreeMap<i64, String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (v, x) = l.split_once(' ').expect("two fields");
            (v.parse().expect("an identifier"), x.trim().to_owned())
        })
        .collect()
}

lpg_test! {
    /// rmp #145 to #147 acceptance: with `semantics: 'GRAPHALYTICS'`,
    /// PageRank and the local clustering coefficient pass Graphalytics'
    /// epsilon rule (`|r − s| ≤ 1e-4·|r|`) and label propagation its exact
    /// rule on every small graph of their kernel (PR: example-directed,
    /// example-undirected, test-pr-directed, test-pr-undirected; CDLP:
    /// example-*, test-cdlp-*; LCC: example-*, test-lcc-*), at
    /// `concurrency` 1 and the environment's, with the same vertices.
    group Datasets;
    async fn graphalytics_semantics_pass_the_reference_outputs(ctx) {
        let files = ctx.dataset_files("graphalytics", Tier::Quick);
        let (db, s) = session(ctx).await;
        let c = i64::try_from(ctx.env().concurrency).unwrap();
        let kernels: [(&str, [&str; 2]); 3] = [
            ("PR", ["test-pr-directed", "test-pr-undirected"]),
            ("CDLP", ["test-cdlp-directed", "test-cdlp-undirected"]),
            ("LCC", ["test-lcc-directed", "test-lcc-undirected"]),
        ];
        let mut case = 0;
        for (kernel, tests) in kernels {
            for name in ["example-directed", "example-undirected", tests[0], tests[1]] {
                let file = files
                    .iter()
                    .find(|f| f.entry.name == format!("{name}.tar.zst"))
                    .unwrap_or_else(|| panic!("{name} is not in the catalogue"));
                file.entry.checksum.verify(&file.path).unwrap();
                let props = member(&file.path, &format!("{name}.properties"));
                let directed = property(&props, name, "directed") == Some("true");
                let ids: Vec<i64> = member(&file.path, &format!("{name}.v"))
                    .split_ascii_whitespace()
                    .map(|v| v.parse().unwrap())
                    .collect();
                let at: BTreeMap<i64, usize> = ids.iter().enumerate().map(|(i, v)| (*v, i)).collect();
                let edges = member(&file.path, &format!("{name}.e"))
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| {
                        let f: Vec<&str> = l.split_ascii_whitespace().collect();
                        (at[&f[0].parse::<i64>().unwrap()], at[&f[1].parse::<i64>().unwrap()])
                    })
                    .collect();
                let g = Graph { ids, edges };
                let l = load(&s, &g, &format!("G{case}"), &format!("R{case}")).await;
                case += 1;
                let orientation = txt(if directed { "NATURAL" } else { "UNDIRECTED" });
                let (proc, extra) = match kernel {
                    "PR" => {
                        let it: i64 = property(&props, name, "pr.num-iterations").unwrap().parse().unwrap();
                        let d: f64 = property(&props, name, "pr.damping-factor").unwrap().parse().unwrap();
                        (
                            "gds.pageRank.stream",
                            vec![
                                ("orientation", orientation),
                                ("maxIterations", Value::Int(it)),
                                ("dampingFactor", Value::Float(d)),
                            ],
                        )
                    }
                    "CDLP" => {
                        let it: i64 = property(&props, name, "cdlp.max-iterations").unwrap().parse().unwrap();
                        (
                            "gds.labelPropagation.stream",
                            vec![
                                // In- and out-neighbours both vote
                                // (`definition.tex:283`).
                                ("orientation", txt("UNDIRECTED")),
                                ("maxIterations", Value::Int(it)),
                                ("seedProperty", txt("id")),
                            ],
                        )
                    }
                    _ => ("gds.localClusteringCoefficient.stream", vec![("orientation", orientation)]),
                };
                let got = run(&s, proc, &l, c, &extra).await;
                let want = reference(&member(&file.path, &format!("{name}-{kernel}")));
                assert_eq!(
                    want.keys().copied().collect::<BTreeSet<i64>>(),
                    g.ids.iter().copied().collect::<BTreeSet<i64>>(),
                    "{name} {kernel}: the vertices differ"
                );
                let mut breaks = Vec::new();
                for (v, id) in g.ids.iter().enumerate() {
                    let r = &want[id];
                    let ok = match (&got[v], kernel) {
                        (Value::Int(x), "CDLP") => r.parse::<i64>().unwrap() == *x,
                        (Value::Float(x), _) => {
                            let r: f64 = r.parse().unwrap();
                            (r - x).abs() <= 1e-4 * r.abs()
                        }
                        (other, _) => panic!("{name} {kernel}: {other:?}"),
                    };
                    if !ok {
                        breaks.push((*id, r.clone(), got[v].clone()));
                    }
                }
                assert!(breaks.is_empty(), "{name} {kernel}: {} of {} vertices break the rule: {breaks:?}", breaks.len(), g.ids.len());
                eprintln!("graphalytics {name} {kernel}: {} vertices pass at concurrency 1 and {c}", g.ids.len());
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// rmp #155 DECISION: under `semantics: 'GRAPHALYTICS'`, a vertex
    /// without neighbours keeps its label, as the specification defines
    /// (ldbc_graphalytics_docs @ `c0f8927`, `tex/definition.tex:283`), not
    /// the label 0 of the reference platform (`CommunityDetectionLPJob.java:84-97`
    /// @ `deebd3a`). Isolated vertices and a vertex whose only edge is a
    /// self-loop keep their label (the seed property, or the element
    /// identifier), at `concurrency` 1 and above; under the default `'GDS'`
    /// semantics they keep their label as well (module documentation of
    /// [`super::community`], ALG-063).
    async fn cdlp_isolated_vertices_keep_their_label(ctx) {
        let (db, s) = session(ctx).await;
        // A triangle, three isolated vertices and one with a self-loop.
        let g = Graph {
            ids: vec![11, 22, 33, 44, 55, 66, 77],
            edges: vec![(0, 1), (1, 2), (2, 0), (4, 4)],
        };
        let l = load(&s, &g, "Iso", "IsoE").await;
        let lonely = [3usize, 4, 5, 6];
        let c = ctx.next_in(2i64..=8);
        for orientation in ORIENTATIONS {
            for seeded in [true, false] {
                let mut extra = vec![
                    ("orientation", txt(orientation)),
                    ("maxIterations", Value::Int(10)),
                ];
                let start: Vec<i64> = if seeded {
                    extra.push(("seedProperty", txt("id")));
                    g.ids.clone()
                } else {
                    l.elements.iter().map(|e| e.cast_signed()).collect()
                };
                let got = ints(&run(&s, "gds.labelPropagation.stream", &l, c, &extra).await);
                for v in lonely {
                    assert_eq!(got[v], start[v], "GRAPHALYTICS {orientation} seeded {seeded}: vertex {v}");
                }
                let (want, _, _) = cdlp_model(&start, &oriented(&g, orientation), 10);
                assert_eq!(got, want, "GRAPHALYTICS {orientation} seeded {seeded}");
            }
            let extra = [("orientation", txt(orientation)), ("semantics", txt("GDS"))];
            let got = ints(&run(&s, "gds.labelPropagation.stream", &l, c, &extra).await);
            for v in lonely {
                assert_eq!(got[v], l.elements[v].cast_signed(), "GDS {orientation}: vertex {v}");
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// rmp #159: label propagation keeps every heap byte of a vertex's
    /// neighbourhood inside its reservations (`algo::mem_check`), under
    /// both semantics, at `concurrency` 1 and above. A hub has 40 000
    /// outgoing edges (100 leaves, 400 parallel edges each), so its
    /// neighbourhood buffers (8 bytes per edge under Graphalytics'
    /// semantics, more under GDS's) exceed the check's tolerance unless
    /// they are reserved; 10 000 isolated vertices, each its own community,
    /// make the result's numbering of the communities exceed it too. Under
    /// Graphalytics' semantics the labels equal the model's.
    async fn label_propagation_reserves_the_largest_neighbourhood(ctx) {
        const LEAVES: usize = 100;
        const DEGREE: usize = 40_000;
        const ISOLATED: usize = 10_000;
        let (db, s) = session(ctx).await;
        let g = Graph {
            ids: (1..=(LEAVES + ISOLATED) as i64 + 1).collect(),
            edges: (0..DEGREE).map(|i| (0, 1 + i % LEAVES)).collect(),
        };
        let l = load(&s, &g, "Hub", "HubE").await;
        let c = ctx.next_in(2i64..=8);
        let extra = [("maxIterations", Value::Int(3)), ("seedProperty", txt("id"))];
        let got = ints(&run(&s, "gds.labelPropagation.stream", &l, c, &extra).await);
        let (want, _, _) = cdlp_model(&g.ids, &g.edges, 3);
        assert_eq!(got, want, "GRAPHALYTICS");
        let extra = [("maxIterations", Value::Int(3)), ("semantics", txt("GDS"))];
        let got = run(&s, "gds.labelPropagation.stream", &l, c, &extra).await;
        assert_eq!(got.len(), LEAVES + ISOLATED + 1, "GDS");
        drop(s);
        db.close().await.unwrap();
    }
}
