//! Rows whose columns the slots share (rmp #673; `query::plan::frame`).
//!
//! The oracle is the same statement with a column per slot
//! ([`super::WHOLE_ROWS`]): a slot whose column was given away too early
//! reads the value of another one, without an error. The statements are
//! generated, of several parts, and read their variables late: in later
//! parts, in subqueries, in calls, after `OPTIONAL`, in `ORDER BY` over
//! columns that are not returned, in `HAVING`, and in writes.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::spill_ops_tests::support_spill::encoded;
use super::tests::support::session;
use super::{Params, WHOLE_ROWS, collect, run};
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;

/// A small graph with cycles, parallel edges, a loop and a lone node.
const GRAPH: &str = "INSERT (a:N {k: 1}), (b:N {k: 2}), (c:M {k: 3}), (d:M {k: 4}), (e:N&M {k: 5}), \
     (:N {k: 6}), (a)-[:R {w: 1}]->(b), (b)-[:R {w: 2}]->(c), (c)-[:S {w: 3}]->(a), \
     (c)-[:R {w: 4}]->(d), (d)-[:S {w: 5}]->(e), (e)-[:R {w: 6}]->(e), (a)-[:S {w: 7}]->(b)";

/// What the statement `text` gives, in a transaction that is dropped: its
/// rows bit for bit and the graph after it, or the code of its error.
fn outcome(e: &Engine, text: &str, whole: bool) -> Result<[Vec<Vec<u8>>; 2], String> {
    WHOLE_ROWS.with(|w| w.set(whole));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut rows = |text: &str| {
        run(text, &mut tx, &session(), &Params::new())
            .and_then(|mut c| collect(&mut c, &mut tx))
            .map(|r| encoded(&r))
            .map_err(|e| e.status().to_string())
    };
    let r = rows(text).and_then(|r| {
        let mut graph =
            rows("MATCH (n) OPTIONAL MATCH (n)-[e]->(m) RETURN n.k AS a, e.w AS b, m.k AS c")?;
        graph.sort();
        Ok([r, graph])
    });
    WHOLE_ROWS.with(|w| w.set(false));
    r
}

/// The number of columns of the rows of `text`, and of its slots.
fn widths(e: &Engine, text: &str) -> (usize, usize) {
    let (columns, slots, _) = checked(e, text);
    (columns, slots)
}

/// [`widths`], and the number of path matchers of the plan of `text`, which
/// passes the checks of `query::plan::frame::check`.
fn checked(e: &Engine, text: &str) -> (usize, usize, usize) {
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let p = super::prepare(text, &mut tx, &session(), &Params::new()).unwrap();
    let matchers = crate::query::plan::frame::check(&p.plan);
    (p.plan.width, p.plan.names.len(), matchers)
}

/// A statement being generated, with the variables in scope by kind.
struct Draw<'a> {
    rng: &'a mut ChaCha8Rng,
    /// Names given out, by all the parts.
    names: &'a mut usize,
    nodes: Vec<String>,
    /// Integers or NULL.
    ints: Vec<String>,
    /// Lists, and group variables.
    lists: Vec<String>,
    paths: Vec<String>,
}

impl Draw<'_> {
    fn below(&mut self, n: usize) -> usize {
        self.rng.random_range(0..n)
    }

    fn name(&mut self, kind: &str) -> String {
        *self.names += 1;
        format!("{kind}{}", self.names)
    }

    fn pick(&mut self, from: impl Fn(&Self) -> &Vec<String>) -> Option<String> {
        let n = from(self).len();
        (n > 0).then(|| {
            let i = self.below(n);
            from(self)[i].clone()
        })
    }

    fn label(&mut self) -> &'static str {
        ["", ":N", ":M", ":N|M"][self.below(4)]
    }

    /// An integer expression.
    fn int(&mut self, depth: usize) -> String {
        let n = if depth == 0 { 5 } else { 13 };
        match self.below(n) {
            0 => self.below(7).to_string(),
            1 | 2 => self.pick(|d| &d.ints).unwrap_or_else(|| "2".into()),
            3 => self
                .pick(|d| &d.nodes)
                .map_or("3".into(), |n| format!("{n}.k")),
            4 => match self.pick(|d| &d.paths) {
                Some(p) => format!("PATH_LENGTH({p})"),
                None => self
                    .pick(|d| &d.lists)
                    .map_or("4".into(), |l| format!("CARDINALITY({l})")),
            },
            5 | 6 => format!("({} + {})", self.int(depth - 1), self.int(depth - 1)),
            7 => format!(
                "CASE WHEN {} THEN {} ELSE {} END",
                self.test(depth - 1),
                self.int(depth - 1),
                self.int(depth - 1)
            ),
            8 => format!("COALESCE({}, {})", self.int(depth - 1), self.int(depth - 1)),
            9 => {
                let x = self.name("l");
                let y = self.name("l");
                let (a, b) = (self.int(depth - 1), self.int(depth - 1));
                self.ints.extend([x.clone(), y.clone()]);
                let e = self.int(depth - 1);
                self.ints.truncate(self.ints.len() - 2);
                format!("LET {x} = {a}, {y} = {b} IN {x} + {e} - {y} END")
            }
            10 | 11 => {
                let (m, q) = self.inner(depth);
                format!("VALUE {{ {m} RETURN COUNT(*) + SUM({q}.k) AS v }}")
            }
            _ => {
                let (m, q) = self.inner(depth);
                format!("VALUE {{ {m} RETURN {q}.k AS v ORDER BY v DESC LIMIT 1 }}")
            }
        }
    }

    /// A condition.
    fn test(&mut self, depth: usize) -> String {
        let n = if depth == 0 { 3 } else { 6 };
        match self.below(n) {
            0 | 1 => {
                let op = ["<", ">=", "<>", "="][self.below(4)];
                format!("{} {op} {}", self.int(depth), self.int(depth))
            }
            2 => format!("{} IS NOT NULL", self.int(depth)),
            3 => format!("({} OR {})", self.test(depth - 1), self.test(depth - 1)),
            _ => {
                let (m, _) = self.inner(depth);
                format!("EXISTS {{ {m} }}")
            }
        }
    }

    /// A `MATCH` of a subquery, which may read the variables outside, and one
    /// of its nodes.
    fn inner(&mut self, depth: usize) -> (String, String) {
        let from = self.pick(|d| &d.nodes).unwrap_or_default();
        let q = self.name("q");
        self.nodes.push(q.clone());
        let test = self.test(depth - 1);
        self.nodes.pop();
        let arrow = ["-[]->", "<-[]-", "-[]-"][self.below(3)];
        (format!("MATCH ({from}){arrow}({q}) WHERE {test}"), q)
    }

    /// A pattern of one or two edges, from a node in scope when there is one.
    fn pattern(&mut self) -> String {
        let mut out = match self.pick(|d| &d.nodes) {
            Some(n) if self.below(5) > 0 => format!("({n})"),
            _ => {
                let n = self.name("n");
                let label = [":N", ":M"][self.below(2)];
                self.nodes.push(n.clone());
                format!("({n}{label})")
            }
        };
        for _ in 0..=self.below(2) {
            let ty = ["", ":R", ":S"][self.below(3)];
            let e = self.name("e");
            let edge = match self.below(4) {
                0 => format!("<-[{e}{ty}]-"),
                1 => format!("-[{e}{ty}]-"),
                2 => format!("-[{ty}]->"),
                _ => format!("-[{e}{ty}]->"),
            };
            let to = match self.pick(|d| &d.nodes) {
                Some(n) if self.below(6) == 0 => n,
                _ => {
                    let n = self.name("n");
                    let label = self.label();
                    self.nodes.push(n.clone());
                    format!("{n}{label}")
                }
            };
            out.push_str(&format!("{edge}({to})"));
        }
        out
    }

    /// A clause that extends the rows.
    fn clause(&mut self, depth: usize) -> String {
        match self.below(12) {
            0 | 1 => {
                let p = self.pattern();
                if self.below(2) == 0 {
                    return format!("MATCH {p}");
                }
                let t = self.test(1);
                format!("MATCH {p} WHERE {t}")
            }
            2 | 3 => {
                let p = self.pattern();
                let t = self.test(1);
                match self.below(3) {
                    0 => format!("OPTIONAL {{ MATCH {p} WHERE {t} }}"),
                    1 => {
                        // One that often nothing reads.
                        let v = self.name("p");
                        self.paths.push(v.clone());
                        format!("OPTIONAL MATCH {v} = {p} WHERE {t}")
                    }
                    _ => format!("OPTIONAL MATCH {p} WHERE {t}"),
                }
            }
            4 => {
                let Some(from) = self.pick(|d| &d.nodes) else {
                    return self.clause(depth);
                };
                let [p, x, e, y, to] = ["p", "x", "e", "y", "n"].map(|k| self.name(k));
                // An outer variable that only the iterations read, beside their
                // own nodes.
                let inner = self.below(3) > 0;
                let outer = self.int(0);
                let t = format!("{x}.k + {outer} <> {y}.k * {}", self.below(3));
                let cond = if inner {
                    format!(" WHERE {t}")
                } else {
                    String::new()
                };
                let select =
                    ["", "ANY SHORTEST ", "ALL SHORTEST ", "SHORTEST 2 GROUPS "][self.below(4)];
                self.paths.push(p.clone());
                self.lists.extend([x.clone(), e.clone(), y.clone()]);
                self.nodes.push(to.clone());
                format!("MATCH {select}{p} = ({from})(({x})-[{e}]->({y}){cond}){{0,2}}({to})")
            }
            5 | 6 => {
                let v = self.name("v");
                let e = self.int(2);
                self.ints.push(v.clone());
                format!("LET {v} = {e}")
            }
            7 => format!("FILTER {}", self.test(2)),
            8 => {
                let v = self.name("v");
                let list = format!("[{}, {}]", self.int(1), self.int(1));
                self.ints.push(v.clone());
                if self.below(2) == 0 {
                    return format!("FOR {v} IN {list}");
                }
                let i = self.name("v");
                self.ints.push(i.clone());
                format!("FOR {v} IN {list} WITH ORDINALITY {i}")
            }
            9 | 10 if depth > 0 => {
                let r = self.name("v");
                let r2 = self.name("v");
                let optional = ["", "OPTIONAL "][self.below(2)];
                let mut args: Vec<String> = Vec::new();
                for v in self.nodes.iter().chain(&self.ints).chain(&self.paths) {
                    if self.rng.random_range(0..2) == 0 {
                        args.push(v.clone());
                    }
                }
                let kept =
                    |all: &Vec<String>| all.iter().filter(|v| args.contains(v)).cloned().collect();
                let mut body = Draw {
                    nodes: kept(&self.nodes),
                    ints: kept(&self.ints),
                    lists: Vec::new(),
                    paths: kept(&self.paths),
                    rng: self.rng,
                    names: self.names,
                };
                let (f, g) = (body.int(1), body.int(1));
                let mut text = body.clauses(depth - 1);
                let e = body.int(1);
                let e2 = body.int(1);
                text.push_str(&match body.below(4) {
                    0 => format!(
                        " RETURN COUNT(*) + {} AS {r}, COUNT(*) AS {r2}",
                        body.below(3)
                    ),
                    1 => {
                        let op = ["UNION ALL", "UNION", "EXCEPT", "OTHERWISE"][body.below(4)];
                        format!(
                            " RETURN {e} AS {r}, {e2} AS {r2} {op} RETURN {f} AS {r}, {g} AS {r2}"
                        )
                    }
                    2 => {
                        format!(" RETURN {e} AS {r}, {e2} AS {r2} ORDER BY {r} DESC, {r2} LIMIT 2")
                    }
                    _ => format!(" RETURN {e} AS {r}, {e2} AS {r2}"),
                });
                self.ints.extend([r, r2]);
                format!("{optional}CALL ({}) {{ {text} }}", args.join(", "))
            }
            _ => self.next(),
        }
    }

    /// The end of a part, which hides some of the variables.
    fn next(&mut self) -> String {
        let order = match self.below(3) {
            // Over variables that the next part may not see.
            0 => format!(" ORDER BY {}", self.int(1)),
            1 => format!(" ORDER BY {} DESC LIMIT 7", self.int(1)),
            _ => String::new(),
        };
        let mut keep = |all: &mut Vec<String>| all.retain(|_| self.rng.random_range(0..3) > 0);
        let mut nodes = std::mem::take(&mut self.nodes);
        let mut ints = std::mem::take(&mut self.ints);
        let mut paths = std::mem::take(&mut self.paths);
        keep(&mut nodes);
        keep(&mut ints);
        keep(&mut paths);
        self.lists.clear();
        let kept: Vec<String> = nodes.iter().chain(&ints).chain(&paths).cloned().collect();
        if kept.is_empty() {
            (self.nodes, self.ints, self.paths) = (nodes, ints, paths);
            let v = self.name("v");
            self.ints.push(v.clone());
            return format!("RETURN 5 AS {v} NEXT");
        }
        let kept_text = kept.join(", ");
        match self.below(4) {
            0 => {
                let (c, s) = (self.name("v"), self.name("v"));
                (self.nodes, self.ints, self.paths) = (nodes, ints, paths);
                let of = self.int(1);
                self.ints.extend([c.clone(), s.clone()]);
                format!(
                    "RETURN {kept_text}, COUNT(*) AS {c}, SUM({of}) + COUNT(DISTINCT {of}) AS {s} \
                     GROUP BY {kept_text} NEXT"
                )
            }
            1 => {
                (self.nodes, self.ints, self.paths) = (nodes, ints, paths);
                format!("RETURN DISTINCT {kept_text} NEXT")
            }
            _ => {
                (self.nodes, self.ints, self.paths) = (nodes, ints, paths);
                format!("RETURN {kept_text}{order} NEXT")
            }
        }
    }

    fn clauses(&mut self, depth: usize) -> String {
        let n = if depth == 2 {
            3 + self.below(4)
        } else {
            1 + self.below(2)
        };
        let all: Vec<String> = (0..n).map(|_| self.clause(depth)).collect();
        all.join(" ")
    }

    /// The last part, which reads what is left; `write`: after a write.
    fn end(&mut self, write: bool) -> String {
        let mut out = String::new();
        if write {
            let (a, b) = (self.int(1), self.int(1));
            let n = self.pick(|d| &d.nodes);
            match (self.below(4), n) {
                (0 | 1, Some(n)) => {
                    let m = self.name("n");
                    out = format!("INSERT ({n})-[:R {{w: {a}}}]->({m}:N {{k: {b}}}) ");
                    self.nodes.push(m);
                }
                (2, Some(n)) => out = format!("SET {n}.k = {a}, {n}.j = {b} "),
                (3, Some(n)) => {
                    let v = self.name("v");
                    self.ints.push(v.clone());
                    out = format!("LET {v} = {a} DETACH DELETE {n} ");
                    self.nodes.clear();
                    self.paths.clear();
                    self.lists.clear();
                }
                _ => {
                    let m = self.name("n");
                    out = format!("INSERT ({m}:M {{k: {a}, j: {b}}}) ");
                    self.nodes.push(m);
                }
            }
        }
        let mut columns: Vec<String> = self.ints.clone();
        columns.extend(self.nodes.iter().map(|n| format!("{n}.k")));
        columns.extend(self.paths.iter().map(|p| format!("PATH_LENGTH({p})")));
        columns.extend(self.lists.iter().map(|l| format!("CARDINALITY({l})")));
        // Few or many: a variable read here is alive to the end.
        let read = self.below(4);
        columns.retain(|_| self.rng.random_range(0..4) < read);
        columns.push(self.int(2));
        let items: Vec<String> = columns
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c} AS c{i}"))
            .collect();
        out.push_str(&format!("RETURN {}", items.join(", ")));
        if self.below(3) == 0 {
            out.push_str(&format!(" ORDER BY {}", self.int(1)));
        }
        out
    }
}

/// A statement; whether it writes.
fn statement(rng: &mut ChaCha8Rng) -> (String, bool) {
    let write = rng.random_range(0..4) == 0;
    let union = !write && rng.random_range(0..5) == 0;
    let mut names = 0;
    let mut one = |rng: &mut ChaCha8Rng| {
        let mut d = Draw {
            rng,
            names: &mut names,
            nodes: Vec::new(),
            ints: Vec::new(),
            lists: Vec::new(),
            paths: Vec::new(),
        };
        let body = d.clauses(2);
        (body, d.end(write), [d.int(1), d.int(1), d.int(1)])
    };
    let (body, end, x) = one(rng);
    if !union {
        return (format!("{body} {end}"), write);
    }
    let (other, _, y) = one(rng);
    let op = ["UNION ALL", "UNION", "EXCEPT ALL", "INTERSECT", "OTHERWISE"][rng.random_range(0..5)];
    let columns = |[a, b, c]: [String; 3]| format!("RETURN {a} AS u, {b} AS v, {c} AS w");
    let mut text = format!("{body} {} {op} {other} {}", columns(x), columns(y));
    if rng.random_range(0..2) == 0 {
        text.push_str(" NEXT FOR i IN [1, 2] RETURN w, i, u - v AS d");
    }
    (text, write)
}

lpg_test! {
    /// rmp #673: generated statements of several parts give the same rows,
    /// the same graph and the same errors whether their slots share columns
    /// or not.
    fn shared_columns_give_the_results_of_a_column_per_slot(ctx) {
        let (_d, e) = db_with_cap(crate::tx::tests::CAP);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut c = run(GRAPH, &mut tx, &session(), &Params::new()).unwrap();
        collect(&mut c, &mut tx).unwrap();
        drop(c);
        tx.commit().unwrap();
        let mut rng = ctx.stream("statements");
        let (n, mut ran, mut rows, mut narrower, mut writes) = (1_500, 0, 0, 0, 0);
        let mut matchers = 0;
        for _ in 0..n {
            let (text, write) = statement(&mut rng);
            let want = outcome(&e, &text, true);
            let got = outcome(&e, &text, false);
            assert_eq!(got, want, "{text}");
            if let Ok([r, _]) = &got {
                ran += 1;
                rows += r.len();
                writes += usize::from(write);
                let (columns, slots, m) = checked(&e, &text);
                matchers += m;
                assert!(columns <= slots, "{text}");
                narrower += usize::from(columns < slots);
            }
        }
        println!("{ran} of {n} ran, {rows} rows, {narrower} narrower, {writes} writes, {matchers} matchers");
        assert!(ran > n / 2, "{ran} of {n} statements ran");
        assert!(narrower > ran / 2, "{narrower} of {ran} plans are narrower");
        assert!(rows > ran && writes > n / 20, "{rows} rows, {writes} writes");
    }
}

/// The slots that are read where the row is not the operator's own: in the
/// iterations of a quantified step, whose argument row has the first node of
/// each, and beside a variable of an `OPTIONAL` that nothing reads, which its
/// row without a match sets to NULL. Also those that an operator reads or leaves
/// alone by itself (rmp #685: the generated statements miss both with some
/// seeds).
#[test]
fn slots_read_in_other_rows_keep_their_columns() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = run(GRAPH, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    drop(c);
    tx.commit().unwrap();
    let step = "((x)-[e]->(y) WHERE x.k < v){1,2}(b)";
    for text in [
        &format!("LET v = 3 MATCH (a:N) LET u = a.k MATCH (a){step} RETURN b.k AS c"),
        &format!("LET v = 3 MATCH (a:N) MATCH ANY SHORTEST (a){step} RETURN a.k AS d, b.k AS c"),
        &format!("LET v = 3 MATCH (a:N) MATCH ALL SHORTEST (a){step} RETURN b.k AS c"),
        // Both ends are known: the iterations also run from the last node.
        &format!(
            "LET v = 3 MATCH (a:N), (b:M) MATCH ALL SHORTEST (a){step} RETURN a.k AS d, b.k AS c"
        ),
        &format!("LET v = 3 MATCH (a:N), (b:M) MATCH (a){step} RETURN a.k AS d, b.k AS c"),
        "LET v = 3 MATCH (a:N) OPTIONAL MATCH p = (a)-[:S]->(b) WHERE b.k > 90 RETURN v, a.k AS k",
        "LET v = 3 MATCH (a:N) OPTIONAL { MATCH p = (a)-[q:S]->(b) WHERE b.k > 90 } RETURN v, a.k AS k",
        // Only the operator itself reads the columns that it compares.
        "MATCH (n:N) RETURN n.k AS u, 1 AS v EXCEPT MATCH (m:M) RETURN m.k AS u, 1 AS v \
         NEXT RETURN COUNT(*) AS c",
        // An `Expand` into a node that is read for the last time: the last edge
        // may take its column, and must still differ from the first one.
        "MATCH (a:N)-[:R]->(b:N) MATCH (b)<-[e:R]-(c:M)-[:R]->(a) RETURN COUNT(*) AS n",
        "LET v = 3 MATCH (a:N) OPTIONAL CALL (a) { MATCH (a)-[q:S]->(b) WHERE b.k > 90 RETURN q, b, 1 AS o } \
         RETURN v, a.k AS k",
    ] {
        let want = outcome(&e, text, true);
        assert!(!want.as_ref().unwrap()[0].is_empty(), "{text}");
        assert_eq!(outcome(&e, text, false), want, "{text}");
    }
}

/// The path matcher reads slots of its input row that no expression names (its
/// ends, and those of the conditions that it holds back), so they are alive
/// below it, beside others.
#[test]
fn the_slots_that_a_path_matcher_reads_keep_their_columns() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = run(GRAPH, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    drop(c);
    tx.commit().unwrap();
    for text in [
        "MATCH (a:N) LET v = 3 MATCH (a)((x)-[:R]->(y))?(b) RETURN v, b.k AS k",
        "MATCH (a:N) LET v = 3 MATCH (a)-[:R]->(b) | (a)-[:S]->(b) RETURN v, b.k AS k",
        "MATCH (a:N), (b:M) LET v = 3 MATCH (a)-[:R]->(b) | (a)-[:S]->(b) RETURN v",
        // The condition of the inner iterations waits for `z`, then for `c`.
        "MATCH (a:N) LET v = 3 MATCH \
         (a)((x)((p)-[]->(q) WHERE p.k < z.k + c.k){1,2}(z)-[]->(y)){1,2}(c) RETURN v, c.k AS k",
    ] {
        assert!(checked(&e, text).2 > 0, "no path matcher: {text}");
        let want = outcome(&e, text, true);
        assert!(!want.as_ref().unwrap()[0].is_empty(), "{text}");
        assert_eq!(outcome(&e, text, false), want, "{text}");
    }
}

/// The variables that a part drops leave their columns to the next one.
#[test]
fn the_parts_of_a_chain_use_the_same_columns() {
    let (_d, e) = db_with_cap(crate::tx::tests::CAP);
    for part in [
        "MATCH (a)-[x]->(b)-[y]->(c) WHERE a.k < c.k RETURN COUNT(*) AS n NEXT ",
        // What a path matcher sets is not alive before it.
        "MATCH (a)-[x:R]->(b) | (a)-[y:S]->(b) WHERE a.k < b.k RETURN COUNT(*) AS n NEXT ",
    ] {
        let one = widths(&e, &format!("{part}RETURN n"));
        let ten = widths(&e, &format!("{}RETURN n", part.repeat(10)));
        assert!(ten.1 > 5 * one.1, "{ten:?} slots of {one:?}");
        assert!(ten.0 <= one.0 + 1, "{ten:?} columns of {one:?}");
    }
}
