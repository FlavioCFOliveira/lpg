//! Tests of quantified path patterns (rmp #199), shortest path search
//! (rmp #200), path values and functions (rmp #201), and of the spill of
//! their search state (commit `43a80ec`).
//!
//! The oracle is a brute-force enumeration of trails (no edge twice, the
//! ID086 default `DIFFERENT EDGES`) over a dump of the graph, sharing no
//! code with the engine; selectors are then applied per pair of end nodes
//! as the GQL search prefixes define them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rand::{RngExt, SeedableRng};

use super::bounds_tests::{bounded, isolated};
use super::tests::support::{error, rows, rows_in, session};
use super::{Params, collect, explain, profile};
use crate::obs::names::store_size::SPILL_BYTES;
use crate::obs::recording::RecordingSink;
use crate::storage::engine::Engine;
use crate::sync::Arc;
use crate::test_support::{OWNER, graph_dir, lpg_test, no_flush};
use crate::tx::Isolation;
use crate::tx::tests::{db, tuning};
use crate::types::Value;

/// A dumped graph: node ids by `k`, edges `(id, src k, dst k)`.
struct Dump {
    node: BTreeMap<i64, u64>,
    k_of: BTreeMap<u64, i64>,
    edges: Vec<(u64, i64, i64)>,
}

fn dump(e: &Engine, ty: &str) -> Dump {
    let mut node = BTreeMap::new();
    for r in rows(e, "MATCH (n:S) RETURN n.k AS k, n") {
        let (Value::Int(k), Value::Node(id)) = (&r[0], &r[1]) else {
            panic!("{r:?}")
        };
        node.insert(*k, *id);
    }
    let k_of = node.iter().map(|(k, id)| (*id, *k)).collect();
    let mut edges = Vec::new();
    for r in rows(
        e,
        &format!("MATCH (a:S)-[r:{ty}]->(b:S) RETURN r, a.k AS s, b.k AS d"),
    ) {
        let (Value::Edge(id), Value::Int(s), Value::Int(d)) = (&r[0], &r[1], &r[2]) else {
            panic!("{r:?}")
        };
        edges.push((*id, *s, *d));
    }
    edges.sort_unstable();
    Dump { node, k_of, edges }
}

impl Dump {
    /// The steps from node `k`: `(edge id, next node k)`, each edge once
    /// (a self-loop once also in either direction).
    fn steps(&self, k: i64, both: bool) -> Vec<(u64, i64)> {
        let mut out = Vec::new();
        for &(id, s, d) in &self.edges {
            if s == k {
                out.push((id, d));
            } else if both && d == k {
                out.push((id, s));
            }
        }
        out
    }

    /// Every trail from `a` of `min..=max` edges, as path id sequences.
    fn trails_from(&self, a: i64, both: bool, min: u64, max: Option<u64>) -> Vec<Vec<u64>> {
        fn go(
            d: &Dump,
            at: i64,
            both: bool,
            (min, max): (u64, Option<u64>),
            path: &mut Vec<u64>,
            used: &mut BTreeSet<u64>,
            out: &mut Vec<Vec<u64>>,
        ) {
            let len = (path.len() / 2) as u64;
            if len >= min {
                out.push(path.clone());
            }
            if max.is_some_and(|m| len >= m) {
                return;
            }
            for (e, next) in d.steps(at, both) {
                if used.insert(e) {
                    path.push(e);
                    path.push(d.node[&next]);
                    go(d, next, both, (min, max), path, used, out);
                    path.truncate(path.len() - 2);
                    used.remove(&e);
                }
            }
        }
        let mut out = Vec::new();
        let mut path = vec![self.node[&a]];
        go(
            self,
            a,
            both,
            (min, max),
            &mut path,
            &mut BTreeSet::new(),
            &mut out,
        );
        out
    }

    /// Every trail of the pattern from every node, by end-node pair.
    fn partitions(
        &self,
        both: bool,
        min: u64,
        max: Option<u64>,
    ) -> BTreeMap<(u64, u64), Vec<Vec<u64>>> {
        let mut parts: BTreeMap<(u64, u64), Vec<Vec<u64>>> = BTreeMap::new();
        for &a in self.node.keys() {
            for t in self.trails_from(a, both, min, max) {
                parts.entry((t[0], *t.last().unwrap())).or_default().push(t);
            }
        }
        for v in parts.values_mut() {
            v.sort_by_key(|t| (t.len(), t.clone()));
        }
        parts
    }

    /// Breadth-first distances from `a` (edges counted), `both`
    /// directions or forward only.
    fn distances(&self, a: i64, both: bool) -> BTreeMap<i64, u64> {
        let mut dist = BTreeMap::from([(a, 0u64)]);
        let mut q = VecDeque::from([a]);
        while let Some(x) = q.pop_front() {
            let dx = dist[&x];
            for (_, y) in self.steps(x, both) {
                if let std::collections::btree_map::Entry::Vacant(v) = dist.entry(y) {
                    v.insert(dx + 1);
                    q.push_back(y);
                }
            }
        }
        dist
    }
}

fn path_of(v: &Value) -> Vec<u64> {
    match v {
        Value::Path(p) => p.to_vec(),
        other => panic!("a path: {other:?}"),
    }
}

/// The paths of a query whose only column is a path.
fn paths(e: &Engine, text: &str) -> Vec<Vec<u64>> {
    rows(e, text).iter().map(|r| path_of(&r[0])).collect()
}

/// A random graph of `n` nodes `(:S {k})` and `m` edges `:R` (self-loops
/// and parallel edges included) and a few `:X` edges the patterns skip.
fn random_graph(e: &Engine, rng: &mut impl RngExt, n: i64, m: usize) {
    let mut text = String::from("INSERT ");
    let nodes: Vec<String> = (0..n).map(|k| format!("(n{k}:S {{k: {k}}})")).collect();
    text.push_str(&nodes.join(", "));
    for _ in 0..m {
        let (s, d) = (rng.random_range(0..n), rng.random_range(0..n));
        text.push_str(&format!(", (n{s})-[:R]->(n{d})"));
    }
    for _ in 0..2 {
        let (s, d) = (rng.random_range(0..n), rng.random_range(0..n));
        text.push_str(&format!(", (n{s})-[:X]->(n{d})"));
    }
    rows(e, &text);
}

fn sorted(mut v: Vec<Vec<u64>>) -> Vec<Vec<u64>> {
    v.sort();
    v
}

/// The quantifier spellings and their bounds.
const QUANTIFIERS: [(&str, u64, Option<u64>); 7] = [
    ("{2}", 2, Some(2)),
    ("{1,3}", 1, Some(3)),
    ("{0,2}", 0, Some(2)),
    ("{0,}", 0, None),
    ("{2,}", 2, None),
    ("*", 0, None),
    ("+", 1, None),
];

lpg_test! {
    /// rmp #199 AC 2: fixed, bounded and unbounded quantifiers over one
    /// edge, pointing right and in either direction (G043), return exactly
    /// the trails of the brute-force oracle on random graphs with cycles,
    /// self-loops and parallel edges, and unbounded ones terminate. The
    /// group variable is the list of the path's edges, in path order.
    fn quantified_edges_return_every_trail(ctx) {
        let mut rng = ctx.stream("graphs");
        for _ in 0..4 {
            let (_d, e) = db();
            random_graph(&e, &mut rng, 5, 7);
            let d = dump(&e, "R");
            for (q, min, max) in QUANTIFIERS {
                for (arrow, both) in [("-[:R]->", false), ("-[:R]-", true)] {
                    let text = format!("MATCH p = (a:S){arrow}{q}(b:S) RETURN p");
                    let want: Vec<Vec<u64>> =
                        d.partitions(both, min, max).into_values().flatten().collect();
                    assert_eq!(sorted(paths(&e, &text)), sorted(want), "{text}; {:?}", d.edges);
                }
            }
            // Group variable: the edges of each trail.
            let arrow = "-[r:R]->";
            let got: Vec<(u64, Vec<u64>, u64)> = rows(
                &e,
                &format!("MATCH (a:S){arrow}{{1,3}}(b:S) RETURN a, r, b"),
            )
            .iter()
            .map(|row| {
                let (Value::Node(a), Value::List(r), Value::Node(b)) = (&row[0], &row[1], &row[2])
                else {
                    panic!("{row:?}")
                };
                let r = r
                    .iter()
                    .map(|x| match x {
                        Value::Edge(id) => *id,
                        o => panic!("{o:?}"),
                    })
                    .collect();
                (*a, r, *b)
            })
            .collect();
            let mut want: Vec<(u64, Vec<u64>, u64)> = d
                .partitions(false, 1, Some(3))
                .into_values()
                .flatten()
                .map(|t| {
                    let edges = t.iter().skip(1).step_by(2).copied().collect();
                    (t[0], edges, *t.last().unwrap())
                })
                .collect();
            let mut got = got;
            got.sort();
            want.sort();
            assert_eq!(got, want);
            // A predicate on the end nodes and an element predicate inside
            // the body.
            let got = paths(&e, "MATCH p = (a:S {k: 0})-[:R]->{1,}(b:S) WHERE b.k > 2 RETURN p");
            let want: Vec<Vec<u64>> = d
                .trails_from(0, false, 1, None)
                .into_iter()
                .filter(|t| d.k_of[t.last().unwrap()] > 2)
                .collect();
            assert_eq!(sorted(got), sorted(want));
        }
    }
}

/// rmp #199 (DECISION 1647): bounds that select nothing or overflow are
/// refused; an implicit join on a group variable and a nested quantifier
/// are refused; a group variable used as one value fails with 22G13.
#[test]
fn quantifier_errors() {
    let (_d, e) = db();
    rows(&e, "INSERT (:S {k: 0})-[:R]->(:S {k: 1})");
    assert_eq!(error(&e, "MATCH (a)-[:R]->{0}(b) RETURN a").code(), "42000");
    assert_eq!(
        error(&e, "MATCH (a)-[:R]->{3,2}(b) RETURN a").code(),
        "42000"
    );
    assert_eq!(
        error(&e, "MATCH (a)-[r:R]->{1,2}(b), (a)-[r:R]->(b) RETURN a").code(),
        "42000"
    );
    assert_eq!(
        error(&e, "MATCH (a)-[r:R]->{1,2}(b) RETURN r = 1 AS v").code(),
        "22G13"
    );
    // A property of a group variable is the list of its values (GQ17,
    // rmp #569).
    assert_eq!(
        rows(&e, "MATCH (a)-[r:R]->{1,2}(b) RETURN r.k AS v"),
        [[Value::List(vec![Value::Null].into())]]
    );
}

/// The selectors of a selective path pattern, as written and as checked.
#[derive(Debug, Clone, Copy)]
enum Sel {
    AnyShortest,
    AllShortest,
    Any(usize),
    Shortest(usize),
    ShortestGroups(usize),
    All,
}

impl Sel {
    fn text(self) -> String {
        match self {
            Sel::AnyShortest => "ANY SHORTEST".into(),
            Sel::AllShortest => "ALL SHORTEST".into(),
            Sel::Any(k) => format!("ANY {k}"),
            Sel::Shortest(k) => format!("SHORTEST {k}"),
            Sel::ShortestGroups(k) => format!("SHORTEST {k} GROUPS"),
            Sel::All => "ALL".into(),
        }
    }
}

/// Checks the paths `got` of selector `sel` against the trails of each
/// partition (sorted by length): which paths, how many, which lengths.
fn check_selection(
    sel: Sel,
    got: &[Vec<u64>],
    parts: &BTreeMap<(u64, u64), Vec<Vec<u64>>>,
    what: &str,
) {
    let mut by: BTreeMap<(u64, u64), Vec<Vec<u64>>> = BTreeMap::new();
    for p in got {
        by.entry((p[0], *p.last().unwrap()))
            .or_default()
            .push(p.clone());
    }
    let len = |t: &Vec<u64>| t.len() / 2;
    for (pair, trails) in parts {
        let mut g = by.remove(pair).unwrap_or_default();
        g.sort();
        for p in &g {
            assert!(trails.contains(p), "{what}: {p:?} is no trail of {pair:?}");
        }
        let distinct: BTreeSet<&Vec<u64>> = g.iter().collect();
        assert_eq!(distinct.len(), g.len(), "{what}: a path twice in {pair:?}");
        let min = len(&trails[0]);
        let lengths: BTreeSet<usize> = trails.iter().map(len).collect();
        match sel {
            Sel::All => assert_eq!(g, sorted(trails.clone()), "{what}"),
            Sel::AllShortest => {
                let want: Vec<Vec<u64>> =
                    trails.iter().filter(|t| len(t) == min).cloned().collect();
                assert_eq!(g, sorted(want), "{what} {pair:?}");
            }
            Sel::AnyShortest => {
                assert_eq!(g.len(), 1, "{what} {pair:?}");
                assert_eq!(len(&g[0]), min, "{what} {pair:?}");
            }
            Sel::Any(k) => assert_eq!(g.len(), k.min(trails.len()), "{what} {pair:?}"),
            Sel::Shortest(k) => {
                let mut want: Vec<usize> = trails.iter().map(len).take(k).collect();
                let mut have: Vec<usize> = g.iter().map(len).collect();
                want.sort_unstable();
                have.sort_unstable();
                assert_eq!(have, want, "{what} {pair:?}");
            }
            Sel::ShortestGroups(k) => {
                let keep: BTreeSet<usize> = lengths.iter().copied().take(k).collect();
                let want: Vec<Vec<u64>> = trails
                    .iter()
                    .filter(|t| keep.contains(&len(t)))
                    .cloned()
                    .collect();
                assert_eq!(g, sorted(want), "{what} {pair:?}");
            }
        }
    }
    assert!(by.is_empty(), "{what}: pairs without a trail: {by:?}");
}

/// The operator names of `text`'s plan.
fn plan_names(e: &Engine, text: &str) -> Vec<String> {
    fn walk(d: &crate::query::plan::Description, out: &mut Vec<String>) {
        out.push(d.name.clone());
        d.children.iter().for_each(|c| walk(c, out));
    }
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
    tx.abort();
    let mut out = Vec::new();
    walk(&d, &mut out);
    out
}

lpg_test! {
    /// rmp #200 AC 2 (G005, G015–G020): every selector, over every end
    /// pair, returns the paths GQL defines among the oracle's trails, both
    /// through the breadth-first search (one-edge body, at most one fewest
    /// iteration) and through sort-and-select (two fewest iterations),
    /// with one end pinned, both ends pinned and the same variable at both
    /// ends (closed trails).
    fn selectors_return_the_paths_gql_defines(ctx) {
        let mut rng = ctx.stream("graphs");
        let sels = [
            Sel::AnyShortest,
            Sel::AllShortest,
            Sel::Any(1),
            Sel::Any(2),
            Sel::Shortest(1),
            Sel::Shortest(3),
            Sel::ShortestGroups(1),
            Sel::ShortestGroups(2),
            Sel::All,
        ];
        let mut bfs_seen = false;
        for _ in 0..4 {
            let (_d, e) = db();
            random_graph(&e, &mut rng, 5, 7);
            let d = dump(&e, "R");
            for (q, min, max) in [("{1,}", 1, None), ("{0,}", 0, None), ("{1,3}", 1, Some(3)), ("{2,4}", 2, Some(4))] {
                for (arrow, both) in [("-[:R]->", false), ("-[:R]-", true)] {
                    let parts = d.partitions(both, min, max);
                    for sel in sels {
                        let text = format!("MATCH p = {} (a:S){arrow}{q}(b:S) RETURN p", sel.text());
                        check_selection(sel, &paths(&e, &text), &parts, &text);
                        // One end pinned.
                        let text = format!(
                            "MATCH p = {} (a:S {{k: 0}}){arrow}{q}(b:S) RETURN p",
                            sel.text()
                        );
                        let one: BTreeMap<_, _> = parts
                            .iter()
                            .filter(|((a, _), _)| *a == d.node[&0])
                            .map(|(k, v)| (*k, v.clone()))
                            .collect();
                        check_selection(sel, &paths(&e, &text), &one, &text);
                        // Closed trails: the same variable at both ends.
                        let text = format!(
                            "MATCH p = {} (a:S){arrow}{q}(a) RETURN p",
                            sel.text()
                        );
                        let closed: BTreeMap<_, _> = parts
                            .iter()
                            .filter(|((a, b), _)| a == b)
                            .map(|(k, v)| (*k, v.clone()))
                            .collect();
                        check_selection(sel, &paths(&e, &text), &closed, &text);
                    }
                    // Both ends pinned, every pair (the bidirectional search).
                    for x in 0..5 {
                        for y in 0..5 {
                            for sel in [Sel::AnyShortest, Sel::AllShortest] {
                                let text = format!(
                                    "MATCH p = {} (a:S {{k: {x}}}){arrow}{q}(b:S {{k: {y}}}) RETURN p",
                                    sel.text()
                                );
                                if plan_names(&e, &text).iter().any(|n| n == "ShortestPath") {
                                    bfs_seen = true;
                                }
                                let pair = (d.node[&x], d.node[&y]);
                                let one: BTreeMap<_, _> = parts
                                    .iter()
                                    .filter(|(k, _)| **k == pair)
                                    .map(|(k, v)| (*k, v.clone()))
                                    .collect();
                                check_selection(sel, &paths(&e, &text), &one, &text);
                            }
                        }
                    }
                }
            }
        }
        assert!(bfs_seen, "no plan used the breadth-first search");
    }
}

/// rmp #200 AC 1 (small-graph form; the SF0.1 comparison is #206's):
/// `ANY SHORTEST … {0,}` between two bound nodes gives the breadth-first
/// distance, and no row for an unreachable pair, through the
/// bidirectional search; `ALL SHORTEST` returns the four shortest paths of
/// a graph with ties; `SHORTEST 3` returns three; a zero count is 22G0F.
#[test]
fn shortest_paths_on_fixed_graphs() {
    let (_d, e) = db();
    // Two diamonds in a row: four shortest paths s → t of length 4, a
    // longer detour, and an unreachable island.
    rows(
        &e,
        "INSERT (s:S {k: 0}), (a1:S {k: 1}), (a2:S {k: 2}), (m:S {k: 3}), \
         (b1:S {k: 4}), (b2:S {k: 5}), (t:S {k: 6}), (x:S {k: 7}), (y:S {k: 8}), \
         (s)-[:R]->(a1), (s)-[:R]->(a2), (a1)-[:R]->(m), (a2)-[:R]->(m), \
         (m)-[:R]->(b1), (m)-[:R]->(b2), (b1)-[:R]->(t), (b2)-[:R]->(t), \
         (s)-[:R]->(x), (x)-[:R]->(a1), (y)-[:R]->(y)",
    );
    let d = dump(&e, "R");
    let text =
        "MATCH p = ANY SHORTEST (a:S {k: 0})-[:R]-{0,}(b:S {k: 6}) RETURN PATH_LENGTH(p) AS l";
    assert!(plan_names(&e, text).iter().any(|n| n == "ShortestPath"));
    assert_eq!(rows(&e, text), vec![vec![Value::Int(4)]]);
    for x in 0..9 {
        let dist = d.distances(x, true);
        for y in 0..9 {
            let got = rows(
                &e,
                &format!(
                    "MATCH p = ANY SHORTEST (a:S {{k: {x}}})-[:R]-{{0,}}(b:S {{k: {y}}}) \
                     RETURN PATH_LENGTH(p) AS l"
                ),
            );
            let want: Vec<Vec<Value>> = dist
                .get(&y)
                .map(|l| vec![vec![Value::Int(i64::try_from(*l).unwrap())]])
                .unwrap_or_default();
            assert_eq!(got, want, "{x} → {y}");
        }
    }
    let all = paths(
        &e,
        "MATCH p = ALL SHORTEST (a:S {k: 0})-[:R]->{1,}(b:S {k: 6}) RETURN p",
    );
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|p| p.len() == 9));
    assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 4);
    let three = paths(
        &e,
        "MATCH p = SHORTEST 3 (a:S {k: 0})-[:R]->{1,}(b:S {k: 6}) RETURN p",
    );
    assert_eq!(three.len(), 3);
    assert!(three.iter().all(|p| p.len() == 9));
    let five = paths(
        &e,
        "MATCH p = SHORTEST 5 (a:S {k: 0})-[:R]->{1,}(b:S {k: 6}) RETURN p",
    );
    assert_eq!(
        five.iter()
            .map(|p| p.len() / 2)
            .collect::<Vec<_>>()
            .iter()
            .filter(|l| **l == 5)
            .count(),
        1,
        "the fifth is the detour"
    );
    assert_eq!(
        error(&e, "MATCH p = SHORTEST 0 (a:S)-[:R]->{1,}(b:S) RETURN p").code(),
        "22G0F"
    );
    assert_eq!(
        error(&e, "MATCH p = ANY 0 (a:S)-[:R]->{1,}(b:S) RETURN p").code(),
        "22G0F"
    );
}

/// rmp #472: a predicate with a subquery beside a selective path pattern
/// reads the elements the pattern bound. The expected rows are those of
/// Neo4j 2026.09.0 for the same statements (`VALUE` as `head(COLLECT …)`).
/// A predicate that would read an element matched later is refused.
#[test]
fn a_subquery_reads_the_elements_of_a_selective_pattern() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a {uid: 0}), (b {uid: 1}), (c {uid: 2}), \
         (a)-[:S]->(b), (b)-[:S]->(a), (a)-[:S]->(c)",
    );
    let cases: [(&str, &[&[i64]]); 4] = [
        (
            "MATCH ANY (n1)-[]->(n2) WHERE EXISTS { MATCH (n2)-[]->(n1) } \
             RETURN n1.uid AS a, n2.uid AS b ORDER BY a",
            &[&[0, 1], &[1, 0]],
        ),
        (
            "MATCH p = ANY SHORTEST (n1)-[]->+(n2) WHERE NOT EXISTS { MATCH (n2)-[]->() } \
             RETURN n1.uid AS a, n2.uid AS b, PATH_LENGTH(p) AS l ORDER BY a",
            &[&[0, 2, 1], &[1, 2, 2]],
        ),
        (
            "MATCH ANY SHORTEST (n1)-[]->+(n2) \
             WHERE n2.uid = VALUE { MATCH (q) WHERE q <> n1 RETURN MAX(q.uid) AS m } \
             RETURN n1.uid AS a, n2.uid AS b ORDER BY a",
            &[&[0, 2], &[1, 2]],
        ),
        (
            "MATCH ALL SHORTEST (n1)-[e]->+(n2) \
             WHERE SIZE(e) = VALUE { MATCH (n1)-[]->() RETURN COUNT(*) AS c } \
             RETURN n1.uid AS a, n2.uid AS b ORDER BY a",
            &[&[0, 0], &[1, 0]],
        ),
    ];
    for (text, want) in cases {
        let want: Vec<Vec<Value>> = want
            .iter()
            .map(|r| r.iter().map(|i| Value::Int(*i)).collect())
            .collect();
        assert_eq!(rows(&e, text), want, "{text}");
    }
    // Predicates of an element that read another one (G041, rmp #571). The
    // rows are worked out by hand; the two edges of a graph pattern differ.
    let nonlocal: [(&str, &[i64]); 6] = [
        (
            "MATCH ANY (a WHERE EXISTS { MATCH (a)-[]->(d) })-[]->(b), ANY (c)-[]->(d) \
             RETURN a.uid AS a ORDER BY a",
            &[0, 0],
        ),
        (
            "MATCH ANY (a {uid: d.uid})-[]->(b), ANY (c)-[]->(d) RETURN a.uid AS a ORDER BY a",
            &[0, 0, 1],
        ),
        (
            "MATCH (x {uid: b.uid}), ANY (a)-[]->(b) RETURN x.uid AS a ORDER BY a",
            &[0, 1, 2],
        ),
        (
            "MATCH (a)-[]->(b WHERE EXISTS { MATCH (b)-[]->(a) }) RETURN a.uid AS a ORDER BY a",
            &[0, 1],
        ),
        (
            "MATCH (a) (()-[]->(y WHERE EXISTS { MATCH (y)-[]->(a) })){1,2} (b) \
             RETURN a.uid AS a ORDER BY a",
            &[0, 1],
        ),
        (
            "MATCH (a WHERE EXISTS { MATCH (a)-[]->(c WHERE EXISTS { MATCH (c)-[]->(b) }) }) \
             -[]->(b) RETURN a.uid AS a",
            &[],
        ),
    ];
    for (text, want) in nonlocal {
        let want: Vec<Vec<Value>> = want.iter().map(|i| vec![Value::Int(*i)]).collect();
        assert_eq!(rows(&e, text), want, "{text}");
    }
    // An element matched before may be read, as may the element itself.
    assert_eq!(
        rows(
            &e,
            "MATCH (x), ANY (a {uid: x.uid})-[]->(b WHERE EXISTS { MATCH (b)-[]->() }) \
             RETURN x.uid AS a, b.uid AS b ORDER BY a"
        ),
        vec![
            vec![Value::Int(0), Value::Int(1)],
            vec![Value::Int(1), Value::Int(0)]
        ]
    );
}

/// rmp #482: a node pattern matches no NULL, so a variable that an
/// `OPTIONAL MATCH` left NULL gives no row, and no write. The expected rows
/// are those of Neo4j 2026.09.0 (`VALUE` as `COUNT { … }`).
#[test]
fn a_node_pattern_matches_no_null() {
    let (_d, e) = db();
    rows(&e, "INSERT (a:A {uid: 0}), (b:B {uid: 1}), (a)-[:S]->(b)");
    for text in [
        "MATCH (n) RETURN n.uid AS u",
        "RETURN n NEXT MATCH (n) RETURN n.uid AS u",
        "MATCH (n), (m) RETURN m.uid AS v",
        "MATCH ANY (n) RETURN 1 AS x",
        "MATCH (n), ANY (a)-[]->(b) RETURN 1 AS x",
        "MATCH ANY (n)-[]->{0,2}(m) RETURN m.uid AS v",
        "MATCH (n)-[]->{0,2}(m) RETURN m.uid AS v",
        "MATCH p = (n) RETURN PATH_LENGTH(p) AS l",
        "MATCH p = ANY (n) RETURN PATH_LENGTH(p) AS l",
        "MATCH (n) INSERT (:Made)",
    ] {
        let text = format!("OPTIONAL MATCH (n:Nope) {text}");
        assert_eq!(rows(&e, &text), Vec::<Vec<Value>>::new(), "{text}");
    }
    let one = |text: &str| rows(&e, text).remove(0);
    assert_eq!(one("MATCH (m:Made) RETURN COUNT(*) AS c"), [Value::Int(0)]);
    assert_eq!(
        one("OPTIONAL MATCH (n:Nope) RETURN EXISTS { MATCH (n) } AS e, \
             VALUE { MATCH (n) RETURN COUNT(*) AS c } AS c"),
        [Value::Bool(false), Value::Int(0)]
    );
    let text = "OPTIONAL MATCH (n:Nope) OPTIONAL MATCH (n), (m) RETURN n.uid AS u, m.uid AS v";
    assert_eq!(rows(&e, text), [[Value::Null, Value::Null]]);
    // A node that is there still matches.
    let text = "OPTIONAL MATCH (n:A) MATCH (n), (m:B) RETURN n.uid AS u, m.uid AS v";
    assert_eq!(rows(&e, text), [[Value::Int(0), Value::Int(1)]]);
}

/// rmp #201 AC 1 and 2: `PATH_LENGTH` and `ELEMENTS` of a one-edge path;
/// paths of a shortest path search carry their nodes and edges; path
/// equality compares element sequences, and `<` on paths is UNKNOWN;
/// `PATH […]` checks that each edge joins its neighbours (22G0Z), and
/// `||` concatenates paths that meet (G004).
#[test]
fn path_values_and_functions() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:P {k: 1})-[:KNOWS {w: 7}]->(b:P {k: 2})-[:KNOWS]->(c:P {k: 3})",
    );
    let r = rows(
        &e,
        "MATCH p = (a:P {k: 1})-[e:KNOWS]->(b) RETURN PATH_LENGTH(p) AS l, ELEMENTS(p) AS x, a, e, b",
    );
    assert_eq!(r.len(), 1);
    assert_eq!(r[0][0], Value::Int(1));
    assert_eq!(
        r[0][1],
        Value::List(vec![r[0][2].clone(), r[0][3].clone(), r[0][4].clone()].into())
    );
    // A shortest path's elements are the graph's nodes and edges.
    assert_eq!(
        rows(
            &e,
            "MATCH p = ANY SHORTEST (a:P {k: 1})-[:KNOWS]->{1,}(c:P {k: 3}) \
             FOR x IN ELEMENTS(p) RETURN x.k AS k, x.w AS w"
        ),
        vec![
            vec![Value::Int(1), Value::Null],
            vec![Value::Null, Value::Int(7)],
            vec![Value::Int(2), Value::Null],
            vec![Value::Null, Value::Null],
            vec![Value::Int(3), Value::Null],
        ]
    );
    // Separate MATCH statements: one graph pattern binds each edge once.
    assert_eq!(
        rows(
            &e,
            "MATCH p = (a:P {k: 1})-[:KNOWS]->(b) MATCH q = (c:P {k: 1})-[:KNOWS]->(d) \
             MATCH r = (b)-[:KNOWS]->(z) RETURN p = q AS eq, p = r AS other, p < r AS lt"
        ),
        // Paths are ordered by their elements (GA09, rmp #589).
        vec![vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true)
        ]]
    );
    assert_eq!(
        rows(
            &e,
            "MATCH p = (a:P {k: 1})-[e:KNOWS]->(b), q = (b)-[f:KNOWS]->(c) \
             RETURN PATH_LENGTH(p || q) AS l, p || q = PATH [a, e, b, f, c] AS x"
        ),
        vec![vec![Value::Int(2), Value::Bool(true)]]
    );
    assert_eq!(
        error(
            &e,
            "MATCH (a:P {k: 1})-[e:KNOWS]->(b)-[:KNOWS]->(c) RETURN PATH [b, e, c] AS p"
        )
        .code(),
        "22G0Z"
    );
    let r = rows(
        &e,
        "MATCH (a:P {k: 1})-[e:KNOWS]->(b)-[f:KNOWS]->(c) \
         RETURN PATH_LENGTH(PATH [a, e, b, f, c]) AS l, PATH_LENGTH(PATH [c, f, b]) AS back",
    );
    assert_eq!(r, vec![vec![Value::Int(2), Value::Int(1)]]);
}

/// A database with its own metrics sink, the tests' tuning and `cap`.
fn sunk(cap: u64) -> (tempfile::TempDir, Engine, Arc<RecordingSink>) {
    let d = graph_dir();
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create_tuned(d.path(), no_flush(), cap, OWNER, sink.clone(), tuning()).unwrap();
    (d, e, sink)
}

/// Runs `text` with the per-operator quota `quota` and, with `hog`, all
/// but `free` bytes of the cap reserved; returns its rows in order and
/// the spill bytes it wrote.
fn run_mode(
    e: &Engine,
    sink: &RecordingSink,
    text: &str,
    quota: Option<u64>,
    free: Option<u64>,
) -> (Vec<Vec<Value>>, u64) {
    *e.core().spill_quota_override.lock().unwrap() = quota;
    let hog = free.map(|f| {
        let take = e.accountant().cap() - e.accountant().used() - f;
        e.pool().reserve(take).unwrap()
    });
    let before = sink.snapshot();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = rows_in(&mut tx, text, &Params::new()).unwrap_or_else(|err| panic!("{text}: {err}"));
    tx.abort();
    drop(hog);
    *e.core().spill_quota_override.lock().unwrap() = None;
    let spilled = sink.snapshot().since(&before).counter(SPILL_BYTES);
    (r, spilled)
}

/// Fills `e` with `n` nodes `(:S {k})`, `3 * n` random edges and three hubs
/// with `n / 2` more each.
fn with_hubs(e: &Engine, n: i64) {
    let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(0x5eed_1999);
    let ks: Vec<Value> = (0..n).map(Value::Int).collect();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(
        &mut tx,
        "FOR k IN $ks INSERT (:S {k: k})",
        &Params::from([("ks".to_string(), Value::List(ks.into()))]),
    )
    .unwrap();
    tx.commit().unwrap();
    let l = e.token(crate::catalog::TokenKind::Label, "S").unwrap();
    let k = e
        .token(crate::catalog::TokenKind::PropertyKey, "k")
        .unwrap();
    let ix = e
        .create_index(
            crate::catalog::DEFAULT_GRAPH_ID,
            crate::index::SchemaKind::Range,
            crate::index::Entity::Node,
            l,
            &[k],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    let edge = |s: i64, d: i64| {
        Value::Record(
            vec![
                (Arc::from("s"), Value::Int(s)),
                (Arc::from("d"), Value::Int(d)),
            ]
            .into(),
        )
    };
    let mut edges: Vec<Value> = (0..3 * n)
        .map(|_| edge(rng.random_range(0..n), rng.random_range(0..n)))
        .collect();
    // Three hubs in a chain, 0 → 2 → 4: with 4 000 nodes, the enumeration
    // from 0 pushes a hub's frame (about 160 KB) over another's twice, so its
    // frames spill twice and the spill map writes a run.
    for h in [0, 2, 4] {
        edges.extend((0..n / 2).map(|_| edge(h, rng.random_range(5..n))));
    }
    edges.push(edge(0, 2));
    edges.push(edge(2, 4));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(
        &mut tx,
        "FOR x IN $es MATCH (a:S {k: x.s}), (b:S {k: x.d}) INSERT (a)-[:R]->(b)",
        &Params::from([("es".to_string(), Value::List(edges.into()))]),
    )
    .unwrap();
    tx.commit().unwrap();
}

/// Commit `43a80ec` (DECISION 1655 on rmp #200): with a tiny
/// per-operator quota, and with a small memory cap (all but 3 MiB of the
/// cap held by another reservation), each search returns the rows of its
/// in-memory run, in the same order: trail enumeration, the bidirectional
/// search between two bound ends (`ANY` and `ALL SHORTEST`), the search
/// from one end (`ANY` and `ALL SHORTEST`), and closed trails. The graph
/// has 4 000 nodes, 12 000 random edges and three hubs with 2 000 more each, so
/// that the searches that hold more than a workspace's 128 KiB minimum
/// write spill files under the tiny quota.
#[test]
fn spilled_searches_return_the_in_memory_rows_in_order() {
    let (_d, e, sink) = sunk(64 << 20);
    with_hubs(&e, 4_000);
    let d = dump(&e, "R");
    let from1 = d.distances(1, false);
    let (&far, _) = from1.iter().max_by_key(|(k, l)| (**l, -**k)).unwrap();
    assert!(from1[&far] >= 3, "{far} at {}", from1[&far]);
    // Query, operator, and whether the tiny quota must spill.
    let queries = [
        (
            "MATCH p = (a:S {k: 0})-[:R]->{1,3}(b:S) RETURN p".to_string(),
            "Repeat(Trail)",
            true,
        ),
        (
            format!(
                "MATCH p = ANY SHORTEST (a:S {{k: 1}})-[:R]->{{1,}}(b:S {{k: {far}}}) RETURN p"
            ),
            "ShortestPath",
            false,
        ),
        (
            format!(
                "MATCH p = ALL SHORTEST (a:S {{k: 1}})-[:R]->{{1,}}(b:S {{k: {far}}}) RETURN p"
            ),
            "ShortestPath",
            false,
        ),
        (
            "MATCH p = ANY SHORTEST (a:S {k: 0})-[:R]->{1,}(b:S) RETURN b.k AS k, p".to_string(),
            "ShortestPath",
            true,
        ),
        (
            "MATCH p = ALL SHORTEST (a:S {k: 1})-[:R]->{1,}(b:S) RETURN p".to_string(),
            "ShortestPath",
            true,
        ),
        (
            "MATCH p = ANY SHORTEST (a:S)-[:R]->{1,}(a) WHERE a.k < 2 RETURN a.k AS k, p"
                .to_string(),
            "ShortestPath",
            false,
        ),
    ];
    for (text, op, must_spill) in &queries {
        assert!(plan_names(&e, text).iter().any(|n| n == op), "{text}: {op}");
        let t = std::time::Instant::now();
        let (base, in_memory) = run_mode(&e, &sink, text, Some(48 << 20), None);
        assert!(!base.is_empty(), "{text}");
        let (tiny, spilled) = run_mode(&e, &sink, text, Some(1), None);
        eprintln!(
            "SPILL {text}: {} rows, {spilled} spill bytes (quota 48 MiB: {in_memory}), {:?}",
            base.len(),
            t.elapsed()
        );
        assert!(
            !must_spill || spilled > 0,
            "{text}: the tiny quota wrote no spill file"
        );
        assert!(
            tiny == base,
            "{text}: tiny quota: {} rows, {} in memory",
            tiny.len(),
            base.len()
        );
        let (small, _) = run_mode(&e, &sink, text, None, Some(3 << 20));
        assert!(
            small == base,
            "{text}: small cap: {} rows, {} in memory",
            small.len(),
            base.len()
        );
    }
    // The single-source distances are the breadth-first ones.
    let dist = d.distances(0, false);
    let (r, _) = run_mode(&e, &sink, &queries[3].0, Some(1), None);
    for row in &r {
        let (Value::Int(k), Value::Path(p)) = (&row[0], &row[1]) else {
            panic!("{row:?}")
        };
        if *k != 0 {
            assert_eq!(dist[k], (p.len() / 2) as u64, "node {k}");
        }
    }
    assert_eq!(
        r.iter().filter(|row| row[0] != Value::Int(0)).count(),
        dist.len() - 1,
        "every reachable node"
    );
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{p:?}");
}

/// Two path patterns whose iterations read each other's variables (rmp #627),
/// one of which merges its matches: the matches wait on disk, their checks stay
/// within the memory, and the rows are those of the join written out.
#[test]
fn spilled_matches_are_checked_for_the_other_path_pattern() {
    let (_d, e, sink) = sunk(64 << 20);
    with_hubs(&e, 2_000);
    let text = "MATCH (a:S {k: 0})\
                (((x)-[:R]->(y) WHERE y.k <= d.k) | (x)-[:Q]->(y)){2}(b:S), \
                (c:S {k: 7})((u)-[:R]->(v) WHERE u.k < b.k){1}(d:S) \
                RETURN b.k AS b, d.k AS d ORDER BY b, d";
    let joined = "MATCH (a:S {k: 0})-[:R]->(m)-[:R]->(b:S), (c:S {k: 7})-[:R]->(d:S) \
                  WHERE m.k <= d.k AND b.k <= d.k AND c.k < b.k \
                  RETURN b.k AS b, d.k AS d ORDER BY b, d";
    let names = plan_names(&e, text);
    assert!(names.iter().any(|n| n == "PathCheck"), "{names:?}");
    let (want, _) = run_mode(&e, &sink, joined, Some(48 << 20), None);
    assert!(want.len() > 100, "{} rows", want.len());
    let (base, _) = run_mode(&e, &sink, text, Some(48 << 20), None);
    assert!(base == want, "{} rows of {}", base.len(), want.len());
    let (got, spilled) = run_mode(&e, &sink, text, Some(64 << 10), None);
    assert!(spilled > 0);
    assert!(got == want, "{} rows of {}", got.len(), want.len());
    let (got, _) = run_mode(&e, &sink, text, None, Some(4 << 20));
    assert!(got == want, "{} rows of {}", got.len(), want.len());
}

/// A quantified step does not follow the edges that an earlier step or edge
/// took (rmp #630): it gives only rows of the answer, where it used to give
/// each of its trails and a filter dropped them. The trails over 5 loops have 1
/// to 5 edges, 5 + 20 + 60 + 120 + 120 of them; one of `n` edges has `n` splits.
#[test]
fn a_quantified_step_does_not_follow_the_edges_already_taken() {
    let (_d, e) = db();
    let loops = ["(a)-[:R]->(a)"; 5].join(", ");
    rows(&e, &format!("INSERT (a), {loops}"));
    for (text, want, most) in [
        (
            "MATCH p = (a)-[e]->*()-[f]->+(a) RETURN p, e, f",
            1_305,
            1_305,
        ),
        // 5 x (4 + 12 + 24 + 24) rows; 325 when the step comes first.
        ("MATCH (a)-[e]->()-[f]->+(a) RETURN e, f", 320, 325),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
        assert_eq!(collect(&mut c, &mut tx).unwrap().len(), want, "{text}");
        let mut steps = Vec::new();
        let mut rest = vec![c.profile().unwrap()];
        while let Some(mut d) = rest.pop() {
            if d.name == "Repeat(Trail)" {
                steps.push(d.profile.unwrap().rows);
            }
            rest.append(&mut d.children);
        }
        assert!(!steps.is_empty(), "{text}");
        assert!(steps.iter().all(|n| *n <= most), "{text}: {steps:?} rows");
    }
}

/// The places where a path takes an operand of `|+|` are part of what goes to
/// disk (rmp #572, DECISION 5072): each edge is taken by the operand or not, so
/// a trail of one edge has two matches and one of two edges four.
#[test]
fn spilled_matches_keep_the_places_of_their_operands() {
    let (_d, e, sink) = sunk(64 << 20);
    with_hubs(&e, 2_000);
    let mut want: Vec<u64> = Vec::new();
    for t in dump(&e, "R").trails_from(0, false, 1, Some(2)) {
        want.extend(std::iter::repeat_n(*t.last().unwrap(), t.len() - 1));
    }
    want.sort_unstable();
    let text = "MATCH (a:S {k: 0})((-[:R]-> |+| -[:Q]->) | -[:R]->){1,2}(b:S) RETURN b";
    let (base, _) = run_mode(&e, &sink, text, Some(48 << 20), None);
    let mut got: Vec<u64> = (base.iter())
        .map(|r| match r[0] {
            Value::Node(id) => id,
            _ => panic!("{r:?}"),
        })
        .collect();
    got.sort_unstable();
    assert!(got == want, "{} rows of {}", got.len(), want.len());
    let (got, spilled) = run_mode(&e, &sink, text, Some(256 << 10), None);
    assert!(spilled > 0);
    assert!(got == base, "{} rows", got.len());
}

/// rmp #570: the path matcher, which runs the patterns that no other path
/// operator can, completes by writing spill files under the quota in use, under
/// a tiny one and with less of the cap free than the quota, with the rows of
/// its in-memory run in their order. The rows are those that the edges give:
/// the breadth-first distances and the trails.
#[test]
fn spilled_path_matches_return_the_in_memory_rows_in_order() {
    let (_d, e, sink) = sunk(64 << 20);
    with_hubs(&e, 2_000);
    let d = dump(&e, "R");
    let from1 = d.distances(1, false);
    let lengths: Vec<Vec<Value>> = (from1.iter().filter(|(k, _)| **k != 1))
        .map(|(k, l)| vec![Value::Int(*k), Value::Int(*l as i64)])
        .collect();
    let trails = |min| -> Vec<u64> {
        (d.trails_from(0, false, min, Some(2)).iter())
            .map(|p| *p.last().unwrap())
            .collect()
    };
    let nested = "((x)-[:R]->{1,2}(y))";
    let either = "((x)-[:R]->(y) | (x)-[:Q]->(y))";
    let shortest = |select: &str, group: &str| {
        format!(
            "MATCH REPEATABLE ELEMENTS p = {select} SHORTEST (a:S {{k: 1}}) {group}{{1,}} (b:S) \
             RETURN b.k AS k, PATH_LENGTH(p) AS l"
        )
    };
    for text in [
        shortest("ANY", nested),
        shortest("ALL", either),
        format!("MATCH (a:S {{k: 0}}) {nested}{{1,1}} (b:S) RETURN b"),
        // Two ways to match each path of one edge, of which one is kept.
        "MATCH (a:S {k: 0})-[:R]->{0,1}-[:R]->{0,1}(b:S) RETURN b".to_string(),
    ] {
        assert!(
            plan_names(&e, &text).iter().any(|n| n == "PathMatch"),
            "{text}"
        );
        let (base, _) = run_mode(&e, &sink, &text, Some(48 << 20), None);
        let mut got = base.clone();
        if text.contains("SHORTEST") {
            // `ALL SHORTEST` gives a node once for each of its paths, and the
            // closed paths of the first node have no distance.
            got.retain(|r| r[0] != Value::Int(1));
            got.sort_by_key(|r| match r[0] {
                Value::Int(k) => k,
                _ => panic!("{r:?}"),
            });
            got.dedup();
            assert!(got == lengths, "{text}: {} rows", got.len());
        } else {
            let mut ends: Vec<u64> = (got.iter())
                .map(|r| match r[0] {
                    Value::Node(id) => id,
                    _ => panic!("{r:?}"),
                })
                .collect();
            let mut want = trails(u64::from(!text.contains("{0,1}")));
            ends.sort_unstable();
            want.sort_unstable();
            assert!(ends == want, "{text}: {} rows", ends.len());
        }
        // A sixteenth of the cap, as in use, and then a sixteenth of that.
        for quota in [None, Some(256 << 10)] {
            let (got, spilled) = run_mode(&e, &sink, &text, quota, None);
            // The quota in use holds the matches of two edges.
            let holds = quota.is_none() && !text.contains("SHORTEST");
            assert_eq!(spilled == 0, holds, "{text} {quota:?}: {spilled} bytes");
            assert!(got == base, "{text} {quota:?}: {} rows", got.len());
        }
        // Less free than the quota in use and what the statement holds
        // besides it: the search writes out what it keeps when a growth that
        // it needs is refused. `ALL SHORTEST` has 4 554 rows, which take most
        // of 2 MiB by themselves.
        for free in if text.contains("ALL") { 3..=6 } else { 2..=6 } {
            let (got, _) = run_mode(&e, &sink, &text, None, Some(free << 20));
            assert!(got == base, "{text} {free} MiB: {} rows", got.len());
        }
    }
}

/// rmp #570: the states of a search under `REPEATABLE ELEMENTS` that hold the
/// values of a condition until a later node is bound can double with each
/// edge. A state that holds more than an earlier one is dropped since rmp #635,
/// so only the least quota still sends them to disk. The reference evaluator
/// drew the graph and the statement with `FILTER NULL` (rmp #594); without the
/// filter, the rows are those of the search alone under a larger cap.
#[test]
fn a_drawn_search_whose_states_hold_conditions_fits_in_four_mebibytes() {
    let search = "MATCH REPEATABLE ELEMENTS SHORTEST GROUP (q3 = -[]-) \
                  (<-[e10 WHERE (e10 = n12)]->+ (n12)){0,1}";
    let run = |cap: u64, text: &str, quota: Option<u64>| {
        let (_d, e, sink) = sunk(cap);
        rows(
            &e,
            "INSERT (n1 {uid: 1}), (n3 {uid: 3}), (n5 {uid: 5}), (n6 {uid: 6}), \
             (n3)-[:S {uid: 102}]->(n5), (n3)-[:R {uid: 103}]->(n5), (n5)-[:R {uid: 104}]->(n6), \
             (n1)-[:S {uid: 105}]->(n5), (n6)-[:S {uid: 106}]->(n5), (n5)-[:S {uid: 108}]->(n1)",
        );
        run_mode(&e, &sink, text, quota, None)
    };
    let (want, _) = run(64 << 20, &format!("{search} RETURN q3 AS c9"), None);
    assert_eq!(want.len(), 12);
    for (filter, want) in [("", &want[..]), ("FILTER NULL", &[])] {
        let text =
            format!("{search} RETURN q3 AS c9 INTERSECT ALL {search} {filter} RETURN q3 AS c9");
        let least = crate::storage::sort::MIN_MEMORY;
        assert!(run(4 << 20, &text, None).0 == want, "{filter}");
        let (got, spilled) = run(4 << 20, &text, Some(least));
        assert!(got == want, "{filter}: {} rows", got.len());
        assert!(spilled > 0, "{filter}");
    }
}

/// Runs `text` under the measured memory limit ([`bounded`]) with the
/// smallest operator quota; returns its number of rows, or `None` when the
/// memory refused, and the spill bytes it wrote.
fn spilled_within(
    e: &Engine,
    sink: &RecordingSink,
    name: &str,
    text: &str,
    params: &Params,
) -> (Option<usize>, u64) {
    *e.core().spill_quota_override.lock().unwrap() = Some(crate::storage::sort::MIN_MEMORY);
    let before = sink.snapshot();
    let r = bounded(e, name, text, params);
    *e.core().spill_quota_override.lock().unwrap() = None;
    let spilled = sink.snapshot().since(&before).counter(SPILL_BYTES);
    (r.ok(), spilled)
}

/// rmp #415: the rows of a shortest-path search come back from their spool
/// with the large values of the input row, which are charged decoded. The
/// list of 100 000 integers fits; decoding the one of 600 000 would take
/// more than the limit.
#[test]
fn path_rows_with_large_values_come_back_from_a_spill() {
    isolated(
        "query::exec::path_tests::path_rows_with_large_values_come_back_from_a_spill",
        || {
            let (_d, e, sink) = sunk(64 << 20);
            rows(
                &e,
                "INSERT (:Z {i: 0})-[:K]->(:Z {i: 1})-[:K]->(:Z {i: 2})-[:K]->(:Z {i: 3})",
            );
            let list = |n: i64| (0..n).map(|i| Value::Int(i % 100)).collect::<Vec<_>>();
            for selector in ["ANY", "ALL"] {
                let text = format!(
                    "MATCH (a:Z {{i: 0}}) LET x = $p || [a.i] \
                     MATCH p = {selector} SHORTEST (a)-[:K]->{{1,}}(b) \
                     RETURN x, PATH_LENGTH(p) AS n"
                );
                for n in [100_000, 600_000] {
                    let p = Params::from([("p".to_string(), Value::List(list(n).into()))]);
                    let name = format!("{selector} SHORTEST with a list of {n}");
                    let (r, spilled) = spilled_within(&e, &sink, &name, &text, &p);
                    if n > 100_000 {
                        continue;
                    }
                    assert_eq!(r, Some(3), "{name}");
                    // At least a byte an element in each of the three rows.
                    assert!(spilled > 300_000, "{name}: {spilled} spill bytes");
                    *e.core().spill_quota_override.lock().unwrap() =
                        Some(crate::storage::sort::MIN_MEMORY);
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let got = rows_in(&mut tx, &text, &p).unwrap();
                    tx.abort();
                    let mut want = list(n);
                    want.push(Value::Int(0));
                    let want = Value::List(want.into());
                    for (row, len) in got.iter().zip(1..) {
                        assert!(row[0] == want, "{name}: the list of row {len}");
                        assert_eq!(row[1], Value::Int(len), "{name}");
                    }
                }
            }
        },
    );
}

/// rmp #415: a depth-first frame of many iterations is written and read back
/// within the memory limit, and no iteration is lost. Node 0 has `n` edges
/// to a sink and one to each of two hubs with `n` edges to it: whichever hub
/// comes first, the frame of node 0 spills with iterations left.
#[test]
fn large_frames_come_back_from_a_spill() {
    isolated(
        "query::exec::path_tests::large_frames_come_back_from_a_spill",
        || {
            for n in [30_000i64, 100_000] {
                let (_d, e, sink) = sunk(64 << 20);
                rows(
                    &e,
                    "INSERT (:Z {i: 0})-[:K]->(:Z {i: 1}), (:Z {i: 2}), (:Y)",
                );
                let p = Params::from([(
                    "p".to_string(),
                    Value::List((0..n).map(Value::Int).collect()),
                )]);
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                rows_in(
                    &mut tx,
                    "MATCH (a:Z), (y:Y) FOR i IN $p INSERT (a)-[:K]->(y)",
                    &p,
                )
                .unwrap();
                tx.commit().unwrap();
                rows(&e, "MATCH (a:Z {i: 0}), (b:Z {i: 2}) INSERT (a)-[:K]->(b)");
                // The LET makes the group variable a list, which an
                // aggregate reads as one value (rmp #569).
                let text = "MATCH p = (a:Z {i: 0})-[r:K]->{1,2}(b) LET n = CARDINALITY(r) \
                            RETURN COUNT(*) AS c, SUM(PATH_LENGTH(p)) AS l, SUM(n) AS g";
                let name = format!("frames of {n} iterations");
                let (r, spilled) = spilled_within(&e, &sink, &name, text, &Params::new());
                if n > 30_000 {
                    continue;
                }
                assert_eq!(r, Some(1), "{name}");
                assert!(spilled > 0, "{name}: no spill file");
                let (got, _) = run_mode(
                    &e,
                    &sink,
                    text,
                    Some(crate::storage::sort::MIN_MEMORY),
                    None,
                );
                // n + 2 trails of one edge and n through each hub.
                let len = n + 2 + 2 * 2 * n;
                assert_eq!(
                    got,
                    vec![vec![
                        Value::Int(3 * n + 2),
                        Value::Int(len),
                        Value::Int(len)
                    ]]
                );
            }
        },
    );
}
