//! The expected results of the GQL suite (`algs/gql/`, rmp #598) that no
//! second GQL statement gives independently: computed in Rust from the
//! elements of the synthetic source, without lpg (TS-30 Correctness).
//!
//! A task-file entry whose comment is `# expected: computed` names one of
//! [`COMPUTED`] as its category; [`Graph::rows`] returns the rows that the
//! statement must return for one parameter row. The graph is the one that
//! `BulkImport` loads: both read [`ElementMaker`] with the static seed.
//! Paths are enumerated by depth-first search and shortest paths by
//! breadth-first search, over the definitions of ISO/IEC 39075 path modes
//! (TRAIL: no edge twice; ACYCLIC: no node twice; SIMPLE: no node twice
//! but the first as the last) and search prefixes, which select among the
//! paths of each pair of end nodes.

use std::collections::{BTreeMap, BTreeSet};

use lpg::{Parameters, Value};

use crate::feeds::element_maker::ElementMaker;
use crate::run::PerfRunData;
use crate::task::TaskError;

/// The properties of a node.
#[derive(Debug, Clone)]
struct NodeProps {
    num: i64,
    amount: f64,
    name: String,
    opt: Option<i64>,
}

/// An edge.
#[derive(Debug, Clone, Copy)]
struct Edge {
    start: usize,
    end: usize,
    /// `n` of the type `T<n>`.
    ty: u32,
    weight: f64,
}

/// The generated graph; a node's index is its `id`.
pub struct Graph {
    nodes: Vec<NodeProps>,
    edges: Vec<Edge>,
    /// The indices of each node's outgoing edges.
    out: Vec<Vec<usize>>,
    /// The indices of each node's incoming edges.
    inc: Vec<Vec<usize>>,
}

/// A path mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Walk,
    Trail,
    Simple,
    Acyclic,
}

/// What a path may use: edges of a type below `types`, `min..=max` of
/// them, in either direction with `any`.
#[derive(Debug, Clone, Copy)]
struct Shape {
    types: u32,
    min: usize,
    max: usize,
    any: bool,
    mode: Mode,
}

type Compute = fn(&Graph, usize) -> Vec<Vec<Value>>;

/// Two types, forwards, 1 to `max` edges.
const fn forward(max: usize) -> Shape {
    Shape {
        types: 2,
        min: 1,
        max,
        any: false,
        mode: Mode::Walk,
    }
}

/// One type, in either direction, 1 to 4 edges.
const fn either(mode: Mode) -> Shape {
    Shape {
        types: 1,
        min: 1,
        max: 4,
        any: true,
        mode,
    }
}

/// The categories computed here, with their function; its second argument
/// is the parameter `$id`, 0 for a category without it.
const COMPUTED: &[(&str, Compute)] = &[
    // Path patterns.
    ("G002_DifferentEdges", |g, s| {
        let n: usize = g
            .steps(s, 2, false)
            .map(|(_, m)| g.entering(m, 2) - 1)
            .sum();
        vec![vec![int(n)]]
    }),
    ("G003_RepeatableElements", |g, s| {
        let n: usize = g.steps(s, 2, false).map(|(_, m)| g.entering(m, 2)).sum();
        vec![vec![int(n)]]
    }),
    ("G010_Walk", |g, s| per_end(g.lengths(s, forward(4)))),
    ("G011_Trail", |g, s| {
        per_length(&g.lengths(s, either(Mode::Trail)))
    }),
    ("G012_Simple", |g, s| {
        per_length(&g.lengths(s, either(Mode::Simple)))
    }),
    ("G013_Acyclic", |g, s| {
        per_length(&g.lengths(s, either(Mode::Acyclic)))
    }),
    ("G006_KeepMode", |g, s| {
        per_length(&g.lengths(s, either(Mode::Acyclic)))
    }),
    ("G015_All", |g, s| per_end(g.lengths(s, forward(3)))),
    ("G016_Any", |g, s| {
        let ends = g.lengths(s, forward(4));
        ends.keys().map(|e| vec![int(*e)]).collect()
    }),
    ("G016_AnyTwo", |g, s| {
        let ends = g.lengths(s, forward(4));
        ends.iter()
            .map(|(e, l)| vec![int(*e), int(l.len().min(2))])
            .collect()
    }),
    // Paths in their order (TS-21, "Order within a group"): the first node,
    // then each edge, by identifier.
    ("GA09_PathOrder", |g, _| {
        let hops = |v: usize, ty: u32| -> Vec<usize> {
            let edges = g.out[v].iter().copied();
            edges.filter(|&e| g.edges[e].ty == ty).collect()
        };
        let mut paths: Vec<(usize, usize)> = (0..g.nodes.len())
            .flat_map(|a| hops(a, 0))
            .flat_map(|e| hops(g.edges[e].end, 1).into_iter().map(move |f| (e, f)))
            .collect();
        paths.sort_by_cached_key(|&(e, f)| {
            (loaded(g.edges[e].start), g.loaded_edge(e), g.loaded_edge(f))
        });
        let row = |(e, f): (usize, usize)| {
            let (e, f) = (&g.edges[e], &g.edges[f]);
            let (w, x) = (Value::Float(e.weight), Value::Float(f.weight));
            vec![int(e.start), int(e.end), int(f.end), w, x]
        };
        paths.into_iter().map(row).collect()
    }),
    ("G017_AllShortest", |g, s| {
        let d = g.shortest(s, 4);
        d.iter()
            .map(|(e, (len, paths))| vec![int(*e), int(*len), int(*paths)])
            .collect()
    }),
    ("G018_AnyShortest", |g, s| {
        let d = g.shortest(s, 4);
        d.iter()
            .map(|(e, (len, _))| vec![int(*e), int(*len)])
            .collect()
    }),
    ("G007_KeepSearch", |g, s| {
        let ends = g.lengths(s, forward(4));
        ends.iter()
            .filter_map(|(e, l)| Some(vec![int(*e), int(*l.first()?)]))
            .collect()
    }),
    ("G019_ShortestThree", |g, s| {
        let ends = g.lengths(s, forward(4));
        ends.iter()
            .flat_map(|(e, l)| l.iter().take(3).map(|n| vec![int(*e), int(*n)]))
            .collect()
    }),
    ("G020_ShortestGroups", |g, s| {
        let ends = g.lengths(s, forward(4));
        ends.iter()
            .flat_map(|(e, l)| {
                let groups: BTreeSet<usize> = l.iter().copied().collect();
                let last = groups.iter().copied().take(2).max().unwrap_or(0);
                l.iter()
                    .filter(move |n| **n <= last)
                    .map(|n| vec![int(*e), int(*n)])
            })
            .collect()
    }),
    ("G035_QuantifiedPath", |g, s| {
        let mut rows = Vec::new();
        g.walk(s, forward(4), &mut |end, edges| {
            let rising = edges
                .iter()
                .all(|&e| g.nodes[g.edges[e].start].num < g.nodes[g.edges[e].end].num);
            if rising {
                rows.push(vec![int(end), int(edges.len())]);
            }
        });
        rows
    }),
    ("GE09_HorizontalAggregation", |g, s| {
        let mut rows = Vec::new();
        g.walk(s, forward(3), &mut |end, edges| {
            let w: f64 = edges.iter().map(|&e| g.edges[e].weight).sum();
            rows.push(vec![int(end), Value::Float(w)]);
        });
        rows
    }),
    // Expressions.
    ("GF01_Numeric", |g, _| {
        let sum = |f: &dyn Fn(f64) -> f64| Value::Float(g.nodes.iter().map(|n| f(n.amount)).sum());
        let ints = |f: &dyn Fn(i64) -> i64| Value::Int(g.nodes.iter().map(|n| f(n.num)).sum());
        vec![vec![
            sum(&f64::floor),
            sum(&f64::ceil),
            ints(&|n| (n - 500).abs()),
            ints(&|n| n % 7),
        ]]
    }),
    // Aggregation.
    ("GQ15_GroupByNode", |g, _| {
        let mut groups: BTreeMap<&str, Vec<&NodeProps>> = BTreeMap::new();
        for n in &g.nodes {
            groups.entry(&n.name).or_default().push(n);
        }
        groups
            .into_iter()
            .map(|(name, n)| {
                let amounts = || n.iter().map(|n| n.amount);
                vec![
                    Value::string(name),
                    int(n.len()),
                    Value::Int(n.iter().map(|n| n.num).sum()),
                    Value::Float(amounts().fold(f64::INFINITY, f64::min)),
                    Value::Float(amounts().fold(f64::NEG_INFINITY, f64::max)),
                    int(n.iter().filter(|n| n.opt.is_some()).count()),
                ]
            })
            .collect()
    }),
    ("GQ15_GroupByEdge", |g, _| {
        let mut groups: BTreeMap<&str, f64> = BTreeMap::new();
        for e in g.edges.iter().filter(|e| e.ty == 0) {
            *groups.entry(&g.nodes[e.start].name).or_default() += e.weight;
        }
        groups
            .into_iter()
            .map(|(name, w)| vec![Value::string(name), Value::Float(w)])
            .collect()
    }),
    ("GQ15_DistinctAggregates", |g, _| {
        let nums: BTreeSet<i64> = g.nodes.iter().map(|n| n.num).collect();
        let names: BTreeSet<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        vec![vec![
            int(nums.len()),
            int(names.len()),
            Value::Int(nums.iter().sum()),
        ]]
    }),
    ("GF10_StandardDeviation", |g, _| {
        // Exact integer sums: n·Σx² − (Σx)² is n² times the variance.
        let n = i128::try_from(g.nodes.len()).unwrap_or(0);
        let sum: i128 = g.nodes.iter().map(|x| i128::from(x.num)).sum();
        let squares: i128 = g.nodes.iter().map(|x| i128::from(x.num).pow(2)).sum();
        #[allow(clippy::cast_precision_loss)]
        let floor = |d: i128| {
            let v = (n * squares - sum * sum) as f64 / d as f64;
            Value::Float((v.sqrt() * 1000.0).floor())
        };
        vec![vec![floor(n * n), floor(n * (n - 1))]]
    }),
    ("GF11_Percentiles", |g, _| {
        let mut x: Vec<i64> = g.nodes.iter().map(|n| n.num).collect();
        x.sort_unstable();
        // The first value whose cumulative distribution is at least 9/10.
        let disc = x[(x.len() * 9).div_ceil(10) - 1];
        // Linear interpolation at half of the way.
        let m = x.len() - 1;
        #[allow(clippy::cast_precision_loss)]
        let cont = (x[m / 2] + x[m.div_ceil(2)]) as f64 / 2.0;
        vec![vec![Value::Int(disc), Value::Float(cont)]]
    }),
    ("GF20_AggregateSortKey", |g, _| {
        let mut degree: Vec<(usize, usize)> = (0..g.nodes.len())
            .map(|v| (g.steps(v, 1, false).count(), v))
            .filter(|(d, _)| *d > 0)
            .collect();
        degree.sort_unstable_by_key(|(d, v)| (std::cmp::Reverse(*d), *v));
        degree.iter().take(10).map(|(_, v)| vec![int(*v)]).collect()
    }),
    // Composition.
    ("GQ13_TopK", |g, _| {
        let mut x: Vec<(f64, usize)> = g
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.amount, i))
            .collect();
        x.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        x.iter().take(100).map(|(_, i)| vec![int(*i)]).collect()
    }),
    // The keys 0 to 19 999, each with a text of 1 KiB.
    ("GE02_SpilledTable", |_, _| {
        let n = 20_000;
        vec![vec![int(n), int(n), int(n * (n - 1) / 2), int(n * 1024)]]
    }),
    ("GQ21_OptionalMatch", |g, _| {
        let matched = g.edges.iter().filter(|e| e.ty == 0).count();
        let alone = (0..g.nodes.len())
            .filter(|v| g.steps(*v, 1, false).count() == 0)
            .count();
        vec![vec![int(matched + alone), int(matched)]]
    }),
    ("GQ22_Exists", |g, _| {
        let n = (0..g.nodes.len())
            .filter(|v| g.steps(*v, 1, false).any(|(_, w)| g.nodes[w].num > 500))
            .count();
        vec![vec![int(n)]]
    }),
];

/// Whether `category` is computed here.
#[must_use]
pub fn computes(category: &str) -> bool {
    COMPUTED.iter().any(|(c, _)| *c == category)
}

fn int(n: usize) -> Value {
    Value::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// The place of node `v` in the order of the identifiers that the fast
/// initial load gives: that of the texts of its input identifiers (TS-26,
/// lpg `src/ops/bulk/fast.rs`, step 2).
fn loaded(v: usize) -> String {
    v.to_string()
}

/// One row per end node: the node and the number of its paths.
fn per_end(ends: BTreeMap<usize, Vec<usize>>) -> Vec<Vec<Value>> {
    ends.into_iter()
        .map(|(e, l)| vec![int(e), int(l.len())])
        .collect()
}

/// One row per path length: the length and the number of its paths.
fn per_length(ends: &BTreeMap<usize, Vec<usize>>) -> Vec<Vec<Value>> {
    let mut n: BTreeMap<usize, usize> = BTreeMap::new();
    for l in ends.values().flatten() {
        *n.entry(*l).or_default() += 1;
    }
    n.into_iter().map(|(l, c)| vec![int(l), int(c)]).collect()
}

impl Graph {
    /// Generates the graph of the run's synthetic source.
    ///
    /// # Errors
    ///
    /// A source other than `synthetic` with `synthetic.props=true`, or an
    /// invalid property (fatal).
    pub fn generate(run: &PerfRunData) -> Result<Graph, TaskError> {
        let fatal = |e: &str| TaskError::Fatal(format!("computed results need {e}"));
        if crate::feeds::scaled_source(run)? != "synthetic"
            || !crate::feeds::prop(run, "synthetic.props", false)?
        {
            return Err(fatal("graph.source=synthetic and synthetic.props=true"));
        }
        let mut maker = ElementMaker::with_batch(run, 4_096)?;
        let mut g = Graph {
            nodes: Vec::new(),
            edges: Vec::new(),
            out: Vec::new(),
            inc: Vec::new(),
        };
        loop {
            let b = match maker.next_batch() {
                Ok(b) if maker.iterations == 0 => b,
                Ok(_) | Err(TaskError::NoMoreData) => break,
                Err(e) => return Err(e),
            };
            for n in &b.nodes {
                let get = |k: &str| n.props.iter().find(|(p, _)| p == k).map(|(_, v)| v);
                match (get("num"), get("amount"), get("name"), get("opt")) {
                    (
                        Some(Value::Int(num)),
                        Some(Value::Float(amount)),
                        Some(Value::String(name)),
                        opt,
                    ) => g.nodes.push(NodeProps {
                        num: *num,
                        amount: *amount,
                        name: name.to_string(),
                        opt: match opt {
                            Some(Value::Int(o)) => Some(*o),
                            _ => None,
                        },
                    }),
                    _ => return Err(fatal("the node properties of synthetic.props")),
                }
            }
            for e in &b.edges {
                let end = |v: &Value| match v {
                    Value::Int(i) => usize::try_from(*i).ok().filter(|i| *i < g.nodes.len()),
                    _ => None,
                };
                let (Some(start), Some(end), Some(Value::Float(weight)), Some(Ok(ty))) = (
                    end(&e.start.value),
                    end(&e.end.value),
                    e.props.first().map(|(_, v)| v),
                    e.ty.strip_prefix('T').map(str::parse),
                ) else {
                    return Err(fatal("the edges of synthetic.props"));
                };
                g.edges.push(Edge {
                    start,
                    end,
                    ty,
                    weight: *weight,
                });
            }
        }
        g.out = vec![Vec::new(); g.nodes.len()];
        g.inc = vec![Vec::new(); g.nodes.len()];
        for (i, e) in g.edges.iter().enumerate() {
            g.out[e.start].push(i);
            g.inc[e.end].push(i);
        }
        Ok(g)
    }

    /// The rows of `category` for `params`.
    ///
    /// # Errors
    ///
    /// A category that is not computed here, or a `$id` that is no node.
    pub fn rows(&self, category: &str, params: &Parameters) -> Result<Vec<Vec<Value>>, String> {
        let (_, f) = COMPUTED
            .iter()
            .find(|(c, _)| *c == category)
            .ok_or("no computed result has this name")?;
        let start = match params.get("id") {
            None => 0,
            Some(Value::Int(i)) => usize::try_from(*i)
                .ok()
                .filter(|i| *i < self.nodes.len())
                .ok_or_else(|| format!("$id = {i} is no node"))?,
            Some(v) => return Err(format!("$id = {v:?} is no node")),
        };
        Ok(f(self, start))
    }

    /// The place of edge `e` in the order of the identifiers that the fast
    /// initial load gives: by its end node ([`loaded`]), then by input order.
    fn loaded_edge(&self, e: usize) -> (String, usize) {
        (loaded(self.edges[e].end), e)
    }

    /// The edges of a type below `types` that leave `v`, or touch it with
    /// `any`, each with the node at its other end.
    fn steps(&self, v: usize, types: u32, any: bool) -> impl Iterator<Item = (usize, usize)> {
        let back: &[usize] = if any { &self.inc[v] } else { &[] };
        self.out[v]
            .iter()
            .map(|&e| (e, self.edges[e].end))
            .chain(back.iter().map(|&e| (e, self.edges[e].start)))
            .filter(move |(e, _)| self.edges[*e].ty < types)
    }

    /// The edges of a type below `types` that enter `v`.
    fn entering(&self, v: usize, types: u32) -> usize {
        self.inc[v]
            .iter()
            .filter(|&&e| self.edges[e].ty < types)
            .count()
    }

    /// Calls `found` with the end node and the edges of every path of
    /// `shape` from `start`.
    fn walk(&self, start: usize, shape: Shape, found: &mut dyn FnMut(usize, &[usize])) {
        let (mut nodes, mut edges) = (vec![start], Vec::new());
        self.extend(shape, &mut nodes, &mut edges, found);
    }

    fn extend(
        &self,
        shape: Shape,
        nodes: &mut Vec<usize>,
        edges: &mut Vec<usize>,
        found: &mut dyn FnMut(usize, &[usize]),
    ) {
        let at = nodes[nodes.len() - 1];
        // A simple path that came back to its start ends there.
        let closed = shape.mode == Mode::Simple && !edges.is_empty() && at == nodes[0];
        if edges.len() == shape.max || closed {
            return;
        }
        for (e, next) in self.steps(at, shape.types, shape.any) {
            // The match mode without a keyword is DIFFERENT EDGES (ID086):
            // no edge twice, whatever the path mode allows.
            if edges.contains(&e) {
                continue;
            }
            let allowed = match shape.mode {
                Mode::Walk | Mode::Trail => true,
                Mode::Acyclic => !nodes.contains(&next),
                Mode::Simple => !nodes[1..].contains(&next),
            };
            if !allowed {
                continue;
            }
            nodes.push(next);
            edges.push(e);
            if edges.len() >= shape.min {
                found(next, edges);
            }
            self.extend(shape, nodes, edges, found);
            nodes.pop();
            edges.pop();
        }
    }

    /// The lengths of the paths of `shape` from `start`, sorted, by end
    /// node.
    fn lengths(&self, start: usize, shape: Shape) -> BTreeMap<usize, Vec<usize>> {
        let mut ends: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        self.walk(start, shape, &mut |end, edges| {
            ends.entry(end).or_default().push(edges.len());
        });
        for l in ends.values_mut() {
            l.sort_unstable();
        }
        ends
    }

    /// The length and the number of the shortest walks of at least one
    /// edge from `start` to each node it reaches, by breadth-first search.
    fn shortest(&self, start: usize, types: u32) -> BTreeMap<usize, (usize, usize)> {
        let mut found: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
        let mut level: BTreeMap<usize, usize> = BTreeMap::from([(start, 1)]);
        let mut length = 0;
        while !level.is_empty() {
            length += 1;
            let mut next: BTreeMap<usize, usize> = BTreeMap::new();
            for (v, paths) in level {
                for (_, w) in self.steps(v, types, false) {
                    if !found.contains_key(&w) {
                        *next.entry(w).or_default() += paths;
                    }
                }
            }
            found.extend(next.iter().map(|(v, paths)| (*v, (length, *paths))));
            // The start, once found again, was expanded already.
            next.remove(&start);
            level = next;
        }
        found
    }
}
