//! Writes to elements of another graph (rmp #616): a failed statement leaves
//! the whole database as it was, whatever gave the element or the graph, and
//! no operation gives one identifier to elements of two graphs.

use super::*;
use crate::test_support::lpg_test;
use crate::test_support::model::DbState;
use crate::{
    ExportScope, Format, ImportMode, ImportRequest, ImportTarget, Transaction, TransactionOptions,
};

const HOME: &str = "/public/lpg";

/// The identifiers of the nodes and the edges of `path`.
fn ids(state: &DbState, path: &str) -> BTreeSet<u64> {
    let (nodes, edges) = &state.graphs[path];
    let nodes = nodes.iter().map(|n| n.0);
    nodes.chain(edges.iter().map(|e| e.0)).collect()
}

/// Runs `text` in `tx` and reads its result.
async fn run(tx: &Transaction, text: &str, p: &Parameters) -> Result<(), Error> {
    let mut stream = tx.execute(text, p.clone()).await?;
    while stream.next().await?.is_some() {}
    Ok(())
}

/// Fails unless every graph of `db` has identifiers of its own, and every
/// write to an element of one while another is in use fails with 22G03 and
/// changes nothing.
async fn refuses(db: &Database, s: &Session, graphs: &[&str], what: &str) {
    let e = db.engine_handle();
    let before = DbState::read(&e).unwrap();
    for a in graphs {
        for b in graphs.iter().filter(|b| *b != a) {
            let (ia, ib) = (ids(&before, a), ids(&before, b));
            assert!(!ia.is_empty() && ia.is_disjoint(&ib), "{what}: {a} {b}");
            for (of, write) in [
                ("(x)", "SET x.i = 0"),
                ("(x)", "REMOVE x:P"),
                ("(x)", "DETACH DELETE x"),
                ("()-[x]->()", "SET x.i = 0"),
                ("()-[x]->()", "DELETE x"),
            ] {
                let q = format!("USE {a} MATCH {of} RETURN x NEXT USE {b} {write}");
                assert_eq!(error(s, &q).await.code(), "22G03", "{what}: {q}");
            }
        }
    }
    assert_eq!(
        before.diff(&DbState::read(&e).unwrap()),
        None,
        "{what}: a write stayed"
    );
}

lpg_test! {
    /// The element comes from a parameter, alone or in a list, and the graph
    /// from a parameter. The rows of the graph in use come first, so that the
    /// statement has written before it fails.
    async fn a_refused_write_changes_nothing(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH h ANY").await;
        rows(&s, "INSERT (:P {i: 1})-[:K {i: 2}]->(:P {i: 3})").await;
        rows(&s, "USE h INSERT (:P {i: 10})-[:K {i: 20}]->(:P {i: 30})").await;
        let mut p = Parameters::new();
        p.insert("g".into(), s.graph("/public/h").await.unwrap());
        let own = rows(&s, "MATCH (n) RETURN n").await;
        let other = rows(&s, "USE h MATCH (n) RETURN n").await;
        p.insert("n".into(), other[0][0].clone());
        let both = own.iter().chain(&other).map(|r| r[0].clone()).collect::<Vec<_>>();
        p.insert("ns".into(), Value::List(both.into()));
        let e = db.engine_handle();
        let before = DbState::read(&e).unwrap();
        for from in [
            "LET n = $n ",
            "FOR n IN $ns ",
            "LET m = $n RETURN m NEXT USE h MATCH (n) WHERE n = m RETURN n NEXT ",
            "USE $$g MATCH (n) RETURN n NEXT ",
            "MATCH (n) RETURN n NEXT USE $$g ",
        ] {
            for write in ["SET n.i = 0", "SET n = {}", "SET n:L", "REMOVE n.i", "REMOVE n:P", "DETACH DELETE n", "INSERT (n)-[:K]->(:Z)"] {
                let want = if write.starts_with("INSERT") { "G1003" } else { "22G03" };
                let q = format!("{from}{write}");
                let r = rows_with(&s, &q, p.clone()).await;
                assert_eq!(r.err().map(|e| e.code().to_owned()).as_deref(), Some(want), "{q}");
            }
        }
        assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "a write stayed");

        // In an explicit transaction it ends as after another failed write.
        let mut after = Vec::new();
        for failing in ["USE h MATCH (n) RETURN n NEXT SET n.i = 0", "MATCH (n) SET n.i = 1 / 0"] {
            rows(&s, "START TRANSACTION").await;
            rows(&s, "INSERT (:P {i: 99})").await;
            error(&s, failing).await;
            let next = error(&s, "MATCH (n) RETURN n").await.code().to_owned();
            let _ = rows_with(&s, "COMMIT", Parameters::new()).await;
            let _ = rows_with(&s, "ROLLBACK", Parameters::new()).await;
            after.push(next);
            assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "{failing}");
        }
        assert_eq!(after[0], after[1]);
        drop(e);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A copy, an import in both modes and a restore bring elements from
    /// elsewhere: each graph still has identifiers of its own, also for the
    /// elements that are inserted afterwards.
    async fn identifiers_stay_apart(ctx) {
        let mut dir = |name: &str| {
            let d = ctx.temp_dir().join(name);
            std::fs::create_dir(&d).unwrap();
            d
        };
        let db = create(&dir("db"), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {i: 1})-[:K {i: 2}]->(:P {i: 3})").await;
        rows(&s, "CREATE GRAPH c ANY AS COPY OF CURRENT_GRAPH").await;
        let out = dir("out");
        s.export(ExportScope::Graph(HOME.into()), Format::JsonLines, &out, &["g.jsonl"]).await.unwrap();
        for (graph, mode) in [("t", ImportMode::Transactional), ("f", ImportMode::FastLoad)] {
            rows(&s, &format!("CREATE GRAPH {graph} ANY")).await;
            let to = ImportTarget::Graph(format!("/public/{graph}"));
            let mut r = ImportRequest::new(Format::JsonLines, to, &out, "g.jsonl", &format!("report-{graph}"));
            r.mode = mode;
            assert_eq!(s.import(r).await.unwrap().nodes, 2);
        }
        let graphs = [HOME, "/public/c", "/public/t", "/public/f"];
        refuses(&db, &s, &graphs, "copied and imported").await;
        let backup = dir("backup");
        db.backup(&backup).await.unwrap();
        drop(s);
        db.close().await.unwrap();

        let options = Options::new(TestAuth::new());
        let db = Database::restore(&backup, &dir("restored"), no_flush(), CAP, options).await.unwrap();
        let s = session(&db, OWNER).await;
        refuses(&db, &s, &graphs, "restored").await;
        for g in graphs {
            rows(&s, &format!("USE {g} INSERT (:P {{i: 4}})-[:K {{i: 5}}]->(:P {{i: 6}})")).await;
        }
        refuses(&db, &s, &graphs, "restored, then inserted").await;
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A second `DELETE` of an element, by a later statement of the
    /// transaction, has no effect and no error; also for an edge that went
    /// with its node.
    async fn a_later_statement_may_delete_an_element_again(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for first in ["FOR n IN $ns DETACH DELETE n", "FOR e IN $es DELETE e NEXT FOR n IN $ns DELETE n"] {
            rows(&s, "INSERT (:P)-[:K]->(:P)~[:K]~(:P)").await;
            let mut p = Parameters::new();
            p.insert("ns".into(), rows(&s, "MATCH (n) RETURN COLLECT_LIST(n)").await[0][0].clone());
            p.insert("es".into(), rows(&s, "MATCH ()-[e]-() RETURN COLLECT_LIST(DISTINCT e)").await[0][0].clone());
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            for text in [first, "FOR n IN $ns DELETE n", "FOR n IN $ns DETACH DELETE n", "FOR e IN $es DELETE e"] {
                run(&tx, text, &p).await.unwrap_or_else(|e| panic!("{first}; {text}: {e}"));
            }
            tx.commit().await.unwrap();
            assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 0);
            assert!(db.check_integrity().await.unwrap().is_ok());
        }
        db.close().await.unwrap();
    }
}

/// The value of `q`'s only row and column.
async fn one(s: &Session, q: &str) -> Value {
    rows(s, q).await[0][0].clone()
}

lpg_test! {
    /// Every failure of `INSERT`, `SET` and `REMOVE` with an element held as a
    /// value (rmp #615, #621) comes after rows that already wrote, alone and
    /// after an earlier statement of a transaction: nothing of the statement
    /// or of the transaction stays, and none of it is there after a reopen.
    async fn a_late_failure_undoes_every_write(ctx) {
        const P: &str = "someone";
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let (s, other, someone) = (session(&db, OWNER).await, session(&db, OWNER).await, session(&db, P).await);
        rows(&s, "CREATE GRAPH h ANY").await;
        rows(&s, "CREATE GRAPH c {(:P {i INT}), (:P)-[:K]->(:P)}").await;
        rows(&s, "INSERT (:P {i: 1})-[:K {i: 2}]->(:P {i: 3})").await;
        for g in ["h", "c"] {
            rows(&s, &format!("USE {g} INSERT (:P {{i: 10}}), (:P {{i: 11}})")).await;
        }
        rows(&s, "INSERT (:Gone {i: 4})").await;
        let gone = one(&s, "MATCH (n:Gone) RETURN n").await;
        rows(&s, "MATCH (n:Gone) DELETE n").await;
        let own = one(&s, "MATCH (n) RETURN COLLECT_LIST(n)").await;
        let Value::List(own) = own else { panic!("{own:?}") };
        // `$ns` ends with the element that fails.
        let ending = |v: Value| {
            let mut p = param("ns", Value::List(own.iter().cloned().chain([v]).collect::<Vec<_>>().into()));
            p.insert("own".into(), Value::List(own.clone()));
            p
        };
        let foreign = ending(one(&s, "USE h MATCH (n) RETURN n LIMIT 1").await);
        let typed = param("ns", one(&s, "USE c MATCH (n) RETURN COLLECT_LIST(n)").await);
        let (null, number, gone) = (ending(Value::Null), ending(Value::Int(7)), ending(gone));
        let on = |a: Action| (a, Object::Catalog(HOME.into()));
        auth.allow_only(&[on(Action::Read), on(Action::Traverse), on(Action::SetProperty)]);

        let set = "FOR n IN $ns SET n.i = 0";
        let remove = "FOR n IN $ns REMOVE n.i";
        let insert = "FOR n IN $ns INSERT (n)-[:K]->(:Z)";
        // The first statement writes, the second one fails at its last row.
        let cases: &[(&Session, &str, &Parameters, &str)] = &[
            (&s, insert, &null, "22004"),
            (&s, "FOR n IN $ns INSERT (:Z)-[:K]->(n)", &null, "22004"),
            (&s, "FOR m IN $own SET m.i = 0 NEXT LET n = 1 SET n.i = 0", &null, "42000"),
            (&s, "FOR m IN $own SET m.i = 0 NEXT LET n = 1 REMOVE n.i", &null, "42000"),
            (&s, "FOR m IN $own SET m.i = 0 NEXT LET n = 1 INSERT (n)-[:K]->(:Z)", &null, "42000"),
            (&s, set, &number, "22G03"),
            (&s, remove, &number, "22G03"),
            (&s, insert, &number, "22G03"),
            (&s, set, &foreign, "22G03"),
            (&s, "FOR n IN $ns SET n:L", &foreign, "22G03"),
            (&s, remove, &foreign, "22G03"),
            (&s, "FOR n IN $ns REMOVE n:P", &foreign, "22G03"),
            (&s, insert, &foreign, "G1003"),
            (&s, set, &gone, "22G11"),
            (&s, remove, &gone, "22G11"),
            (&s, insert, &gone, "G1002"),
            (&s, "FOR n IN $own DETACH DELETE n NEXT FOR n IN $ns SET n.i = 0", &null, "22G11"),
            (&s, "FOR n IN $own DETACH DELETE n NEXT FOR n IN $ns REMOVE n.i", &null, "22G11"),
            (&s, "FOR n IN $own DETACH DELETE n NEXT FOR n IN $ns INSERT (n)-[:K]->(:Z)", &null, "G1002"),
            (&s, "MATCH (m) SET m.i = 0 NEXT USE c FOR n IN $ns SET n.other = 1", &typed, "G2000"),
            (&s, "MATCH (m) SET m.i = 0 NEXT USE c FOR n IN $ns REMOVE n:P", &typed, "G2000"),
            (&s, "MATCH (m) SET m.i = 0 NEXT USE c FOR n IN $ns INSERT (n)-[:Other]->(n)", &typed, "G2000"),
            (&someone, "FOR n IN $own SET n.i = 0 NEXT FOR n IN $ns SET n:L", &null, "42NFF"),
            (&someone, "FOR n IN $own SET n.i = 0 NEXT FOR n IN $ns REMOVE n:P", &null, "42NFF"),
            (&someone, "FOR n IN $own SET n.i = 0 NEXT FOR n IN $ns INSERT (n)-[:K]->(:Z)", &null, "42NFF"),
        ];
        let earlier = param("own", Value::List(own.clone()));
        let e = db.engine_handle();
        let mut before = DbState::read(&e).unwrap();
        for (who, q, p, want) in cases {
            let r = rows_with(who, q, (*p).clone()).await;
            assert_eq!(r.err().map(|e| e.code().to_owned()).as_deref(), Some(*want), "{q}");
            assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "{want}: {q}");

            let tx = who.begin(TransactionOptions::default()).await.unwrap();
            run(&tx, "FOR n IN $own SET n.i = 50", &earlier).await.unwrap();
            let r = run(&tx, q, p).await;
            assert_eq!(r.err().map(|e| e.code().to_owned()).as_deref(), Some(*want), "{q}");
            assert!(tx.commit().await.is_err(), "{want}: {q}");
            assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "{want}, in a transaction: {q}");
        }

        // Another transaction changed or deleted the last element.
        for (change, q) in [
            ("MATCH (n:Late) SET n.i = 6", set),
            ("MATCH (n:Late) SET n.i = 7", remove),
            ("MATCH (n:Late) DELETE n", set),
            ("MATCH (n:Late) DELETE n", remove),
            ("MATCH (n:Late) DELETE n", insert),
        ] {
            rows(&s, "INSERT (:Late {i: 5})").await;
            let p = ending(one(&s, "MATCH (n:Late) RETURN n LIMIT 1").await);
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            run(&tx, "INSERT (:P {i: 99})", &p).await.unwrap();
            rows(&other, change).await;
            before = DbState::read(&e).unwrap();
            let r = run(&tx, q, &p).await;
            assert_eq!(r.err().map(|e| e.code().to_owned()).as_deref(), Some("25N11"), "{change}: {q}");
            assert!(tx.commit().await.is_err(), "{change}: {q}");
            assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "{change}: {q}");
            rows(&s, "MATCH (n:Late) DELETE n").await;
        }
        before = DbState::read(&e).unwrap();
        drop((e, s, other, someone));
        db.close().await.unwrap();
        let db = Database::open(ctx.temp_dir(), no_flush(), CAP, Options::new(auth)).await.unwrap();
        let e = db.engine_handle();
        assert_eq!(before.diff(&DbState::read(&e).unwrap()), None, "after a reopen");
        assert!(db.check_integrity().await.unwrap().is_ok());
        drop(e);
        db.close().await.unwrap();
    }
}
