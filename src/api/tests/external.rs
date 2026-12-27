//! External object references (GH01; rmp #588): the application's
//! [`GraphTypeResolver`].

use super::*;
use crate::GraphTypeResolver;
use crate::api::Limits;
use crate::auth::BoxFuture as Fut;
use crate::gqlstatus::GqlStatus;
use crate::proc::{ReadContext, Rows, Signature, WriteContext, WriteProcedure};
use crate::query::exec::Params;
use crate::test_support::lpg_test;
use crate::test_support::{WAIT_BOUND, wait_until};

/// Answers by URI, and records what it is asked.
#[derive(Default)]
struct Resolver {
    asked: Mutex<Vec<(String, String)>>,
    dropped: Arc<AtomicUsize>,
}

/// Notes the drop of a future that never answers.
struct Waits(Arc<AtomicUsize>);

impl Drop for Waits {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl GraphTypeResolver for Resolver {
    fn graph_type<'a>(
        &'a self,
        principal: &'a str,
        uri: &'a str,
    ) -> Fut<'a, Result<Option<String>, Error>> {
        self.asked
            .lock()
            .unwrap()
            .push((principal.to_string(), uri.to_string()));
        let text = match uri {
            "urn:t" => "{(:P {x INT})}".to_string(),
            "urn:edges" => " {\n(:P {x INT}), (:P)-[:R {w FLOAT}]->(:P) } ".to_string(),
            "urn:two" => "{(:P)} DROP GRAPH g".to_string(),
            "urn:statement" => "CREATE GRAPH z ANY".to_string(),
            "urn:close" => "{(:P)} SESSION CLOSE".to_string(),
            "urn:syntax" => "{(:P {x INT}".to_string(),
            "urn:empty" => String::new(),
            "urn:unknown-type" => "{(:P {x NOTHING_KNOWN})}".to_string(),
            "urn:twice" => "{(:P), (:P)}".to_string(),
            "urn:zero" => "{(:P {\"\" INT})}".to_string(),
            "urn:escape" => r"{(:P {`a\uD800` INT})}".to_string(),
            "urn:deep" => format!(
                "{{(:P {{x {}INT{}}})}}",
                "LIST<".repeat(20_000),
                ">".repeat(20_000)
            ),
            "urn:braces" => "{".repeat(100_000),
            "urn:large" => format!(
                "{{{}}}",
                (0..500)
                    .map(|i| format!("(:L{i} {{x INT}})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            "urn:reference" => "$p".to_string(),
            "urn:fails" => {
                return Box::pin(async {
                    let refused = GqlStatus::from_code("42NFF").unwrap();
                    Err(Error::new(refused, "the registry refuses"))
                });
            }
            "urn:panics" => return Box::pin(async { panic!("the resolver panics") }),
            "urn:waits" => {
                let guard = Waits(self.dropped.clone());
                return Box::pin(async move {
                    let _guard = guard;
                    std::future::pending().await
                });
            }
            "urn:later" => {
                return Box::pin(async {
                    let mut turns = 0;
                    std::future::poll_fn(move |cx| {
                        turns += 1;
                        cx.waker().wake_by_ref();
                        if turns > 100 {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    })
                    .await;
                    Ok(Some("{(:Late)}".to_string()))
                });
            }
            _ => return Box::pin(async { Ok(None) }),
        };
        Box::pin(async move { Ok(Some(text)) })
    }
}

impl Resolver {
    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

async fn with_resolver(dir: &Path, auth: &Arc<TestAuth>) -> (Database, Arc<Resolver>) {
    let r = Arc::new(Resolver::default());
    let options = Options::new(auth.clone()).with_graph_types(r.clone());
    let db = Database::create(dir, no_flush(), CAP, OWNER, options)
        .await
        .unwrap();
    (db, r)
}

fn copy(name: &str, uri: &str) -> String {
    format!("CREATE GRAPH TYPE {name} AS COPY OF '{uri}'")
}

/// The number of graph types in the catalog.
fn types(db: &Database) -> usize {
    let e = db.engine_handle();
    let objects = e.core().catalog.objects();
    objects
        .values()
        .filter(|o| o.kind == crate::catalog::Kind::GraphType)
        .count()
}

lpg_test! {
    /// The type is what the same text would make in the statement; the
    /// resolver gets the session's principal and the URI, once per statement.
    async fn the_application_gives_the_type(ctx) {
        let auth = TestAuth::new();
        let (db, r) = with_resolver(ctx.temp_dir(), &auth).await;
        let s = session(&db, OWNER).await;
        for (uri, good, bad) in [
            ("urn:t", "(:P {x: 1})", "(:P {x: 'a'})"),
            ("urn:edges", "(:P {x: 1})-[:R {w: 1e0}]->(:P {x: 2})", "(:P {x: 1})-[:S]->(:P {x: 2})"),
            ("urn:later", "(:Late)", "(:P)"),
            ("urn:large", "(:L499 {x: 3})", "(:L500 {x: 3})"),
        ] {
            let x = summary(&s, &copy("t", uri)).await;
            assert_eq!((x.gqlstatus.code(), x.counters.catalog_updates), ("00001", 1), "{uri}");
            assert_eq!(r.take(), [(OWNER.to_string(), uri.to_string())]);
            rows(&s, "CREATE GRAPH g :: t").await;
            rows(&s, &format!("USE g INSERT {good}")).await;
            assert_eq!(error(&s, &format!("USE g INSERT {bad}")).await.code(), "G2000", "{uri}");
            rows(&s, "DROP GRAPH g DROP GRAPH TYPE t").await;
        }
        // Once for two uses in one statement; the text of a URI is not kept
        // for the next statement.
        for _ in 0..2 {
            rows(&s, &format!("{} {}", copy("a", "urn:t"), copy("b", "urn:t"))).await;
            assert_eq!(r.take().len(), 1);
            rows(&s, "DROP GRAPH TYPE a DROP GRAPH TYPE b").await;
        }
        // In a list, after others, and inside a program with data.
        rows(&s, &format!("CREATE SCHEMA /s {} CREATE GRAPH /s/g :: /s/t", copy("/s/t", "urn:t"))).await;
        rows(&s, "USE /s/g INSERT (:P {x: 1})").await;
        r.take();
        // An existing type stays as it is, and is asked for all the same.
        let q = copy("/s/t", "urn:later").replace("TYPE", "TYPE IF NOT EXISTS");
        assert_eq!(summary(&s, &q).await.counters.catalog_updates, 0);
        assert_eq!(r.take().len(), 1);
        rows(&s, "USE /s/g INSERT (:P {x: 1})").await;
        // `EXPLAIN` does not ask.
        s.explain(&copy("t", "urn:t"), Parameters::new()).await.unwrap();
        assert!(r.take().is_empty());
        // A name in double quotes is a name of the catalog, not a URI.
        let e = error(&s, "CREATE GRAPH TYPE t AS COPY OF \"urn:t\"").await;
        assert_eq!(codes_of(&e), ("42000", Some("42002")));
        assert!(r.take().is_empty());
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Wrong, hostile and absent answers fail the statement, which creates
    /// nothing, not even what came before in its list.
    async fn a_wrong_answer_creates_nothing(ctx) {
        let (db, _) = with_resolver(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g ANY").await;
        for (uri, code) in [
            ("urn:none", "42002"),
            ("", "42002"),
            ("urn:two", "42001"),
            ("urn:statement", "42001"),
            ("urn:close", "42001"),
            ("urn:syntax", "42001"),
            ("urn:empty", "42001"),
            ("urn:unknown-type", "42001"),
            ("urn:twice", "42000"),
            ("urn:zero", "42000"),
            ("urn:escape", "42001"),
            ("urn:deep", "42001"),
            ("urn:braces", "42001"),
            ("urn:reference", "42001"),
            ("urn:fails", "42NFF"),
            ("urn:panics", "50N00"),
        ] {
            let q = format!("CREATE SCHEMA /s {}", copy("/s/t", uri));
            let e = error(&s, &q).await;
            assert_eq!(e.code(), code, "{uri}: {e} {:?}", e.cause());
            assert_eq!(types(&db), 0, "{uri}");
            assert_eq!(error(&s, "SESSION SET SCHEMA /s").await.code(), "42002", "{uri}");
            // The database goes on.
            assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 0, "{uri}");
        }
        db.close().await.unwrap();

        // Without a resolver.
        let dir = ctx.temp_dir().join("none");
        std::fs::create_dir(&dir).unwrap();
        let db = create(&dir, &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        assert_eq!(error(&s, &copy("t", "urn:t")).await.code(), "42002");
        db.close().await.unwrap();
    }
}

/// Runs a statement of the application.
struct Runs(String);

impl WriteProcedure for Runs {
    fn call(&self, cx: &mut WriteContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.execute(&self.0, &Params::new())?;
        Ok(Box::new(std::iter::empty()))
    }
}

impl crate::proc::ReadProcedure for Runs {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.query(&self.0, &Params::new())?;
        Ok(Box::new(std::iter::empty()))
    }
}

lpg_test! {
    /// It is not asked for a statement that may not run: one that the
    /// authoriser refuses, or in a read-only transaction, also inside a
    /// procedure, where it is otherwise asked.
    async fn a_refused_statement_does_not_ask(ctx) {
        let auth = TestAuth::new();
        let (db, r) = with_resolver(ctx.temp_dir(), &auth).await;
        let runs = || Arc::new(Runs(copy("made", "urn:t")));
        db.register_write_procedure(Signature::new("t.make", vec![], &[]), runs()).unwrap();
        db.register_procedure(Signature::new("t.sneak", vec![], &[]), runs()).unwrap();
        let (s, p) = (session(&db, OWNER).await, session(&db, "p").await);
        auth.refuse(Some("p"), Action::CreateGraphType, None);
        for q in [copy("t", "urn:t"), "CALL t.make()".to_string()] {
            assert_eq!(error(&p, &q).await.code(), "42NFF", "{q}");
        }
        rows(&s, "START TRANSACTION READ ONLY").await;
        assert_eq!(error(&s, &copy("t", "urn:t")).await.code(), "25G03");
        rows(&s, "ROLLBACK").await;
        assert_eq!(error(&s, "CALL t.sneak()").await.code(), "42N02");
        assert_eq!(r.take(), []);
        rows(&s, "CALL t.make()").await;
        assert_eq!(r.take(), [(OWNER.to_string(), "urn:t".to_string())]);
        assert_eq!(types(&db), 1);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A resolver that does not answer: the time limit, a cancel, a
    /// termination, the drop of the request and `close` end the wait, and its
    /// future is dropped.
    async fn a_statement_that_waits_for_the_resolver_can_be_stopped(ctx) {
        let auth = TestAuth::new();
        let (db, r) = with_resolver(ctx.temp_dir(), &auth).await;
        let q = copy("t", "urn:waits");
        for how in ["time", "cancel", "terminate", "drop", "close"] {
            let s = session(&db, OWNER).await;
            let before = r.dropped.load(Ordering::SeqCst);
            if how == "time" {
                s.set_limits(Limits { time: Some(std::time::Duration::from_millis(50)), ..Limits::default() });
            }
            let (s2, q2) = (s.clone(), q.clone());
            let run = tokio::spawn(async move { s2.execute(&q2, Parameters::new()).await.map(drop) });
            while r.asked.lock().unwrap().is_empty() {
                assert!(!run.is_finished(), "{how}: it ended without asking");
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            r.take();
            match how {
                "cancel" => assert!(s.cancel()),
                "terminate" => {
                    let other = session(&db, OWNER).await;
                    let id = other.list_transactions().await.unwrap()[0].id;
                    assert!(other.terminate_transaction(id).await.unwrap());
                }
                "drop" => run.abort(),
                "close" => drop(db.close_with_timeout(std::time::Duration::from_millis(1)).await),
                _ => {}
            }
            let ended = tokio::time::timeout(WAIT_BOUND, run).await.expect(how);
            match ended {
                Ok(e) => {
                    let e = e.unwrap_err();
                    assert_eq!(e.code(), if how == "close" { e.code() } else { "25N14" }, "{how}: {e}");
                }
                Err(e) => assert!(how == "drop" && e.is_cancelled()),
            }
            wait_until("the future is dropped", || r.dropped.load(Ordering::SeqCst) == before + 1);
            if how != "close" {
                assert_eq!(types(&db), 0, "{how}: nothing is created");
            }
        }
    }
}
