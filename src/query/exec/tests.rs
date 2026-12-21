//! Tests of the executor (rmp #45) and of the statements it runs.

pub(crate) mod support {
    //! Helpers shared by the engine tests.

    use crate::error::Error;
    use crate::query::binder::SessionCtx;
    use crate::query::exec::{Params, collect, run};
    use crate::storage::engine::Engine;
    use crate::test_support::OWNER;
    use crate::tx::{Isolation, Transaction};
    use crate::types::Value;

    /// The default session of the tests.
    pub(crate) fn session() -> SessionCtx {
        SessionCtx::new(OWNER)
    }

    /// Runs `text` in `tx` with `params` and returns its rows.
    pub(crate) fn rows_in(
        tx: &mut Transaction,
        text: &str,
        params: &Params,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let mut c = run(text, tx, &session(), params)?;
        collect(&mut c, tx)
    }

    /// Runs `text` in a transaction of its own, committed, and returns its
    /// rows.
    pub(crate) fn rows(e: &Engine, text: &str) -> Vec<Vec<Value>> {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let r =
            rows_in(&mut tx, text, &Params::new()).unwrap_or_else(|err| panic!("{text}: {err}"));
        tx.commit().unwrap();
        r
    }

    /// The error of `text`, run in a transaction of its own.
    pub(crate) fn error(e: &Engine, text: &str) -> Error {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        match rows_in(&mut tx, text, &Params::new()) {
            Ok(r) => panic!("{text}: expected an error, got {r:?}"),
            Err(err) => err,
        }
    }
}

use support::*;

use crate::tx::tests::db;
use crate::types::Value;

#[test]
fn smoke_insert_match_return() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:P {name: 'a', age: 30})-[:K {w: 1}]->(:P {name: 'b', age: 40})",
    );
    let r = rows(
        &e,
        "MATCH (a:P)-[k:K]->(b:P) RETURN a.name AS x, b.age AS y, k.w AS w",
    );
    assert_eq!(
        r,
        vec![vec![Value::string("a"), Value::Int(40), Value::Int(1)]]
    );
    let r = rows(&e, "MATCH (n:P) RETURN count(*) AS c, sum(n.age) AS s");
    assert_eq!(r, vec![vec![Value::Int(2), Value::Int(70)]]);
    let r = rows(&e, "MATCH (n:P) RETURN n.name AS n ORDER BY n DESC");
    assert_eq!(r, vec![vec![Value::string("b")], vec![Value::string("a")]]);
    let r = rows(
        &e,
        "MATCH (n:P) WHERE n.age > 35 SET n.age = n.age + 1 RETURN n.age AS a",
    );
    assert_eq!(r, vec![vec![Value::Int(41)]]);
    let r = rows(
        &e,
        "MATCH (n:P) OPTIONAL MATCH (n)-[:K]->(m) RETURN n.name AS a, m.name AS b ORDER BY a",
    );
    assert_eq!(
        r,
        vec![
            vec![Value::string("a"), Value::string("b")],
            vec![Value::string("b"), Value::Null]
        ]
    );
    let r = rows(
        &e,
        "MATCH (n:P) WHERE EXISTS { (n)-[:K]->() } RETURN n.name AS a",
    );
    assert_eq!(r, vec![vec![Value::string("a")]]);
    assert_eq!(error(&e, "MATCH (n) RETURN m").code(), "42002");
}

mod reference {
    //! The reference evaluator of rmp #45: a brute-force evaluator over a
    //! dump of the snapshot, the oracle for seeded random queries. It
    //! shares no code with the engine: it enumerates every binding of a
    //! generated pattern and applies its own three-valued logic over
    //! integer properties.

    use std::collections::BTreeMap;

    use rand::RngExt;
    use rand::rngs::ChaCha8Rng;

    use super::support::rows_in;
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::query::exec::Params;
    use crate::storage::engine::Engine;
    use crate::storage::graph::{decode_edge, element_of};
    use crate::test_support::lpg_test;
    use crate::tx::Isolation;
    use crate::tx::tests::db;
    use crate::types::{Value, record, total_cmp};

    #[derive(Debug, Clone)]
    struct DNode {
        id: u64,
        labels: Vec<String>,
        p: Option<i64>,
        q: Option<i64>,
    }

    #[derive(Debug, Clone)]
    struct DEdge {
        src: u64,
        dst: u64,
        ty: String,
        w: Option<i64>,
    }

    /// The nodes and edges of the default graph, read from its trees.
    fn dump(e: &Engine) -> (Vec<DNode>, Vec<DEdge>) {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let name = |t: u64| e.token_name(t).unwrap().1;
        let prop = |ps: &[(u64, Value)], n: &str| {
            ps.iter()
                .find(|(k, _)| name(*k) == n)
                .and_then(|(_, v)| match v {
                    Value::Int(i) => Some(*i),
                    _ => None,
                })
        };
        let mut raw = Vec::new();
        tx.scan_prefix(g.nodes, b"", |k, v| {
            raw.push((element_of(k).unwrap(), record::decode(v).unwrap()));
            true
        })
        .unwrap();
        let nodes = raw
            .into_iter()
            .map(|(id, (labels, props))| DNode {
                id,
                labels: labels.into_iter().map(name).collect(),
                p: prop(&props, "p"),
                q: prop(&props, "q"),
            })
            .collect();
        let mut raw = Vec::new();
        tx.scan_prefix(g.edges, b"", |k, v| {
            raw.push((element_of(k).unwrap(), decode_edge(v).unwrap()));
            true
        })
        .unwrap();
        let edges = raw
            .into_iter()
            .map(|(_, r)| DEdge {
                src: r.src,
                dst: r.dst,
                ty: name(r.ty),
                w: prop(&r.props, "w"),
            })
            .collect();
        (nodes, edges)
    }

    #[derive(Debug, Clone, Copy)]
    enum Col {
        Node(usize, bool),
        Edge(usize),
        Opt,
    }

    #[derive(Debug, Clone)]
    enum Pred {
        Cmp(usize, bool, u8, i64),
        Null(usize, bool),
        Not(Box<Pred>),
        And(Box<Pred>, Box<Pred>),
        Or(Box<Pred>, Box<Pred>),
    }

    #[derive(Debug, Clone, Copy)]
    enum Agg {
        CountStar,
        Count(Col),
        Sum(Col),
        Min(Col),
        Max(Col),
    }

    #[derive(Debug, Clone)]
    struct Query {
        labels: Vec<Option<&'static str>>,
        specs: Vec<Option<i64>>,
        types: Vec<Option<&'static str>>,
        pred: Option<Pred>,
        optional: Option<(usize, Option<&'static str>)>,
        cols: Vec<Col>,
        distinct: bool,
        order: bool,
        group: Option<(Option<Col>, Vec<Agg>)>,
    }

    fn col_text(c: Col) -> String {
        match c {
            Col::Node(i, p) => format!("n{i}.{}", if p { "p" } else { "q" }),
            Col::Edge(i) => format!("e{i}.w"),
            Col::Opt => "x.q".into(),
        }
    }

    fn pred_text(p: &Pred) -> String {
        match p {
            Pred::Cmp(n, pp, op, c) => format!(
                "n{n}.{} {} {c}",
                if *pp { "p" } else { "q" },
                ["<", "=", ">=", "<>"][*op as usize]
            ),
            Pred::Null(n, pp) => format!("n{n}.{} IS NULL", if *pp { "p" } else { "q" }),
            Pred::Not(x) => format!("NOT ({})", pred_text(x)),
            Pred::And(a, b) => format!("({}) AND ({})", pred_text(a), pred_text(b)),
            Pred::Or(a, b) => format!("({}) OR ({})", pred_text(a), pred_text(b)),
        }
    }

    impl Query {
        fn text(&self) -> String {
            let mut s = String::from("MATCH ");
            for i in 0..self.labels.len() {
                if i > 0 {
                    s.push_str(&format!(
                        "-[e{}{}]->",
                        i - 1,
                        self.types[i - 1].map_or(String::new(), |t| format!(":{t}"))
                    ));
                }
                s.push_str(&format!(
                    "(n{i}{}{})",
                    self.labels[i].map_or(String::new(), |l| format!(":{l}")),
                    self.specs[i].map_or(String::new(), |v| format!(" {{p: {v}}}"))
                ));
            }
            if let Some(p) = &self.pred {
                s.push_str(&format!(" WHERE {}", pred_text(p)));
            }
            if let Some((n, t)) = self.optional {
                s.push_str(&format!(
                    " OPTIONAL MATCH (n{n})-[o{}]->(x)",
                    t.map_or(String::new(), |t| format!(":{t}"))
                ));
            }
            match &self.group {
                Some((key, aggs)) => {
                    let mut items = Vec::new();
                    if let Some(k) = key {
                        items.push(format!("{} AS k", col_text(*k)));
                    }
                    for (i, a) in aggs.iter().enumerate() {
                        items.push(match a {
                            Agg::CountStar => format!("count(*) AS c{i}"),
                            Agg::Count(c) => format!("count({}) AS c{i}", col_text(*c)),
                            Agg::Sum(c) => format!("sum({}) AS c{i}", col_text(*c)),
                            Agg::Min(c) => format!("min({}) AS c{i}", col_text(*c)),
                            Agg::Max(c) => format!("max({}) AS c{i}", col_text(*c)),
                        });
                    }
                    s.push_str(&format!(" RETURN {}", items.join(", ")));
                }
                None => {
                    let items: Vec<String> = self
                        .cols
                        .iter()
                        .enumerate()
                        .map(|(i, c)| format!("{} AS c{i}", col_text(*c)))
                        .collect();
                    s.push_str(&format!(
                        " RETURN {}{}",
                        if self.distinct { "DISTINCT " } else { "" },
                        items.join(", ")
                    ));
                    if self.order {
                        s.push_str(" ORDER BY c0");
                    }
                }
            }
            s
        }
    }

    fn gen_pred(rng: &mut ChaCha8Rng, n: usize, depth: u32) -> Pred {
        match if depth == 0 {
            0
        } else {
            rng.random_range(0..5)
        } {
            0 | 1 => Pred::Cmp(
                rng.random_range(0..n),
                rng.random_bool(0.5),
                rng.random_range(0..4),
                rng.random_range(0..6),
            ),
            2 => Pred::Null(rng.random_range(0..n), rng.random_bool(0.5)),
            3 => Pred::Not(Box::new(gen_pred(rng, n, depth - 1))),
            _ => {
                let (a, b) = (gen_pred(rng, n, depth - 1), gen_pred(rng, n, depth - 1));
                if rng.random_bool(0.5) {
                    Pred::And(Box::new(a), Box::new(b))
                } else {
                    Pred::Or(Box::new(a), Box::new(b))
                }
            }
        }
    }

    fn gen_query(rng: &mut ChaCha8Rng) -> Query {
        let n = rng.random_range(1..=3);
        let label = |rng: &mut ChaCha8Rng| [None, Some("A"), Some("B")][rng.random_range(0..3)];
        let ty = |rng: &mut ChaCha8Rng| [None, Some("T"), Some("U")][rng.random_range(0..3)];
        let optional = rng
            .random_bool(0.25)
            .then(|| (rng.random_range(0..n), ty(rng)));
        let col = |rng: &mut ChaCha8Rng| match rng.random_range(0..6) {
            0 if n > 1 => Col::Edge(rng.random_range(0..n - 1)),
            1 if optional.is_some() => Col::Opt,
            _ => Col::Node(rng.random_range(0..n), rng.random_bool(0.5)),
        };
        let group = rng.random_bool(0.3).then(|| {
            let key = rng.random_bool(0.6).then(|| col(rng));
            let aggs = (0..rng.random_range(1..=3))
                .map(|_| match rng.random_range(0..5) {
                    0 => Agg::CountStar,
                    1 => Agg::Count(col(rng)),
                    2 => Agg::Sum(col(rng)),
                    3 => Agg::Min(col(rng)),
                    _ => Agg::Max(col(rng)),
                })
                .collect();
            (key, aggs)
        });
        Query {
            labels: (0..n).map(|_| label(rng)).collect(),
            specs: (0..n)
                .map(|_| rng.random_bool(0.2).then(|| rng.random_range(0..5)))
                .collect(),
            types: (0..n.saturating_sub(1)).map(|_| ty(rng)).collect(),
            pred: rng.random_bool(0.6).then(|| gen_pred(rng, n, 2)),
            optional,
            cols: (0..rng.random_range(1..=3)).map(|_| col(rng)).collect(),
            distinct: rng.random_bool(0.3),
            order: rng.random_bool(0.3),
            group,
        }
    }

    /// A binding: node indexes, edge indexes, and the optional neighbour.
    struct Binding {
        nodes: Vec<usize>,
        edges: Vec<usize>,
        opt: Option<usize>,
    }

    fn eval3(p: &Pred, b: &Binding, ns: &[DNode]) -> Option<bool> {
        let get = |n: usize, pp: bool| {
            let d = &ns[b.nodes[n]];
            if pp { d.p } else { d.q }
        };
        match p {
            Pred::Cmp(n, pp, op, c) => get(*n, *pp).map(|v| match op {
                0 => v < *c,
                1 => v == *c,
                2 => v >= *c,
                _ => v != *c,
            }),
            Pred::Null(n, pp) => Some(get(*n, *pp).is_none()),
            Pred::Not(x) => eval3(x, b, ns).map(|v| !v),
            Pred::And(x, y) => match (eval3(x, b, ns), eval3(y, b, ns)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Pred::Or(x, y) => match (eval3(x, b, ns), eval3(y, b, ns)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
        }
    }

    fn value(c: Col, b: &Binding, ns: &[DNode], es: &[DEdge]) -> Option<i64> {
        match c {
            Col::Node(n, p) => {
                let d = &ns[b.nodes[n]];
                if p { d.p } else { d.q }
            }
            Col::Edge(i) => es[b.edges[i]].w,
            Col::Opt => b.opt.and_then(|o| ns[o].q),
        }
    }

    fn v(x: Option<i64>) -> Value {
        x.map_or(Value::Null, Value::Int)
    }

    /// Every result row of `q`, by enumeration.
    fn oracle(q: &Query, ns: &[DNode], es: &[DEdge]) -> Vec<Vec<Value>> {
        let n = q.labels.len();
        let node_ok = |i: usize, d: &DNode| {
            q.labels[i].is_none_or(|l| d.labels.iter().any(|x| x == l))
                && q.specs[i].is_none_or(|c| d.p == Some(c))
        };
        let mut bindings = Vec::new();
        fn walk(
            q: &Query,
            ns: &[DNode],
            es: &[DEdge],
            node_ok: &dyn Fn(usize, &DNode) -> bool,
            cur: &mut Binding,
            out: &mut Vec<Binding>,
        ) {
            let i = cur.nodes.len();
            if i == q.labels.len() {
                out.push(Binding {
                    nodes: cur.nodes.clone(),
                    edges: cur.edges.clone(),
                    opt: None,
                });
                return;
            }
            if i == 0 {
                for (k, d) in ns.iter().enumerate() {
                    if node_ok(0, d) {
                        cur.nodes.push(k);
                        walk(q, ns, es, node_ok, cur, out);
                        cur.nodes.pop();
                    }
                }
                return;
            }
            let from = ns[cur.nodes[i - 1]].id;
            for (ei, e) in es.iter().enumerate() {
                if e.src != from
                    || cur.edges.contains(&ei)
                    || q.types[i - 1].is_some_and(|t| t != e.ty)
                {
                    continue;
                }
                let Some(k) = ns.iter().position(|d| d.id == e.dst) else {
                    continue;
                };
                if !node_ok(i, &ns[k]) {
                    continue;
                }
                cur.nodes.push(k);
                cur.edges.push(ei);
                walk(q, ns, es, node_ok, cur, out);
                cur.nodes.pop();
                cur.edges.pop();
            }
        }
        let mut cur = Binding {
            nodes: Vec::new(),
            edges: Vec::new(),
            opt: None,
        };
        walk(q, ns, es, &node_ok, &mut cur, &mut bindings);
        let _ = n;
        bindings.retain(|b| {
            q.pred
                .as_ref()
                .is_none_or(|p| eval3(p, b, ns) == Some(true))
        });
        if let Some((at, ty)) = q.optional {
            let mut out = Vec::new();
            for b in bindings {
                let from = ns[b.nodes[at]].id;
                let hits: Vec<usize> = es
                    .iter()
                    .filter(|e| e.src == from && ty.is_none_or(|t| t == e.ty))
                    .filter_map(|e| ns.iter().position(|d| d.id == e.dst))
                    .collect();
                if hits.is_empty() {
                    out.push(b);
                } else {
                    for h in hits {
                        out.push(Binding {
                            nodes: b.nodes.clone(),
                            edges: b.edges.clone(),
                            opt: Some(h),
                        });
                    }
                }
            }
            bindings = out;
        }
        match &q.group {
            None => {
                let mut rows: Vec<Vec<Value>> = bindings
                    .iter()
                    .map(|b| q.cols.iter().map(|c| v(value(*c, b, ns, es))).collect())
                    .collect();
                if q.distinct {
                    rows = sorted(rows);
                    rows.dedup();
                }
                rows
            }
            Some((key, aggs)) => {
                let mut groups: BTreeMap<Option<i64>, Vec<&Binding>> = BTreeMap::new();
                for b in &bindings {
                    groups
                        .entry(key.and_then(|k| value(k, b, ns, es)))
                        .or_default()
                        .push(b);
                }
                if groups.is_empty() && key.is_none() {
                    groups.insert(None, Vec::new());
                }
                groups
                    .into_iter()
                    .map(|(k, bs)| {
                        let mut row = Vec::new();
                        if key.is_some() {
                            row.push(v(k));
                        }
                        for a in aggs {
                            let vals = |c: Col| -> Vec<i64> {
                                bs.iter().filter_map(|b| value(c, b, ns, es)).collect()
                            };
                            row.push(match a {
                                Agg::CountStar => Value::Int(bs.len() as i64),
                                Agg::Count(c) => Value::Int(vals(*c).len() as i64),
                                Agg::Sum(c) => {
                                    let xs = vals(*c);
                                    if xs.is_empty() {
                                        Value::Null
                                    } else {
                                        Value::Int(xs.iter().sum())
                                    }
                                }
                                Agg::Min(c) => v(vals(*c).into_iter().min()),
                                Agg::Max(c) => v(vals(*c).into_iter().max()),
                            });
                        }
                        row
                    })
                    .collect()
            }
        }
    }

    fn sorted(mut r: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
        r.sort_by(|a, b| {
            for (x, y) in a.iter().zip(b) {
                let o = total_cmp(x, y);
                if o.is_ne() {
                    return o;
                }
            }
            a.len().cmp(&b.len())
        });
        r
    }

    /// A seeded random graph of integer properties.
    fn graph(e: &Engine, rng: &mut ChaCha8Rng) {
        let n = rng.random_range(8..16);
        let mut text = String::from("INSERT ");
        let prop = |rng: &mut ChaCha8Rng, name: &str| {
            if rng.random_range(0..4) == 0 {
                String::new()
            } else {
                format!("{name}: {}", rng.random_range(0..5))
            }
        };
        for i in 0..n {
            let labels = ["", ":A", ":B", ":A&B"][rng.random_range(0..4)];
            let props: Vec<String> = [prop(rng, "p"), prop(rng, "q")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            if i > 0 {
                text.push_str(", ");
            }
            let props = if props.is_empty() {
                String::new()
            } else {
                format!(" {{{}}}", props.join(", "))
            };
            text.push_str(&format!("(n{i}{labels}{props})"));
        }
        for _ in 0..rng.random_range(n..2 * n) {
            let (a, b) = (rng.random_range(0..n), rng.random_range(0..n));
            let ty = if rng.random_bool(0.5) { "T" } else { "U" };
            let w = prop(rng, "w");
            let w = if w.is_empty() { w } else { format!(" {{{w}}}") };
            text.push_str(&format!(", (n{a})-[:{ty}{w}]->(n{b})"));
        }
        super::support::rows(e, &text);
    }

    lpg_test! {
        /// rmp #45: for 5 000 seeded queries over seeded graphs, the results
        /// equal the reference evaluator's.
        fn five_thousand_seeded_queries_equal_the_reference_evaluator(ctx) {
            let s = ctx.seed_text();
            let mut rng = ctx.stream("queries");
            let mut checked = 0;
            let mut nonempty = 0;
            for _ in 0..5 {
                let (_d, e) = db();
                graph(&e, &mut rng);
                let (ns, es) = dump(&e);
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                for _ in 0..1000 {
                    let q = gen_query(&mut rng);
                    let text = q.text();
                    let got = rows_in(&mut tx, &text, &Params::new())
                        .unwrap_or_else(|err| panic!("seed {s}: {text}: {err}"));
                    if q.order && q.group.is_none() {
                        for w in got.windows(2) {
                            assert!(
                                crate::query::expr::sort_cmp(&w[0][0], &w[1][0], false).is_le(),
                                "seed {s}: {text}: not sorted"
                            );
                        }
                    }
                    let want = oracle(&q, &ns, &es);
                    assert_eq!(sorted(got.clone()), sorted(want), "seed {s}: {text}");
                    nonempty += usize::from(!got.is_empty());
                    checked += 1;
                }
                tx.commit().unwrap();
            }
            assert_eq!(checked, 5000);
            // The generated queries are not vacuous.
            assert!(nonempty > 2500, "{nonempty} non-empty results");
        }
    }
}

mod execution {
    //! Streaming, one thread, PROFILE and memory (rmp #45).

    use super::support::{rows, session};
    use crate::catalog::TokenKind;
    use crate::query::exec::{BATCH, Params, collect, profile, run};
    use crate::tx::Isolation;
    use crate::tx::tests::{db, db_with_cap};
    use crate::types::Value;

    fn insert_nodes(e: &crate::storage::engine::Engine, n: usize, label: &str) {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
        let l = e.token(TokenKind::Label, label).unwrap();
        let k = e.token(TokenKind::PropertyKey, "k").unwrap();
        for i in 0..n {
            tx.create_node(&g, &[l], &[(k, Value::Int(i as i64))])
                .unwrap();
        }
        tx.commit().unwrap();
    }

    /// FR-API-010: a scan reads in chunks of one batch, so the first batch
    /// of a 3 000-node scan comes after the scan produced 1 024 rows; and
    /// a query of 1 000 000 rows returns its first batch after each of its
    /// scans produced at most 1 024 rows.
    #[test]
    fn the_first_batch_comes_after_at_most_one_batch_of_scanned_rows() {
        let (_d, e) = db();
        insert_nodes(&e, 3000, "N");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run("MATCH (a) RETURN a", &mut tx, &session(), &Params::new()).unwrap();
        let b = c.next_batch(&mut tx).unwrap().unwrap();
        assert_eq!(b.len(), BATCH);
        assert_eq!(c.scan_rows(), BATCH as u64);
        assert_eq!(collect(&mut c, &mut tx).unwrap().len(), 3000 - BATCH);
        drop(tx);

        let (_d, e) = db();
        insert_nodes(&e, 1000, "N");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(
            "MATCH (a), (b) RETURN a, b",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        let first = c.next_batch(&mut tx).unwrap().unwrap();
        assert_eq!(first.len(), BATCH);
        // The left scan ran once (1 000 rows) and the right scan twice
        // (1 000 rows each): every scan run produced at most 1 024 rows, and
        // 3 000 rows of 1 000 000 were produced before the first batch.
        assert_eq!(c.scan_rows(), 3000);
        let mut total = first.len();
        while let Some(b) = c.next_batch(&mut tx).unwrap() {
            assert!(b.len() <= BATCH);
            total += b.len();
        }
        assert_eq!(total, 1_000_000);
    }

    /// NFR-PERF-007: across 1 000 batches, the number of operators running
    /// at once never exceeds 1.
    #[test]
    fn across_a_thousand_batches_at_most_one_operator_runs_at_once() {
        let (_d, e) = db();
        insert_nodes(&e, 1013, "N");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(
            "MATCH (a), (b) RETURN a, b",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        let mut batches = 0;
        while let Some(_b) = c.next_batch(&mut tx).unwrap() {
            batches += 1;
            assert_eq!(c.max_running(), Some(1));
        }
        assert!(batches >= 1000, "{batches}");
        assert_eq!(c.max_running(), Some(1));
    }

    /// FR-OBS-006: profiling a query that returns 10 rows returns the rows
    /// and a final operator reporting 10 rows; each operator's entries read
    /// equals the transaction layer's independent count.
    #[test]
    fn profile_reports_rows_and_entries_read_per_operator() {
        let (_d, e) = db();
        let mut text = String::from("INSERT ");
        for i in 0..10 {
            if i > 0 {
                text.push_str(", ");
            }
            text.push_str(&format!("(:P {{v: {i}}})-[:K]->(:Q {{w: {}}})", i * 10));
        }
        text.push_str(", (:Q {w: -1})");
        rows(&e, &text);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(
            "MATCH (p:P)-[:K]->(q) WHERE q.w >= 0 RETURN p.v AS v, q.w AS w",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        let r = collect(&mut c, &mut tx).unwrap();
        assert_eq!(r.len(), 10);
        let d = c.profile().unwrap();
        assert_eq!(d.name, "ProduceResults");
        assert_eq!(d.profile.unwrap().rows, 10);
        let mut all = Vec::new();
        fn walk<'a>(
            d: &'a crate::query::plan::Description,
            out: &mut Vec<&'a crate::query::plan::Description>,
        ) {
            out.push(d);
            for c in &d.children {
                walk(c, out);
            }
        }
        walk(&d, &mut all);
        let mut total = 0;
        for n in &all {
            let p = n.profile.unwrap();
            assert_eq!(p.entries_read, p.tx_entries, "{} {}", n.name, n.details);
            total += p.entries_read;
        }
        // 21 node records and 10 edges were read at least once.
        assert!(total >= 31, "{total}");
        assert!(
            all.iter()
                .any(|n| n.name.starts_with("Expand") && n.profile.unwrap().entries_read >= 10)
        );
        // A normal plan holds no decorator: run returns no profile.
        let mut c = run("MATCH (p:P) RETURN p", &mut tx, &session(), &Params::new()).unwrap();
        collect(&mut c, &mut tx).unwrap();
        assert!(c.profile().is_none());
    }

    /// FR-LIM-003, FR-LIM-008 (rmp #89, #90): a sort and an aggregation
    /// over an input larger than the memory cap spill to disk instead of
    /// failing, return every row, never take the accountant past the cap,
    /// and leave no spill file.
    #[test]
    fn a_sort_and_an_aggregation_beyond_the_cap_spill_and_succeed() {
        const CAP: u64 = 8 << 20;
        for text in [
            "MATCH (a), (b) RETURN a, b ORDER BY a",
            "MATCH (a), (b) RETURN a, b, count(*) AS c",
        ] {
            let (_d, e) = db_with_cap(CAP);
            insert_nodes(&e, 400, "N");
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
            let r = collect(&mut c, &mut tx).unwrap_or_else(|err| panic!("{text}: {err}"));
            drop(c);
            assert_eq!(r.len(), 160_000, "{text}");
            if text.contains("ORDER BY") {
                assert!(
                    r.windows(2)
                        .all(|w| crate::query::expr::sort_cmp(&w[0][0], &w[1][0], false).is_le()),
                    "{text}: sorted"
                );
            } else {
                assert!(r.iter().all(|row| row[2] == Value::Int(1)), "{text}");
            }
            tx.commit().unwrap();
            let acc = &e.core().accountant;
            assert!(
                acc.peak() <= acc.cap(),
                "{text}: peak {} cap {}",
                acc.peak(),
                acc.cap()
            );
            let core = e.core();
            let tmp = core
                .storage
                .list(&core.location.join(crate::storage::spill::TMP))
                .unwrap();
            assert!(tmp.is_empty(), "{text}: {tmp:?}");
        }
    }
}

mod catalog {
    //! Catalog statements, multi-graph queries and closed graph types
    //! (rmp #46).

    use super::support::{error, rows, rows_in, session};
    use crate::catalog::{Kind, ROOT};
    use crate::error::Error;
    use crate::query::exec::{Params, run};
    use crate::test_support::OWNER;
    use crate::tx::Isolation;
    use crate::tx::tests::{db, reopen};
    use crate::types::Value;

    /// FR-GQL-004: a closed graph type rejects an inserted node whose label
    /// it does not allow, and the same statement succeeds on an open graph;
    /// the open graph runs the check 0 times.
    #[test]
    fn a_closed_graph_type_rejects_what_it_does_not_describe() {
        let (_d, e) = db();
        rows(
            &e,
            "CREATE GRAPH c { (:Person {name STRING, age INT})-[:Knows {since INT}]->(:Person) }",
        );
        let err = error(&e, "USE c INSERT (:Robot {name: 'r'})");
        assert_eq!(err.code(), "G2000", "{err}");
        // An undeclared property, a wrong property type, an edge type not
        // declared.
        assert_eq!(
            error(&e, "USE c INSERT (:Person {nick: 'x'})").code(),
            "G2000"
        );
        assert_eq!(
            error(&e, "USE c INSERT (:Person {age: 'x'})").code(),
            "G2000"
        );
        assert_eq!(
            error(&e, "USE c INSERT (:Person)-[:Likes]->(:Person)").code(),
            "G2000"
        );
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut cur = run(
            "USE c INSERT (:Person {name: 'a', age: 3})-[:Knows {since: 1}]->(:Person)",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        crate::query::exec::collect(&mut cur, &mut tx).unwrap();
        assert_eq!(cur.type_checks(), 1);
        let mut cur = run(
            "USE lpg INSERT (:Robot {name: 'r'})",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        crate::query::exec::collect(&mut cur, &mut tx).unwrap();
        assert_eq!(cur.type_checks(), 0);
        tx.commit().unwrap();
        assert_eq!(
            rows(&e, "USE c MATCH (p:Person) RETURN count(*) AS n"),
            vec![vec![Value::Int(2)]]
        );
        assert_eq!(
            rows(&e, "MATCH (r:Robot) RETURN r.name AS n"),
            vec![vec![Value::string("r")]]
        );
    }

    /// A failed closed-type check leaves none of the statement's writes.
    #[test]
    fn a_failed_closed_type_check_leaves_none_of_the_statement_writes() {
        let (_d, e) = db();
        rows(&e, "CREATE GRAPH c { (:Person {name STRING}) }");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let err = rows_in(
            &mut tx,
            "USE c INSERT (:Person {name: 'ok'}), (:Person {name: 'ok2'}), (:Robot)",
            &Params::new(),
        )
        .unwrap_err();
        assert_eq!(err.code(), "G2000");
        assert!(tx.check_active().is_err());
        drop(tx);
        assert_eq!(
            rows(&e, "USE c MATCH (p) RETURN count(*) AS n"),
            vec![vec![Value::Int(0)]]
        );
    }

    /// FR-CAT-004: a transaction that creates a graph and inserts nodes
    /// into it, then rolls back, leaves neither.
    #[test]
    fn a_rolled_back_transaction_leaves_neither_the_graph_nor_its_nodes() {
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, "CREATE GRAPH g ANY", &Params::new()).unwrap();
        rows_in(
            &mut tx,
            "USE g INSERT (:N {x: 1}), (:N {x: 2})",
            &Params::new(),
        )
        .unwrap();
        assert_eq!(
            rows_in(
                &mut tx,
                "USE g MATCH (n:N) RETURN count(*) AS c",
                &Params::new()
            )
            .unwrap(),
            vec![vec![Value::Int(2)]]
        );
        tx.abort();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert!(tx.resolve(&["public", "g"]).unwrap().is_none());
        drop(tx);
        assert_eq!(error(&e, "USE g MATCH (n) RETURN n").code(), "42002");
        assert_eq!(
            rows(&e, "MATCH (n:N) RETURN count(*) AS c"),
            vec![vec![Value::Int(0)]]
        );
    }

    /// FR-CAT-003: one query reads two graphs and its result combines both.
    #[test]
    fn one_query_reads_two_graphs() {
        let (_d, e) = db();
        rows(&e, "CREATE GRAPH g2 ANY");
        rows(&e, "INSERT (:A {x: 1}), (:A {x: 2})");
        rows(&e, "USE g2 INSERT (:B {y: 10})");
        let mut r = rows(
            &e,
            "USE lpg MATCH (a:A) USE g2 MATCH (b:B) RETURN a.x AS x, b.y AS y",
        );
        r.sort_by(|p, q| crate::types::total_cmp(&p[0], &q[0]));
        assert_eq!(
            r,
            vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(10)]
            ]
        );
    }

    /// FR-CAT-001 (statement part): a directory (through the API), a schema
    /// in it, a graph type and two graphs created in one transaction are
    /// present after reopen, owned by the session's principal.
    #[test]
    fn catalog_objects_created_in_one_transaction_survive_reopen() {
        let (d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.create_directory(ROOT, "dir", OWNER).unwrap();
        for text in [
            "CREATE SCHEMA /dir/s",
            "CREATE GRAPH TYPE /dir/s/t { (:A {p STRING}) }",
            "CREATE GRAPH /dir/s/g1 TYPED /dir/s/t",
            "CREATE GRAPH /dir/s/g2 ANY",
            "USE /dir/s/g1 INSERT (:A {p: 'x'})",
        ] {
            rows_in(&mut tx, text, &Params::new()).unwrap_or_else(|err| panic!("{text}: {err}"));
        }
        tx.commit().unwrap();
        drop(e);
        let e = reopen(d.path());
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for (path, kind) in [
            (&["dir"][..], Kind::Directory),
            (&["dir", "s"][..], Kind::Schema),
            (&["dir", "s", "t"][..], Kind::GraphType),
            (&["dir", "s", "g1"][..], Kind::Graph),
            (&["dir", "s", "g2"][..], Kind::Graph),
        ] {
            let o = tx
                .resolve(path)
                .unwrap()
                .unwrap_or_else(|| panic!("{path:?}"));
            assert_eq!(o.kind, kind);
            assert_eq!(o.owner, OWNER);
        }
        drop(tx);
        assert_eq!(
            rows(&e, "USE /dir/s/g1 MATCH (a:A) RETURN a.p AS p"),
            vec![vec![Value::string("x")]]
        );
        // The type is closed after reopen too.
        assert_eq!(error(&e, "USE /dir/s/g1 INSERT (:B)").code(), "G2000");
    }

    #[test]
    fn drop_statements_and_their_errors() {
        let (_d, e) = db();
        rows(&e, "CREATE SCHEMA /s");
        rows(&e, "CREATE GRAPH /s/g { (:A) }");
        // A catalog-modifying statement that fails with 42N11, 42002 or
        // G1000 reports 42000 with that error as its cause (opengql/tck
        // `Create1.feature`, `drop1.feature`; DECISION 386 on rmp #52).
        let caused = |text: &str, cause: &str| {
            let err = error(&e, text);
            assert_eq!(err.code(), "42000", "{text}");
            assert_eq!(err.cause().map(Error::code), Some(cause), "{text}");
        };
        caused("CREATE GRAPH /s/g ANY", "42N11");
        caused("CREATE SCHEMA /s", "42N11");
        rows(&e, "CREATE OR REPLACE GRAPH /s/g ANY");
        caused("DROP SCHEMA /s", "G1000");
        caused("CREATE SCHEMA /s/g", "42002");
        caused("DROP SCHEMA /s/g", "42002");
        rows(&e, "DROP GRAPH /s/g");
        rows(&e, "DROP SCHEMA /s");
        caused("DROP GRAPH /s/g", "42002");
        caused("DROP SCHEMA /s", "42002");
        rows(&e, "CREATE GRAPH TYPE t { (:A) }");
        rows(&e, "CREATE GRAPH h TYPED t");
        caused("DROP GRAPH TYPE t", "G1000");
        rows(&e, "CREATE GRAPH TYPE t2 COPY OF t");
        rows(&e, "CREATE GRAPH h2 TYPED t2");
        assert_eq!(error(&e, "USE h2 INSERT (:B)").code(), "G2000");
    }
}

mod cursor {
    //! What the cursor gives the API of rmp #47 and the cancellation of
    //! rmp #49.

    use super::support::session;
    use crate::error::Error;
    use crate::gqlstatus::codes;
    use crate::query::bound::StatementKind;
    use crate::query::exec::{Params, collect, run};
    use crate::tx::Isolation;
    use crate::tx::tests::db;

    fn assert_send<T: Send + 'static>() {}

    #[test]
    fn the_cursor_is_send_and_reports_columns_kind_control_and_counters() {
        assert_send::<crate::query::exec::Cursor>();
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(
            "START TRANSACTION INSERT (a:A {x: 1})-[:T]->(:B) RETURN a.x AS x COMMIT",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        assert_eq!(c.columns(), vec!["x"]);
        assert_eq!(c.kind(), StatementKind::Write);
        assert!(c.control().start);
        assert_eq!(
            c.control().end,
            Some(crate::query::ast::EndTransaction::Commit)
        );
        collect(&mut c, &mut tx).unwrap();
        let n = c.counters();
        assert_eq!(
            (n.nodes_created, n.edges_created, n.properties_set),
            (2, 1, 1)
        );
        let c = run("MATCH (a) RETURN a", &mut tx, &session(), &Params::new()).unwrap();
        assert_eq!(c.kind(), StatementKind::Read);
    }

    /// The status check runs before each batch and every 1 024 loop
    /// iterations; its error fails the statement and aborts the
    /// transaction.
    #[test]
    fn a_failing_status_check_fails_the_statement_and_aborts_the_transaction() {
        let (_d, e) = db();
        super::support::rows(&e, "INSERT (:N), (:N), (:N)");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(
            "MATCH (a), (b), (c) RETURN a",
            &mut tx,
            &session(),
            &Params::new(),
        )
        .unwrap();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        c.set_check(std::sync::Arc::new(move |_| {
            if seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                Err(Error::new(codes::C25N14, "cancelled"))
            } else {
                Ok(())
            }
        }));
        assert!(c.next_batch(&mut tx).unwrap().is_some());
        let err = c.next_batch(&mut tx).unwrap_err();
        assert_eq!(err.code(), "25N14");
        assert!(tx.check_active().is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}

mod memory {
    //! The blocking operators on one input (rmp #45 evidence): each test
    //! profiles one blocking operator over the same 10 000 rows (the
    //! product of 100 nodes with themselves) and prints its peak
    //! reservation; `heaptrack-tests.sh` measures each test's peak heap.

    use super::support::session;
    use crate::catalog::TokenKind;
    use crate::query::exec::{Params, collect, profile};
    use crate::query::plan::Description;
    use crate::tx::Isolation;
    use crate::tx::tests::db;
    use crate::types::Value;

    fn find<'a>(d: &'a Description, name: &str) -> Option<&'a Description> {
        if d.name == name {
            return Some(d);
        }
        d.children.iter().find_map(|c| find(c, name))
    }

    /// Runs `text` profiled over 100 nodes and returns the rows and the
    /// operator `name`'s peak reservation.
    fn peak(text: &str, name: &str) -> (usize, u64) {
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
        let l = e.token(TokenKind::Label, "N").unwrap();
        let k = e.token(TokenKind::PropertyKey, "k").unwrap();
        for i in 0..100 {
            tx.create_node(&g, &[l], &[(k, Value::Int(i % 10))])
                .unwrap();
        }
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
        let n = collect(&mut c, &mut tx).unwrap().len();
        let d = c.profile().unwrap();
        let p = find(&d, name)
            .unwrap_or_else(|| panic!("{name}: {d:#?}"))
            .profile
            .unwrap();
        println!("{name}\trows {n}\tpeak reservation {} bytes", p.peak_memory);
        (n, p.peak_memory)
    }

    #[test]
    fn blocking_sort_peak() {
        let (n, p) = peak("MATCH (a), (b) RETURN a, b ORDER BY a", "Sort");
        assert_eq!(n, 10_000);
        assert!(p >= crate::query::exec::CHUNK);
    }

    #[test]
    fn blocking_aggregate_peak() {
        let (n, p) = peak(
            "MATCH (a), (b) RETURN a, b, count(*) AS c",
            "EagerAggregation",
        );
        assert_eq!(n, 10_000);
        assert!(p >= crate::query::exec::CHUNK);
    }

    #[test]
    fn blocking_distinct_peak() {
        let (n, p) = peak("MATCH (a), (b) RETURN DISTINCT a, b", "Distinct");
        assert_eq!(n, 10_000);
        assert!(p >= crate::query::exec::CHUNK);
    }

    #[test]
    fn blocking_insert_peak() {
        let (n, p) = peak("MATCH (a), (b) INSERT (a)-[:T]->(b) RETURN a", "Create");
        assert_eq!(n, 10_000);
        assert!(p >= crate::query::exec::CHUNK);
    }

    /// rmp #81 acceptance (TS-14 Cursors, TS-20, FR-LIM-003): `Expand`
    /// pulls a node's adjacency 1 024 entries at a time through a cursor
    /// that holds one leaf, so the peak heap of a statement that expands a
    /// node of degree 10⁶ differs from that of a node of degree 10³ by at
    /// most one leaf (allocation counter, this thread's heap). The 10⁶
    /// adjacency entries are installed by a bulk build (TS-26 step 3);
    /// `Expand` reads only the adjacency tree.
    #[test]
    fn expand_peak_memory_does_not_grow_with_the_degree() {
        use crate::storage::btree::Keys;
        use crate::storage::graph::{Adj, OUT, adj_key};
        use crate::test_support::{Generated, install_generated};
        let (_d, e) = crate::tx::tests::db_with_cap(64 << 20);
        let small = e.token(TokenKind::Label, "Few").unwrap();
        let large = e.token(TokenKind::Label, "Many").unwrap();
        let t = e.token(TokenKind::EdgeType, "T").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
        let a = tx.create_node(&g, &[small], &[]).unwrap();
        let b = tx.create_node(&g, &[large], &[]).unwrap();
        tx.commit().unwrap();
        assert!(a < b);
        const SMALL: u64 = 1_000;
        const LARGE: u64 = 1_000_000;
        let mut src = Generated::new(SMALL + LARGE, |i, k, _| {
            let (node, j) = if i < SMALL { (a, i) } else { (b, i - SMALL) };
            k.extend_from_slice(&adj_key(Adj {
                node,
                dir: OUT,
                ty: t,
                nbr: 10_000_000 + j,
                edge: 20_000_000 + i,
            }));
        });
        install_generated(&e, vec![(g.adj, Keys::Fields, &mut src)]);
        let peak = |label: &str, degree: u64| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let text = format!("MATCH (x:{label})-[:T]->(y) RETURN count(*) AS c");
            let mut rows = Vec::new();
            let info = allocation_counter::measure(|| {
                rows = super::support::rows_in(&mut tx, &text, &Params::new()).unwrap();
            });
            tx.abort();
            assert_eq!(rows, vec![vec![Value::Int(degree as i64)]]);
            info.bytes_max
        };
        // The buffer pool's frames are the cache, charged to the cap and
        // not to the statement: both runs first load every page into the
        // pool (64 MiB holds them), so the measured runs allocate no frame.
        peak("Many", LARGE);
        peak("Few", SMALL);
        let at_small = peak("Few", SMALL);
        let at_large = peak("Many", LARGE);
        println!("peak heap: {at_small} bytes at degree 10^3, {at_large} at 10^6");
        let leaf = crate::storage::page::PAGE_BYTES;
        assert!(
            at_large.abs_diff(at_small) <= leaf,
            "peak heap {at_small} bytes at degree 10^3, {at_large} at 10^6"
        );
    }
}

mod lookup {
    //! The default lookup indexes in queries (rmp #82; TS-18 Default lookup
    //! indexes, TS-20 Planner).

    use std::collections::BTreeSet;

    use super::support::{rows_in, session};
    use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, TokenKind};
    use crate::index::{Entity, SchemaKind, State};
    use crate::query::exec::{Params, explain};
    use crate::query::plan::Description;
    use crate::storage::engine::Engine;
    use crate::storage::graph::element_of;
    use crate::test_support::OWNER;
    use crate::tx::tests::db;
    use crate::tx::{Isolation, Transaction};
    use crate::types::{Value, record};

    fn names(d: &Description, out: &mut Vec<String>) {
        out.push(d.name.clone());
        for c in &d.children {
            names(c, out);
        }
    }

    /// The operator names of `text`'s plan in `tx`.
    fn plan(tx: &mut Transaction, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        names(
            &explain(text, tx, &session(), &Params::new()).unwrap(),
            &mut out,
        );
        out
    }

    /// The nodes `MATCH (n:L) RETURN n` returns in `tx`.
    fn matched(tx: &mut Transaction) -> BTreeSet<u64> {
        rows_in(tx, "MATCH (n:L) RETURN n", &Params::new())
            .unwrap()
            .into_iter()
            .map(|r| match r[0] {
                Value::Node(id) => id,
                ref v => panic!("{v:?}"),
            })
            .collect()
    }

    /// The nodes with label `l` that `tx` sees, by a scan of every node
    /// record and a filter on its labels: what `AllNodesScan` with a label
    /// filter returns.
    fn scanned(tx: &mut Transaction, l: u64) -> BTreeSet<u64> {
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let mut out = BTreeSet::new();
        tx.scan_range(g.nodes, b"", None, |k, v| {
            if record::decode_labels(v).unwrap().contains(&l) {
                out.insert(element_of(k).unwrap());
            }
            true
        })
        .unwrap();
        out
    }

    /// The default node-label lookup index of the default graph.
    fn label_index(e: &Engine) -> u64 {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let d = tx
            .schema_defs(DEFAULT_GRAPH_ID)
            .unwrap()
            .into_iter()
            .find(|d| d.kind == SchemaKind::Lookup && d.entity == Entity::Node)
            .unwrap();
        tx.abort();
        d.id
    }

    /// rmp #82 acceptance: `MATCH (n:L)` plans a label scan of the default
    /// node-label lookup index, and returns the same nodes as a scan of
    /// every node record filtered by label, at every snapshot of a history
    /// that adds the label, removes it, adds it again (a version entry of
    /// the index, TS-06) and deletes and creates nodes, also with the
    /// reading transaction's own label changes; once the index is dropped,
    /// the plan falls back to `AllNodesScan` with a filter, with the same
    /// rows.
    #[test]
    fn label_scans_use_the_default_lookup_index_at_every_snapshot() {
        let (_d, e) = db();
        let l = e.token(TokenKind::Label, "L").unwrap();
        let m = e.token(TokenKind::Label, "M").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let ids: Vec<u64> = (0..300)
            .map(|i| {
                let labels: &[u64] = if i % 2 == 0 { &[l] } else { &[m] };
                tx.create_node(&g, labels, &[]).unwrap()
            })
            .collect();
        tx.commit().unwrap();
        let mut snapshots = vec![e.begin(Isolation::Snapshot).unwrap()];
        let step = |f: &dyn Fn(&mut Transaction, u64)| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for &id in &ids {
                f(&mut tx, id);
            }
            tx.commit().unwrap();
        };
        // Remove L from every fourth node.
        step(&|tx, id| {
            if id % 4 == ids[0] % 4 {
                tx.remove_label(&g, id, l).unwrap();
            }
        });
        snapshots.push(e.begin(Isolation::Snapshot).unwrap());
        // Add it again, and to every third node that lacks it.
        step(&|tx, id| {
            let has = tx.node(&g, id).unwrap().unwrap().0.contains(&l);
            if !has && (id % 4 == ids[0] % 4 || id % 3 == 0) {
                tx.add_label(&g, id, l).unwrap();
            }
        });
        snapshots.push(e.begin(Isolation::Snapshot).unwrap());
        // The re-added label's entries keep their removed entries as
        // version entries (TS-06), which the older snapshots read.
        let tree = {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let d = tx
                .schema_def(DEFAULT_GRAPH_ID, label_index(&e))
                .unwrap()
                .unwrap();
            tx.abort();
            e.store().tree(d.tree).unwrap().unwrap()
        };
        assert!(
            crate::tx::tests::raw(&e, tree)
                .iter()
                .any(|(_, _, st)| st.version),
            "no version entry in the lookup index"
        );
        // Delete some nodes and create others.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for &id in ids.iter().step_by(7) {
            tx.delete_node(&g, id, true).unwrap();
        }
        for _ in 0..40 {
            tx.create_node(&g, &[l, m], &[]).unwrap();
        }
        tx.commit().unwrap();
        snapshots.push(e.begin(Isolation::Snapshot).unwrap());
        let mut seen = Vec::new();
        for mut s in snapshots {
            assert!(plan(&mut s, "MATCH (n:L) RETURN n").contains(&"NodeByLabelScan".into()));
            let got = matched(&mut s);
            assert_eq!(got, scanned(&mut s, l));
            seen.push(got);
            s.abort();
        }
        assert!(
            seen.windows(2).all(|w| w[0] != w[1]),
            "each step changed the label's nodes"
        );
        // The reader's own label changes, applied once per scan.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut want = scanned(&mut tx, l);
        let gone = *want.iter().next().unwrap();
        tx.remove_label(&g, gone, l).unwrap();
        want.remove(&gone);
        let added = tx.create_node(&g, &[l], &[]).unwrap();
        want.insert(added);
        assert_eq!(matched(&mut tx), want);
        assert_eq!(scanned(&mut tx, l), want);
        tx.abort();
        // Dropped: the fallback.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert!(tx.drop_schema(DEFAULT_GRAPH_ID, label_index(&e)).unwrap());
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let p = plan(&mut tx, "MATCH (n:L) RETURN n");
        assert!(!p.contains(&"NodeByLabelScan".into()), "{p:?}");
        assert!(
            p.contains(&"AllNodesScan".into()) && p.contains(&"Filter".into()),
            "{p:?}"
        );
        assert_eq!(matched(&mut tx), seen[seen.len() - 1]);
        tx.abort();
        let problems = e.check_integrity().unwrap();
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// rmp #82 acceptance (TS-18 Default lookup indexes, TS-17 Creation):
    /// a new database lists both default lookup indexes of its default
    /// graph ONLINE, and so does each graph created later, also one that
    /// receives nodes and edges in its creating transaction; their entries
    /// are those of the data (the integrity check compares every ONLINE
    /// index with the data and the statistics with a recount), and they
    /// stay after a reopen.
    #[test]
    fn a_new_database_and_each_new_graph_have_both_lookup_indexes_online() {
        let (d, e) = db();
        let lookups = |e: &Engine, graph: u64| {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let mut got: Vec<(Entity, State)> = tx
                .schema_defs(graph)
                .unwrap()
                .into_iter()
                .filter(|d| d.kind == SchemaKind::Lookup && d.token == 0)
                .map(|d| (d.entity, d.state))
                .collect();
            tx.abort();
            got.sort_by_key(|(en, _)| *en as u8);
            got
        };
        let both = vec![(Entity::Node, State::Online), (Entity::Edge, State::Online)];
        assert_eq!(lookups(&e, DEFAULT_GRAPH_ID), both);
        let l = e.token(TokenKind::Label, "L").unwrap();
        let t = e.token(TokenKind::EdgeType, "T").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g1 = tx
            .create_graph(DEFAULT_SCHEMA_ID, "g1", OWNER, None)
            .unwrap();
        let gr = tx.graph(g1).unwrap();
        let a = tx.create_node(&gr, &[l], &[]).unwrap();
        let b = tx.create_node(&gr, &[], &[]).unwrap();
        let ab = tx.create_edge(&gr, a, b, t, &[]).unwrap();
        // The creating transaction reads its own data through the indexes.
        assert_eq!(matched_in(&mut tx, "g1"), [a].into());
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g2 = tx
            .create_graph(DEFAULT_SCHEMA_ID, "g2", OWNER, None)
            .unwrap();
        tx.commit().unwrap();
        for g in [DEFAULT_GRAPH_ID, g1, g2] {
            assert_eq!(lookups(&e, g), both, "graph {g}");
        }
        let check = |e: &Engine| {
            let p = e.check_integrity().unwrap();
            assert!(p.is_empty(), "{p:?}");
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let gr = tx.graph(g1).unwrap();
            let defs = tx.schema_defs(g1).unwrap();
            let by = |en: Entity| defs.iter().find(|d| d.entity == en).unwrap().id;
            let ty = t.to_be_bytes();
            let next = (t + 1).to_be_bytes();
            assert_eq!(
                tx.index_scan(&gr, by(Entity::Edge), &ty, Some(&next))
                    .unwrap(),
                [ab]
            );
            assert_eq!(matched_in(&mut tx, "g1"), [a].into());
            tx.abort();
        };
        check(&e);
        e.close().unwrap();
        let e = crate::tx::tests::reopen(d.path());
        for g in [DEFAULT_GRAPH_ID, g1, g2] {
            assert_eq!(lookups(&e, g), both, "graph {g} after the reopen");
        }
        check(&e);
    }

    /// The nodes of label `L` of graph `/public/<graph>` that `tx` sees,
    /// through a label scan.
    fn matched_in(tx: &mut Transaction, graph: &str) -> BTreeSet<u64> {
        let text = format!("USE /public/{graph} MATCH (n:L) RETURN n");
        assert!(plan(tx, &text).contains(&"NodeByLabelScan".into()));
        rows_in(tx, &text, &Params::new())
            .unwrap()
            .into_iter()
            .map(|r| match r[0] {
                Value::Node(id) => id,
                ref v => panic!("{v:?}"),
            })
            .collect()
    }
}

mod statements {
    //! Statements of the approved set end to end (rmp #42–#45).

    use super::support::{error, rows, rows_in};
    use crate::query::exec::Params;
    use crate::test_support::OWNER;
    use crate::tx::Isolation;
    use crate::tx::tests::db;
    use crate::types::Value;

    #[test]
    fn set_remove_session_user_clock_and_select_run_end_to_end() {
        let (_d, e) = db();
        rows(&e, "INSERT (:N {a: 1, b: 2})-[:T {w: 1}]->(:M {a: 5})");
        assert_eq!(
            rows(&e, "MATCH (n:N) SET n = {c: 3} RETURN n.a AS a, n.c AS c"),
            vec![vec![Value::Null, Value::Int(3)]]
        );
        assert_eq!(
            rows(&e, "MATCH (n:N) REMOVE n.c RETURN n.c AS c"),
            vec![vec![Value::Null]]
        );
        assert_eq!(
            rows(
                &e,
                "MATCH (:N)-[t:T]->() SET t.w = t.w + 1 REMOVE t.x RETURN t.w AS w"
            ),
            vec![vec![Value::Int(2)]]
        );
        assert_eq!(
            rows(&e, "RETURN SESSION_USER AS u"),
            vec![vec![Value::string(OWNER)]]
        );
        let r = rows(
            &e,
            "RETURN CURRENT_DATE AS d, CURRENT_DATE = CURRENT_DATE AS s",
        );
        assert!(matches!(r[0][0], Value::Date(_)) && r[0][1] == Value::Bool(true));
        assert_eq!(
            rows(&e, "SELECT m.a AS a FROM lpg MATCH (m:M) WHERE m.a > 1"),
            vec![vec![Value::Int(5)]]
        );
        // EXISTS with a nested query: its filter, projection, aggregation
        // and sort run again for every outer row.
        rows(&e, "INSERT (:N {a: 7}), (:N {a: 8})");
        let mut r = rows(
            &e,
            "MATCH (n:N) WHERE EXISTS { MATCH (n)-[:T]->(m) WHERE m.a > 1 RETURN DISTINCT m.a AS x, count(*) AS c ORDER BY x } RETURN count(*) AS c",
        );
        r.sort_by(|p, q| crate::types::total_cmp(&p[0], &q[0]));
        assert_eq!(r, vec![vec![Value::Int(1)]]);
        // An insert from an optional match's NULL node fails with 22004.
        assert_eq!(
            error(
                &e,
                "MATCH (n:M) OPTIONAL MATCH (n)-[:T]->(x) INSERT (x)-[:T]->(:Z)"
            )
            .code(),
            "22004"
        );
        // A list parameter holding a NULL compares as UNKNOWN.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut p = Params::new();
        p.insert(
            "l".into(),
            Value::List(vec![Value::Int(1), Value::Null].into()),
        );
        assert_eq!(
            rows_in(&mut tx, "RETURN $l < $l AS lt, $l = $l AS eq", &p).unwrap(),
            vec![vec![Value::Null, Value::Null]]
        );
        // Setting a property to a value that is not a property value.
        p.insert(
            "bad".into(),
            Value::List(vec![Value::Int(1), Value::string("a")].into()),
        );
        assert_eq!(
            rows_in(&mut tx, "MATCH (n:M) SET n.p = $bad", &p)
                .unwrap_err()
                .code(),
            "22G03"
        );
    }
}

mod conformance {
    //! Defects found by the conformance scenarios of rmp #52; each test
    //! names its scenario.

    use super::support::{error, rows};
    use crate::tx::tests::db;
    use crate::types::Value;

    /// gql-compat `condition/22g03/non-boolean-search-condition`: a search
    /// condition that is not a boolean raises 22G03 when it runs.
    #[test]
    fn a_non_boolean_search_condition_raises_22g03() {
        let (_d, e) = db();
        rows(&e, "INSERT (:P {age: 3})");
        assert_eq!(
            error(&e, "MATCH (p:P) WHERE p.age RETURN p").code(),
            "22G03"
        );
        // NULL and FALSE drop the row without an error.
        assert!(rows(&e, "MATCH (p:P) WHERE p.missing RETURN p").is_empty());
    }

    /// gql-compat `condition/22g0m/multiple-assignments-to-one-property`.
    #[test]
    fn two_assignments_to_one_property_raise_22g0m() {
        let (_d, e) = db();
        rows(&e, "INSERT (:P {name: 'a'})");
        for text in [
            "MATCH (p:P) SET p.age = 1, p.age = 2",
            "MATCH (p:P) SET p = {age: 1}, p.age = 2",
            "MATCH (p:P), (q:P) SET p.age = 1, q.age = 2",
        ] {
            assert_eq!(error(&e, text).code(), "22G0M", "{text}");
        }
        rows(&e, "MATCH (p:P) SET p.age = 1, p.height = 2");
    }

    /// openCypher TCK `Set1.feature` [8] and `Set4.feature` [5]: a SET on
    /// an optional match's NULL changes nothing and counts nothing.
    #[test]
    fn a_set_on_a_null_element_counts_no_property() {
        let (_d, e) = db();
        let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
        for text in [
            "OPTIONAL MATCH (a:None) SET a.num = 42 RETURN a",
            "OPTIONAL MATCH (a:None) SET a = {num: 42} RETURN a",
        ] {
            let mut c = crate::query::exec::run(
                text,
                &mut tx,
                &super::support::session(),
                &crate::query::exec::Params::new(),
            )
            .unwrap();
            crate::query::exec::collect(&mut c, &mut tx).unwrap();
            assert_eq!(c.counters().properties_set, 0, "{text}");
        }
    }

    /// gql-compat `condition/22014/incompatible-temporal-units`: a date
    /// shifted by time-of-day units, or a time by months, raises 22G14.
    #[test]
    fn incompatible_temporal_units_raise_22g14() {
        let (_d, e) = db();
        for text in [
            "RETURN DATE '2024-01-01' + DURATION 'PT1H' AS v",
            "RETURN DATE '2024-01-01' - DURATION 'PT0.5S' AS v",
            "RETURN LOCAL_TIME('10:00') + DURATION 'P1M' AS v",
        ] {
            assert_eq!(error(&e, text).code(), "22G14", "{text}");
        }
        assert_eq!(
            rows(&e, "RETURN DATE '2024-01-01' + DURATION 'P2D' AS v"),
            rows(&e, "RETURN DATE '2024-01-03' AS v")
        );
    }

    /// openCypher TCK `Temporal2.feature` [1]: the ISO 8601 date forms.
    #[test]
    fn iso_8601_date_forms_are_dates() {
        let (_d, e) = db();
        for (text, want) in [
            ("20150721", "2015-07-21"),
            ("2015-07", "2015-07-01"),
            ("201507", "2015-07-01"),
            ("2015-W30-2", "2015-07-21"),
            ("2015W302", "2015-07-21"),
            ("2015-W30", "2015-07-20"),
            ("2015W30", "2015-07-20"),
            ("2015-202", "2015-07-21"),
            ("2015202", "2015-07-21"),
            ("2015", "2015-01-01"),
        ] {
            let got = rows(&e, &format!("RETURN DATE('{text}') AS d"));
            let want: jiff::civil::Date = want.parse().unwrap();
            assert_eq!(got, vec![vec![Value::Date(want)]], "{text}");
        }
        // The last two hold a multi-byte character where the year or the
        // week would be; the first is the input of a panic the binder fuzz
        // target found (`DATE '1\u{19}\u{fffd}-9'` after lossy decoding).
        for bad in [
            "2015-W54",
            "2015-W30-8",
            "2015-366",
            "2015W30-2",
            "2015-W302",
            "2015-Q2",
            "1\u{19}\u{fffd}-9",
            "2015-Wé1",
        ] {
            assert_eq!(
                error(&e, &format!("RETURN DATE('{bad}') AS d")).code(),
                "22007",
                "{bad}"
            );
        }
    }
}

/// rmp #144: the cost of a correlated multi-hop `EXISTS` with both ends
/// bound, and its results against an equivalent `MATCH … DISTINCT`.
mod exists_cost {
    use std::collections::{BTreeMap, BTreeSet};

    use rand::RngExt;

    use super::support::{rows_in, session};
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::query::exec::{Params, collect, profile};
    use crate::query::plan::Description;
    use crate::test_support::lpg_test;
    use crate::tx::Isolation;
    use crate::tx::tests::db;
    use crate::types::{Value, total_cmp};

    fn all(d: &Description) -> Vec<&Description> {
        let mut out = vec![d];
        for c in &d.children {
            out.extend(all(c));
        }
        out
    }

    lpg_test! {
        /// One evaluation of `EXISTS { (root)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }`
        /// reads a number of entries bounded by the degrees of its bound
        /// ends, `root` and `friend`, not by the paths from `root`: every
        /// middle node has more than 100 other `KNOWS` edges, which a check
        /// of the last hop must not read.
        fn a_two_hop_exists_with_both_ends_bound_reads_in_proportion_to_their_degrees(ctx) {
            let mut rng = ctx.stream("rng");
            let (_d, e) = db();
            let person = e.token(TokenKind::Label, "Person").unwrap();
            let cand = e.token(TokenKind::Label, "Cand").unwrap();
            let filler = e.token(TokenKind::Label, "Filler").unwrap();
            let pid = e.token(TokenKind::PropertyKey, "pid").unwrap();
            let knows = e.token(TokenKind::EdgeType, "KNOWS").unwrap();
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
            let root = tx.create_node(&g, &[person], &[(pid, Value::Int(0))]).unwrap();
            let middles: Vec<u64> = (0..rng.random_range(3..8))
                .map(|i| {
                    let x = tx
                        .create_node(&g, &[person], &[(pid, Value::Int(10 + i))])
                        .unwrap();
                    tx.create_edge(&g, root, x, knows, &[]).unwrap();
                    x
                })
                .collect();
            let fillers: Vec<u64> = (0..20)
                .map(|_| tx.create_node(&g, &[filler], &[]).unwrap())
                .collect();
            let mut fan_out = 0;
            for &x in &middles {
                for k in 0..rng.random_range(100..150) {
                    tx.create_edge(&g, x, fillers[k % fillers.len()], knows, &[])
                        .unwrap();
                    fan_out += 1;
                }
            }
            // Candidates: each reached through 0 to 2 middles; its
            // incoming `KNOWS` degree is that number.
            let cands = rng.random_range(8..16);
            let mut reached = Vec::new();
            let mut in_degree = BTreeMap::new();
            for c in 0..cands {
                let f = tx
                    .create_node(&g, &[person, cand], &[(pid, Value::Int(100 + c))])
                    .unwrap();
                let k = rng.random_range(0..3);
                for _ in 0..k {
                    let x = middles[rng.random_range(0..middles.len())];
                    tx.create_edge(&g, x, f, knows, &[]).unwrap();
                }
                in_degree.insert(100 + c, k as u64);
                if k > 0 {
                    reached.push(vec![Value::Int(100 + c)]);
                }
            }
            tx.commit().unwrap();
            let q = "MATCH (root:Person {pid: 0}), (friend:Cand) \
                     WHERE EXISTS { (root)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) } \
                     RETURN friend.pid AS f";
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut c = profile(q, &mut tx, &session(), &Params::new()).unwrap();
            let mut got = collect(&mut c, &mut tx).unwrap();
            got.sort_by(|a, b| total_cmp(&a[0], &b[0]));
            assert_eq!(got, reached);
            let subs = c.sub_profiles().unwrap();
            assert_eq!(subs.len(), 1);
            let sub = all(&subs[0]);
            // One argument row per evaluation: one per candidate.
            let evaluations: u64 = sub
                .iter()
                .filter(|n| n.name == "Argument")
                .map(|n| n.profile.unwrap().rows)
                .sum();
            assert_eq!(evaluations, cands as u64, "{subs:#?}");
            let entries: u64 = sub.iter().map(|n| n.profile.unwrap().entries_read).sum();
            for n in &sub {
                let p = n.profile.unwrap();
                assert_eq!(p.entries_read, p.tx_entries, "{} {}", n.name, n.details);
            }
            // Per evaluation: the adjacency of one bound end and the middle
            // nodes' records and edges to the other bound end, a few
            // entries each; the paths from `root` are `fan_out` and more.
            let degree_root = middles.len() as u64;
            let bound: u64 = in_degree
                .values()
                .map(|&d| 4 * (degree_root + d + 1))
                .sum();
            println!(
                "evaluations {evaluations}, sub entries {entries}, bound {bound}, \
                 paths from root {fan_out}"
            );
            assert!(
                entries <= bound,
                "{entries} entries in {evaluations} evaluations (bound {bound}, \
                 fan-out {fan_out}): {subs:#?}"
            );
            tx.commit().unwrap();
        }
    }

    /// rmp #154: the untyped form of the #144 graph, run forwards or with
    /// every edge reversed. Every edge takes one of three types at random,
    /// and the pattern names none, so each `Expand(Into)` looks its bound
    /// target up under every type the node has. Returns the subplan's
    /// `Expand(Into)` details, and asserts the results, the #144 bound with
    /// one entry per type and lookup added, and the lookup bound of each
    /// `Expand(Into)`: at most one entry per type per input row plus one
    /// per output row.
    fn untyped_two_hop_exists(rng: &mut rand::rngs::ChaCha8Rng, reverse: bool) -> Vec<String> {
        let (_d, e) = db();
        let person = e.token(TokenKind::Label, "Person").unwrap();
        let cand = e.token(TokenKind::Label, "Cand").unwrap();
        let filler = e.token(TokenKind::Label, "Filler").unwrap();
        let pid = e.token(TokenKind::PropertyKey, "pid").unwrap();
        let types: Vec<u64> = ["KNOWS", "LIKES", "FOLLOWS"]
            .iter()
            .map(|t| e.token(TokenKind::EdgeType, t).unwrap())
            .collect();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let edge = |tx: &mut crate::tx::Transaction, a: u64, b: u64, ty: u64| {
            let (a, b) = if reverse { (b, a) } else { (a, b) };
            tx.create_edge(&g, a, b, ty, &[]).unwrap();
        };
        let root = tx
            .create_node(&g, &[person], &[(pid, Value::Int(0))])
            .unwrap();
        let middles: Vec<u64> = (0..rng.random_range(3..8))
            .map(|i| {
                let x = tx
                    .create_node(&g, &[person], &[(pid, Value::Int(10 + i))])
                    .unwrap();
                edge(&mut tx, root, x, types[rng.random_range(0..3)]);
                x
            })
            .collect();
        let fillers: Vec<u64> = (0..20)
            .map(|_| tx.create_node(&g, &[filler], &[]).unwrap())
            .collect();
        let mut fan_out = 0;
        for &x in &middles {
            for k in 0..rng.random_range(100..150) {
                edge(
                    &mut tx,
                    x,
                    fillers[k % fillers.len()],
                    types[rng.random_range(0..3)],
                );
                fan_out += 1;
            }
        }
        let cands = rng.random_range(8..16);
        let mut reached = Vec::new();
        let mut in_degree = BTreeMap::new();
        for c in 0..cands {
            let f = tx
                .create_node(&g, &[person, cand], &[(pid, Value::Int(100 + c))])
                .unwrap();
            let k = rng.random_range(0..3);
            for _ in 0..k {
                let x = middles[rng.random_range(0..middles.len())];
                edge(&mut tx, x, f, types[rng.random_range(0..3)]);
            }
            in_degree.insert(100 + c, k as u64);
            if k > 0 {
                reached.push(vec![Value::Int(100 + c)]);
            }
        }
        tx.commit().unwrap();
        let pattern = if reverse {
            "(friend)-[]->(:Person)-[]->(root)"
        } else {
            "(root)-[]->(:Person)-[]->(friend)"
        };
        let q = format!(
            "MATCH (root:Person {{pid: 0}}), (friend:Cand) \
             WHERE EXISTS {{ {pattern} }} RETURN friend.pid AS f"
        );
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(&q, &mut tx, &session(), &Params::new()).unwrap();
        let mut got = collect(&mut c, &mut tx).unwrap();
        got.sort_by(|a, b| total_cmp(&a[0], &b[0]));
        assert_eq!(got, reached, "{q}");
        let subs = c.sub_profiles().unwrap();
        assert_eq!(subs.len(), 1);
        let sub = all(&subs[0]);
        let evaluations: u64 = sub
            .iter()
            .filter(|n| n.name == "Argument")
            .map(|n| n.profile.unwrap().rows)
            .sum();
        assert_eq!(evaluations, cands as u64, "{subs:#?}");
        let entries: u64 = sub.iter().map(|n| n.profile.unwrap().entries_read).sum();
        let mut intos = Vec::new();
        for n in &sub {
            let p = n.profile.unwrap();
            assert_eq!(p.entries_read, p.tx_entries, "{} {}", n.name, n.details);
            if n.name == "Expand(Into)" {
                let input: u64 = n.children.iter().map(|c| c.profile.unwrap().rows).sum();
                let bound = input * types.len() as u64 + p.rows;
                println!(
                    "{q}: Expand(Into) {}: {} entries, {input} input rows, {} output rows, bound {bound}",
                    n.details, p.entries_read, p.rows
                );
                assert!(
                    p.entries_read <= bound,
                    "{} entries > {bound}: {subs:#?}",
                    p.entries_read
                );
                intos.push(n.details.clone());
            }
        }
        assert!(!intos.is_empty(), "{subs:#?}");
        let degree_root = middles.len() as u64;
        let t = types.len() as u64;
        let bound: u64 = in_degree
            .values()
            .map(|&d| 4 * (degree_root + d + 1) + t * degree_root)
            .sum();
        println!(
            "{q}: evaluations {evaluations}, sub entries {entries}, bound {bound}, \
             paths from root {fan_out}"
        );
        assert!(
            entries <= bound,
            "{entries} entries in {evaluations} evaluations (bound {bound}, \
             fan-out {fan_out}): {subs:#?}"
        );
        tx.commit().unwrap();
        intos
    }

    lpg_test! {
        /// rmp #154: the untyped copy of the #144 test. One evaluation of
        /// `EXISTS { (root)-[]->(:Person)-[]->(friend) }`, and of its
        /// reverse over reversed edges, reads a number of entries bounded by
        /// the degrees of its bound ends plus one entry per relationship
        /// type for each `Expand(Into)` lookup, not by the paths from
        /// `root`; the two forms together run `Expand(Into)` in both
        /// directions.
        fn an_untyped_two_hop_exists_with_both_ends_bound_reads_types_plus_matches(ctx) {
            let mut rng = ctx.stream("rng");
            let mut dirs = BTreeSet::new();
            for reverse in [false, true] {
                for d in untyped_two_hop_exists(&mut rng, reverse) {
                    dirs.insert(if d.contains("]->") { "OUTGOING" } else { "INCOMING" });
                }
            }
            assert_eq!(dirs.len(), 2, "Expand(Into) directions {dirs:?}");
        }
    }

    lpg_test! {
        /// On seeded graphs (self-loops, parallel edges, two labels, two
        /// types), each `EXISTS` subquery of one, two and three hops with
        /// both ends bound returns the rows of the equivalent
        /// `MATCH … RETURN DISTINCT`.
        fn exists_equals_match_distinct_on_generated_graphs(ctx) {
            let mut rng = ctx.stream("rng");
            let (_d, e) = db();
            let n = rng.random_range(5..40_i64);
            let mut text = String::from("INSERT ");
            for i in 0..n {
                if i > 0 {
                    text.push_str(", ");
                }
                let label = if rng.random_range(0..10) < 7 { "Person" } else { "Other" };
                text.push_str(&format!("(n{i}:{label} {{pid: {i}}})"));
            }
            for _ in 0..rng.random_range(0..120) {
                let (a, b) = (rng.random_range(0..n), rng.random_range(0..n));
                let ty = if rng.random_range(0..10) < 7 { "KNOWS" } else { "LIKES" };
                text.push_str(&format!(", (n{a})-[:{ty}]->(n{b})"));
            }
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            rows_in(&mut tx, &text, &Params::new()).unwrap();
            tx.commit().unwrap();
            let patterns = [
                "(root)-[:KNOWS]->(friend)",
                "(friend)-[:LIKES]->(root)",
                "(root)-[:KNOWS]->(:Person)-[:KNOWS]->(friend)",
                "(friend)-[:KNOWS]->(:Person)-[:KNOWS]->(root)",
                "(friend)-[:LIKES]->(x)-[:KNOWS]->(root)",
                "(root)-[e1]->()-[e2]->(friend)",
                "(root)-[]->(friend)",
                "(friend)-[]->(root)",
                "(friend)-[]->()-[]->(root)",
                "(root)-[:KNOWS]->()-[:KNOWS]->()-[:LIKES]->(friend)",
            ];
            let sorted = |mut r: Vec<Vec<Value>>| {
                r.sort_by(|a, b| total_cmp(&a[0], &b[0]));
                r
            };
            let mut non_empty = 0;
            for p in patterns {
                for _ in 0..3 {
                    let mut params = Params::new();
                    params.insert("r".into(), Value::Int(rng.random_range(0..n)));
                    let ex = format!(
                        "MATCH (root {{pid: $r}}), (friend) WHERE EXISTS {{ {p} }} \
                         RETURN friend.pid AS f"
                    );
                    let m = format!("MATCH {p} WHERE root.pid = $r RETURN DISTINCT friend.pid AS f");
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let a = sorted(rows_in(&mut tx, &ex, &params).unwrap());
                    let b = sorted(rows_in(&mut tx, &m, &params).unwrap());
                    tx.commit().unwrap();
                    let distinct: BTreeSet<String> = a.iter().map(|r| format!("{r:?}")).collect();
                    assert_eq!(distinct.len(), a.len(), "{ex}: duplicate rows");
                    assert_eq!(a, b, "{ex} against {m} with {params:?}");
                    non_empty += usize::from(!a.is_empty());
                }
            }
            println!("{non_empty} of {} subqueries matched", patterns.len() * 3);
        }
    }

    /// rmp #182: PROFILE shows each `EXISTS` subplan under the operator
    /// that evaluates it, as a `SubPlan` node counting its evaluations and
    /// those that found a row, with the subplan's operators and their
    /// counters below it; EXPLAIN shows the same tree without counters.
    #[test]
    fn profile_shows_each_exists_subplan_under_its_operator() {
        let (_d, e) = db();
        let mut text = String::from("INSERT ");
        for i in 0..40 {
            if i > 0 {
                text.push_str(", ");
            }
            // Every third person knows one other person.
            if i % 3 == 0 {
                text.push_str(&format!(
                    "(:P {{pid: {i}}})-[:KNOWS]->(:Q {{pid: {}}})",
                    1000 + i
                ));
            } else {
                text.push_str(&format!("(:P {{pid: {i}}})"));
            }
        }
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, &text, &Params::new()).unwrap();
        tx.commit().unwrap();
        let q = "MATCH (p:P) WHERE EXISTS { (p)-[:KNOWS]->(q:Q) WHERE q.pid > 1010 } \
                 RETURN p.pid AS pid";
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = profile(q, &mut tx, &session(), &Params::new()).unwrap();
        let got = collect(&mut c, &mut tx).unwrap();
        // Persons 12, 15, …, 39 know a Q above 1010.
        assert_eq!(got.len(), 10);
        let d = c.profile().unwrap();
        let nodes = all(&d);
        let subplans: Vec<&&Description> = nodes.iter().filter(|n| n.name == "SubPlan").collect();
        assert_eq!(subplans.len(), 1, "{d:#?}");
        let sp = subplans[0];
        assert_eq!(sp.details, "Exists(0)");
        let p = sp.profile.unwrap();
        assert_eq!((p.calls, p.rows), (40, 10), "{d:#?}");
        // Its parent is the operator whose predicate evaluates it.
        let parent = nodes
            .iter()
            .find(|n| n.children.iter().any(|c| c.name == "SubPlan"))
            .unwrap();
        assert_eq!(parent.name, "Filter", "{d:#?}");
        assert!(parent.details.contains("Exists(0)"), "{d:#?}");
        // The subplan's operators carry its work: 40 argument rows, the
        // expansions of the 14 persons with an edge and the reads of their
        // `q`.
        let sub = all(&sp.children[0]);
        let arg = sub.iter().find(|n| n.name == "Argument").unwrap();
        assert_eq!(arg.profile.unwrap().rows, 40, "{d:#?}");
        let entries: u64 = sub.iter().map(|n| n.profile.unwrap().entries_read).sum();
        let time: u64 = sub.iter().map(|n| n.profile.unwrap().time_ns).sum();
        assert!(entries >= 14, "{entries} entries: {d:#?}");
        assert!(time > 0, "{d:#?}");
        for n in &sub {
            let p = n.profile.unwrap();
            assert_eq!(p.entries_read, p.tx_entries, "{} {}", n.name, n.details);
        }
        // The same tree, without counters, in EXPLAIN.
        let x = crate::query::exec::explain(q, &mut tx, &session(), &Params::new()).unwrap();
        let xs = all(&x);
        assert!(xs.iter().all(|n| n.profile.is_none()));
        assert_eq!(
            xs.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>()
        );
        tx.commit().unwrap();
    }
}

/// rmp #212: a scan over nodes written earlier in the same transaction (an
/// index read merged with the transaction's own writes) returns batches of
/// at most `BATCH` rows; the `AssertingOperator` each operator is wrapped
/// in panics on a larger one.
mod own_write_batches {
    use super::support::{rows, rows_in, session};
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};
    use crate::query::exec::{BATCH, Params, explain};
    use crate::tx::tests::db;
    use crate::tx::{Isolation, Transaction};
    use crate::types::Value;

    /// More nodes than a batch holds (the 2 000 of the rmp #212
    /// reproduction), so a scan over them needs two chunks.
    const N: i64 = 2_000;

    fn list(n: std::ops::Range<i64>) -> Value {
        Value::List(n.map(Value::Int).collect::<Vec<_>>().into())
    }

    fn params(fields: &[(&str, Value)]) -> Params {
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    /// The operator names of the plan of `text` in `tx`.
    fn plan(tx: &mut Transaction, text: &str, p: &Params) -> Vec<String> {
        fn walk(d: &crate::query::plan::Description, out: &mut Vec<String>) {
            out.push(d.name.clone());
            d.children.iter().for_each(|c| walk(c, out));
        }
        let d = explain(text, tx, &session(), p).unwrap();
        let mut out = Vec::new();
        walk(&d, &mut out);
        out
    }

    /// The sorted `id`s `text` returns in `tx`.
    fn ids(tx: &mut Transaction, text: &str) -> Vec<i64> {
        let mut v: Vec<i64> = rows_in(tx, text, &Params::new())
            .unwrap()
            .into_iter()
            .map(|r| match r[0] {
                Value::Int(i) => i,
                ref other => panic!("{other:?}"),
            })
            .collect();
        v.sort_unstable();
        v
    }

    fn insert(tx: &mut Transaction, n: std::ops::Range<i64>) {
        rows_in(
            tx,
            "FOR i IN $ids INSERT (:N {id: i})",
            &params(&[("ids", list(n))]),
        )
        .unwrap();
    }

    /// The reproduction of rmp #212: 2 000 nodes inserted, then matched
    /// by label in the same transaction; and a plain label scan over them.
    #[test]
    fn label_scan_over_own_inserts() {
        const { assert!(N as usize > BATCH) };
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        insert(&mut tx, 0..N);
        let q = "FOR r IN $rows MATCH (a:N {id: r.s}), (b:N {id: r.d}) INSERT (a)-[:E]->(b)";
        let rec = |s: i64, d: i64| {
            Value::Record(
                vec![
                    (crate::sync::Arc::from("s"), Value::Int(s)),
                    (crate::sync::Arc::from("d"), Value::Int(d)),
                ]
                .into(),
            )
        };
        let p = params(&[(
            "rows",
            Value::List(vec![rec(0, N - 1), rec(N - 1, 1)].into()),
        )]);
        assert!(
            plan(&mut tx, q, &p).iter().any(|n| n == "NodeByLabelScan"),
            "a label scan"
        );
        rows_in(&mut tx, q, &p).unwrap();
        assert_eq!(
            ids(&mut tx, "MATCH (n:N) RETURN n.id"),
            (0..N).collect::<Vec<_>>()
        );
        assert_eq!(
            rows_in(
                &mut tx,
                "MATCH ()-[r:E]->() RETURN count(r)",
                &Params::new()
            )
            .unwrap(),
            vec![vec![Value::Int(2)]]
        );
        tx.commit().unwrap();
    }

    /// The merge of committed and own-write keys: committed nodes, some
    /// changed (their derived key equals their committed one), some
    /// deleted, and new ones, read by a label scan and by a range seek.
    #[test]
    fn scans_merge_committed_and_own_keys() {
        let (_d, e) = db();
        let l = e.token(TokenKind::Label, "N").unwrap();
        let k = e.token(TokenKind::PropertyKey, "id").unwrap();
        let ix = e
            .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[k])
            .unwrap();
        e.wait_index(ix).unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        insert(&mut tx, 0..N);
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        insert(&mut tx, N..2 * N);
        let each = |tx: &mut Transaction, q: &str, keep: fn(&i64) -> bool| {
            let v: Vec<Value> = (0..N).filter(keep).map(Value::Int).collect();
            rows_in(tx, q, &params(&[("ids", Value::List(v.into()))])).unwrap();
        };
        each(
            &mut tx,
            "FOR i IN $ids MATCH (n:N {id: i}) SET n.x = 1",
            |i| i % 3 == 0,
        );
        each(&mut tx, "FOR i IN $ids MATCH (n:N {id: i}) DELETE n", |i| {
            i % 7 == 1
        });
        let want: Vec<i64> = (0..2 * N).filter(|i| *i >= N || i % 7 != 1).collect();
        let seek = "MATCH (n:N) WHERE n.id >= 0 RETURN n.id";
        assert!(
            plan(&mut tx, seek, &Params::new())
                .iter()
                .any(|n| n == "NodeIndexSeekByRange"),
            "a range seek"
        );
        assert_eq!(ids(&mut tx, seek), want);
        assert_eq!(ids(&mut tx, "MATCH (n:N) RETURN n.id"), want);
        tx.commit().unwrap();
        assert_eq!(
            rows(&e, "MATCH (n:N) RETURN count(n)"),
            vec![vec![Value::Int(want.len() as i64)]]
        );
    }
}

/// rmp #214: a chunk whose entries all belong to elements deleted in the
/// current transaction yields no row but does not end the read. Each
/// chunked reader of a query is checked over 1 100 committed elements of
/// which this transaction deleted the first 1 050, more than one
/// `BATCH`-entry chunk, so the first chunk holds deleted entries only.
mod deleted_chunks {
    use super::support::{rows_in, session};
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};
    use crate::query::exec::{BATCH, Params, explain};
    use crate::tx::tests::db;
    use crate::tx::{Isolation, Transaction};
    use crate::types::Value;

    /// The committed elements.
    const N: i64 = 1_100;
    /// The elements deleted in the reading transaction: ids `0..CUT`.
    const CUT: i64 = 1_050;

    fn ids_param(n: std::ops::Range<i64>) -> Params {
        std::iter::once((
            "ids".to_owned(),
            Value::List(n.map(Value::Int).collect::<Vec<_>>().into()),
        ))
        .collect()
    }

    /// The operator names of the plan of `text` in `tx`.
    fn plan(tx: &mut Transaction, text: &str) -> Vec<String> {
        fn walk(d: &crate::query::plan::Description, out: &mut Vec<String>) {
            out.push(d.name.clone());
            d.children.iter().for_each(|c| walk(c, out));
        }
        let d = explain(text, tx, &session(), &Params::new()).unwrap();
        let mut out = Vec::new();
        walk(&d, &mut out);
        out
    }

    /// The sorted integers of column 0 of `text` in `tx`, NULLs (the nodes
    /// without an `id`) left out,
    /// after checking that its plan holds operator `op`.
    fn ints(tx: &mut Transaction, text: &str, op: &str) -> Vec<i64> {
        let p = plan(tx, text);
        assert!(p.iter().any(|n| n == op), "{text}: no {op} in {p:?}");
        let mut v: Vec<i64> = rows_in(tx, text, &Params::new())
            .unwrap()
            .into_iter()
            .filter_map(|r| match r[0] {
                Value::Int(i) => Some(i),
                Value::Null => None,
                ref other => panic!("{other:?}"),
            })
            .collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn scans_read_past_chunks_of_deleted_elements() {
        const { assert!(CUT as usize > BATCH && N > CUT) };
        let (_d, e) = db();
        let l = e.token(TokenKind::Label, "N").unwrap();
        for p in ["id", "g"] {
            let k = e.token(TokenKind::PropertyKey, p).unwrap();
            let ix = e
                .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[k])
                .unwrap();
            e.wait_index(ix).unwrap();
        }
        // `N` nodes, each the target of one `:E` edge from the hub `:H`,
        // and `N` parallel `:P` edges from the hub to node `:B`.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, "INSERT (:H), (:B)", &Params::new()).unwrap();
        rows_in(
            &mut tx,
            "FOR i IN $ids MATCH (h:H) INSERT (h)-[:E]->(:N {id: i, g: 0})",
            &ids_param(0..N),
        )
        .unwrap();
        rows_in(
            &mut tx,
            "FOR i IN $ids MATCH (h:H), (b:B) INSERT (h)-[:P {id: i}]->(b)",
            &ids_param(0..N),
        )
        .unwrap();
        // `N` more `:N` nodes without an `id`, each with its own `g`, so
        // that `g = 0` looks selective and is planned as an index seek.
        rows_in(
            &mut tx,
            "FOR i IN $ids INSERT (:N {g: i})",
            &ids_param(1..N + 1),
        )
        .unwrap();
        tx.commit().unwrap();

        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(
            &mut tx,
            &format!("MATCH (n:N) WHERE n.id < {CUT} DETACH DELETE n"),
            &Params::new(),
        )
        .unwrap();
        rows_in(
            &mut tx,
            &format!("MATCH (:H)-[r:P]->(:B) WHERE r.id < {CUT} DELETE r"),
            &Params::new(),
        )
        .unwrap();
        let want: Vec<i64> = (CUT..N).collect();
        // Every reader is checked before the test fails, so that a failure
        // names each one that reads too few rows.
        let mut wrong = Vec::new();
        for (q, op) in [
            // The reproduction of rmp #214.
            ("MATCH (n:N) RETURN n.id", "NodeByLabelScan"),
            (
                "MATCH (n:N) WHERE n.id >= 0 RETURN n.id",
                "NodeIndexSeekByRange",
            ),
            ("MATCH (n:N) WHERE n.g = 0 RETURN n.id", "NodeIndexSeek"),
            ("MATCH (n) RETURN n.id", "AllNodesScan"),
            ("MATCH (:H)-[:E]->(n) RETURN n.id", "Expand(All)"),
            (
                "MATCH (h:H), (b:B) MATCH (h)-[r:P]->(b) RETURN r.id",
                "Expand(Into)",
            ),
            (
                "MATCH (h:H), (b:B) MATCH (h)-[r]->(b) RETURN r.id",
                "Expand(Into)",
            ),
        ] {
            let got = ints(&mut tx, q, op);
            if got != want {
                wrong.push(format!("{op}: {q} returned {} rows", got.len()));
            }
        }
        assert!(
            wrong.is_empty(),
            "expected {} rows each: {wrong:#?}",
            want.len()
        );
        tx.commit().unwrap();
    }
}

/// FR-TX-010, rmp #243: the implicit transaction of a read statement keeps
/// no read set; the same statement in an explicit transaction, and a
/// statement that writes in an implicit one, keep theirs, so a read-write
/// transaction is validated against every read from its first.
#[test]
fn only_an_implicit_read_statement_drops_its_read_set() {
    use crate::query::exec::Params;
    use crate::tx::Isolation;
    let (_d, e) = db();
    rows(&e, "INSERT (:P {name: 'a'})-[:K]->(:P {name: 'b'})");
    let read = "MATCH (a:P)-[:K]->(b:P) RETURN a.name AS x, b.name AS y";
    let write = "MATCH (a:P {name: 'a'}) SET a.seen = true";
    for (auto, text, kept) in [
        (true, read, false),
        (false, read, true),
        (true, write, true),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.auto_commit = auto;
        let r = rows_in(&mut tx, text, &Params::new()).unwrap();
        if text == read {
            assert_eq!(r, vec![vec![Value::string("a"), Value::string("b")]]);
        }
        assert_eq!(
            !tx.reads.all_intervals().is_empty(),
            kept,
            "auto-commit {auto}: {text}"
        );
        tx.commit().unwrap();
    }
}
