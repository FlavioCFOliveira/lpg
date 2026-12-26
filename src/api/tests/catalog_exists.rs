//! `CREATE … IF NOT EXISTS` and `DROP … IF EXISTS` (GC02, GC03, GC05; rmp
//! #549).

use super::*;
use crate::catalog::Kind;
use crate::test_support::r#gen::names;
use crate::test_support::lpg_test;
use crate::test_support::model::DbState;

/// The catalog objects of `db`: identifier, parent, name, kind and owner.
fn objects(db: &Database) -> Vec<(u64, u64, String, Kind, String)> {
    DbState::read(&db.engine_handle()).unwrap().objects
}

/// The kinds of object with their clauses: what creates one, what drops one,
/// and the status of a `DROP … IF EXISTS` that finds none.
const KINDS: [(&str, &str, &str); 3] = [
    ("SCHEMA", "", "00001"),
    ("GRAPH", "ANY", "01G03"),
    ("GRAPH TYPE", "AS {(:P {x INT})}", "01G04"),
];

lpg_test! {
    /// The second run of an idempotent script changes nothing: the same
    /// objects, with their identifiers, and no catalog update. A drop of what
    /// is absent has its warning; one of what exists has none.
    async fn a_script_with_exists_clauses_runs_twice(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for (kind, content, missing) in KINDS {
            let name = names::quote(&names::name(ctx.rng()));
            let path = if name.contains('/') { "/public/plain".to_string() } else { format!("/public/{name}") };
            let path = if kind == "SCHEMA" { path.replacen("/public", "", 1) } else { path };
            let make = format!("CREATE {kind} IF NOT EXISTS {path} {content}");
            let drop_it = format!("DROP {kind} IF EXISTS {path}");
            let start = objects(&db);
            let x = summary(&s, &drop_it).await;
            assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), (missing, 0), "{drop_it}");
            assert_eq!(objects(&db), start, "{drop_it}");

            for round in 0..3 {
                let x = summary(&s, &make).await;
                assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), ("00001", 1), "{make}");
                let made = objects(&db);
                assert_eq!(made.len(), start.len() + 1, "{make}");
                let x = summary(&s, &make).await;
                assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), ("00001", 0), "{make}");
                assert_eq!(objects(&db), made, "{make}");
                // Without the clause it fails, and so it does for another kind.
                let e = error(&s, &make.replace(" IF NOT EXISTS", "")).await;
                assert_eq!(codes_of(&e), ("42000", Some("42N11")), "{make}: {e}");

                let x = summary(&s, &drop_it).await;
                assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), ("00001", 1), "{round}: {drop_it}");
                assert_eq!(objects(&db), start, "{drop_it}");
                let e = error(&s, &drop_it.replace(" IF EXISTS", "")).await;
                assert_eq!(codes_of(&e), ("42000", Some("42002")), "{drop_it}: {e}");
            }
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// An object of another kind with the name: the creation fails with
    /// 42N11, and the drop finds nothing and leaves the object. A type of the
    /// graph other than the one asked for does not matter. A missing parent
    /// makes a creation fail; a drop finds nothing there (opengql/tck @
    /// `d5f9e88` `drop1.feature` [7]).
    async fn only_the_object_itself_may_be_there_or_absent(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for q in ["CREATE GRAPH g ANY", "CREATE GRAPH TYPE t AS {(:P)}"] {
            summary(&s, q).await;
        }
        let before = objects(&db);
        for (q, cause) in [
            ("CREATE GRAPH IF NOT EXISTS t ANY", "42N11"),
            ("CREATE GRAPH TYPE IF NOT EXISTS g AS {(:P)}", "42N11"),
            ("CREATE GRAPH IF NOT EXISTS /none/g ANY", "42002"),
            ("CREATE GRAPH TYPE IF NOT EXISTS /none/t AS {(:P)}", "42002"),
            ("CREATE SCHEMA IF NOT EXISTS /none/s", "42002"),
        ] {
            let e = error(&s, q).await;
            assert_eq!(codes_of(&e), ("42000", Some(cause)), "{q}: {e}");
        }
        for (q, status) in [
            ("DROP GRAPH IF EXISTS t", "01G03"),
            ("DROP GRAPH TYPE IF EXISTS g", "01G04"),
            ("DROP GRAPH IF EXISTS /none/g", "01G03"),
            ("DROP GRAPH TYPE IF EXISTS /none/t", "01G04"),
            ("DROP SCHEMA IF EXISTS /none/s", "00001"),
            // The graph is there, whatever type or source is asked for.
            ("CREATE GRAPH IF NOT EXISTS g {(:Q)}", "00001"),
            ("CREATE GRAPH IF NOT EXISTS g :: t", "00001"),
            ("CREATE GRAPH IF NOT EXISTS g ANY AS COPY OF g", "00001"),
            ("CREATE GRAPH IF NOT EXISTS g ANY AS COPY OF none", "00001"),
            ("CREATE GRAPH IF NOT EXISTS g LIKE none", "00001"),
            ("CREATE GRAPH TYPE IF NOT EXISTS t LIKE none", "00001"),
        ] {
            let x = summary(&s, q).await;
            assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), (status, 0), "{q}");
        }
        assert_eq!(objects(&db), before);
        // A schema that holds objects does not go.
        summary(&s, "CREATE SCHEMA /s").await;
        summary(&s, "CREATE GRAPH /s/g ANY").await;
        let e = error(&s, "DROP SCHEMA IF EXISTS /s").await;
        assert_eq!(codes_of(&e), ("42000", Some("G1000")), "{e}");
        // Nor does a type in use.
        summary(&s, "CREATE GRAPH u :: t").await;
        let e = error(&s, "DROP GRAPH TYPE IF EXISTS t").await;
        assert_eq!(codes_of(&e), ("42000", Some("G1000")), "{e}");
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Each statement of a list and of a transaction sees the ones before
    /// it, and a rollback takes them all back.
    async fn the_clauses_see_the_transaction(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let start = objects(&db);
        let x = summary(
            &s,
            "CREATE GRAPH g ANY CREATE GRAPH IF NOT EXISTS g ANY DROP GRAPH IF EXISTS g",
        )
        .await;
        assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), ("00001", 2));
        let x = summary(
            &s,
            "DROP GRAPH IF EXISTS g CREATE GRAPH g ANY DROP GRAPH g DROP GRAPH IF EXISTS g \
             DROP GRAPH TYPE IF EXISTS g",
        )
        .await;
        let all: Vec<_> = x.statuses.iter().map(|o| o.status().code()).collect();
        assert_eq!(all, ["01G03", "01G04", "00001"], "each once");
        assert_eq!(objects(&db), start);

        rows(&s, "START TRANSACTION").await;
        summary(&s, "CREATE GRAPH g ANY").await;
        let x = summary(&s, "DROP GRAPH IF EXISTS g").await;
        assert_eq!(x.gqlstatus.code(), "00001", "it was there");
        let x = summary(&s, "DROP GRAPH IF EXISTS g").await;
        assert_eq!(x.gqlstatus.code(), "01G03");
        summary(&s, "CREATE GRAPH IF NOT EXISTS g ANY").await;
        rows(&s, "USE g INSERT (:P)").await;
        rows(&s, "ROLLBACK").await;
        assert_eq!(objects(&db), start);
        assert_eq!(codes_of(&error(&s, "USE g MATCH (n) RETURN n").await).0, "42002");

        // A drop and a creation of the same name, taken back.
        summary(&s, "CREATE GRAPH IF NOT EXISTS g ANY").await;
        rows(&s, "USE g INSERT (:P), (:P)").await;
        let kept = objects(&db);
        rows(&s, "START TRANSACTION").await;
        summary(&s, "DROP GRAPH IF EXISTS g").await;
        summary(&s, "CREATE GRAPH IF NOT EXISTS g ANY").await;
        assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 0);
        rows(&s, "ROLLBACK").await;
        assert_eq!(objects(&db), kept);
        assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 2);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A session at a graph and a schema that a rollback took back: a later
    /// object never takes their place, and `SESSION RESET` brings it back.
    async fn a_session_at_a_rolled_back_graph_does_not_reach_another(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
        rows(&s, "INSERT (:Home)").await;
        rows(&s, "START TRANSACTION").await;
        summary(&s, "CREATE SCHEMA /s CREATE GRAPH /s/g ANY").await;
        rows(&s, "COMMIT").await;
        rows(&s, "START TRANSACTION").await;
        summary(&s, "CREATE GRAPH /s/h ANY").await;
        rows(&s, "SESSION SET SCHEMA /s SESSION SET GRAPH h").await;
        rows(&s, "SESSION SET GRAPH $g = h").await;
        rows(&s, "INSERT (:Lost)").await;
        rows(&s, "ROLLBACK").await;
        summary(&other, "CREATE GRAPH IF NOT EXISTS /s/h ANY").await;
        summary(&other, "CREATE GRAPH IF NOT EXISTS /s/i ANY").await;
        for g in ["h", "i"] {
            rows(&other, &format!("USE /s/{g} INSERT (:Other), (:Other)")).await;
        }
        for (q, code) in [
            ("MATCH (n) RETURN COUNT(*) AS c", "22N51"),
            ("USE $g MATCH (n) RETURN COUNT(*) AS c", "22G11"),
            ("INSERT (:X)", "22N51"),
        ] {
            let e = error(&s, q).await;
            assert_eq!(e.code(), code, "{q}: {e}");
        }
        // Its schema is still there.
        assert_eq!(int(&s, "USE h MATCH (n) RETURN COUNT(*) AS c").await, 2);
        rows(&s, "SESSION RESET").await;
        assert_eq!(int(&s, "MATCH (n:Home) RETURN COUNT(*) AS c").await, 1);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The clause conflicts as the statement without it does: of two
    /// transactions that create an object, one waits for the other, then
    /// fails if that commits, and goes on if it is rolled back. A retry then
    /// finds the object.
    async fn two_transactions_that_create_one_object_conflict(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (a, b) = (session(&db, OWNER).await, session(&db, OWNER).await);
        for (kind, content, _) in KINDS {
            let mut seen = Vec::new();
            for clause in ["", "IF NOT EXISTS "] {
                for commits in [true, false] {
                    let path = if kind == "SCHEMA" { "/x" } else { "/public/x" };
                    let make = format!("CREATE {kind} {clause}{path} {content}");
                    rows(&a, "START TRANSACTION").await;
                    summary(&a, &make).await;
                    rows(&b, "START TRANSACTION").await;
                    rows(&b, "RETURN 1 AS x").await;
                    let (b2, text) = (b.clone(), make.clone());
                    let waits = tokio::spawn(async move {
                        b2.execute(&text, Parameters::new()).await.map(drop)
                    });
                    let waiting = || db.engine_handle().core().mvcc.locks.waiting() > 0;
                    while !waiting() && !waits.is_finished() {
                        tokio::task::yield_now().await;
                    }
                    rows(&a, if commits { "COMMIT" } else { "ROLLBACK" }).await;
                    let r = waits.await.unwrap();
                    let code = r.as_ref().err().map(|e| e.code());
                    if commits {
                        assert_eq!(code, Some("25N11"), "{make}: {r:?}");
                        rows(&b, "ROLLBACK").await;
                    } else {
                        assert_eq!(code, None, "{make}: {r:?}");
                        rows(&b, "COMMIT").await;
                    }
                    seen.push((commits, code));
                    // A retry finds it.
                    let again = format!("CREATE {kind} IF NOT EXISTS {path} {content}");
                    assert_eq!(summary(&b, &again).await.counters.catalog_updates, 0);
                    summary(&b, &format!("DROP {kind} IF EXISTS {path}")).await;
                }
            }
            assert_eq!(seen[..2], seen[2..], "{kind}: as without the clause");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Sessions that create and drop a few objects at random, each statement
    /// tried again after a conflict: every object is created and dropped in
    /// turn, so the creations less the drops say whether it is there; and the
    /// catalog is whole, also after a reopen.
    async fn concurrent_scripts_leave_a_catalog_they_account_for(ctx) {
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let (tasks, steps) = (4, ctx.at_least(25));
        let mut all = Vec::new();
        for t in 0..tasks {
            let (s, mut rng) = (session(&db, OWNER).await, ctx.stream(&format!("task {t}")));
            all.push(tokio::spawn(async move {
                use rand::RngExt;
                let mut net = [0i64; 6];
                for _ in 0..steps {
                    let (k, n) = (rng.random_range(0..3usize), rng.random_range(0..2usize));
                    let (kind, content, _) = KINDS[k];
                    let path = if k == 0 { format!("/s{n}") } else { format!("/public/o{k}{n}") };
                    let makes = rng.random_bool(0.6);
                    let q = if makes {
                        format!("CREATE {kind} IF NOT EXISTS {path} {content}")
                    } else {
                        format!("DROP {kind} IF EXISTS {path}")
                    };
                    let explicit = rng.random_bool(0.4);
                    let keeps = rng.random_bool(0.6);
                    loop {
                        if explicit {
                            rows(&s, "START TRANSACTION").await;
                        }
                        let mut r = async {
                            let mut st = s.execute(&q, Parameters::new()).await?;
                            while st.next().await?.is_some() {}
                            Ok::<_, Error>(st.summary().unwrap().counters.catalog_updates as i64)
                        }
                        .await;
                        if explicit {
                            let end = if keeps && r.is_ok() { "COMMIT" } else { "ROLLBACK" };
                            if let Err(e) = rows_with(&s, end, Parameters::new()).await {
                                r = Err(e);
                            }
                        }
                        match r {
                            Ok(n_updates) => {
                                if !explicit || keeps {
                                    net[2 * k + n] += if makes { n_updates } else { -n_updates };
                                }
                                break;
                            }
                            Err(e) => {
                                assert!(["25N11", "50N05"].contains(&e.code()), "{q}: {e}");
                                tokio::task::yield_now().await;
                            }
                        }
                    }
                }
                net
            }));
        }
        let mut net = [0i64; 6];
        for t in all {
            for (a, b) in net.iter_mut().zip(t.await.unwrap()) {
                *a += b;
            }
        }
        let have = objects(&db);
        for (i, n) in net.iter().enumerate() {
            let (k, i) = (i / 2, i % 2);
            let name = if k == 0 { format!("s{i}") } else { format!("o{k}{i}") };
            let there = have.iter().filter(|o| o.2 == name).count();
            assert_eq!(there as i64, *n, "{name}: {have:?}");
        }
        assert!(db.check_integrity().await.unwrap().is_ok());
        db.close().await.unwrap();
        let options = Options::new(auth);
        let db = Database::open(ctx.temp_dir(), no_flush(), CAP, options).await.unwrap();
        assert_eq!(objects(&db), have);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The authoriser is asked the same whether the object is there or not,
    /// and as without the clause; a refusal tells neither (TS-23).
    async fn a_refusal_does_not_tell_whether_the_object_exists(ctx) {
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let (owner, p) = (session(&db, OWNER).await, session(&db, "p").await);
        for q in ["CREATE SCHEMA /s", "CREATE GRAPH g ANY", "CREATE GRAPH TYPE t AS {(:P)}"] {
            summary(&owner, q).await;
        }
        auth.allow_only(&[]);
        for (kind, there, absent, content) in [
            ("SCHEMA", "/s", "/z", ""),
            ("GRAPH", "/public/g", "/public/z", "ANY"),
            ("GRAPH TYPE", "/public/t", "/public/z", "AS {(:P)}"),
        ] {
            for (verb, clause, content) in [("CREATE", "IF NOT EXISTS", content), ("DROP", "IF EXISTS", "")] {
                let mut answers = Vec::new();
                for path in [there, absent] {
                    for clause in [clause, ""] {
                        auth.clear();
                        let e = error(&p, &format!("{verb} {kind} {clause} {path} {content}")).await;
                        let asked: Vec<_> = auth.take_pairs("p").into_iter().map(|(a, _)| a).collect();
                        answers.push((codes_of(&e).0, e.message().replace(path, "?"), asked));
                    }
                }
                assert_eq!(answers[0].0, "42NFF", "{verb} {kind}");
                assert!(answers.iter().all(|a| *a == answers[0]), "{verb} {kind}: {answers:?}");
            }
        }
        db.close().await.unwrap();
    }
}
