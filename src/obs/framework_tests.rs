//! The framework-driven test of the metrics (rmp #112 coverage matrix):
//! seeded statements and transactions through the API of a database whose
//! sink records every call, against the counts a model of the same steps
//! gives (TS-24 Metrics; FR-OBS-001).

use std::collections::BTreeMap;

use super::names::{data_counts, query_execution, transactions};
use super::recording::RecordingSink;
use crate::api::{Options, ResultStream, Session, TransactionOptions};
use crate::sync::Arc;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::types::Value;

/// Reads every row of `stream`.
async fn drain(mut stream: ResultStream) -> Result<(), crate::Error> {
    while stream.next().await?.is_some() {}
    Ok(())
}

/// Runs `text` with `params` in its own transaction of `s`.
async fn auto(
    s: &Session,
    text: &str,
    params: BTreeMap<String, Value>,
) -> Result<(), crate::Error> {
    drain(s.execute(text, params).await?).await
}

/// The counts of the model, per metric.
#[derive(Debug, Default, PartialEq, Eq)]
struct Expected {
    started: u64,
    committed: u64,
    rollbacks: u64,
    success: u64,
    failure: u64,
}

lpg_test! {
    /// Over seeded steps (auto-commit inserts, reads and failing statements;
    /// explicit transactions of inserts and reads, committed or rolled
    /// back), the counters equal the model: one `transaction.started` per
    /// transaction, one `transaction.committed` per committed transaction,
    /// read-only ones included, and none for the internal commit of the
    /// label token (rmp #151), `transaction.rollbacks` per rollback and per
    /// failed auto-commit statement, one query success or failure per
    /// statement, one query latency sample per success, and one commit
    /// latency sample per storage commit: each committed transaction that
    /// wrote, plus the token's; `check_integrity` sets the node gauge to the
    /// model's node count.
    async fn the_metrics_count_every_transaction_and_statement_of_a_seeded_run(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let sink = Arc::new(RecordingSink::default());
        let db = ctx
            .new_database_with(Options::new(Arc::new(AllowAll)).with_metrics(sink.clone()))
            .await;
        let s = db.session(crate::test_support::OWNER, None, None).await.expect("session");
        let before = sink.snapshot();
        let mut want = Expected::default();
        let mut nodes = 0u64;
        // Storage commits: each committed transaction that wrote, plus the
        // internal commit of the label token `N`, made by the first insert
        // whatever happens to its transaction (TS-17 Tokens).
        let mut storage_commits = 0u64;
        let mut token = false;
        let zero = BTreeMap::from([("z".to_owned(), Value::Int(0))]);
        for _ in 0..ctx.at_least(40) {
            match ctx.next_in(0..4u8) {
                0 => {
                    auto(&s, "INSERT (:N)", BTreeMap::new()).await.expect("insert");
                    token = true;
                    nodes += 1;
                    want.started += 1;
                    want.committed += 1;
                    storage_commits += 1;
                    want.success += 1;
                }
                1 => {
                    auto(&s, "MATCH (n:N) RETURN count(*) AS c", BTreeMap::new())
                        .await
                        .expect("read");
                    want.started += 1;
                    want.committed += 1;
                    want.success += 1;
                }
                2 => {
                    let e = auto(&s, "RETURN 1 / $z AS q", zero.clone())
                        .await
                        .expect_err("a division by zero");
                    assert_eq!(e.code(), "22012", "{e}");
                    want.started += 1;
                    want.rollbacks += 1;
                    want.failure += 1;
                }
                _ => {
                    let tx = s.begin(TransactionOptions::default()).await.expect("begin");
                    want.started += 1;
                    let mut wrote = 0u64;
                    for _ in 0..ctx.next_in(1..=3u8) {
                        let text = if ctx.next_in(0..2u8) == 0 {
                            wrote += 1;
                            token = true;
                            "INSERT (:N)"
                        } else {
                            "MATCH (n:N) RETURN count(*) AS c"
                        };
                        drain(tx.execute(text, BTreeMap::new()).await.expect(text))
                            .await
                            .expect(text);
                        want.success += 1;
                    }
                    if ctx.next_in(0..2u8) == 0 {
                        tx.commit().await.expect("commit");
                        nodes += wrote;
                        want.committed += 1;
                        storage_commits += u64::from(wrote > 0);
                    } else {
                        tx.rollback().await.expect("rollback");
                        want.rollbacks += 1;
                    }
                }
            }
        }
        let m = sink.snapshot().since(&before);
        let got = Expected {
            started: m.counter(transactions::STARTED),
            committed: m.counter(transactions::COMMITTED),
            rollbacks: m.counter(transactions::ROLLBACKS),
            success: m.counter(query_execution::SUCCESS),
            failure: m.counter(query_execution::FAILURE),
        };
        assert_eq!(got, want, "{m}");
        assert_eq!(m.counter(transactions::FAILED_COMMITS), 0, "{m}");
        assert_eq!(m.samples(query_execution::LATENCY_MILLIS).len() as u64, want.success, "{m}");
        // One latency sample per committed user transaction (rmp #153);
        // the storage commits, internal ones included, by their WAL groups.
        assert_eq!(m.samples(transactions::COMMIT_LATENCY).len() as u64, want.committed, "{m}");
        assert_eq!(m.storage_commits(), storage_commits + u64::from(token), "{m}");
        let report = db.check_integrity().await.expect("integrity check");
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(sink.snapshot().gauge(data_counts::NODE), Some(nodes));
        drop(s);
        db.close().await.expect("close");
    }
}
