//! rmp #520: a commit whose outcome is unknown (TS-16 Unknown outcome),
//! through the public API.

use super::*;
use crate::api::{ConstraintKind, Entity, IndexKind, TransactionOptions};
use crate::obs::names::transactions;
use crate::storage::FsStorage;
use crate::storage::fault::{Crash, FaultStorage, Kind};
use crate::test_support::graph_dir;
use crate::{ExportScope, Format, ImportMode, ImportRequest, ImportTarget, InputFile, Limits};

/// What commits.
#[derive(Debug, Clone, Copy)]
enum By {
    /// `Transaction::commit`.
    Commit,
    /// The `COMMIT` statement.
    CommitStatement,
    /// The end of an auto-commit statement without columns.
    Statement,
    /// The last pull of an auto-commit statement with rows.
    Rows,
    /// A catalog statement.
    Catalog,
    Index,
    Constraint,
}

const WRITE: &str = "INSERT (:W {v: 1})";
const COUNT: &str = "MATCH (n:W) RETURN count(*) AS c";

/// The sync of the commit's record fails: every way to commit returns 08007
/// with the I/O error as its cause, and the database refuses what follows
/// with 08N09 until it is reopened.
#[test]
fn every_way_to_commit_tells_that_the_outcome_is_unknown() {
    use By::*;
    both(|| async {
        for by in [
            Commit,
            CommitStatement,
            Statement,
            Rows,
            Catalog,
            Index,
            Constraint,
        ] {
            let d = graph_dir();
            let storage = Arc::new(FaultStorage::new(Box::new(FsStorage)));
            storage.skip_device_sync();
            let sink = Arc::new(RecordingSink::default());
            let options = options(&TestAuth::new(), &sink);
            let db = Database::create(d.path(), storage.clone(), CAP, OWNER, options)
                .await
                .unwrap();
            crate::tx::tests::pause_gc(&db.engine_handle());
            let s = session(&db, OWNER).await;
            // The tokens have commits of their own.
            rows(&s, "INSERT (:W {v: 0})").await;
            let before = sink.snapshot();
            let fail = || storage.fail_sync_data(storage.count(Kind::SyncData) + 1);
            let r = match by {
                Commit => {
                    let tx = s.begin(TransactionOptions::default()).await.unwrap();
                    tx.execute(WRITE, Parameters::new()).await.unwrap();
                    fail();
                    tx.commit().await
                }
                CommitStatement => {
                    rows(&s, "START TRANSACTION").await;
                    rows(&s, WRITE).await;
                    fail();
                    s.execute("COMMIT", Parameters::new()).await.map(drop)
                }
                Statement => {
                    fail();
                    s.execute(WRITE, Parameters::new()).await.map(drop)
                }
                Rows => {
                    let gql = "INSERT (n:W {v: 1}) RETURN n.v AS v";
                    fail();
                    rows_with(&s, gql, Parameters::new()).await.map(drop)
                }
                Catalog => {
                    fail();
                    let r = s.execute("CREATE GRAPH g ANY", Parameters::new()).await;
                    r.map(drop)
                }
                Index => {
                    fail();
                    let (kind, on) = (IndexKind::Range, Entity::Node);
                    let r = s.create_index("/public/lpg", kind, on, "W", &["v"]).await;
                    r.map(drop)
                }
                Constraint => {
                    fail();
                    let (kind, on) = (ConstraintKind::Exists, Entity::Node);
                    let r = s.create_constraint("/public/lpg", kind, on, "W", &["v"]);
                    r.await.map(drop)
                }
            };
            let e = r.expect_err("the sync failed");
            assert_eq!(e.code(), "08007", "{by:?}: {e}");
            assert_eq!(e.cause().map(Error::code), Some("50N00"), "{by:?}: {e:?}");
            // It counts as a failed commit alone.
            let m = sink.snapshot().since(&before);
            assert_eq!(m.counter(transactions::FAILED_COMMITS), 1, "{by:?}");
            assert_eq!(m.counter(transactions::COMMITTED), 0, "{by:?}");
            assert_eq!(m.counter(transactions::ROLLBACKS), 0, "{by:?}");
            assert_eq!(error(&s, COUNT).await.code(), "08N09", "{by:?}");
            drop(s);
            let _ = db.close().await;
            // This storage forgets the writes of a sync that failed.
            storage.crash(Crash::KeepAll).unwrap();
            let options = super::options(&TestAuth::new(), &sink);
            let db = Database::open(d.path(), storage, CAP, options)
                .await
                .unwrap();
            assert_eq!(int(&session(&db, OWNER).await, COUNT).await, 1, "{by:?}");
            db.close().await.unwrap();
        }
    });
}

/// What reaches a commit while its record is made durable.
#[derive(Debug, Clone, Copy, PartialEq)]
enum During {
    Cancel,
    Terminate,
    /// The time limit of the transaction.
    Timeout,
    SessionReset,
    /// Nobody waits for the outcome any more.
    Dropped,
}

/// A request to stop that comes while the commit's record is synced neither
/// stops the commit nor hides that its outcome is unknown: the status is 08007,
/// not one that tells to try again. The record is stored, once.
#[test]
fn nothing_that_stops_a_statement_hides_an_unknown_outcome() {
    use During::*;
    both(|| async {
        for during in [Cancel, Terminate, Timeout, SessionReset, Dropped] {
            for explicit in [true, false] {
                let what = format!("{during:?}, explicit: {explicit}");
                let d = graph_dir();
                let storage = Arc::new(FaultStorage::new(Box::new(FsStorage)));
                storage.skip_device_sync();
                let sink = Arc::new(RecordingSink::default());
                let options = options(&TestAuth::new(), &sink);
                let db = Database::create(d.path(), storage.clone(), CAP, OWNER, options)
                    .await
                    .unwrap();
                crate::tx::tests::pause_gc(&db.engine_handle());
                let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
                rows(&s, "INSERT (:W {v: 0})").await;
                if during == Timeout {
                    s.set_limits(Limits {
                        time: Some(TIME),
                        ..Limits::default()
                    });
                }
                let tx = if explicit {
                    let tx = s.begin(TransactionOptions::default()).await.unwrap();
                    tx.execute(WRITE, Parameters::new()).await.unwrap();
                    Some(tx)
                } else {
                    None
                };
                let held = storage.hold_sync_data();
                let by = s.clone();
                let commit = tokio::spawn(async move {
                    match tx {
                        Some(tx) => tx.commit().await,
                        None => by.execute(WRITE, Parameters::new()).await.map(drop),
                    }
                });
                held.reached().await;
                match during {
                    Cancel => assert!(!s.cancel(), "{what}"),
                    Terminate => {
                        let all = other.list_transactions().await.unwrap();
                        assert_eq!(all.len(), 1, "{what}");
                        let stopped = other.terminate_transaction(all[0].id).await.unwrap();
                        assert!(!stopped, "{what}");
                    }
                    Timeout => tokio::time::sleep(TIME + TIME / 4).await,
                    SessionReset => s.reset(),
                    Dropped => commit.abort(),
                }
                // Were the commit given up, it would end before its sync does.
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                assert_eq!(commit.is_finished(), during == Dropped, "{what}");
                drop(held);
                match commit.await {
                    Ok(r) => {
                        let e = r.expect_err(&what);
                        assert_eq!(e.code(), "08007", "{what}: {e}");
                        assert_eq!(e.cause().map(Error::code), Some("50N00"), "{what}: {e:?}");
                    }
                    Err(e) => assert!(e.is_cancelled() && during == Dropped, "{what}: {e}"),
                }
                while !db.inner.txs.transactions().is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                drop((s, other));
                let _ = db.close().await;
                storage.crash(Crash::KeepAll).unwrap();
                let options = super::options(&TestAuth::new(), &sink);
                let db = Database::open(d.path(), storage, CAP, options)
                    .await
                    .unwrap();
                let stored = "MATCH (n:W {v: 1}) RETURN count(*) AS c";
                assert_eq!(int(&session(&db, OWNER).await, stored).await, 1, "{what}");
                db.close().await.unwrap();
            }
        }
    });
}

/// The time limit of [`During::Timeout`]: long enough to reach the sync.
const TIME: std::time::Duration = std::time::Duration::from_secs(1);

/// What commits, and then panics.
#[derive(Debug, Clone, Copy)]
enum Then {
    Commit,
    Statement,
    Index,
    /// Commits alone, or with the tree of its index.
    Constraint(bool),
    Import(ImportMode),
    /// A database-scope dump: a commit for the catalog, then one for its
    /// graph; the panic comes after the first or the second.
    ImportDatabase(u32),
}

/// Runs a commit of `then` that is stored and then panics, and checks that
/// it fails with 08007, and is there.
async fn panic_after_commit(then: Then) {
    let d = graph_dir();
    let dir = |name: &str| {
        let p = d.path().join(name);
        std::fs::create_dir(&p).unwrap();
        p
    };
    let files = dir("files");
    std::fs::write(files.join("n.csv"), ":ID,v:long,:LABEL\n1,1,W\n").unwrap();
    if matches!(then, Then::ImportDatabase(_)) {
        let db = create(&dir("source"), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, WRITE).await;
        let scope = ExportScope::Database;
        s.export(scope, Format::Dump, &files, &["db.dump"])
            .await
            .unwrap();
        drop(s);
        db.close().await.unwrap();
    }
    let sink = Arc::new(RecordingSink::default());
    let db = create_with(&dir("db"), &TestAuth::new(), &sink, CAP).await;
    let s = session(&db, OWNER).await;
    let engine = db.engine_handle();
    let definitions = || engine.core().catalog.schema().len();
    let (before, had) = (sink.snapshot(), definitions());
    let left = AtomicUsize::new(match then {
        Then::ImportDatabase(n) => n as usize,
        _ => 1,
    });
    *engine.wal().points.after_commit.lock().unwrap() = Some(Box::new(move || {
        let n = left.load(Ordering::SeqCst);
        if n > 0 {
            left.store(n - 1, Ordering::SeqCst);
            assert!(n > 1, "a panic after a commit");
        }
    }));
    let on = ("/public/lpg", Entity::Node);
    let r = match then {
        Then::Commit => {
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            tx.execute(WRITE, Parameters::new()).await.unwrap();
            tx.commit().await
        }
        Then::Statement => s.execute(WRITE, Parameters::new()).await.map(drop),
        Then::Index => {
            let r = s.create_index(on.0, IndexKind::Range, on.1, "W", &["v"]);
            r.await.map(drop)
        }
        Then::Constraint(unique) => {
            let kind = if unique {
                ConstraintKind::Unique
            } else {
                ConstraintKind::Exists
            };
            let r = s.create_constraint(on.0, kind, on.1, "W", &["v"]).await;
            r.map(drop)
        }
        Then::Import(mode) => {
            let nodes = vec![InputFile::new("n.csv")];
            let mut req = ImportRequest::csv(on.0, &files, nodes, vec![], "report");
            req.mode = mode;
            s.import(req).await.map(drop)
        }
        Then::ImportDatabase(_) => {
            let to = ImportTarget::Database;
            let req = ImportRequest::new(Format::Dump, to, &files, "db.dump", "report");
            s.import(req).await.map(drop)
        }
    };
    let e = r.expect_err("it panicked");
    assert_eq!(e.code(), "08007", "{then:?}: {e}");
    assert_eq!(e.cause().map(Error::code), Some("50N00"), "{then:?}: {e:?}");
    let m = sink.snapshot().since(&before);
    assert_eq!(m.counter(transactions::COMMITTED), 0, "{then:?}");
    assert_eq!(m.counter(transactions::ROLLBACKS), 0, "{then:?}");
    // The commit is there, and the session and the database go on.
    let nodes = match then {
        Then::Index | Then::Constraint(_) => {
            assert!(definitions() > had, "{then:?}");
            0
        }
        Then::ImportDatabase(1) => 0,
        _ => 1,
    };
    assert_eq!(int(&s, COUNT).await, nodes, "{then:?}");
    assert!(s.list_transactions().await.unwrap().is_empty(), "{then:?}");
    rows(&s, "INSERT (:W {v: 7})").await;
    drop(s);
    drop(engine);
    db.close().await.unwrap();
}

/// A panic once the commit is stored, wherever it was made, tells that the
/// outcome is unknown, never that the request failed.
#[test]
fn a_panic_after_a_commit_tells_that_the_outcome_is_unknown() {
    both(|| async {
        for then in [
            Then::Commit,
            Then::Statement,
            Then::Index,
            Then::Constraint(false),
            Then::Constraint(true),
            Then::Import(ImportMode::Transactional),
            Then::Import(ImportMode::FastLoad),
            Then::ImportDatabase(1),
            Then::ImportDatabase(2),
        ] {
            panic_after_commit(then).await;
        }
    });
}

/// The events of a commit with an unknown outcome: neither a commit nor a
/// rollback.
#[test]
fn the_event_of_an_unknown_outcome_is_its_own() {
    let r = super::obs::Recorder::default();
    super::obs::recorded(&r, panic_after_commit(Then::Commit));
    let lines = r.lines();
    let ends = |what: &str| {
        let what = format!("message={what}");
        let end = |l: &&String| {
            l.starts_with("event lpg::transaction") && l.split(' ').any(|w| w == what)
        };
        lines.iter().filter(end).count()
    };
    assert_eq!(ends("commit_unknown"), 1, "{lines:#?}");
    assert_eq!(ends("rollback"), 0, "{lines:#?}");
}
