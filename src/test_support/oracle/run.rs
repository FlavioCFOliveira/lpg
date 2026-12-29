//! Running a statement on lpg and judging its answer (rmp #467).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;

use super::ast::{Clause, Dialect, Expr, Page, Query, Return, print, quote_plain};
use super::eval::{Answer, Codes, Edge, FUEL, Fault, Got, Graph, Node, Reference, Ruling, pushed};
use super::r#gen::Statement;
use super::path_eval::{Refusal, refusals};
use super::value::Eval;
use crate::api::{Database, Parameters, Session, Transaction};
use crate::test_support::OWNER;
#[cfg(feature = "bolt")]
use crate::test_support::bolt::Remote;
use crate::types::Value;

pub(crate) type Rows = Vec<Vec<Value>>;
/// The error of a statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Failure {
    /// The GQLSTATUS, or Neo4j's own code.
    pub(crate) code: String,
    pub(crate) text: String,
    /// The rows that the engine gave before the error.
    pub(crate) before: Rows,
}

impl Failure {
    pub(crate) fn new(code: impl Into<String>, text: impl Into<String>) -> Failure {
        Failure {
            code: code.into(),
            text: text.into(),
            before: Rows::new(),
        }
    }
}

pub(crate) type Outcome = Result<Rows, Failure>;

/// lpg with one graph: the elements of a result are given the numbers of
/// the model, by their property `uid`.
pub(crate) struct Lpg {
    pub(crate) db: Database,
    pub(crate) session: Session,
    ids: HashMap<(bool, u64), u64>,
    /// The end nodes of every edge.
    ends: Vec<(u64, u64)>,
    /// The connection that the judged statements go through, instead of
    /// `session`.
    #[cfg(feature = "bolt")]
    remote: Option<Remote>,
}

/// The code of a statement that lpg did not finish in [`PATIENCE`] on a
/// graph of more than [`MANY_WALKS`] walks as long as its patterns allow, or
/// as many combinations of the walks of the path patterns that are joined.
pub(crate) const UNFINISHED: &str = "unfinished";
/// Why such a statement is not judged.
pub(crate) const TOO_MANY_WALKS: &str = "too many walks to finish in 20 s";
/// Why a statement is not judged whose path patterns, those of one subquery or
/// of consecutive `MATCH`es, have as many walks together (rmp #644).
pub(crate) const TOO_MANY_COMBINATIONS: &str =
    "too many combinations of the walks of a block to finish in 20 s";
/// The class of a statement that does not end although it has few walks: a
/// failure, but no answer to judge.
pub(crate) const SLOW: &str = "no end in 20 s";
const PATIENCE: Duration = Duration::from_secs(20);
const MANY_WALKS: u32 = 100_000;
/// The MiB that one statement may add to the process.
pub(super) const MOST_MEMORY: u64 = 1024;

/// The resident memory of this process, in MiB.
pub(super) fn resident() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib / 1024
}

/// The walks of at most `most` edges from `at`, over the edges not yet
/// `used`, in either direction, counted up to `left`. An edge is used once,
/// unless `repeats`.
fn walks(ends: &[(u64, u64)], at: u64, most: u32, used: u32, repeats: bool, left: &mut u32) {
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
            let used = if repeats { 0 } else { used | 1 << i };
            walks(ends, next, most - 1, used, repeats, left);
        }
    }
}

/// The walks of at most `most` edges from every node, up to [`MANY_WALKS`].
fn walks_of(ends: &[(u64, u64)], most: u32, repeats: bool) -> u32 {
    let mut left = MANY_WALKS;
    for at in ends.iter().map(|e| e.0).collect::<BTreeSet<_>>() {
        walks(ends, at, most, 0, repeats, &mut left);
    }
    MANY_WALKS - left
}

/// The most combinations of one walk for each path pattern of a block of `q`,
/// those of a subquery together with the statement around it: what a join of
/// the patterns may enumerate.
fn combinations(ends: &[(u64, u64)], q: &Query) -> u32 {
    let of = |(most, repeats): (u32, bool)| walks_of(ends, most, repeats).max(1);
    let block = |b: Vec<_>| b.into_iter().map(of).fold(1, u32::saturating_mul);
    q.joins().into_iter().map(block).max().unwrap_or(0)
}

/// Why `q`, which did not end, may be slow; `None` when it has to visit few
/// walks, so that it is a failure.
fn too_many(ends: &[(u64, u64)], q: &Query) -> Option<&'static str> {
    let of = |most, repeats| walks_of(ends, most, repeats);
    // One pattern may repeat elements while another does not: the larger of
    // the two counts is taken.
    let one = match q.repeats() {
        true => of(q.reach(), true).max(of(q.longest_path(), false)),
        false => of(q.longest_path(), false),
    };
    // The walks of several path patterns of one `MATCH` are joined.
    let mut patterns = Vec::new();
    q.patterns(&mut patterns);
    let joined = patterns.iter().map(|p| p.len() as u32).max().unwrap_or(1);
    if one.saturating_pow(joined.max(1)) >= MANY_WALKS {
        Some(TOO_MANY_WALKS)
    } else if combinations(ends, q) >= MANY_WALKS {
        Some(TOO_MANY_COMBINATIONS)
    } else {
        None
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
        let (a, b) = if e.directed { ("-", "->") } else { ("~", "~") };
        parts.push(format!(
            "(n{}){a}[:{} {{{}}}]{b}(n{})",
            e.from,
            quote_plain(&e.label),
            fields(&e.props),
            e.to
        ));
    }
    (format!("INSERT {}", parts.join(", ")), params)
}

pub(crate) async fn execute(s: &Session, text: &str, params: Parameters) -> Outcome {
    let mut rows = Rows::new();
    let run = async {
        let mut stream = s.execute(text, params).await?;
        while let Some(row) = stream.next().await? {
            rows.push(row);
        }
        Ok::<_, crate::Error>(())
    };
    match run.await {
        Ok(()) => Ok(rows),
        Err(e) => Err(Failure {
            code: e.code().to_string(),
            text: e.to_string(),
            before: rows,
        }),
    }
}

impl Lpg {
    pub(crate) fn new(rt: &Runtime, db: Database, g: &Graph) -> Lpg {
        let session = rt.block_on(db.session(OWNER, None, None)).unwrap();
        let mut lpg = Lpg {
            db,
            session,
            ids: HashMap::new(),
            ends: Vec::new(),
            #[cfg(feature = "bolt")]
            remote: None,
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
            #[cfg(feature = "bolt")]
            remote: None,
        };
        rt.block_on(lpg.number());
        lpg
    }

    /// Sends the judged statements through Bolt from now on.
    #[cfg(feature = "bolt")]
    pub(crate) fn over_bolt(mut self, rt: &Runtime, rng: &mut rand::rngs::ChaCha8Rng) -> Lpg {
        self.remote = Some(rt.block_on(Remote::to(&self.db, rng)));
        self
    }

    /// Closes the connection of [`Lpg::over_bolt`].
    pub(crate) fn hang_up(&mut self, rt: &Runtime) {
        #[cfg(feature = "bolt")]
        if let Some(r) = self.remote.take() {
            rt.block_on(r.leave());
        }
        #[cfg(not(feature = "bolt"))]
        let _ = (rt, &self.session);
    }

    /// Runs a judged statement, through Bolt or through the Rust API.
    async fn send(&self, text: &str, params: Parameters) -> Outcome {
        #[cfg(feature = "bolt")]
        if let Some(r) = &self.remote {
            let (rows, end) = r.rows_to_end(text, &params).await;
            return match end {
                Ok(()) => Ok(rows),
                Err(e) => Err(Failure {
                    code: e.code().to_string(),
                    text: e.to_string(),
                    before: rows,
                }),
            };
        }
        execute(&self.session, text, params).await
    }

    /// Starts the transaction that a judged write is rolled back in.
    pub(crate) fn begin(&self, rt: &Runtime) -> Option<Transaction> {
        #[cfg(feature = "bolt")]
        if let Some(r) = &self.remote {
            rt.block_on(r.control(crate::bolt::tag::BEGIN)).unwrap();
            return None;
        }
        Some(rt.block_on(self.session.begin(Default::default())).unwrap())
    }

    /// Ends `tx`; `failed` says that its statement failed, after which Bolt
    /// has rolled it back already.
    pub(crate) fn roll_back(&self, rt: &Runtime, tx: Option<Transaction>, failed: bool) {
        if let Some(tx) = tx {
            rt.block_on(tx.rollback()).unwrap();
        }
        #[cfg(feature = "bolt")]
        if let Some(r) = &self.remote
            && !failed
        {
            rt.block_on(r.control(crate::bolt::tag::ROLLBACK)).unwrap();
        }
        #[cfg(not(feature = "bolt"))]
        let _ = failed;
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
            "MATCH (a)~[e]~(b) RETURN e, e.uid, a, b",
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
        // What the storage of the test keeps is no memory of lpg.
        let kept = || crate::storage::fault::kept() >> 20;
        let (before, kept_before) = (resident(), kept());
        let run = self.send(&text, params);
        let ended = rt.block_on(async {
            tokio::pin!(run);
            let start = Instant::now();
            while start.elapsed() < PATIENCE {
                let step = Duration::from_millis(50);
                if let Ok(r) = tokio::time::timeout(step, &mut run).await {
                    return Some(r);
                }
                let (now, kept) = (resident(), kept().saturating_sub(kept_before));
                assert!(
                    now.saturating_sub(before + kept) < MOST_MEMORY,
                    "the process takes {now} MiB, {kept} of them for the storage of the test, \
                     after {before} MiB before: {shown}\n  edges: {:?}",
                    self.ends
                );
            }
            None
        });
        if resident().saturating_sub(before) >= MOST_MEMORY / 2 {
            println!(
                "memory: {} MiB, {} of them for the storage of the test, after {before}: {shown}",
                resident(),
                kept().saturating_sub(kept_before)
            );
        }
        let Some(rows) = ended else {
            let why = match too_many(&self.ends, q) {
                Some(why) => why.to_owned(),
                None => format!("{SLOW}: {shown}\n  edges: {:?}", self.ends),
            };
            #[cfg(feature = "bolt")]
            assert!(
                !self.remote.as_ref().is_some_and(Remote::lost),
                "too many walks for a statement through Bolt: {shown}"
            );
            // The session is busy until the dropped statement has stopped.
            rt.block_on(async {
                while let Err(e) = execute(&self.session, "RETURN 1 AS a", Parameters::new()).await
                    && e.code == "25N03"
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            });
            return Err(Failure::new(UNFINISHED, &why));
        };
        let numbered = |rows: Rows| -> Rows {
            rows.into_iter()
                .map(|r| r.into_iter().map(|v| self.numbered(v)).collect())
                .collect()
        };
        rows.map(numbered).map_err(|e| Failure {
            before: numbered(e.before),
            ..e
        })
    }

    /// The graph as lpg stores it now, by lpg's identifiers.
    pub(crate) fn graph(&self, rt: &Runtime) -> Graph {
        let mut g = Graph::default();
        let read = |text: &str| rt.block_on(self.send(text, Parameters::new())).unwrap();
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
        let both = super::r#gen::TYPES.map(|t| [(t, "-", "->"), (t, "~", "~")]);
        for (t, open, close) in both.into_iter().flatten() {
            for row in read(&format!(
                "MATCH (a){open}[e:{t}]{close}(b) RETURN e, a, b, {}",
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
                        directed: open == "-",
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
            let (out, into) = if e.directed {
                ("out", "in")
            } else {
                ("with", "with")
            };
            around
                .entry(e.from)
                .or_default()
                .push(digest(&format!("{out}{edge}{}", name[&e.to])));
            around
                .entry(e.to)
                .or_default()
                .push(digest(&format!("{into}{edge}{}", name[&e.from])));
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
    /// lpg fails on a row that the answer needs, after the right rows.
    Failed,
    /// lpg fails, and the reference says why it may ([`Ruling::Free`]).
    Early(&'static str),
    /// The reference does not decide.
    Skipped(&'static str),
    /// The class of the difference, which a shrunk statement must keep, and
    /// its text.
    Wrong(String, String),
}

/// The codes that an engine may give for `s` although the reference meets
/// none: only for a statement drawn to fail somewhere.
pub(crate) fn extra(s: &Statement) -> Codes {
    if s.risky {
        pushed(&s.query)
    } else {
        Codes::new()
    }
}

impl Refusal {
    /// Whether `text` is the message of lpg for this refusal.
    pub(super) fn is_in(&self, text: &str) -> bool {
        text.contains(match self {
            Refusal::Shares => "only the variables of its end nodes",
            Refusal::Circle => {
                "path patterns with a path search prefix read each other's variables"
            }
        })
    }
}

/// Judges a statement whose pattern GQL refuses ([`refusals`]; rmp #614,
/// #627); `None` for any other. A right refusal does not count as judged.
pub(crate) fn refused(s: &Statement, run: impl FnOnce() -> Outcome) -> Option<Verdict> {
    let why = refusals(&s.query);
    if why.is_empty() {
        return None;
    }
    Some(match run() {
        Err(e) if e.code == "42000" && why.iter().any(|r| r.is_in(&e.text)) => {
            Verdict::Skipped("a pattern that GQL refuses")
        }
        // Only a shrunk statement has lost a variable that it reads.
        Err(e) if e.code == "42002" => Verdict::Skipped("a variable that is not defined"),
        Err(e) if e.code == UNFINISHED => unfinished(&e),
        // The class tells another refusal apart, so that shrinking keeps this
        // one.
        got => {
            let other = got.as_ref().err().map(|e| class_of(&e.text));
            let class = format!("not refused: {:?} {}", why[0], other.unwrap_or_default());
            Verdict::Wrong(class, format!("{got:?}"))
        }
    })
}

/// The verdict of a statement that did not end.
pub(crate) fn unfinished(e: &Failure) -> Verdict {
    let many = [TOO_MANY_WALKS, TOO_MANY_COMBINATIONS];
    match many.into_iter().find(|why| e.text == *why) {
        Some(why) => Verdict::Skipped(why),
        None => Verdict::Wrong(SLOW.to_owned(), e.text.clone()),
    }
}

/// Judges what lpg returned for `s` against the reference's answer.
pub(crate) fn judge(s: &Statement, want: &Answer, got: &Outcome) -> Verdict {
    let (what, text) = match got {
        Err(e) if e.code == UNFINISHED => return unfinished(e),
        Err(e) => (Got::Error(Some(&e.code), Some(&e.before)), e.text.as_str()),
        Ok(rows) => (Got::Rows(rows), ""),
    };
    match want.judge(&what, 1.0, &extra(s), writes(s)) {
        Ruling::Right => Verdict::Rows,
        Ruling::Failed => Verdict::Failed,
        Ruling::Free(why) => Verdict::Early(why),
        Ruling::Wrong(class, why) if text.is_empty() => Verdict::Wrong(class, why),
        Ruling::Wrong(class, why) => Verdict::Wrong(
            format!("{class}: {}", class_of(text)),
            format!("{text}\n  {why}"),
        ),
    }
}

/// The message `text` without the place and the names: two failures with one
/// cause have one class.
pub(super) fn class_of(text: &str) -> String {
    let most = if text.starts_with("42") { 16 } else { 5 };
    let message: Vec<&str> = (text.split([' ', '\'']))
        .take_while(|w| *w != "(at")
        .filter(|w| !w.contains(|c: char| c.is_ascii_digit()) || text.starts_with("42002"))
        .take(most)
        .collect();
    message.join(" ")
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
    expected_within(g, s, FUEL)
}

/// [`expected`], given up after `fuel` steps of the reference.
pub(crate) fn expected_within(g: &Graph, s: &Statement, fuel: u32) -> Eval<(Answer, Graph)> {
    let mut reference = Reference::new(g.clone());
    reference.fuel = fuel;
    let want = reference.run(&s.query)?;
    if reference.open {
        return Err(Fault::Skip("a choice among paths"));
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
        other.fuel = fuel;
        if i < reference.set_rows {
            (other.rotated, other.reversed) = (i, i == 0);
        } else {
            other.shuffled = Some(i as u64);
        }
        let answer = other.run(&s.query)?;
        let rows = |a: &Answer| {
            let mut rows: Vec<String> = a.rows.iter().map(|r| format!("{r:?}")).collect();
            rows.sort();
            (rows, a.faults.len())
        };
        // A statement that fails leaves no graph, and which of its rows
        // fails first is open.
        let same = if want.fails() && answer.fails() {
            true
        } else {
            rows(&answer) == rows(&want) && content(&other.graph) == content(&reference.graph)
        };
        if !same {
            return Err(Fault::Skip("a write that depends on the order of the rows"));
        }
    }
    Ok((want, reference.graph))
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
    if let Some(v) = refused(s, || lpg.run(rt, &s.query)) {
        return v;
    }
    let (want, after) = match expected(g, s) {
        Ok(want) => want,
        Err(Fault::Skip(why)) => return Verdict::Skipped(why),
        Err(e) => unreachable!("an error of a row outside its row: {e:?}"),
    };
    if !writes(s) {
        return judge(s, &want, &lpg.run(rt, &s.query));
    }
    let tx = lpg.begin(rt);
    let got = lpg.run(rt, &s.query);
    let verdict = written(rt, lpg, s, (&want, &after), &got);
    lpg.roll_back(rt, tx, got.is_err());
    match verdict {
        // Nothing that a failing statement wrote is stored.
        Verdict::Failed | Verdict::Early(_) => match graph_difference(&lpg.graph(rt), g) {
            None => verdict,
            Some(why) => Verdict::Wrong("a failed write is stored".to_owned(), why),
        },
        verdict => verdict,
    }
}

/// The rows that the reference has after each `MATCH` of `s` itself, to tell a
/// slow statement from one with many rows.
pub(crate) fn rows_after_matches(g: &Graph, s: &Statement) -> String {
    let mut out = Vec::new();
    for (i, c) in s.query.clauses.iter().enumerate() {
        if !matches!(c, Clause::Match { .. }) {
            continue;
        }
        let mut s = s.clone();
        s.query.clauses.truncate(i + 1);
        s.query.clauses.push(Clause::Return(Return {
            distinct: false,
            items: vec![(Expr::Lit(Value::Int(1), false), "c".to_owned())],
            group: None,
            having: None,
            select: false,
            page: Page::default(),
        }));
        out.push(match expected(g, &s) {
            Ok((a, _)) => format!("clause {i}: {} rows", a.rows.len()),
            Err(e) => format!("clause {i}: {e:?}"),
        });
    }
    out.join(", ")
}

/// Judges the rows of the write `s` and the graph that lpg now holds, when
/// the statement succeeded and had to.
pub(crate) fn written(
    rt: &Runtime,
    lpg: &Lpg,
    s: &Statement,
    (want, after): (&Answer, &Graph),
    got: &Outcome,
) -> Verdict {
    if got.is_ok()
        && !want.fails()
        && let Some(why) = graph_difference(&lpg.graph(rt), after)
    {
        return Verdict::Wrong("graph".to_owned(), why);
    }
    judge(s, want, got)
}

/// The text of a statement and a graph, as a person can run them.
pub(crate) fn describe(g: &Graph, s: &Statement) -> String {
    let (text, params) = print(&s.query, Dialect::Gql).unwrap();
    let (load, values) = insert(g);
    format!("  graph: {load}\n  with {values:?}\n  statement: {text}\n  with {params:?}")
}

/// rmp #644: the path patterns of an `EXISTS` are joined with each other,
/// also those of its two `MATCH`es.
#[test]
fn the_patterns_of_a_subquery_are_counted_together() {
    use super::ast::{Expr, Path, Quant};
    use super::path::{Mode, Pat, Prefix, Rules, Way};

    // The edges between the two nodes of the seed 6CD666DFD6645204.
    let ends = [
        (1, 0),
        (1, 1),
        (1, 1),
        (0, 1),
        (1, 0),
        (1, 0),
        (1, 1),
        (0, 1),
        (0, 1),
    ];
    let find = |repeatable, patterns: &[(Option<Mode>, u32)]| Clause::Match {
        optional: false,
        rules: Rules {
            repeatable,
            ..Rules::default()
        },
        paths: (patterns.iter())
            .map(|(mode, edges)| {
                let edge = Pat::Edge(Default::default(), Way::RIGHT, false);
                let quant = Quant {
                    min: *edges,
                    max: Some(*edges),
                };
                let prefix = Prefix {
                    mode: *mode,
                    ..Prefix::default()
                };
                Path {
                    rich: Some(Box::new((prefix, Pat::Quant(Box::new(edge), quant)))),
                    ..Path::default()
                }
            })
            .collect(),
        cond: None,
    };
    let exists = |clauses| Query {
        clauses: vec![
            find(None, &[(None, 2)]),
            Clause::Filter(Expr::Exists(Box::new(Query { clauses }))),
        ],
    };
    // From node 1 six edges to node 0 and three loops, from node 0 six edges.
    assert_eq!(walks_of(&ends, 1, false), 15);
    assert_eq!(walks_of(&ends, 2, true), 15 + 6 * 6 + 3 * 9 + 6 * 9);
    let first = find(None, &[(None, 3), (None, 1)]);
    let second = find(Some(true), &[(None, 3), (Some(Mode::Acyclic), 4)]);
    let three = walks_of(&ends, 3, false);
    // The pattern around the subquery, for each of whose rows it runs.
    let outer = walks_of(&ends, 2, false);
    for (q, count, why) in [
        // The seed: two patterns in each of the two `MATCH`es.
        (
            exists(vec![first.clone(), second]),
            u32::MAX,
            Some(TOO_MANY_COMBINATIONS),
        ),
        // Neither of two consecutive `MATCH`es alone has too many.
        (
            exists(vec![first.clone(), first.clone()]),
            u32::MAX,
            Some(TOO_MANY_COMBINATIONS),
        ),
        // The subquery alone has few, but it runs for each row around it.
        (
            exists(vec![first.clone()]),
            outer * three * 15,
            Some(TOO_MANY_COMBINATIONS),
        ),
        (
            exists(vec![find(None, &[(None, 1), (None, 1)])]),
            outer * 15 * 15,
            None,
        ),
    ] {
        assert_eq!(combinations(&ends, &q), count);
        assert_eq!(too_many(&ends, &q), why);
    }
    // The verdict of each: a block with few combinations is a failure.
    let verdict = |why: &str| unfinished(&Failure::new(UNFINISHED, why));
    assert!(matches!(
        verdict(TOO_MANY_COMBINATIONS),
        Verdict::Skipped(TOO_MANY_COMBINATIONS)
    ));
    assert!(matches!(verdict("no end in 20 s: MATCH"), Verdict::Wrong(class, _) if class == SLOW));
}
