//! `SET`, `REMOVE` and `INSERT` with an element that a variable holds as a
//! value (rmp #621, #615): the same rules as for the variable of a pattern.

use super::*;
use crate::test_support::lpg_test;
use crate::{ConstraintKind, Entity, IndexKind, Isolation, Transaction, TransactionOptions};

const HOME: &str = "/public/lpg";

/// Runs `text` in `tx` and gives its GQLSTATUS if it fails.
async fn run(tx: &Transaction, text: &str, p: &Parameters) -> Option<String> {
    let done = async {
        let mut stream = tx.execute(text, p.clone()).await?;
        while stream.next().await?.is_some() {}
        Ok::<_, Error>(())
    };
    done.await.err().map(|e| e.code().to_owned())
}

/// The nodes of `graph` as the parameter `ns`.
async fn nodes(s: &Session, graph: &str) -> Parameters {
    let q = format!("USE {graph} MATCH (n) RETURN COLLECT_LIST(n)");
    param("ns", rows(s, &q).await[0][0].clone())
}

lpg_test! {
    /// Declared types, constraints and indexes see the write of a matched
    /// node and of a node from a parameter alike.
    async fn types_constraints_and_indexes(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH c {(:A {i INT, s STRING(3)}), (:A)-[:K {w STRING(3)}]->(:A)}").await;
        rows(&s, "USE c INSERT (:A {i: 1})").await;
        rows(&s, "INSERT (:P {k: 1}), (:P {k: 2})").await;
        s.create_constraint(HOME, ConstraintKind::Unique, Entity::Node, "P", &["k"]).await.unwrap();
        let i = s.create_index(HOME, IndexKind::Range, Entity::Node, "P", &["x"]).await.unwrap();
        db.engine_handle().wait_index(i).unwrap();
        for (graph, write, want) in [
            ("c", "SET n.s = 'abcd'", Some("22001")),
            ("c", "SET n.z = 1", Some("G2000")),
            ("c", "SET n:B", Some("G2000")),
            ("c", "SET n.s = 'ab    '", None),
            ("c", "INSERT (n)-[:K {w: 'abcd'}]->(n)", Some("22001")),
            ("c", "INSERT (n)-[:Z]->(n)", Some("G2000")),
            ("c", "INSERT (n)-[:K {w: 'ab    '}]->(n)", None),
            ("lpg", "SET n.k = 1", Some("22N79")),
            ("lpg", "SET n.x = 77", None),
            ("lpg", "REMOVE n.k", None),
        ] {
            for from in ["MATCH (n)", "FOR n IN $ns"] {
                let p = nodes(&s, graph).await;
                let tx = s.begin(TransactionOptions::default()).await.unwrap();
                let mut got = run(&tx, &format!("USE {graph} MATCH (z) RETURN COUNT(*) AS z NEXT USE {graph} {from} {write}"), &p).await;
                if got.is_none() {
                    got = tx.commit().await.err().map(|e| e.code().to_owned());
                } else {
                    tx.rollback().await.unwrap();
                }
                assert_eq!(got.as_deref(), want, "{graph}: {from} {write}");
            }
        }
        assert_eq!(rows(&s, "USE c MATCH (n) RETURN n.s").await, [[string("ab ")]]);
        assert_eq!(rows(&s, "USE c MATCH ()-[e]->() RETURN e.w").await, [[string("ab ")], [string("ab ")]]);
        assert_eq!(int(&s, "MATCH (n:P {x: 77}) RETURN COUNT(*) AS c").await, 2);
        assert_eq!(int(&s, "MATCH (n) RETURN COUNT(n.k) AS c").await, 0);
        assert!(db.check_integrity().await.unwrap().is_ok());
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The write asks for its own action only, in the graph in use, and is
    /// refused without it. A type violation names nothing without `READ`.
    async fn authorisation(ctx) {
        const P: &str = "someone";
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let (owner, s) = (session(&db, OWNER).await, session(&db, P).await);
        rows(&owner, "CREATE GRAPH c {(:Hush {hidden INT}), (:Hush)-[:To]->(:Hush)}").await;
        rows(&owner, "USE c INSERT (:Hush {hidden: 7})").await;
        let p = nodes(&owner, "c").await;
        let on = |a: Action| (a, Object::Catalog("/public/c".into()));
        for (write, action) in [
            ("SET n.hidden = 8", Action::SetProperty),
            ("REMOVE n.hidden", Action::SetProperty),
            ("SET n:Hush", Action::SetLabel),
            ("REMOVE n:None", Action::RemoveLabel),
            ("INSERT (n)-[:To]->(n)", Action::Create),
        ] {
            let q = format!("USE c FOR n IN $ns {write}");
            auth.allow_only(&[on(action)]);
            auth.clear();
            rows_with(&s, &q, p.clone()).await.unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(auth.take_pairs(P), [on(action)].into(), "{q}");
            auth.allow_only(&[on(Action::Read), on(Action::Traverse), on(Action::Delete)]);
            assert_eq!(rows_with(&s, &q, p.clone()).await.unwrap_err().code(), "42NFF", "{q}");
        }
        auth.allow_only(&[on(Action::SetProperty)]);
        let e = rows_with(&s, "USE c FOR n IN $ns SET n.other = 1", p).await.unwrap_err();
        assert_eq!(e.code(), "G2000");
        assert!(!format!("{e} {e:?}").contains("Hush"), "{e:?}");
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// An element that another transaction deleted before the write fails
    /// with 22G11, also after a reopen, and `DELETE` leaves it; an element
    /// that is still there is written after a reopen.
    async fn an_element_that_is_gone(ctx) {
        let auth = TestAuth::new();
        let mut db = create(ctx.temp_dir(), &auth).await;
        let mut s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {i: 1})-[:K {i: 3}]->(:P {i: 2})").await;
        let kept = nodes(&s, "lpg").await;
        rows(&s, "INSERT (:P {i: 4})-[:K {i: 5}]->(:P {i: 6})").await;
        let gone = [
            param("ns", rows(&s, "MATCH (n) WHERE n.i > 3 RETURN COLLECT_LIST(n)").await[0][0].clone()),
            param("ns", rows(&s, "MATCH ()-[n]->() WHERE n.i > 3 RETURN COLLECT_LIST(n)").await[0][0].clone()),
        ];
        rows(&s, "MATCH (n) WHERE n.i > 3 DETACH DELETE n").await;
        for reopened in [false, true] {
            if reopened {
                drop(s);
                db.close().await.unwrap();
                db = Database::open(ctx.temp_dir(), no_flush(), CAP, Options::new(auth.clone())).await.unwrap();
                s = session(&db, OWNER).await;
            }
            for p in &gone {
                for write in ["SET n.i = 0", "SET n = {}", "REMOVE n.i"] {
                    let r = rows_with(&s, &format!("FOR n IN $ns {write}"), p.clone()).await;
                    assert_eq!(r.unwrap_err().code(), "22G11", "{write}");
                }
                rows_with(&s, "FOR n IN $ns DETACH DELETE n", p.clone()).await.unwrap();
                // An edge at a deleted node has a code of its own; an edge is no end.
                let r = rows_with(&s, "FOR n IN $ns INSERT (n)-[:K]->(:Q)", p.clone()).await;
                let want = if p.get("ns") == gone[0].get("ns") { "G1002" } else { "22G03" };
                assert_eq!(r.unwrap_err().code(), want);
            }
            rows_with(&s, "FOR n IN $ns SET n.i = n.i + 10", kept.clone()).await.unwrap();
        }
        assert_eq!(int(&s, "MATCH (n) RETURN SUM(n.i) AS c").await, 43);
        assert_eq!(int(&s, "MATCH ()-[e]->() RETURN SUM(e.i) AS c").await, 3);
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Another transaction deletes or changes the node after the snapshot:
    /// the conflict decides, as for a matched node, in both isolation levels.
    async fn a_conflict_comes_first(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
        for isolation in [Isolation::Snapshot, Isolation::Serializable] {
            for change in ["MATCH (n:P) DETACH DELETE n", "MATCH (n:P) SET n.i = 2"] {
                for write in ["SET n.i = 5", "REMOVE n.i", "DELETE n", "INSERT (n)-[:K]->(:Q)"] {
                    // An edge does not conflict with a property of its node.
                    if write.starts_with("INSERT") && !change.contains("DELETE") {
                        continue;
                    }
                    let mut got = Vec::new();
                    for from in ["MATCH (n:P)", "FOR n IN $ns"] {
                        rows(&other, "MATCH (n) DETACH DELETE n").await;
                        rows(&other, "INSERT (:P {i: 1})").await;
                        let p = nodes(&other, "lpg").await;
                        let options = TransactionOptions { isolation, ..TransactionOptions::default() };
                        let tx = s.begin(options).await.unwrap();
                        assert_eq!(run(&tx, "MATCH (q:Q) RETURN COUNT(*)", &p).await, None);
                        rows(&other, change).await;
                        let failed = run(&tx, &format!("{from} {write}"), &p).await;
                        got.push(match failed {
                            Some(code) => {
                                let _ = tx.rollback().await;
                                Some(code)
                            }
                            None => tx.commit().await.err().map(|e| e.code().to_owned()),
                        });
                    }
                    let what = format!("{isolation:?}: {change}; {write}");
                    assert_eq!(got[0].as_deref(), Some("25N11"), "{what}");
                    assert_eq!(got[1], got[0], "{what}");
                }
            }
        }
        db.close().await.unwrap();
    }
}
