//! The path matcher (rmp #599): a quantified edge pattern matched from one
//! node, for each path mode, on two graphs that are the ends of its work.
//!
//! | Shape | Graph | What the matcher does |
//! |---|---|---|
//! | `chain` | `nodes:` nodes in a line | one edge to follow at every node: the cost of a step on a path that grows long |
//! | `dense` | a complete directed graph of `nodes:` nodes | every edge of every node, most of which `TRAIL`, `SIMPLE` and `ACYCLIC` refuse as the path grows |
//!
//! The statement is `MATCH REPEATABLE ELEMENTS <MODE> (a:V {id:
//! 0})-[e:E]->{1,<depth>}(b:V) LET k = SIZE(e) RETURN count(*) AS n, sum(k)
//! AS total`: the match mode leaves the path mode as the only restriction
//! (without it, DIFFERENT EDGES makes a walk a trail), and the group variable
//! is read, so every path is walked and none is only counted. An operation is a
//! step of the matcher: an edge appended to a path, which gives one path of
//! the result. The edges that a mode refuses are part of its cost and are
//! not counted.
//!
//! The expected paths and edges are enumerated here, by a depth-first search
//! that keeps the nodes and edges of the path, from the definitions of the
//! modes (GQL, "path mode"): `WALK` allows everything, `TRAIL` no repeated
//! edge, `ACYCLIC` no repeated node, `SIMPLE` no repeated node except that
//! the last may be the first.

use lpg::{Database, Parameters, Session, Value};

use super::queries::{open, rows};
use super::{Bench, Cx, Done, Params, expect_eq, wrong};
use crate::task::TaskError;

const MODES: [&str; 4] = ["walk", "trail", "simple", "acyclic"];

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    (name == "path.match").then(|| PathBench::new(p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct PathBench {
    shape: &'static str,
    mode: &'static str,
    nodes: usize,
    depth: usize,
    gql: String,
    /// The paths of one statement and the edges in them.
    want: (u64, u64),
    // The session goes before the database.
    session: Option<Session>,
    db: Option<Database>,
}

/// The state of the enumeration.
struct Walker<'a> {
    mode: &'a str,
    depth: usize,
    /// The nodes that each node has an edge to.
    out: &'a [Vec<usize>],
    nodes: Vec<usize>,
    edges: Vec<(usize, usize)>,
    paths: u64,
    total: u64,
}

impl Walker<'_> {
    fn from(&mut self, node: usize) {
        if self.edges.len() == self.depth {
            return;
        }
        for &next in &self.out[node] {
            let edge = (node, next);
            let closes = self.nodes[0] == next;
            // A simple path that came back to its start goes no further.
            let closed = self.nodes.len() > 1 && self.nodes[0] == node;
            let allowed = match self.mode {
                "walk" => true,
                "trail" => !self.edges.contains(&edge),
                "acyclic" => !self.nodes.contains(&next),
                _ => !closed && (closes || !self.nodes.contains(&next)),
            };
            if !allowed {
                continue;
            }
            self.nodes.push(next);
            self.edges.push(edge);
            self.paths += 1;
            self.total += self.edges.len() as u64;
            self.from(next);
            self.nodes.pop();
            self.edges.pop();
        }
    }
}

impl PathBench {
    fn new(p: &mut Params) -> Result<PathBench, String> {
        let shape = p.choice("shape", &["chain", "dense"], "chain")?;
        let mode = p.choice("mode", &MODES, "walk")?;
        let chain = shape == "chain";
        let nodes = p.get("nodes", if chain { 1_000 } else { 8 })?;
        let depth = p.get("depth", if chain { nodes.max(2) - 1 } else { 5 })?;
        // The enumeration recurses once per edge of a path, and the graph is
        // one INSERT statement.
        let most = if chain { 1_000 } else { 16 };
        if !(2..=most).contains(&nodes) || !(1..=1_000).contains(&depth) {
            return Err(format!(
                "a {shape} needs nodes from 2 to {most} and depth from 1 to 1000"
            ));
        }
        Ok(PathBench {
            shape,
            mode,
            nodes,
            depth,
            gql: format!(
                "MATCH REPEATABLE ELEMENTS {} (a:V {{id: 0}})-[e:E]->{{1,{depth}}}(b:V) \
                 LET k = SIZE(e) RETURN count(*) AS n, sum(k) AS total",
                mode.to_uppercase()
            ),
            want: (0, 0),
            session: None,
            db: None,
        })
    }

    fn edges(&self) -> Vec<(usize, usize)> {
        let n = self.nodes;
        if self.shape == "chain" {
            (1..n).map(|b| (b - 1, b)).collect()
        } else {
            (0..n)
                .flat_map(|a| (0..n).filter(move |b| *b != a).map(move |b| (a, b)))
                .collect()
        }
    }

    async fn once(&self, s: &Session) -> Result<(u64, u64), TaskError> {
        let (r, _) = rows(s, &self.gql, Parameters::new()).await?;
        match r.as_slice() {
            [row] => match row.as_slice() {
                [Value::Int(paths), Value::Int(edges)] => {
                    Ok((paths.cast_unsigned(), edges.cast_unsigned()))
                }
                _ => Err(wrong(format!("{}: a row {row:?}", self.gql))),
            },
            _ => Err(wrong(format!("{}: {} rows", self.gql, r.len()))),
        }
    }
}

impl Drop for PathBench {
    fn drop(&mut self) {
        drop(self.session.take());
        drop(self.db.take());
    }
}

impl Bench for PathBench {
    fn publish_metrics(&self) {
        super::publish_database(self.db.as_ref());
    }

    /// A batch reads a graph and changes nothing.
    fn reusable(&self) -> bool {
        true
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let (db, sess) = open(cx)?;
        let edges = self.edges();
        let mut out = vec![Vec::new(); self.nodes];
        for &(a, b) in &edges {
            out[a].push(b);
        }
        let items: Vec<String> = (0..self.nodes)
            .map(|i| format!("(n{i}:V {{id: {i}}})"))
            .chain(edges.iter().map(|(a, b)| format!("(n{a})-[:E]->(n{b})")))
            .collect();
        let mut w = Walker {
            mode: self.mode,
            depth: self.depth,
            out: &out,
            nodes: vec![0],
            edges: Vec::new(),
            paths: 0,
            total: 0,
        };
        w.from(0);
        self.want = (w.paths, w.total);
        let insert = format!("INSERT {}", items.join(", "));
        let got = cx.run.block_on(async {
            let (_, created) = rows(&sess, &insert, Parameters::new()).await?;
            expect_eq("edges created", created, edges.len() as u64)?;
            self.once(&sess).await
        })?;
        expect_eq(&self.gql, got, self.want)?;
        self.db = Some(db);
        self.session = Some(sess);
        Ok(format!(
            "{} {} of {} nodes to depth {}: {} paths of {} edges, as enumerated",
            self.shape, self.mode, self.nodes, self.depth, self.want.0, self.want.1
        ))
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let sess = self
            .session
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
        let mut right = 0;
        cx.run.block_on(async {
            for _ in 0..batch {
                right += u64::from(self.once(sess).await? == self.want);
            }
            Ok::<_, TaskError>(())
        })?;
        Ok(Done {
            ops: batch * self.want.0,
            result: right,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq("statements with the enumerated paths", done.result, batch)
    }
}
