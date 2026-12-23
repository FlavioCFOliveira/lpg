//! Running a statement on lpg and judging its answer (rmp #467).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;

use super::ast::{Clause, Dialect, Expr, Query, print, quote_plain};
use super::eval::{Answer, Edge, Fault, Graph, Node, Reference, risks};
use super::r#gen::Statement;
use super::value::Eval;
use crate::api::{Database, Parameters, Session};
use crate::test_support::OWNER;
use crate::types::Value;

pub(crate) type Rows = Vec<Vec<Value>>;
/// Rows, or the GQLSTATUS and the text of an error.
pub(crate) type Outcome = Result<Rows, (String, String)>;

/// lpg with one graph: the elements of a result are given the numbers of
/// the model, by their property `uid`.
pub(crate) struct Lpg {
    pub(crate) db: Database,
    pub(crate) session: Session,
    ids: HashMap<(bool, u64), u64>,
    /// The end nodes of every edge.
    ends: Vec<(u64, u64)>,
}

/// The code of a statement that lpg did not finish in [`PATIENCE`] on a
/// graph of more than [`MANY_WALKS`] walks as long as its patterns allow.
pub(crate) const UNFINISHED: &str = "unfinished";
/// Why such a statement is not judged.
pub(crate) const TOO_MANY_WALKS: &str = "too many walks to finish in 20 s";
const PATIENCE: Duration = Duration::from_secs(20);
const MANY_WALKS: u32 = 100_000;
/// The MiB that one statement may add to the process.
const MOST_MEMORY: u64 = 1024;

/// The resident memory of this process, in MiB.
fn resident() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib / 1024
}

/// The walks of at most `most` edges without a repeated one from `at`, over
/// the edges not yet `used`, in either direction, counted up to `left`.
fn walks(ends: &[(u64, u64)], at: u64, most: u32, used: u32, left: &mut u32) {
    if most == 0 {
        return;
    }
    for (i, (a, b)) in ends.iter().enumerate() {
        if *left == 0 {
            return;
        }
        if used & (1 << i) == 0 && (*a == at || *b == at) {
            *left -= 1;
            let next = if *a == at { *b } else { *a };
            walks(ends, next, most - 1, used | 1 << i, left);
        }
    }
}

/// The statement that inserts `g`, and its parameters.
pub(crate) fn insert(g: &Graph) -> (String, Parameters) {
    let mut params = Parameters::new();
    let mut parts = Vec::new();
    let mut fields = |props: &BTreeMap<String, Value>| {
        let texts: Vec<String> = props
            .iter()
            .map(|(k, v)| {
                let name = format!("p{}", params.len());
                params.insert(name.clone(), v.clone());
                format!("{}: ${name}", quote_plain(k))
            })
            .collect();
        texts.join(", ")
    };
    for (id, n) in &g.nodes {
        let labels: Vec<String> = n.labels.iter().map(|l| quote_plain(l)).collect();
        let labels = if labels.is_empty() {
            String::new()
        } else {
            format!(":{}", labels.join("&"))
        };
        parts.push(format!("(n{id}{labels} {{{}}})", fields(&n.props)));
    }
    for e in g.edges.values() {
        parts.push(format!(
            "(n{})-[:{} {{{}}}]->(n{})",
            e.from,
            quote_plain(&e.label),
            fields(&e.props),
            e.to
        ));
    }
    (format!("INSERT {}", parts.join(", ")), params)
}

pub(crate) async fn execute(s: &Session, text: &str, params: Parameters) -> Outcome {
    let run = async {
        let mut stream = s.execute(text, params).await?;
        let mut rows = Vec::new();
        while let Some(row) = stream.next().await? {
            rows.push(row);
        }
        Ok::<_, crate::Error>(rows)
    };
    run.await.map_err(|e| (e.code().to_string(), e.to_string()))
}

impl Lpg {
    pub(crate) fn new(rt: &Runtime, db: Database, g: &Graph) -> Lpg {
        let session = rt.block_on(db.session(OWNER, None, None)).unwrap();
        let mut lpg = Lpg {
            db,
            session,
            ids: HashMap::new(),
            ends: Vec::new(),
        };
        lpg.load(rt, g);
        lpg
    }

    /// A session on `db` as it is.
    pub(crate) fn attach(rt: &Runtime, db: Database) -> Lpg {
        let session = rt.block_on(db.session(OWNER, None, None)).unwrap();
        let mut lpg = Lpg {
            db,
            session,
            ids: HashMap::new(),
            ends: Vec::new(),
        };
        rt.block_on(lpg.number());
        lpg
    }

    /// Replaces the graph.
    pub(crate) fn load(&mut self, rt: &Runtime, g: &Graph) {
        rt.block_on(async {
            let s = &self.session;
            execute(s, "MATCH (n) DETACH DELETE n", Parameters::new())
                .await
                .unwrap();
            if !g.nodes.is_empty() {
                let (text, params) = insert(g);
                execute(s, &text, params).await.unwrap();
            }
            self.number().await;
        });
    }

    /// Reads which element has which `uid`.
    pub(crate) async fn number(&mut self) {
        self.ids.clear();
        self.ends.clear();
        for text in [
            "MATCH (n) RETURN n, n.uid",
            "MATCH (a)-[e]->(b) RETURN e, e.uid, a, b",
        ] {
            for row in execute(&self.session, text, Parameters::new())
                .await
                .unwrap()
            {
                if let [_, _, Value::Node(a), Value::Node(b)] = row.as_slice() {
                    self.ends.push((*a, *b));
                }
                match (&row[0], &row[1]) {
                    (Value::Node(id), Value::Int(uid)) => self.ids.insert((true, *id), *uid as u64),
                    (Value::Edge(id), Value::Int(uid)) => {
                        self.ids.insert((false, *id), *uid as u64)
                    }
                    _ => None,
                };
            }
        }
    }

    fn numbered(&self, v: Value) -> Value {
        let id = |node: bool, id: u64| self.ids.get(&(node, id)).copied().unwrap_or(u64::MAX);
        match v {
            Value::Node(x) => Value::Node(id(true, x)),
            Value::Edge(x) => Value::Edge(id(false, x)),
            Value::Path(p) => Value::Path(
                p.iter()
                    .enumerate()
                    .map(|(i, x)| id(i % 2 == 0, *x))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            Value::List(l) => Value::List(
                l.iter()
                    .map(|x| self.numbered(x.clone()))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            v => v,
        }
    }

    pub(crate) fn run(&self, rt: &Runtime, q: &Query) -> Outcome {
        let (text, params) = print(q, Dialect::Gql).unwrap();
        let shown = format!("{text}\n  with {params:?}");
        let before = resident();
        let run = execute(&self.session, &text, params);
        let ended = rt.block_on(async {
            tokio::pin!(run);
            let start = Instant::now();
            while start.elapsed() < PATIENCE {
                let step = Duration::from_millis(50);
                if let Ok(r) = tokio::time::timeout(step, &mut run).await {
                    return Some(r);
                }
                let now = resident();
                assert!(
                    now.saturating_sub(before) < MOST_MEMORY,
                    "lpg takes {} MiB, after {before} MiB before: {shown}\n  edges: {:?}",
                    now,
                    self.ends
                );
            }
            None
        });
        let Some(rows) = ended else {
            // Slow, or without an end: only a statement that has to visit
            // very many walks may be slow.
            let mut left = MANY_WALKS;
            for at in self.ends.iter().map(|e| e.0).collect::<BTreeSet<_>>() {
                walks(&self.ends, at, q.longest_path(), 0, &mut left);
            }
            assert!(
                left == 0,
                "lpg does not finish in {PATIENCE:?}: {shown}\n  edges: {:?}",
                self.ends
            );
            // The session is busy until the dropped statement has stopped.
            rt.block_on(async {
                while let Err((code, _)) =
                    execute(&self.session, "RETURN 1 AS a", Parameters::new()).await
                    && code == "25N03"
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            });
            return Err((UNFINISHED.to_owned(), TOO_MANY_WALKS.to_owned()));
        };
        let rows = rows?;
        Ok(rows
            .into_iter()
            .map(|r| r.into_iter().map(|v| self.numbered(v)).collect())
            .collect())
    }

    /// The graph as lpg stores it now, by lpg's identifiers.
    pub(crate) fn graph(&self, rt: &Runtime) -> Graph {
        let mut g = Graph::default();
        let read = |text: &str| {
            rt.block_on(execute(&self.session, text, Parameters::new()))
                .unwrap()
        };
        let names: Vec<&str> = super::r#gen::PROPS
            .iter()
            .map(|p| p.0)
            .chain(["uid", "l"])
            .collect();
        let props = |v: &str| {
            let texts: Vec<String> = names.iter().map(|k| format!("{v}.{k}")).collect();
            texts.join(", ")
        };
        let kept = |row: &[Value]| {
            names
                .iter()
                .zip(row)
                .filter(|(_, v)| !matches!(v, Value::Null))
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect()
        };
        for row in read(&format!("MATCH (n) RETURN n, {}", props("n"))) {
            let Value::Node(id) = row[0] else {
                unreachable!()
            };
            g.nodes.insert(
                id,
                Node {
                    labels: Default::default(),
                    props: kept(&row[1..]),
                },
            );
        }
        for l in super::r#gen::LABELS {
            for row in read(&format!("MATCH (n:{}) RETURN n", quote_plain(l))) {
                let Value::Node(id) = row[0] else {
                    unreachable!()
                };
                g.nodes.get_mut(&id).unwrap().labels.insert(l.to_owned());
            }
        }
        for t in super::r#gen::TYPES {
            for row in read(&format!(
                "MATCH (a)-[e:{t}]->(b) RETURN e, a, b, {}",
                props("e")
            )) {
                let (Value::Edge(id), Value::Node(from), Value::Node(to)) =
                    (&row[0], &row[1], &row[2])
                else {
                    unreachable!()
                };
                g.edges.insert(
                    *id,
                    Edge {
                        label: t.to_owned(),
                        from: *from,
                        to: *to,
                        props: kept(&row[3..]),
                    },
                );
            }
        }
        g
    }
}

/// The content of a graph without its identifiers: each node with what
/// three rounds of its neighbours say (Weisfeiler and Leman), and each edge
/// with its ends.
pub(crate) fn content(g: &Graph) -> Vec<String> {
    let mut name: BTreeMap<u64, String> = g
        .nodes
        .iter()
        .map(|(id, n)| (*id, format!("{n:?}")))
        .collect();
    let digest = |s: &str| {
        format!(
            "{:016x}",
            crate::test_support::random::murmur3(s.as_bytes())
        )
    };
    let mut out: Vec<String> = name.values().cloned().collect();
    for _ in 0..3 {
        let mut around: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        for e in g.edges.values() {
            let edge = format!("{}{:?}", e.label, e.props);
            around
                .entry(e.from)
                .or_default()
                .push(digest(&format!("out{edge}{}", name[&e.to])));
            around
                .entry(e.to)
                .or_default()
                .push(digest(&format!("in{edge}{}", name[&e.from])));
        }
        for (id, text) in &mut name {
            let mut near = around.remove(id).unwrap_or_default();
            near.sort();
            *text = digest(&format!("{text}{}", near.concat()));
        }
    }
    out.extend(name.into_values());
    out.extend(
        g.edges
            .values()
            .map(|e| format!("{}{:?}", e.label, e.props)),
    );
    out.sort();
    out
}

/// What the comparison of one statement says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The rows are right.
    Rows,
    /// Both fail, as they must.
    Failed,
    /// A risky statement failed where the reference, which evaluates less,
    /// did not; the code is one the statement predicts.
    Early,
    /// The reference does not decide.
    Skipped(&'static str),
    /// The class of the difference, which a shrunk statement must keep, and
    /// its text.
    Wrong(String, String),
}

/// Whether an engine may answer without evaluating an expression that
/// fails: a page or `EXISTS` stops early.
fn lazy(q: &Query) -> bool {
    let mut lazy = q.clauses.iter().any(|c| match c {
        Clause::Return(r) => r.page.limit.is_some(),
        Clause::Order(p) => p.limit.is_some(),
        _ => false,
    });
    q.walk(&mut |e| lazy |= matches!(e, Expr::Exists(_) | Expr::Scalar(_)));
    lazy
}

/// Judges what an engine returned for `s` against the reference's answer.
/// `slack` is 1 for lpg, whose float aggregates the bounds describe.
pub(crate) fn judge(
    s: &Statement,
    want: &Result<Answer, Fault>,
    got: &Outcome,
    slack: f64,
) -> Verdict {
    match (want, got) {
        (Err(Fault::Skip(why)), _) => Verdict::Skipped(why),
        (_, Err((code, _))) if code == UNFINISHED => Verdict::Skipped(TOO_MANY_WALKS),
        (Ok(answer), Ok(rows)) => match answer.wrong(rows, slack) {
            None => Verdict::Rows,
            Some(why) => Verdict::Wrong(
                "rows".to_owned(),
                format!("{why}\n  got:  {rows:?}\n  want: {:?}", answer.rows),
            ),
        },
        // Both fail for one reason, also in a statement that was not drawn
        // to fail: a value left its range.
        (Err(Fault::Code(want)), Err((code, _))) if want == code => Verdict::Failed,
        (want, Err((code, text))) => {
            if !s.risky || !risks(&s.query).contains(code.as_str()) {
                // The message without the place and the names.
                let class = text
                    .split([' ', '\''])
                    .take(5)
                    .collect::<Vec<_>>()
                    .join(" ");
                return Verdict::Wrong(
                    format!("error {class}"),
                    format!("{text}\n  want: {want:?}"),
                );
            }
            match want {
                Ok(_) => Verdict::Early,
                Err(_) => Verdict::Failed,
            }
        }
        (Err(Fault::Code(_)), Ok(_)) if lazy(&s.query) => Verdict::Skipped("a lazy error"),
        (Err(Fault::Code(code)), Ok(rows)) => Verdict::Wrong(
            format!("no error {code}"),
            format!("no error, but {code} was expected\n  got: {rows:?}"),
        ),
    }
}

/// Whether `s` writes the graph.
pub(crate) fn writes(s: &Statement) -> bool {
    s.query.clauses.iter().any(Clause::writes)
}

/// The most rows of a `SET` that [`expected`] takes in every order.
const MAX_SET_ROWS: usize = 40;

/// The random orders of the rows of a `SET` that [`expected`] tries.
const SHUFFLES: usize = 40;

/// The answer to `s` and the graph it leaves, by the reference evaluator.
pub(crate) fn expected(g: &Graph, s: &Statement) -> Eval<(Answer, Graph)> {
    let mut reference = Reference::new(g.clone());
    let want = reference.run(&s.query);
    if matches!(want, Err(Fault::Skip(_))) {
        return want.map(|a| (a, Graph::default()));
    }
    // A row that another one overwrites: with every row the last one once,
    // once with the rows reversed, and in random orders: a row that reads
    // what others write may need several of them in place.
    if reference.set_rows > MAX_SET_ROWS {
        return Err(Fault::Skip("a write of many rows"));
    }
    let shuffles = if reference.set_rows > 2 { SHUFFLES } else { 0 };
    for i in 0..reference.set_rows + shuffles {
        let mut other = Reference::new(g.clone());
        if i < reference.set_rows {
            (other.rotated, other.reversed) = (i, i == 0);
        } else {
            other.shuffled = Some(i as u64);
        }
        let answer = other.run(&s.query);
        let rows = |a: &Eval<Answer>| {
            let mut rows: Vec<String> = a
                .iter()
                .flat_map(|a| &a.rows)
                .map(|r| format!("{r:?}"))
                .collect();
            rows.sort();
            rows
        };
        if answer.is_err() != want.is_err()
            || rows(&answer) != rows(&want)
            || content(&other.graph) != content(&reference.graph)
        {
            return Err(Fault::Skip("a write that depends on the order of the rows"));
        }
    }
    want.map(|a| (a, reference.graph))
}

/// The elements of `is` that `must` does not hold, and the reverse.
pub(crate) fn graph_difference(is: &Graph, must: &Graph) -> Option<String> {
    let (is, must) = (content(is), content(must));
    let only = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter()
            .filter(|x| !b.contains(x) && x.len() > 16)
            .cloned()
            .collect()
    };
    (is != must).then(|| {
        format!(
            "the graph differs\n  got:  {:#?}\n  want: {:#?}",
            only(&is, &must),
            only(&must, &is)
        )
    })
}

/// Runs `s` on lpg and judges its rows, and for a statement that writes the
/// graph it leaves, which is rolled back.
pub(crate) fn check(rt: &Runtime, lpg: &Lpg, g: &Graph, s: &Statement) -> Verdict {
    let (want, after) = match expected(g, s) {
        Ok((answer, after)) => (Ok(answer), after),
        Err(Fault::Skip(why)) => return Verdict::Skipped(why),
        Err(e) => (Err(e), Graph::default()),
    };
    if !writes(s) {
        return judge(s, &want, &lpg.run(rt, &s.query), 1.0);
    }
    let tx = rt.block_on(lpg.session.begin(Default::default())).unwrap();
    let got = lpg.run(rt, &s.query);
    let verdict = match (&want, &got) {
        (Ok(_), Ok(_)) => match graph_difference(&lpg.graph(rt), &after) {
            None => judge(s, &want, &got, 1.0),
            Some(why) => Verdict::Wrong("graph".to_owned(), why),
        },
        _ => judge(s, &want, &got, 1.0),
    };
    rt.block_on(tx.rollback()).unwrap();
    verdict
}

/// The text of a statement and a graph, as a person can run them.
pub(crate) fn describe(g: &Graph, s: &Statement) -> String {
    let (text, params) = print(&s.query, Dialect::Gql).unwrap();
    let (load, values) = insert(g);
    format!("  graph: {load}\n  with {values:?}\n  statement: {text}\n  with {params:?}")
}
