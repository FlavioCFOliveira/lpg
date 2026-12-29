//! rmp #51: `tracing` events and metrics (FR-OPS-005, FR-OBS-002,
//! FR-OBS-001, FR-OPS-006). The subscriber is the minimal one below, which
//! records every field and message; no `tracing-subscriber` dependency.

use std::fmt::Debug;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

use super::auth::wait_builds;
use super::*;
use crate::obs::names::*;
use crate::test_support::graph_dir;
use crate::{Entity, IndexKind, TransactionOptions};

/// Everything recorded: one line per span, span record and event, with
/// its target, name and every field.
#[derive(Clone, Default)]
pub(super) struct Recorder {
    lines: Arc<Mutex<Vec<String>>>,
    next: Arc<AtomicUsize>,
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }
}

impl Subscriber for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut f = Fields(format!(
            "span {} {}",
            span.metadata().target(),
            span.metadata().name()
        ));
        span.record(&mut f);
        self.lines.lock().unwrap().push(f.0);
        Id::from_u64(self.next.fetch_add(1, Ordering::SeqCst) as u64 + 1)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut f = Fields(format!("record {}", span.into_u64()));
        values.record(&mut f);
        self.lines.lock().unwrap().push(f.0);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut f = Fields(format!("event {}", event.metadata().target()));
        event.record(&mut f);
        self.lines.lock().unwrap().push(f.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

impl Recorder {
    pub(super) fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

/// Runs `f` on a `current_thread` runtime with `r` as the default
/// subscriber; the API carries it to its blocking threads.
pub(super) fn recorded<Fut: Future<Output = ()>>(r: &Recorder, f: Fut) {
    tracing::subscriber::with_default(r.clone(), || current(f));
}

use std::future::Future;

/// FR-OPS-005: a subscriber receives the events of a query: its span with
/// the text and principal, `start` and `success`, and the transaction's
/// `start` and `commit`.
#[test]
fn a_subscriber_receives_events_for_a_query() {
    let r = Recorder::default();
    recorded(&r, async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, "p1").await;
        rows(&s, "INSERT (:Ev)").await;
        db.close().await.unwrap();
    });
    let lines = r.lines();
    let has = |needle: &[&str]| lines.iter().any(|l| needle.iter().all(|n| l.contains(n)));
    assert!(
        has(&[
            "span lpg::query query",
            "query=INSERT (:Ev)",
            "principal=p1"
        ]),
        "{lines:#?}"
    );
    assert!(has(&["event lpg::query", "message=start"]));
    assert!(has(&[
        "event lpg::query",
        "message=success",
        "elapsed_ms=",
        "peak_memory_bytes=",
        "buffer_hits=",
        "buffer_misses="
    ]));
    assert!(has(&[
        "event lpg::transaction",
        "message=start",
        "principal=p1"
    ]));
    assert!(has(&["event lpg::transaction", "message=commit"]));
    assert!(has(&["record", "transaction_id="]));
}

/// FR-OBS-002: with the parameter value "secret-42", the events carry the
/// query text and no recorded field or message holds the value, also when
/// the statement fails; neither do the errors' `Debug` and `Display`.
#[test]
fn no_event_or_error_holds_a_parameter_value() {
    let r = Recorder::default();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let errs = errors.clone();
    recorded(&r, async move {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, "p1").await;
        let p = || param("p", s_("secret-42"));
        rows_with(&s, "INSERT (:Sec {v: $p})", p()).await.unwrap();
        rows_with(&s, "MATCH (n:Sec) WHERE n.v = $p RETURN n.v AS v", p())
            .await
            .unwrap();
        for bad in [
            "RETURN $p + 1 AS x",
            "RETURN -$p AS x",
            "MATCH (n:Sec) WHERE n.v = $p RETURN n.v / 0 AS x",
            "CALL point($p, 1)",
        ] {
            let e = rows_with(&s, bad, p()).await.unwrap_err();
            errs.lock().unwrap().push(format!("{e:?} {e}"));
        }
        let tx = s
            .begin(TransactionOptions {
                metadata: param("app", s_("visible-metadata")),
                ..TransactionOptions::default()
            })
            .await
            .unwrap();
        tx.execute("INSERT (:Sec {v: $p})", p()).await.unwrap();
        tx.rollback().await.unwrap();
        db.close().await.unwrap();
    });
    let lines = r.lines();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("query=INSERT (:Sec {v: $p})"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("message=fail") && l.contains("gqlstatus="))
    );
    assert!(
        lines.iter().any(|l| l.contains("visible-metadata")),
        "tx_metadata is recorded"
    );
    for l in &lines {
        assert!(!l.contains("secret-42"), "{l}");
    }
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 4);
    for e in errors.iter() {
        assert!(!e.contains("secret-42"), "{e}");
    }
}

fn s_(x: &str) -> Value {
    Value::string(x)
}

/// FR-OBS-001: a recording sink receives at least one metric of each
/// category but Bolt during a workload that covers them; FR-OPS-006:
/// committing transactions produces transaction metrics.
#[test]
fn every_category_but_bolt_reports_a_metric() {
    both(|| async {
        let d = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let auth = TestAuth::new();
        let db = create_with(d.path(), &auth, &sink, CAP).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:M {v: 1})-[:R]->(:M {v: 2})").await;
        let tx = s.begin(TransactionOptions::default()).await.unwrap();
        tx.execute("INSERT (:M {v: 3})", Parameters::new())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let tx = s.begin(TransactionOptions::default()).await.unwrap();
        tx.rollback().await.unwrap();
        let _ = error(&s, "RETURN 1 / 0 AS x").await;
        s.create_index("/public/lpg", IndexKind::Lookup, Entity::Node, "", &[])
            .await
            .unwrap();
        wait_builds(&db);
        assert_eq!(int(&s, "MATCH (n:M) RETURN count(*) AS c").await, 3);
        db.check_integrity().await.unwrap();
        drop(s);
        db.close().await.unwrap();
        // The whole workload, from the database's creation on.
        let m = sink.snapshot();
        // FR-OPS-006.
        assert!(m.counter(transactions::COMMITTED) >= 2, "{m}");
        assert!(m.counter(transactions::STARTED) >= 4, "{m}");
        assert!(m.counter(transactions::ROLLBACKS) >= 1, "{m}");
        // FR-OBS-001, category by category.
        assert!(m.counter(transaction_log::APPENDED_BYTES) > 0, "log: {m}");
        assert!(m.counter(checkpointing::EVENTS) > 0, "checkpoint: {m}");
        assert!(
            m.counter(cache::HITS) + m.counter(cache::PAGE_FAULTS) > 0,
            "cache: {m}"
        );
        assert!(m.counter(query_execution::SUCCESS) >= 3, "{m}");
        assert!(m.counter(query_execution::FAILURE) >= 1, "{m}");
        assert!(
            !m.samples(query_execution::LATENCY_MILLIS).is_empty(),
            "{m}"
        );
        assert!(
            m.gauge(store_size::DATABASE).is_some() || m.gauge(store_size::FULL).is_some(),
            "store: {m}"
        );
        assert_eq!(m.gauge(data_counts::NODE), Some(3), "{m}");
        assert_eq!(m.gauge(data_counts::RELATIONSHIP), Some(1), "{m}");
        assert_eq!(m.gauge(data_counts::RELATIONSHIP_TYPES), Some(1), "{m}");
        assert_eq!(m.counter(indexes::LOOKUP_POPULATED), 1, "{m}");
        assert!(m.counter(indexes::LOOKUP_QUERIED) >= 1, "{m}");
    });
}

/// AC of rmp #79 (gap M9, TS-09 Expected volume): once the pages a commit
/// changes have had their first change after the redo point, a lone commit
/// of one edge between two existing nodes logs leaf and header records
/// only, and its group is one frame: the `APPENDED_BYTES` metric grows by
/// exactly one frame (8 224 bytes). The first edge's group, which logs the
/// full images of those pages, is several frames.
#[test]
fn a_lone_single_edge_commit_writes_one_wal_frame() {
    use crate::storage::wal::FRAME_BYTES;
    current(async {
        let d = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let auth = TestAuth::new();
        let db = create_with(d.path(), &auth, &sink, CAP).await;
        wait_builds(&db);
        let s = session(&db, OWNER).await;
        rows(
            &s,
            "INSERT (:M {v: 1}), (:M {v: 2}), (:M {v: 3}), (:M {v: 4})",
        )
        .await;
        let log = |m: &crate::obs::recording::Metrics| {
            (
                m.counter(transaction_log::GROUPS),
                m.counter(transaction_log::FRAMES),
                m.counter(transaction_log::APPENDED_BYTES),
            )
        };
        let edge = |a: i64, b: i64| {
            format!("MATCH (a:M {{v: {a}}}), (b:M {{v: {b}}}) INSERT (a)-[:R]->(b)")
        };
        let before = log(&sink.snapshot());
        rows(&s, &edge(1, 2)).await;
        let first = log(&sink.snapshot());
        rows(&s, &edge(3, 4)).await;
        let second = log(&sink.snapshot());
        assert!(
            first.1 - before.1 > 1,
            "the first edge's group: {first:?} {before:?}"
        );
        assert_eq!(
            (second.0 - first.0, second.1 - first.1, second.2 - first.2),
            (1, 1, FRAME_BYTES),
            "one group of one frame"
        );
        assert_eq!(int(&s, "MATCH ()-[r:R]->() RETURN count(r) AS c").await, 2);
        drop(s);
        db.close().await.unwrap();
    });
}

/// rmp #151, #153: `transaction.committed` counts user transactions only,
/// as Neo4j and Memgraph do, and `transaction.commit_latency` has one
/// sample per counted transaction. A user insert that also commits two
/// internal tokens counts once; a read-only user transaction counts once;
/// a checkpoint, an index build and a fast initial load, whose commits are
/// internal, count none. The storage commits, counted by their WAL groups,
/// show that the internal commits happened. Over the run, every started
/// transaction is committed or rolled back, and the latency samples equal
/// the committed user transactions.
#[test]
fn only_user_transactions_count_as_committed() {
    current(async {
        let d = graph_dir();
        let (db_dir, out) = (d.path().join("db"), d.path().join("out"));
        std::fs::create_dir(&db_dir).unwrap();
        std::fs::create_dir(&out).unwrap();
        let sink = Arc::new(RecordingSink::default());
        let auth = TestAuth::new();
        let db = create_with(&db_dir, &auth, &sink, CAP).await;
        let s = session(&db, OWNER).await;
        let start = sink.snapshot();
        // The user commits, their latency samples and the storage commits
        // since `before`.
        let counts = |before: &crate::obs::recording::Metrics| {
            let m = sink.snapshot().since(before);
            (
                m.counter(transactions::COMMITTED),
                m.samples(transactions::COMMIT_LATENCY).len() as u64,
                m.storage_commits(),
            )
        };
        // The label token `Fresh` and the property key token `v` are each
        // committed by an internal batch (TS-17 Tokens), then the insert.
        let before = sink.snapshot();
        rows(&s, "INSERT (:Fresh {v: 1})").await;
        assert_eq!(counts(&before), (1, 1, 3), "a user insert with new tokens");
        // A read-only commit writes nothing (TS-16 step 1) and still counts.
        let before = sink.snapshot();
        assert_eq!(int(&s, "MATCH (n:Fresh) RETURN count(*) AS c").await, 1);
        assert_eq!(counts(&before), (1, 1, 0), "a read-only user transaction");
        // A checkpoint is no user transaction.
        let before = sink.snapshot();
        db.inner.engine_handle().unwrap().checkpoint().unwrap();
        let (user, latency, _) = counts(&before);
        assert_eq!((user, latency), (0, 0), "a checkpoint");
        // An index build: its token, catalog, build and install commits.
        let before = sink.snapshot();
        s.create_index(
            "/public/lpg",
            IndexKind::Range,
            Entity::Node,
            "Fresh",
            &["w"],
        )
        .await
        .unwrap();
        wait_builds(&db);
        let (user, latency, storage) = counts(&before);
        assert_eq!((user, latency), (0, 0), "an index build");
        assert!(storage > 0, "the index build committed nothing");
        // A fast initial load: its bulk-build page runs, install and
        // release commits.
        s.export(
            crate::ExportScope::Graph("/public/lpg".into()),
            crate::Format::JsonLines,
            &out,
            &["g.jsonl"],
        )
        .await
        .unwrap();
        rows(&s, "CREATE GRAPH /public/g2 ANY").await;
        let mut req = crate::ImportRequest::new(
            crate::Format::JsonLines,
            crate::ImportTarget::Graph("/public/g2".into()),
            &out,
            "g.jsonl",
            "rep",
        );
        req.mode = crate::ImportMode::FastLoad;
        let before = sink.snapshot();
        let summary = s.import(req).await.unwrap();
        assert_eq!(summary.nodes, 1);
        let (user, latency, storage) = counts(&before);
        assert_eq!((user, latency), (0, 0), "a fast initial load");
        assert!(storage > 0, "the fast initial load committed nothing");
        assert_eq!(
            int(&s, "USE /public/g2 MATCH (n:Fresh) RETURN count(n) AS c").await,
            1
        );
        let m = sink.snapshot().since(&start);
        assert_eq!(
            m.counter(transactions::STARTED),
            m.counter(transactions::COMMITTED) + m.counter(transactions::ROLLBACKS),
            "{m}"
        );
        // The insert, the read, `CREATE GRAPH` and the last count; `export`
        // reads through its own snapshot, outside the API transactions.
        let committed = m.counter(transactions::COMMITTED);
        assert!(committed >= 4, "{m}");
        assert_eq!(
            m.samples(transactions::COMMIT_LATENCY).len() as u64,
            committed,
            "{m}"
        );
        drop(s);
        db.close().await.unwrap();
    });
}

/// Everything the background threads recorded: the process's global
/// subscriber, since a scoped one is not seen by the engine's threads.
pub(super) fn background() -> &'static Recorder {
    static GLOBAL: std::sync::OnceLock<Recorder> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(|| {
        let r = Recorder::default();
        tracing::subscriber::set_global_default(r.clone()).expect("no other global subscriber");
        r
    })
}

impl Recorder {
    /// Whether an event of the target `lpg::background` holds all of
    /// `needles`.
    pub(super) fn has_background(&self, needles: &[&str]) -> bool {
        self.lines().iter().any(|l| {
            l.starts_with("event lpg::background") && needles.iter().all(|n| l.contains(n))
        })
    }
}

/// A sink that panics when the thread named `thread` calls it, once armed.
struct PanickingSink {
    thread: &'static str,
    armed: crate::sync::atomic::AtomicBool,
}

impl PanickingSink {
    fn call(&self) {
        if self.armed.load(Ordering::SeqCst) && std::thread::current().name() == Some(self.thread) {
            panic!("the sink refuses {}", self.thread);
        }
    }
}

impl crate::obs::MetricsSink for PanickingSink {
    fn counter(&self, _: &'static str, _: u64) {
        self.call();
    }

    fn gauge(&self, _: &'static str, _: u64) {
        self.call();
    }

    fn histogram(&self, _: &'static str, _: u64) {
        self.call();
    }
}

/// rmp #420 (TS-02 Background threads): a panic in each background thread,
/// here from the application's metrics sink, makes the database unusable
/// and is reported as an error event that names the thread and the panic;
/// no call hangs. Before the fix the thread ended without a word and the
/// writes went on.
#[test]
fn a_panic_in_a_background_thread_is_reported_and_closes_the_database() {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::SchemaKind;
    use crate::storage::engine::{Engine, Tuning};
    use crate::storage::error::Error;
    use crate::test_support::wait_until;
    use crate::tx::Isolation;
    let log = background();
    for thread in [
        "lpg-wal",
        "lpg-checkpoint",
        "lpg-gc",
        "lpg-cleaner",
        "lpg-index-build",
    ] {
        let d = graph_dir();
        let sink = Arc::new(PanickingSink {
            thread,
            armed: crate::sync::atomic::AtomicBool::new(false),
        });
        let tuning = Tuning {
            checkpoint_commits: if thread == "lpg-checkpoint" {
                4
            } else {
                u64::MAX
            },
            ..Tuning::default()
        };
        let cap = 8 << 20;
        let e =
            Engine::create_tuned(d.path(), no_flush(), cap, OWNER, sink.clone(), tuning).unwrap();
        let l = e.token(TokenKind::Label, "L").unwrap();
        let p = e.token(TokenKind::PropertyKey, "p").unwrap();
        let t = e.create_trees(1).unwrap()[0];
        sink.armed.store(true, Ordering::SeqCst);
        if thread == "lpg-index-build" {
            let r = e.create_index(
                DEFAULT_GRAPH_ID,
                SchemaKind::Range,
                crate::index::Entity::Node,
                l,
                &[p],
            );
            assert!(e.wait_index(r.unwrap()).is_err(), "the build did not end");
        }
        // Writes until one fails, at most 32 MiB, four times the cap; with
        // deletes for the collector, and without them for the cleaner, which
        // works only once the pool is full.
        let deletes = thread != "lpg-cleaner";
        let mut failed = None;
        for i in 0..4_000u32 {
            let r = e.begin(Isolation::Serializable).and_then(|mut tx| {
                tx.put(t, &i.to_be_bytes(), &[1; 8_000])?;
                if deletes && i > 0 {
                    tx.delete(t, &(i - 1).to_be_bytes())?;
                }
                tx.commit()
            });
            if let Err(err) = r {
                failed = Some(err);
                break;
            }
        }
        wait_until(&format!("{thread}: the panic is reported"), || {
            log.has_background(&[
                &format!("thread={thread}"),
                &format!("panic=the sink refuses {thread}"),
                "unusable=true",
                "a background thread panicked",
            ])
        });
        assert!(failed.is_some(), "{thread}: every later write succeeded");
        let err = e.check().unwrap_err();
        assert!(matches!(err, Error::Unusable), "{thread}: {err}");
        assert_eq!(err.gqlstatus().code(), "08N09", "{thread}");
        drop(e);
    }
}

/// rmp #420: a garbage-collection pass that fails without a panic is
/// counted in `transaction.gc_failures` and reported as an event; the
/// database stays usable and the next pass does the work.
#[test]
fn a_failed_garbage_collection_pass_is_counted_and_reported() {
    use crate::storage::engine::{Engine, Tuning};
    use crate::test_support::wait_until;
    use crate::tx::Isolation;
    let log = background();
    let d = graph_dir();
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create_tuned(
        d.path(),
        no_flush(),
        CAP,
        OWNER,
        sink.clone(),
        Tuning::default(),
    )
    .unwrap();
    let t = e.create_trees(1).unwrap()[0];
    e.core().mvcc.gc_fail_read.store(true, Ordering::SeqCst);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, b"a", b"1").unwrap();
    tx.commit().unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.delete(t, b"a").unwrap();
    tx.commit().unwrap();
    wait_until("a failed pass is counted", || {
        sink.snapshot().counter(transactions::GC_FAILURES) == 1
    });
    wait_until("the failed pass is reported", || {
        log.has_background(&[
            "thread=lpg-gc",
            "unusable=false",
            "a garbage-collection pass failed",
        ])
    });
    e.check().unwrap();
    crate::tx::gc::pass(e.core()).unwrap();
    assert!(e.check_integrity_except(&[t.id()]).unwrap().is_empty());
}

/// FR-OBS-002: no event, and no answer but the rows, holds the credentials,
/// a parameter or a bookmark that a Bolt client sent.
#[cfg(feature = "bolt")]
#[test]
fn no_bolt_event_holds_what_the_client_sent() {
    use rand::SeedableRng;

    use crate::bolt::{Server, Version, tag};
    use crate::test_support::bolt::{Accounts, PASSWORD, Peer, at, map, text};

    let r = Recorder::default();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let said = answers.clone();
    recorded(&r, async move {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let auth = Arc::new(Accounts::default());
        let server = Server::new(db.clone(), "a:1", crate::Limits::default(), auth);
        let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(1);
        let v = Version::new(6, 1);
        let mut p = Peer::connect(&server, v, OWNER, &mut rng).await;
        let secret = || param("p", s_("secret-42"));
        for gql in ["RETURN $p + 1 AS x", "CALL point($p, 1)"] {
            let r = p.query(gql, &secret(), map(&[])).await.unwrap_err();
            said.lock().unwrap().push(format!("{r:?}"));
            p.reset().await;
        }
        let of = |name, v| map(&[(name, v)]);
        for extra in [
            of("bookmarks", Value::List([text("secret-42")].into())),
            of("mode", text("secret-42")),
            of("db", text("secret-42")),
            of("imp_user", text("nobody")),
        ] {
            let r = p.ask(tag::BEGIN, &[extra]).await;
            assert!(at(&r.clone().failure(), "gql_status").is_some());
            said.lock().unwrap().push(format!("{r:?}"));
            p.reset().await;
        }
        p.leave().await;
        let mut p = Peer::shake(&server, v, &mut rng).await;
        p.ask(tag::HELLO, &[map(&Peer::agent())]).await.success();
        let wrong = map(&[
            ("scheme", text("basic")),
            ("principal", text("secret-42")),
            ("credentials", text("wrong-secret-42")),
        ]);
        let r = p.ask(tag::LOGON, &[wrong]).await;
        said.lock().unwrap().push(format!("{r:?}"));
        p.closed().await;
        drop(server);
        db.close().await.unwrap();
    });
    let lines = r.lines();
    assert!(lines.iter().any(|l| l.contains("event lpg::bolt")));
    let answers = answers.lock().unwrap();
    for l in lines.iter().chain(answers.iter()) {
        assert!(!l.contains("secret-42") && !l.contains(PASSWORD), "{l}");
    }
}
