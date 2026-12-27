//! `LIKE` and `AS COPY OF` (GG04, GG05; rmp #587). The copy under a crash and
//! over the memory cap is in `src/suites/copy.rs`.

use super::*;
use crate::catalog::Kind;
use crate::test_support::r#gen::graph::{self, GraphSpec};
use crate::test_support::graphs;
use crate::test_support::lpg_test;
use crate::test_support::model::DbState;
use crate::{ConstraintKind, Entity, IndexKind};

const HOME: &str = "/public/lpg";

lpg_test! {
    /// A copy of a random graph equals it by value, with other element
    /// identifiers; the copies then change apart; and the degrees and
    /// statistics of each are right.
    async fn a_copy_of_a_random_graph(ctx) {
        for i in 0..ctx.at_least(4) {
            let dir = ctx.temp_dir().join(format!("db{i}"));
            std::fs::create_dir(&dir).unwrap();
            let auth = TestAuth::new();
            let db = create(&dir, &auth).await;
            let s = session(&db, OWNER).await;
            let e = db.engine_handle();
            let mut spec = GraphSpec::random(ctx.rng(), 60, 200);
            spec.undirected = true;
            let g = graph::graph(ctx.rng(), &spec);
            graphs::write(&e, HOME, &g).unwrap();
            let source = graphs::read(&e, HOME).unwrap().unwrap();
            assert_eq!((source.nodes.len(), source.edges.len()), (g.0.len(), g.1.len()));

            let x = summary(&s, "CREATE GRAPH c ANY AS COPY OF CURRENT_GRAPH").await;
            assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates, x.counters.nodes_created), ("00001", 1, 0));
            assert_eq!(graphs::read(&e, "/public/c").unwrap().unwrap(), source);
            // A copy of the copy, under the name it is copied from.
            rows(&s, "CREATE OR REPLACE GRAPH c ANY AS COPY OF c").await;
            assert_eq!(graphs::read(&e, "/public/c").unwrap().unwrap(), source);
            let state = DbState::read(&e).unwrap();
            let ids = |path: &str| -> BTreeSet<u64> {
                let (n, d) = &state.graphs[path];
                n.iter().map(|n| n.0).chain(d.iter().map(|d| d.0)).collect()
            };
            assert!(ids(HOME).is_disjoint(&ids("/public/c")));
            assert_eq!(state.objects.iter().filter(|o| o.3 == Kind::Graph).count(), 2);
            // Every traversal of the copy answers as in the source.
            for q in [
                "MATCH (a)-[e]->(b) RETURN COUNT(*) AS c, SUM(a.uid * 7 + b.uid) AS s",
                "MATCH (a)~[e]~(b) RETURN COUNT(*) AS c, SUM(a.uid * 7 + b.uid) AS s",
                "MATCH (a)-[e]-(b) RETURN COUNT(*) AS c, SUM(a.uid * 7 + b.uid) AS s",
                "MATCH (a:A)-[e:R]-(b) RETURN COUNT(*) AS c, SUM(e.eid) AS s",
            ] {
                assert_eq!(rows(&s, &format!("USE c {q}")).await, rows(&s, q).await, "{q}");
            }
            // They change apart.
            rows(&s, "USE c MATCH (n) DETACH DELETE n").await;
            assert_eq!(graphs::read(&e, HOME).unwrap().unwrap(), source);
            rows(&s, "CREATE OR REPLACE GRAPH c ANY AS COPY OF CURRENT_GRAPH").await;
            rows(&s, "MATCH (n) SET n.uid = -1").await;
            assert_eq!(graphs::read(&e, "/public/c").unwrap().unwrap(), source);
            let report = db.check_integrity().await.unwrap();
            assert!(report.is_ok(), "{:?}", report.problems);
            drop(e);
            db.close().await.unwrap();
            let db = Database::open(&dir, no_flush(), CAP, Options::new(auth)).await.unwrap();
            assert_eq!(graphs::read(&db.engine_handle(), "/public/c").unwrap().unwrap(), source);
            db.close().await.unwrap();
        }
    }
}

lpg_test! {
    /// The copy sees the transaction's own changes, of a source that it may
    /// have created too, and goes with a rollback. A definition and a
    /// parameter name the source as a name does.
    async fn a_copy_belongs_to_its_transaction(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
        rows(&s, "INSERT (:P {uid: 1})~[:R {eid: 1}]~(:P {uid: 2})").await;
        let count = |g: &str| format!("USE {g} MATCH (n) RETURN COUNT(*) AS c");
        for (end, others) in [("ROLLBACK", 0), ("COMMIT", 1)] {
            rows(&s, "START TRANSACTION").await;
            rows(&s, "INSERT (:P {uid: 3})").await;
            rows(&s, "MATCH (n {uid: 1}) DETACH DELETE n").await;
            rows(&s, "CREATE GRAPH c ANY AS COPY OF CURRENT_GRAPH CREATE GRAPH d ANY AS COPY OF c").await;
            rows(&s, "USE d INSERT (:P)").await;
            assert_eq!((int(&s, &count("c")).await, int(&s, &count("d")).await), (2 + others, 3 + others));
            let there = end == "COMMIT";
            if !there {
                // Another writer of the source is not seen. A commit would
                // fail with 25N11: the copy read all of the source.
                rows(&other, "INSERT (:Q)").await;
                assert_eq!(int(&s, "MATCH (n:Q) RETURN COUNT(*) AS c").await, 0);
            }
            rows(&s, end).await;
            assert_eq!(rows_with(&s, &count("c"), Parameters::new()).await.is_ok(), there, "{end}");
        }
        assert_eq!((int(&s, &count("c")).await, int(&s, &count("d")).await), (3, 4));
        let mut p = Parameters::new();
        p.insert("g".into(), s.graph("/public/d").await.unwrap());
        rows_with(&s, "CREATE GRAPH e ANY AS COPY OF $$g", p.clone()).await.unwrap();
        rows_with(&s, "CREATE GRAPH f ANY AS COPY OF VARIABLE $g", p).await.unwrap();
        // The definition hides the graph of its name.
        rows(&s, "CREATE GRAPH x {(:Decoy)}").await;
        rows(&s, "GRAPH x = d CREATE GRAPH h LIKE x AS COPY OF x").await;
        rows(&s, "SESSION SET GRAPH d").await;
        rows(&s, "CREATE GRAPH i ANY AS COPY OF CURRENT_GRAPH").await;
        rows(&s, "SESSION RESET").await;
        for g in ["e", "f", "h", "i"] {
            assert_eq!(int(&s, &count(g)).await, 4, "{g}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The declared type decides what a copy may hold: a violation, by a node
    /// or by an edge, fails with G2000 and leaves nothing, not even the graph
    /// that `OR REPLACE` drops.
    async fn a_copy_satisfies_the_declared_type(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1})-[:R]->(:P {x: 2})").await;
        rows(&s, "CREATE GRAPH TYPE t AS {(:P {x INT}), (:P)-[:R]->(:P)}").await;
        rows(&s, "CREATE GRAPH old ANY").await;
        rows(&s, "USE old INSERT (:Old)").await;
        let start = DbState::read(&db.engine_handle()).unwrap();
        for of in ["{(:P {x INT})}", "{(:P {x STRING}), (:P)-[:R]->(:P)}", "{(:Q)}", "{(:P {x INT}), (:P)-[:S]->(:P)}", "{(:P {x INT}), (:P)~[:R]~(:P)}"] {
            for q in [format!("CREATE GRAPH c {of} AS COPY OF lpg"), format!("CREATE OR REPLACE GRAPH old {of} AS COPY OF lpg")] {
                let e = error(&s, &q).await;
                assert_eq!(e.code(), "G2000", "{q}: {e}");
                assert_eq!(start.diff(&DbState::read(&db.engine_handle()).unwrap()), None, "{q}");
            }
        }
        for (q, n) in [
            ("CREATE GRAPH c :: t AS COPY OF lpg", 2),
            ("CREATE GRAPH c {(:P {x INT}), (:P)-[:R]->(:P)} AS COPY OF lpg", 2),
            ("CREATE OR REPLACE GRAPH old LIKE old AS COPY OF lpg", 2),
        ] {
            rows(&s, q).await;
            let g = if q.contains("old") { "old" } else { "c" };
            assert_eq!(int(&s, &format!("USE {g} MATCH (n) RETURN COUNT(*) AS c")).await, n, "{q}");
            let closed = rows_with(&s, &format!("USE {g} INSERT (:Z)"), Parameters::new()).await;
            assert_eq!(closed.err().map(|e| e.code()), (g == "c").then_some("G2000"), "{q}");
            // The copy of a closed graph, with its own type and with none.
            if g == "c" {
                rows(&s, "CREATE GRAPH k LIKE c AS COPY OF c CREATE GRAPH l ANY AS COPY OF c").await;
                assert_eq!(error(&s, "USE k INSERT (:Z)").await.code(), "G2000");
                rows(&s, "USE l INSERT (:Z)").await;
                // The copy of a closed graph, replaced by itself, stays closed.
                rows(&s, "CREATE OR REPLACE GRAPH c LIKE c AS COPY OF c").await;
                assert_eq!(error(&s, "USE c INSERT (:Z)").await.code(), "G2000");
                assert_eq!(int(&s, "USE c MATCH (n) RETURN COUNT(*) AS c").await, 2);
                rows(&s, "DROP GRAPH c DROP GRAPH k DROP GRAPH l").await;
            }
        }
        // Nothing of the types written with the graphs is left.
        let left = DbState::read(&db.engine_handle()).unwrap();
        let types: Vec<_> = left.objects.iter().filter(|o| o.3 == Kind::GraphType).map(|o| o.2.as_str()).collect();
        assert_eq!(types, ["t"]);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// `LIKE` takes the type and no element: that of an open graph is open, a
    /// type of the catalog is shared, and a type written with the graph is the
    /// new graph's own. A graph type like an open graph fails with 42000.
    async fn a_graph_and_a_type_like_a_graph(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for q in [
            "CREATE GRAPH TYPE t AS {(:P {x INT})}",
            "CREATE GRAPH named :: t",
            "CREATE GRAPH own {(:Q {y STRING})}",
            "USE named INSERT (:P {x: 1})",
            "INSERT (:Loose)",
        ] {
            rows(&s, q).await;
        }
        let empty = |g: &'static str| (g, format!("USE {g} MATCH (n) RETURN COUNT(*) AS c"));
        rows(&s, "CREATE GRAPH a LIKE CURRENT_GRAPH CREATE GRAPH b LIKE named CREATE GRAPH c LIKE own").await;
        for (g, q) in [empty("a"), empty("b"), empty("c")] {
            assert_eq!(int(&s, &q).await, 0, "{g}");
        }
        rows(&s, "USE a INSERT (:Whatever)").await;
        rows(&s, "USE b INSERT (:P {x: 1})").await;
        rows(&s, "USE c INSERT (:Q {y: 'a'})").await;
        for q in ["USE b INSERT (:Q {y: 'a'})", "USE c INSERT (:P {x: 1})"] {
            assert_eq!(error(&s, q).await.code(), "G2000", "{q}");
        }
        // The shared type is in use until its last graph goes; the graph whose
        // own type was taken may go at once.
        rows(&s, "DROP GRAPH own").await;
        assert_eq!(error(&s, "USE c INSERT (:P {x: 1})").await.code(), "G2000");
        rows(&s, "DROP GRAPH named").await;
        assert_eq!(codes_of(&error(&s, "DROP GRAPH TYPE t").await), ("42000", Some("G1000")));
        rows(&s, "CREATE GRAPH TYPE u LIKE b CREATE GRAPH TYPE v LIKE c").await;
        rows(&s, "DROP GRAPH b DROP GRAPH TYPE t DROP GRAPH c").await;
        rows(&s, "CREATE GRAPH d :: u CREATE GRAPH e :: v").await;
        rows(&s, "USE d INSERT (:P {x: 1})").await;
        rows(&s, "USE e INSERT (:Q {y: 'a'})").await;
        for q in ["USE d INSERT (:Q {y: 'a'})", "USE e INSERT (:P {x: 1})"] {
            assert_eq!(error(&s, q).await.code(), "G2000", "{q}");
        }
        // `AS COPY OF` after the name of a type copies a type: `TYPE` is not
        // the name of a graph.
        rows(&s, "CREATE GRAPH TYPE x AS COPY OF u CREATE GRAPH f :: x").await;
        assert_eq!(error(&s, "USE f INSERT (:Q {y: 'a'})").await.code(), "G2000");
        rows(&s, "CREATE GRAPH TYPE :: x AS COPY OF f").await;
        rows(&s, "USE \"TYPE\" INSERT (:P {x: 1})").await;
        for (q, codes) in [
            ("CREATE GRAPH TYPE w LIKE CURRENT_GRAPH", ("42000", None)),
            ("CREATE GRAPH w LIKE none", ("42000", Some("42002"))),
            ("CREATE GRAPH w LIKE u", ("42000", Some("42002"))),
            ("CREATE GRAPH TYPE w LIKE none", ("42000", Some("42002"))),
            ("CREATE GRAPH w ANY AS COPY OF none", ("42000", Some("42002"))),
        ] {
            assert_eq!(codes_of(&error(&s, q).await), codes, "{q}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Indexes and constraints stay with the source: the copy has none, so it
    /// may break what they ask.
    async fn indexes_and_constraints_are_not_copied(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2})").await;
        s.create_index(HOME, IndexKind::Range, Entity::Node, "P", &["y"]).await.unwrap();
        s.create_constraint(HOME, ConstraintKind::Unique, Entity::Node, "P", &["x"]).await.unwrap();
        super::auth::wait_builds(&db);
        rows(&s, "CREATE GRAPH c ANY AS COPY OF lpg").await;
        rows(&s, "USE c INSERT (:P {x: 1})").await;
        assert_eq!(error(&s, "INSERT (:P {x: 1})").await.code(), "22N79");
        assert_eq!(int(&s, "USE c MATCH (n:P {x: 1}) RETURN COUNT(*) AS c").await, 2);
        assert!(db.check_integrity().await.unwrap().is_ok());
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A copy asks for `TRAVERSE` and `READ` on the source besides the
    /// creation; `LIKE` also on the source's type of the catalog. A refusal of
    /// any one of them fails the statement, which creates nothing.
    async fn what_a_copy_asks_the_authoriser(ctx) {
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let (s, p) = (session(&db, OWNER).await, session(&db, "p").await);
        for q in ["CREATE GRAPH TYPE t AS {(:P)}", "CREATE GRAPH g :: t", "CREATE GRAPH own {(:P)}"] {
            rows(&s, q).await;
        }
        let start = DbState::read(&db.engine_handle()).unwrap();
        let on = |a: Action, path: &str| (a, Object::Catalog(path.into()));
        let read = |path: &str| [on(Action::Traverse, path), on(Action::Read, path)];
        let made = on(Action::CreateGraph, "/public/c");
        for (q, want) in [
            ("CREATE GRAPH c ANY AS COPY OF g", vec![read("/public/g")]),
            ("CREATE GRAPH c LIKE g", vec![read("/public/g"), read("/public/t")]),
            ("CREATE GRAPH c LIKE own", vec![read("/public/own")]),
            ("CREATE GRAPH c LIKE g AS COPY OF own", vec![read("/public/g"), read("/public/t"), read("/public/own")]),
        ] {
            let want: BTreeSet<_> = want.into_iter().flatten().chain([made.clone()]).collect();
            for refused in &want {
                let allowed: Vec<_> = want.iter().filter(|r| *r != refused).cloned().collect();
                auth.allow_only(&allowed);
                assert_eq!(error(&p, q).await.code(), "42NFF", "{q} without {refused:?}");
                assert_eq!(start.diff(&DbState::read(&db.engine_handle()).unwrap()), None);
            }
            auth.clear();
            auth.allow_only(&want.iter().cloned().collect::<Vec<_>>());
            rows(&p, q).await;
            assert_eq!(auth.take_pairs("p"), want, "{q}");
            auth.allow_all();
            rows(&s, "DROP GRAPH c").await;
        }
        db.close().await.unwrap();
    }
}
