//! What a statement reads takes part in serializable isolation, whatever read
//! it, also when it found nothing (FR-TX-004, FR-TX-008; TS-15 "Read sets").
//!
//! Each case is a write skew. `T` reads, and `O` changes what `T` read; `O`
//! reads what `T` writes. No order of the two explains both, so one of them
//! fails under serializable isolation; under snapshot isolation both commit.
//! `O` commits first, so `T` fails only if it recorded its read.

use super::*;
use crate::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
use crate::test_support::lpg_test;
use crate::types::{Point, Srid};
use crate::{ConstraintKind, Entity, IndexKind, Isolation, Transaction, TransactionOptions};

const HOME: &str = "/public/lpg";

/// `#` in a name of a case: a part that no earlier run has used, so that a
/// label, an edge type or a property is one that the database has never had.
fn named(text: &str, run: usize) -> String {
    text.replace('#', &run.to_string())
}

async fn all(tx: &Transaction, text: &str, p: &Parameters) -> Result<Vec<Vec<Value>>, Error> {
    let mut stream = tx.execute(text, p.clone()).await?;
    let mut out = Vec::new();
    while let Some(row) = stream.next().await? {
        out.push(row);
    }
    Ok(out)
}

fn code<T>(r: Result<T, Error>) -> Option<String> {
    r.err().map(|e| e.code().to_owned())
}

/// The nodes that the cases start from, as `$a`, `$b`, `$c` and `$d`.
async fn data(s: &Session) -> Parameters {
    rows(s, "MATCH (n) DETACH DELETE n").await;
    rows(s, "INSERT (:A {i: 1})-[:K {w: 1}]->(:A {i: 2})-[:K {w: 1}]->(c:A {i: 3}), (:D {i: 9}), (c)~[:U]~(:E {i: 4})").await;
    rows(
        s,
        "INSERT (:Mark {i: 0}), (:F {i: 7, v: 1})-[:L]->(:F {i: 8})",
    )
    .await;
    let mut p = Parameters::new();
    for (name, i) in [("a", 1), ("b", 2), ("c", 3), ("d", 9)] {
        let q = format!("MATCH (n {{i: {i}}}) RETURN n");
        p.insert(name.into(), rows(s, &q).await[0][0].clone());
    }
    p.insert("home".into(), s.graph(HOME).await.unwrap());
    let origin = Point::new(Srid::Cartesian2D, &[0.0, 0.0]).unwrap();
    p.insert("origin".into(), Value::Point(Box::new(origin)));
    p
}

/// How the write skew of `read` and `change` ends: `both` commit, `T` fails
/// with a code, or `waits`: `O` waited for a lock of `T`, and the outcome of
/// `O` after `T` had committed.
async fn skew(
    db: &Database,
    isolation: Isolation,
    read: &str,
    change: &str,
    p: &Parameters,
) -> String {
    let (s, r) = (session(db, OWNER).await, session(db, OWNER).await);
    let options = TransactionOptions {
        isolation,
        ..TransactionOptions::default()
    };
    let t = s.begin(options.clone()).await.unwrap();
    let o = r.begin(options).await.unwrap();
    all(&t, read, p)
        .await
        .unwrap_or_else(|e| panic!("{read}: {e}"));
    all(&t, "INSERT (:Mark {i: 1})", p).await.unwrap();
    all(&o, "MATCH (m:Mark) RETURN COUNT(*)", p).await.unwrap();
    let mut changing = Box::pin(all(&o, change, p));
    match tokio::time::timeout(std::time::Duration::from_millis(400), &mut changing).await {
        Ok(done) => {
            done.unwrap_or_else(|e| panic!("{change}: {e}"));
            drop(changing);
            o.commit().await.unwrap();
            code(t.commit().await).unwrap_or_else(|| "both".into())
        }
        Err(_) => {
            t.commit().await.unwrap();
            let failed = code(changing.await);
            let end = if failed.is_none() {
                code(o.commit().await)
            } else {
                failed
            };
            format!("waits, {}", end.unwrap_or_else(|| "both".into()))
        }
    }
}

/// The rows of `read`, or its GQLSTATUS, in a transaction that is rolled back.
async fn all_once(s: &Session, read: &str, p: &Parameters) -> Result<Vec<Vec<Value>>, String> {
    let tx = s.begin(TransactionOptions::default()).await.unwrap();
    let r = all(&tx, read, p).await.map_err(|e| e.code().to_owned());
    let _ = tx.rollback().await;
    r
}

/// Runs every case `(before, read, change)` in both isolation levels and
/// gives those that do not end as `want` says under serializable isolation,
/// or do not commit both under snapshot isolation. With `differs`, `read` must
/// give another answer after `change`, or the case would show nothing.
async fn wrong(
    db: &Database,
    cases: &[(&str, &str, &str)],
    want: &str,
    differs: bool,
) -> Vec<String> {
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let s = session(db, OWNER).await;
    let mut out = Vec::new();
    for (before, read, change) in cases {
        for (isolation, want) in [
            (Isolation::Serializable, want),
            (Isolation::Snapshot, "both"),
        ] {
            let run = RUN.fetch_add(1, Ordering::Relaxed);
            let p = data(&s).await;
            let (before, read, change) = (named(before, run), named(read, run), named(change, run));
            for text in before.split(" ;; ").filter(|t| !t.is_empty()) {
                rows(&s, text).await;
            }
            let old = all_once(&s, &read, &p).await;
            let got = skew(db, isolation, &read, &change, &p).await;
            if got == "both"
                && isolation == Isolation::Snapshot
                && differs
                && old == all_once(&s, &read, &p).await
            {
                out.push(format!("{read} ;; {change}: the answer is still {old:?}"));
            }
            if got != want {
                out.push(format!("{isolation:?}: {read} ;; {change}: {got}"));
            }
        }
    }
    out
}

/// Fails with the cases that [`wrong`] gives.
fn none(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "{} cases:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Reads of patterns, with what changes their answer.
const PATTERNS: &[(&str, &str, &str)] = &[
    // Quantified paths: a longer path, and an end that was not there.
    (
        "",
        "MATCH (a:A {i: 1})-[:K]->{1,4}(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH (a:A {i: 1})-[:K]->{1,4}(x:D) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH (a:A {i: 1})-[:K]->{1,4}(x:D) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}) SET x:D",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) ((x)-[:K]->(y WHERE y.v IS NULL)){2} RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 2}) SET x.v = 1",
    ),
    (
        "",
        "MATCH (a:A {i: 1})-[e:K WHERE e.w = 1]->{2}() RETURN COUNT(*) AS n",
        "MATCH (:A {i: 2})-[e:K]->() SET e.w = 2",
    ),
    (
        "",
        "MATCH (a:A {i: 1})-[:K]->*(x) RETURN COUNT(*) AS n",
        "MATCH (:A {i: 2})-[e:K]->() DELETE e",
    ),
    (
        "",
        "MATCH TRAIL (a:A {i: 1})-[:K]->+(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:A {i: 1}) INSERT (x)-[:K]->(y)",
    ),
    // Shortest paths: a shorter one, and one where there was none.
    (
        "",
        "MATCH p = ANY SHORTEST (:A {i: 1})-[:K]->*(:A {i: 3}) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 1}), (y:A {i: 3}) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH p = ANY SHORTEST (:A {i: 1})-[:K]->*(:D) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH p = ALL SHORTEST (:A {i: 1})-[:K]->*(:A {i: 3}) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 1}), (y:A {i: 3}) INSERT (x)-[:K]->(z:D)-[:K]->(y)",
    ),
    (
        "",
        "MATCH p = SHORTEST 2 GROUPS (:A {i: 1})-[:K]->*(:A {i: 3}) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 1}), (y:A {i: 3}) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH p = ANY SHORTEST (:A {i: 1})~[:U]~*(:D) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)~[:U]~(y)",
    ),
    // The product search: alternations in a repetition, and its dead ends.
    (
        "",
        "MATCH (a:A {i: 1}) (()-[:K]->() | ()-[:L]->()){1,4} (x:D) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) (()-[:K]->() |+| ()-[:L]->()){1,4} (x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 2}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH p = ANY SHORTEST (a:A {i: 1}) (()-[:K]->() | ()-[:L]->()){1,4} (x:D) RETURN PATH_LENGTH(p) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) (()-[:K]->(x) | ()-[:L]->(x)){1,2} RETURN COUNT(*) AS n",
        "MATCH (:A {i: 1})-[e:K]->() DELETE e",
    ),
    // Undirected edges.
    (
        "",
        "MATCH (:A {i: 3})~[:U]~(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (y)~[:U]~(x)",
    ),
    (
        "",
        "MATCH (:A {i: 1})~[]~(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (y)~[:U]~(x)",
    ),
    (
        "",
        "MATCH (:A {i: 1})-[]-(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (y)-[:L]->(x)",
    ),
    (
        "",
        "MATCH (:A {i: 3})~[e]~(x) RETURN COUNT(*) AS n",
        "MATCH ()~[e:U]~() DELETE e",
    ),
    // Elements held as values.
    (
        "",
        "LET x = $c MATCH (x)-[:K]->(y) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "LET x = $a, y = $c MATCH (x)-[:K]->(y) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:A {i: 3}) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "LET x = $a, y = $d MATCH (x)-[:K]->{1,4}(y) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "FOR x IN [$c, $d] MATCH (x) RETURN COUNT(*) AS n",
        "MATCH (x:D) DELETE x",
    ),
    (
        "",
        "FOR x IN [$c, $d] MATCH (x:D) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}) SET x:D",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) RETURN $d.v AS v",
        "MATCH (x:D) SET x.v = 1",
    ),
    (
        "",
        "LET x = $d MATCH (a:A {i: 1}) RETURN x IS LABELED A AS v",
        "MATCH (x:D) SET x:A",
    ),
    // Subqueries that stop at their first row, or find none.
    (
        "",
        "MATCH (a:A) WHERE EXISTS {(a)-[:L]->()} RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH (a:A) WHERE NOT EXISTS {MATCH (d:D) WHERE d.v = a.i} RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x.v = 3",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) RETURN EXISTS {(a)-[:K]->()} AS n",
        "MATCH (:A {i: 1})-[e:K]->() DELETE e",
    ),
    (
        "",
        "MATCH (a:A {i: 3}) RETURN VALUE {MATCH (a)-[:K]->(x) RETURN x.i ORDER BY x.i LIMIT 1} AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "MATCH (a:A) OPTIONAL CALL (a) {MATCH (a)-[:L]->(x) RETURN x.i AS i LIMIT 1} RETURN COUNT(i) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH (a:A) OPTIONAL MATCH (a)-[:L]->(x) RETURN COUNT(x) AS n",
        "MATCH (x:A {i: 3}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    // Pages, and queries that run only when others give no row.
    (
        "",
        "MATCH (a:A) RETURN a.i AS i ORDER BY i LIMIT 1",
        "INSERT (:A {i: 0})",
    ),
    (
        "",
        "MATCH (a:A) RETURN a.i AS i ORDER BY i DESC OFFSET 1 LIMIT 1",
        "INSERT (:A {i: 7})",
    ),
    (
        "",
        "MATCH (a:A) RETURN a.i AS i ORDER BY i LIMIT 5",
        "INSERT (:A {i: 7})",
    ),
    (
        "",
        "MATCH (d:D) WHERE d.v = 1 RETURN d.i AS i OTHERWISE MATCH (a:A) RETURN SUM(a.i) AS i",
        "MATCH (x:D) SET x.v = 1",
    ),
    (
        "",
        "MATCH (d:D) RETURN d.i AS i OTHERWISE MATCH (a:A) RETURN SUM(a.i) AS i",
        "MATCH (x:D) DELETE x",
    ),
    (
        "",
        "MATCH (d:D) RETURN d.i AS i EXCEPT MATCH (a:A) RETURN a.i AS i",
        "INSERT (:A {i: 9})",
    ),
    // Several graphs, and a graph from a parameter.
    (
        "CREATE GRAPH g# ANY",
        "USE g# MATCH (n:A) RETURN COUNT(*) AS n NEXT USE $$home MATCH (a:A) RETURN n + COUNT(*) AS m GROUP BY n",
        "USE g# INSERT (:A)",
    ),
    (
        "CREATE GRAPH g# ANY",
        "USE g# MATCH (n:A) RETURN COUNT(*) AS n UNION ALL MATCH (d:D) RETURN COUNT(*) AS n",
        "INSERT (:D)",
    ),
    (
        "",
        "USE $$home MATCH (d:D) RETURN COUNT(*) AS n",
        "INSERT (:D)",
    ),
    (
        "CREATE GRAPH g# ANY",
        "SELECT COUNT(*) AS n FROM CURRENT_GRAPH MATCH (a:A), g# MATCH (x:D)",
        "USE g# INSERT (:D)",
    ),
];

/// Reads by a name that nothing in the database has had before the change.
const NEW_NAMES: &[(&str, &str, &str)] = &[
    (
        "",
        "MATCH (n:N#) RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x:N#",
    ),
    (
        "",
        "MATCH (n:A&!N#) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 2}) SET x:N#",
    ),
    (
        "",
        "MATCH (:A {i: 1})-[:N#]->(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:N#]->(y)",
    ),
    (
        "",
        "MATCH (:A {i: 1})-[:N#]->{1,2}(x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:N#]->(y)",
    ),
    (
        "",
        "MATCH (:A {i: 1}) (()-[:N#]->() | ()-[:L]->()){1,2} (x) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:N#]->(y)",
    ),
    (
        "",
        "MATCH (d:D) WHERE d.n# IS NULL RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x.n# = 1",
    ),
    (
        "",
        "MATCH (d:D) RETURN d.n# AS n",
        "MATCH (x:D) SET x.n# = 1",
    ),
    (
        "",
        "MATCH (d:D) WHERE PROPERTY_EXISTS(d, n#) RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x.n# = 1",
    ),
    (
        "",
        "MATCH (d:D) RETURN COUNT(d.n#) AS n",
        "MATCH (x:D) SET x.n# = 1",
    ),
    (
        "",
        "MATCH ()-[e:L]->() RETURN e.n# AS n",
        "MATCH ()-[e:L]->() SET e.n# = 1",
    ),
    (
        "",
        "LET x = $d MATCH (a:A {i: 1}) RETURN x.n# AS n",
        "MATCH (x:D) SET x.n# = 1",
    ),
];

/// `test.nodes(g)`: the nodes of the graph `g`, by a statement of its own.
struct Count;

impl ReadProcedure for Count {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let r = cx.query_on(
            &args[0],
            "MATCH (n:D) RETURN COUNT(*) AS n",
            &Parameters::new(),
        )?;
        Ok(Box::new(r.into_iter().map(Ok)))
    }
}

/// Procedures that read the graph.
const PROCEDURES: &[(&str, &str, &str)] = &[
    ("", "CALL test.nodes($home) YIELD n RETURN n", "INSERT (:D)"),
    (
        "",
        "CALL gds.linkprediction.totalNeighbors($a, $b, {relationshipQuery: 'K'}) YIELD score RETURN score",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "CALL gds.linkprediction.preferentialAttachment($a, $b, {relationshipQuery: 'N#'}) YIELD score RETURN score",
        "MATCH (x:A {i: 1}), (y:A {i: 2}) INSERT (x)-[:N#]->(y)",
    ),
    (
        "",
        "CALL gds.linkprediction.totalNeighbors($a, $b, {relationshipQuery: 'N#'}) YIELD score RETURN score",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:N#]->(y)",
    ),
    (
        "",
        "CALL gds.pageRank.stream({nodeLabels: ['D']}) YIELD nodeId, score RETURN COUNT(*) AS n",
        "INSERT (:D)",
    ),
    (
        "",
        "CALL gds.pageRank.stream({nodeLabels: ['D']}) YIELD nodeId, score RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}) SET x:D",
    ),
    (
        "",
        "CALL gds.degree.stream({nodeLabels: ['A'], relationshipTypes: ['K']}) YIELD nodeId, score RETURN SUM(score) AS n",
        "MATCH (x:A {i: 3}), (y:A {i: 1}) INSERT (x)-[:K]->(y)",
    ),
    (
        "",
        "CALL gds.pageRank.stream({}) YIELD nodeId, score RETURN COUNT(*) AS n",
        "INSERT (:D)",
    ),
    (
        "",
        "CALL point.nodesWithinDistance('D', 'loc', $origin, 1.0) YIELD node RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x.loc = $origin",
    ),
    (
        "",
        "CALL point.nodesWithinDistance('N#', 'loc', $origin, 1.0) YIELD node RETURN COUNT(*) AS n",
        "INSERT (:N# {loc: $origin})",
    ),
    (
        "",
        "CALL point.nodesWithinDistance('D', 'n#', $origin, 1.0) YIELD node RETURN COUNT(*) AS n",
        "MATCH (x:D) SET x.n# = $origin",
    ),
    (
        "",
        "CALL point.edgesWithinDistance('N#', 'loc', $origin, 1.0) YIELD edge RETURN COUNT(*) AS n",
        "MATCH (x:D) INSERT (x)-[:N# {loc: $origin}]->(x)",
    ),
];

/// Reads through the label lookup, an index or a key.
const SEEKS: &[(&str, &str, &str)] = &[
    (
        "",
        "MATCH (a:A {i: 5}) RETURN COUNT(*) AS n",
        "INSERT (:A {i: 5})",
    ),
    (
        "",
        "MATCH (a:A) WHERE a.i > 3 RETURN COUNT(*) AS n",
        "INSERT (:A {i: 5})",
    ),
    (
        "",
        "MATCH (a:A) WHERE a.i > 2 AND a.i < 5 RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}) SET x.i = 6",
    ),
    (
        "",
        "FOR i IN [1, 5] MATCH (a:A {i: i}) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 3}) SET x.i = 5",
    ),
    (
        "",
        "MATCH (a:A {i: 1}) RETURN COUNT(*) AS n",
        "MATCH (x:A {i: 1}) DETACH DELETE x",
    ),
    (
        "CREATE GRAPH g# {(:A {i INT, k INT})}",
        "USE g# MATCH (a:A {i: 5}) RETURN COUNT(*) AS n",
        "USE g# INSERT (:A {i: 5})",
    ),
    (
        "CREATE GRAPH g# {(:A {i INT, k INT})} ;; USE g# INSERT (:A {i: 5})",
        "USE g# MATCH (a:A) WHERE a.k IS NULL RETURN COUNT(*) AS n",
        "USE g# MATCH (a:A) SET a.k = 1",
    ),
    (
        "CREATE GRAPH g# {(:A {i INT}), (:A)-[:K]->(:A)} ;; USE g# INSERT (:A {i: 5})",
        "USE g# MATCH (:A)-[e]->(:A) RETURN COUNT(*) AS n",
        "USE g# MATCH (a:A) INSERT (a)-[:K]->(a)",
    ),
];

/// Reads through an index on edges.
const EDGE_SEEKS: &[(&str, &str, &str)] = &[
    (
        "",
        "MATCH ()-[e:K {w: 5}]->() RETURN COUNT(*) AS n",
        "MATCH (x:D) INSERT (x)-[:K {w: 5}]->(x)",
    ),
    (
        "",
        "MATCH ()-[e:K]->() WHERE e.w > 3 RETURN COUNT(*) AS n",
        "MATCH (:A {i: 2})-[e:K]->() SET e.w = 4",
    ),
    (
        "",
        "MATCH ()-[e:K {w: 1}]->() RETURN COUNT(*) AS n",
        "MATCH (:A {i: 2})-[e:K]->() DELETE e",
    ),
];

lpg_test! {
    /// Patterns, elements held as values, subqueries, pages and graphs, each
    /// without and with an index.
    async fn every_read_of_a_query_takes_part(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let mut found = Vec::new();
        for cases in [PATTERNS, NEW_NAMES, SEEKS] {
            found.extend(wrong(&db, cases, "25N11", true).await);
        }
        let id = s.create_index(HOME, IndexKind::Range, Entity::Node, "A", &["i"]).await.unwrap();
        db.engine_handle().wait_index(id).unwrap();
        found.extend(wrong(&db, SEEKS, "25N11", true).await);
        let id = s.create_index(HOME, IndexKind::Range, Entity::Relationship, "K", &["w"]).await.unwrap();
        db.engine_handle().wait_index(id).unwrap();
        found.extend(wrong(&db, EDGE_SEEKS, "25N11", true).await);
        none(&found);
        db.close().await.unwrap();
    }
}

lpg_test! {
    async fn every_read_of_a_procedure_takes_part(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let sig = Signature::new("test.nodes", vec![Parameter::graph("g")], &["n"]);
        db.register_procedure(sig, Arc::new(Count)).unwrap();
        none(&wrong(&db, PROCEDURES, "25N11", true).await);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Statements that read the catalog, against a change of it.
    async fn every_read_of_the_catalog_takes_part(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        none(&wrong(&db, &[
            ("CREATE GRAPH g# ANY", "CREATE GRAPH IF NOT EXISTS g# ANY", "DROP GRAPH g#"),
            ("", "DROP GRAPH IF EXISTS g#", "CREATE GRAPH g# ANY"),
            ("CREATE SCHEMA /s#", "CREATE SCHEMA IF NOT EXISTS /s#", "DROP SCHEMA /s#"),
            ("", "DROP SCHEMA IF EXISTS /s#", "CREATE SCHEMA /s#"),
            ("CREATE GRAPH TYPE t# {(:A)}", "CREATE GRAPH TYPE IF NOT EXISTS t# {(:A)}", "DROP GRAPH TYPE t#"),
            ("", "DROP GRAPH TYPE IF EXISTS t#", "CREATE GRAPH TYPE t# {(:A)}"),
            ("CREATE GRAPH TYPE t# {(:A)}", "CREATE GRAPH TYPE u# COPY OF t#", "CREATE OR REPLACE GRAPH TYPE t# {(:B)}"),
            ("CREATE GRAPH g# {(:A)}", "CREATE GRAPH c# LIKE g#", "DROP GRAPH g#"),
            ("CREATE GRAPH g# ANY", "CREATE GRAPH c# ANY AS COPY OF g#", "USE g# INSERT (:A)"),
            ("CREATE GRAPH g# ANY", "CREATE GRAPH c# ANY AS COPY OF g#", "DROP GRAPH g#"),
            ("CREATE GRAPH g# ANY", "USE g# MATCH (n) RETURN COUNT(*) AS n", "DROP GRAPH g#"),
            ("CREATE GRAPH g# ANY", "USE g# MATCH (n) RETURN COUNT(*) AS n", "CREATE OR REPLACE GRAPH g# ANY"),
        ], "25N11", false).await);
        // The graph type is locked: a graph of a type that is gone would be
        // wrong in both isolation levels.
        let s = session(&db, OWNER).await;
        for (i, isolation) in [Isolation::Serializable, Isolation::Snapshot].into_iter().enumerate() {
            let p = data(&s).await;
            rows(&s, &format!("CREATE GRAPH TYPE used{i} {{(:A)}}")).await;
            let read = format!("CREATE GRAPH of{i} TYPED used{i}");
            let change = format!("CREATE OR REPLACE GRAPH TYPE used{i} {{(:B)}}");
            assert_eq!(skew(&db, isolation, &read, &change, &p).await, "waits, 25N11");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A change of what a statement did not have to read fails nothing: the
    /// reads that the other tests see are not those of the whole graph.
    async fn a_change_elsewhere_fails_nothing(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        none(&wrong(&db, &[
            ("", "MATCH (a:A)-[:K]->{1,4}(x) RETURN COUNT(*) AS n", "MATCH (x:F {i: 7}), (y:F {i: 8}) INSERT (x)-[:K]->(y)"),
            ("", "MATCH p = ANY SHORTEST (:A {i: 1})-[:K]->*(:A {i: 3}) RETURN PATH_LENGTH(p) AS n", "MATCH (x:F {i: 7}), (y:F {i: 8}) INSERT (x)-[:K]->(y)"),
            ("", "MATCH (a:A) WHERE EXISTS {(a)-[:L]->()} RETURN COUNT(*) AS n", "MATCH (x:F {i: 7}), (y:F {i: 8}) INSERT (x)-[:L]->(y)"),
            ("", "MATCH (d:D) RETURN d.i AS i OTHERWISE MATCH (a:A) RETURN SUM(a.i) AS i", "INSERT (:A {i: 5})"),
            ("", "MATCH (d:D) RETURN d.n# AS n", "MATCH (x:F {i: 7}) SET x.n# = 1"),
            ("CREATE GRAPH g# ANY", "MATCH (n) RETURN COUNT(*) AS n", "USE g# INSERT (:A)"),
        ], "both", false).await);
        db.close().await.unwrap();
    }
}

/// Writes that find nothing to change: what they found is a read.
const NOTHING_TO_DO: &[(&str, &str, &str)] = &[
    ("", "MATCH (d:D) REMOVE d.v", "MATCH (x:D) SET x.v = 1"),
    ("", "MATCH (d:D) REMOVE d.n#", "MATCH (x:D) SET x.n# = 1"),
    ("", "MATCH (d:D) REMOVE d:Q", "MATCH (x:D) SET x:Q"),
    ("", "MATCH (d:D) REMOVE d:N#", "MATCH (x:D) SET x:N#"),
    ("", "MATCH (d:D) SET d.i = 9", "MATCH (x:D) SET x.i = 1"),
    ("", "MATCH (d:D) SET d:D", "MATCH (x:D) SET x:Q"),
    ("", "MATCH (d:D) SET d.v = NULL", "MATCH (x:D) SET x.v = 1"),
    (
        "",
        "MATCH (d:D) WHERE d.v = 1 DELETE d",
        "MATCH (x:D) SET x.v = 1",
    ),
    (
        "",
        "MATCH (a:A {i: 1})-[e:L]->() DELETE e",
        "MATCH (x:A {i: 1}), (y:D) INSERT (x)-[:L]->(y)",
    ),
    (
        "",
        "MATCH (d:D) DETACH DELETE d",
        "MATCH (x:D), (y:Mark) INSERT (x)-[:L]->(y)",
    ),
];

lpg_test! {
    /// `O` waits where `T` locked the element, and fails; else `T` fails.
    async fn a_write_that_changes_nothing_takes_part(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let mut found = Vec::new();
        for (i, (_, read, change)) in NOTHING_TO_DO.iter().enumerate() {
            let p = data(&s).await;
            let (read, change) = (named(read, i), named(change, i));
            let got = skew(&db, Isolation::Serializable, &read, &change, &p).await;
            if got != "25N11" && got != "waits, 25N11" {
                found.push(format!("{read} ;; {change}: {got}"));
            }
        }
        none(&found);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The graph of the session, which no statement names. It is empty, so
    /// that no node of it is there to conflict.
    async fn the_graph_of_a_session_takes_part(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let admin = session(&db, OWNER).await;
        rows(&admin, "INSERT (:Mark)").await;
        let mut run = 0;
        for change in ["DROP GRAPH g#", "CREATE OR REPLACE GRAPH g# ANY", "USE g# INSERT (:D)"] {
            for (isolation, want) in [(Isolation::Serializable, Some("25N11")), (Isolation::Snapshot, None)] {
                run += 1;
                rows(&admin, &named("CREATE GRAPH g# ANY", run)).await;
                let (s, r) = (session(&db, OWNER).await, session(&db, OWNER).await);
                rows(&s, &named("SESSION SET GRAPH g#", run)).await;
                let options = TransactionOptions { isolation, ..TransactionOptions::default() };
                let (t, o) = (s.begin(options.clone()).await.unwrap(), r.begin(options).await.unwrap());
                let p = Parameters::new();
                all(&t, "MATCH (n) RETURN COUNT(*) AS n", &p).await.unwrap();
                all(&t, "USE /public/lpg INSERT (:Mark)", &p).await.unwrap();
                all(&o, "MATCH (m:Mark) RETURN COUNT(*)", &p).await.unwrap();
                all(&o, &named(change, run), &p).await.unwrap();
                o.commit().await.unwrap();
                assert_eq!(code(t.commit().await).as_deref(), want, "{isolation:?}: {change}");
            }
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A uniqueness constraint and a closed graph type hold for what two
    /// transactions write together, in both isolation levels.
    async fn no_two_transactions_break_a_rule(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        const JOIN: &str = "MATCH (a:A {i: 1}), (b:B) INSERT (a)-[:K {i: 2}]->(b)";
        const LOOP: &str = "MATCH (x:A {i: 1}) INSERT (x)-[:K {i: 5}]->(x)";
        let mut found = Vec::new();
        let mut run = 0;
        for (entity, name, cases) in [
            (Some(Entity::Node), "A", &[
                ("INSERT (:A {i: 5})", "INSERT (:A {i: 5})"),
                ("INSERT (:A {i: 5})", "MATCH (x:B) SET x:A"),
                ("MATCH (x:B) SET x:A", "INSERT (:A {i: 5})"),
                ("INSERT (:A {i: 5})", "MATCH (x:A {i: 1}) SET x.i = 5"),
                ("MATCH (x:A {i: 1}) SET x.i = 6", "MATCH (x:A {i: 2}) SET x.i = 6"),
                ("MATCH (x:A {i: 1}) SET x.i = 6", "INSERT (:A {i: 1})"),
                ("MATCH (x:A {i: 1}) DETACH DELETE x", "INSERT (:A {i: 1})"),
            ][..]),
            (Some(Entity::Relationship), "K", &[
                (LOOP, "MATCH (x:A {i: 2}) INSERT (x)-[:K {i: 5}]->(x)"),
                (LOOP, "MATCH ()-[e:K]->() SET e.i = 5"),
            ][..]),
            (None, "", &[
                (JOIN, "MATCH (b:B) SET b:C"),
                ("MATCH (b:B) SET b:C", JOIN),
                (JOIN, "MATCH (b:B) DELETE b"),
                ("MATCH (b:B) DELETE b", JOIN),
            ][..]),
        ] {
            for ((first, second), isolation) in cases.iter().flat_map(|c| {
                [Isolation::Serializable, Isolation::Snapshot].map(|i| (c, i))
            }) {
                run += 1;
                let graph = named("USE r# ", run);
                if let Some(entity) = entity {
                    rows(&s, &named("CREATE GRAPH r# ANY", run)).await;
                    rows(&s, &format!("{graph}INSERT (x:A {{i: 1}})-[:K {{i: 1}}]->(x), (:A {{i: 2}}), (:B {{i: 5}})")).await;
                    let path = named("/public/r#", run);
                    s.create_constraint(&path, ConstraintKind::Unique, entity, name, &["i"]).await.unwrap();
                } else {
                    rows(&s, &named("CREATE GRAPH r# {(a:A {i INT}), (b:B {i INT}), (a)-[:K {i INT}]->(b), (:B&C {i INT})}", run)).await;
                    rows(&s, &format!("{graph}INSERT (:A {{i: 1}}), (:B {{i: 5}})")).await;
                }
                let options = TransactionOptions { isolation, ..TransactionOptions::default() };
                let (a, b) = (session(&db, OWNER).await, session(&db, OWNER).await);
                let (t, o) = (a.begin(options.clone()).await.unwrap(), b.begin(options).await.unwrap());
                let p = Parameters::new();
                // Both snapshots are taken before either writes.
                all(&o, "MATCH (m:Mark) RETURN COUNT(*)", &p).await.unwrap();
                all(&t, &format!("{graph}{first}"), &p).await.unwrap();
                let text = format!("{graph}{second}");
                let mut changing = Box::pin(all(&o, &text, &p));
                let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut changing).await;
                let ended = code(t.commit().await);
                let done = match early {
                    Ok(r) => r,
                    Err(_) => (&mut changing).await,
                };
                drop(changing);
                let last = match done {
                    Err(e) => Some(e.code().to_owned()),
                    Ok(_) => code(o.commit().await),
                };
                // Every pair of nodes or edges that breaks the rule.
                let broken = match entity {
                    Some(Entity::Node) => "MATCH (x:A), (y:A) WHERE x.i = y.i AND NOT SAME(x, y) RETURN COUNT(*) AS n",
                    Some(_) => "MATCH ()-[x:K]->(), ()-[y:K]->() WHERE x.i = y.i AND NOT SAME(x, y) RETURN COUNT(*) AS n",
                    None => "MATCH (x)-[]->(y) WHERE NOT (x IS LABELED A AND y IS LABELED B AND y IS NOT LABELED C) RETURN COUNT(*) AS n",
                };
                let left = rows(&s, &format!("{graph}{broken}")).await;
                if left != [[Value::Int(0)]] || (ended.is_some() && last.is_some()) {
                    found.push(format!("{isolation:?}: {first} ;; {second}: {ended:?}, {last:?}, {left:?} broken"));
                }
            }
        }
        none(&found);
        let report = db.check_integrity().await.unwrap();
        assert!(report.is_ok(), "{:?}", report.problems);
        db.close().await.unwrap();
    }
}
