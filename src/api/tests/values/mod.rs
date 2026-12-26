//! The values of GQL through the public API (sprint 14): literals, bounded
//! strings, records, unions, references, definitions and comparisons.
//!
//! A case is a text and its rows, worked out by hand from the rule of the
//! task, never from what lpg returned. Several texts of one case, separated
//! by ` ;; `, run in one transaction; it is rolled back, so that no case sees
//! another one.

mod compare;
mod definitions;
mod elements;
mod imports;
mod literals;
mod names;
mod procedures;
mod records;
mod references;
mod sites;
mod stored;
mod unions;

use super::*;
use crate::TransactionOptions;
use crate::test_support::env::Suppress;
use crate::types::lexical::lexical;

/// A database whose answers are the ones under test: no memory reservation is
/// refused at random and the cap is not extreme, for a case must not give way
/// to 51N72.
async fn new_database(ctx: &mut crate::test_support::TestContext) -> Database {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    ctx.new_database().await
}

/// `rows` as a case writes them: `, ` between columns and `; ` between rows.
fn shown(rows: &[Vec<Value>]) -> String {
    let row = |r: &Vec<Value>| r.iter().map(lexical).collect::<Vec<_>>().join(", ");
    rows.iter().map(row).collect::<Vec<_>>().join("; ")
}

/// `!` and the GQLSTATUS of `e`, with those of its causes after `<`.
fn failed(e: &Error) -> String {
    let mut out = format!("!{}", e.code());
    let mut cause = e.cause();
    while let Some(c) = cause {
        out.push('<');
        out.push_str(c.code());
        cause = c.cause();
    }
    out
}

/// What the last of `texts` gives with `params`.
async fn outcome(s: &Session, texts: &str, params: &Parameters) -> String {
    let tx = s
        .begin(TransactionOptions::default())
        .await
        .expect("a transaction");
    let mut last = String::new();
    for text in texts.split(" ;; ") {
        let rows = async {
            let mut stream = tx.execute(text, params.clone()).await?;
            let mut rows = Vec::new();
            while let Some(r) = stream.next().await? {
                rows.push(r);
            }
            Ok::<_, Error>(rows)
        };
        match rows.await {
            Ok(rows) => last = shown(&rows),
            Err(e) => {
                last = failed(&e);
                break;
            }
        }
    }
    tx.rollback().await.expect("a rollback");
    last
}

/// Fails with every case whose outcome is not the expected one.
async fn check_with(s: &Session, params: &Parameters, cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (text, want) in cases {
        let got = outcome(s, text, params).await;
        if got != *want {
            wrong.push(format!("{text}\n  got  {got}\n  want {want}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// [`check_with`] without parameters.
async fn check(s: &Session, cases: &[(&str, &str)]) {
    check_with(s, &Parameters::new(), cases).await;
}
