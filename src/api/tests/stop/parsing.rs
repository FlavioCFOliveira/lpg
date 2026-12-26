//! A stop that comes while a long text is parsed: the request ends with
//! 25N14, and not when the parse does (rmp #628, FR-API-007 to FR-API-009,
//! FR-OBS-004).

use super::*;

/// How long the requests run before they are stopped.
const SOON: Duration = Duration::from_millis(20);

/// A text of about `bytes` bytes, full of decisions, whose error is at its
/// end: it is read many times before it is refused.
pub(crate) fn long_text(bytes: usize) -> String {
    let item = "1 IS TYPED ANY < TRUE, ";
    format!("RETURN [{}1] ]", item.repeat(bytes / item.len()))
}

/// The ways to run a text.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Run {
    AutoCommit,
    InTransaction,
    Explain,
}

/// The ways to stop it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    TimeLimit,
    Cancel,
    Terminate,
    Drop,
}

/// Every way to stop a request, for every way to make one, ends the parse of
/// its text.
#[test]
fn a_stop_ends_the_parse_of_a_long_text() {
    both(|| async {
        let f = Fixture::new().await;
        let text = long_text(TEXT);
        let s = f.session().await;
        let t0 = Instant::now();
        let e = error(&s, &text).await;
        let whole = t0.elapsed();
        assert_eq!(e.code(), "42001");
        let mut faults = Vec::new();
        for run in [Run::AutoCommit, Run::InTransaction, Run::Explain] {
            for stop in [Stop::TimeLimit, Stop::Cancel, Stop::Terminate, Stop::Drop] {
                // Only an active transaction is listed.
                if stop == Stop::Terminate && run != Run::InTransaction {
                    continue;
                }
                let s = f.session().await;
                let limits = Limits {
                    time: (stop == Stop::TimeLimit).then_some(SOON),
                    ..Limits::default()
                };
                s.set_limits(limits);
                let _t = match run {
                    Run::InTransaction => {
                        Some(s.begin(TransactionOptions::default()).await.unwrap())
                    }
                    _ => None,
                };
                let (runs, text) = (s.clone(), text.clone());
                let t0 = Instant::now();
                let task = tokio::spawn(async move {
                    match run {
                        Run::Explain => runs.explain(&text, Parameters::new()).await.map(drop),
                        _ => runs.execute(&text, Parameters::new()).await.map(drop),
                    }
                });
                tokio::time::sleep(SOON).await;
                match stop {
                    Stop::TimeLimit => {}
                    Stop::Cancel => assert!(s.cancel()),
                    Stop::Terminate => {
                        let other = f.session().await;
                        let id = other.list_transactions().await.unwrap()[0].id;
                        assert!(other.terminate_transaction(id).await.unwrap());
                    }
                    Stop::Drop => {
                        task.abort();
                        assert!(task.await.unwrap_err().is_cancelled());
                        until_free(&s).await;
                        let took = t0.elapsed();
                        if took > whole / 2 {
                            faults.push(format!("{run:?} {stop:?}: {took:?} of {whole:?}"));
                        }
                        continue;
                    }
                }
                let r = task.await.unwrap();
                let code = r.err().map(|e| e.code().to_string());
                if code.as_deref() != Some("25N14") {
                    let took = t0.elapsed();
                    faults.push(format!("{run:?} {stop:?}: {code:?}, {took:?} of {whole:?}"));
                }
            }
        }
        assert!(faults.is_empty(), "{faults:#?}");
    });
}

/// A `ROLLBACK` of a stopped transaction succeeds also when it has as many
/// comments as make the parse look at the stop.
#[test]
fn a_long_rollback_ends_a_stopped_transaction() {
    current(async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let _t = s.begin(TransactionOptions::default()).await.unwrap();
        assert!(s.cancel());
        let text = "/**/".repeat(10_000) + "ROLLBACK";
        rows(&s, &text).await;
        assert_eq!(f.listed().await, 0);
    });
}

/// How long the text is, in bytes.
const TEXT: usize = 1 << 20;
