//! The status objects and diagnostic records over Bolt (GA08; rmp #591):
//! what a peer reads is what the Rust API gives.

use super::Server;
use crate::api::{Limits, Parameters};
use crate::bolt::{Version, tag};
use crate::gqlstatus::StatusObject;
use crate::sync::Arc;
use crate::test_support::bolt::{Accounts, Peer, Reply, at, map, names as keys, text};
use crate::test_support::env::Suppress;
use crate::test_support::{OWNER, lpg_test};
use crate::types::Value;
use crate::{Error, Options, Session};

/// The three keys of the standard, as a peer reads them.
fn standard(o: &StatusObject) -> [Value; 3] {
    let r = o.record();
    [
        text(r.operation()),
        text(&r.operation_code().to_string()),
        text(r.current_schema()),
    ]
}

/// Those of the `diagnostic_record` in `m`.
fn sent(m: &Value) -> [Value; 3] {
    let r = at(m, "diagnostic_record").expect("a diagnostic record");
    ["OPERATION", "OPERATION_CODE", "CURRENT_SCHEMA"]
        .map(|k| at(r, k).unwrap_or_else(|| panic!("{k}: {r:?}")).clone())
}

/// The outcome of `gql` through the Rust API.
async fn direct(s: &Session, gql: &str) -> Result<Vec<StatusObject>, Error> {
    let mut st = s.execute(gql, Parameters::new()).await?;
    while st.next().await?.is_some() {}
    Ok(st.summary().unwrap().statuses.clone())
}

lpg_test! {
    /// Each status of a completed request, in the same order, and the record
    /// of a failure, in every version that has them; before, none. With the
    /// notifications off, the warnings are left out and nothing else.
    async fn a_peer_reads_the_objects_of_the_api(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        ctx.env().cap = ctx.env().cap.max(64 << 20);
        let auth = Arc::new(Accounts::default());
        let db = ctx.new_database_with(Options::new(auth.clone())).await;
        let server = Server::new(db.clone(), "db.example:7687", Limits::default(), auth);
        let s = db.session(OWNER, None, None).await.unwrap();
        direct(&s, "CREATE SCHEMA /a").await.unwrap();
        direct(&s, "INSERT (:P {x: 0}), (:P)").await.unwrap();
        for (major, minor) in [(5, 4), (5, 6), (5, 7), (5, 8), (6, 0), (6, 1)] {
            let v = Version::new(major, minor);
            let since = |m: u8| (major, minor) >= (5, m);
            let mut p = Peer::shake(&server, v, ctx.rng()).await;
            p.log_on(OWNER).await.success();
            for q in [
                "RETURN 1 AS x",
                "MATCH (p:None) RETURN p.x AS x",
                "INSERT (:Q)",
                "MATCH (p:P) RETURN SUM(p.x) AS s",
                "MATCH (p:P) RETURN SUM(p.x) AS s LIMIT 0",
                "MATCH (p:P) RETURN SUM(p.x) AS s, MAX(CAST('ab   ' AS STRING(3))) AS c",
                "AT /a RETURN 1 AS x",
                "DROP GRAPH IF EXISTS none",
                "DROP GRAPH TYPE IF EXISTS none",
            ] {
                let want = direct(&s, q).await.unwrap();
                for (extra, warnings) in [
                    (map(&[]), true),
                    (map(&[("notifications_minimum_severity", text("OFF"))]), false),
                    (map(&[("notifications_minimum_severity", text("WARNING"))]), true),
                ] {
                    p.run(q, &Parameters::new(), extra).await.success();
                    let m = p.pull(tag::PULL, -1).await.1.success();
                    let Some(got) = at(&m, "statuses") else {
                        assert!(!since(6), "{v:?} {q}: no statuses");
                        continue;
                    };
                    assert!(since(6), "{v:?} {q}: statuses");
                    let Value::List(got) = got else { panic!("{got:?}") };
                    let want: Vec<_> = want.iter().filter(|o| warnings || !o.status().code().starts_with("01")).collect();
                    assert_eq!(got.len(), want.len(), "{v:?} {q}: {got:?}");
                    for (g, w) in got.iter().zip(want) {
                        assert_eq!(at(g, "gql_status"), Some(&text(w.status().code())), "{v:?} {q}");
                        let Some(Value::String(d)) = at(g, "status_description") else { panic!("{g:?}") };
                        let known = w.description();
                        assert!(d.contains(known.split(": ").last().unwrap()), "{q}: {d} / {known}");
                        assert_eq!(sent(g), standard(w), "{v:?} {q}");
                        // Neo4j's fields of the notification, only where it has a code.
                        let skipped = "The query contains an aggregation function that skips null values.";
                        let named = [
                            ("neo4j_code", "Neo.ClientNotification.Statement.AggregationSkippedNull"),
                            ("title", skipped),
                            ("description", skipped),
                        ];
                        for (k, t) in named {
                            let want = (w.status().code() == "01G11").then(|| text(t));
                            assert_eq!(at(g, k), want.as_ref(), "{v:?} {q}: {k}");
                        }
                    }
                }
            }
            for q in [
                "RETURN\n  missing AS x",
                "AT /a RETURN missing AS x",
                "AT /a RETURN 1 / 0 AS x",
                "INSERT (:Q {x: missing})",
                "RETURN RETURN",
                "CREATE GRAPH lpg ANY",
            ] {
                let e = direct(&s, q).await.unwrap_err();
                let mut last = p.run(q, &Parameters::new(), map(&[])).await;
                if matches!(last, Reply::Success(_)) {
                    last = p.pull(tag::PULL, -1).await.1;
                }
                let m = last.failure();
                if since(7) {
                    assert_eq!(at(&m, "gql_status"), Some(&text(e.code())), "{v:?} {q}");
                    let r = e.record();
                    let want = [text(r.operation()), text(&r.operation_code().to_string()), text(r.current_schema())];
                    assert_eq!(sent(&m), want, "{v:?} {q}");
                    let position = at(at(&m, "diagnostic_record").unwrap(), "_position");
                    assert_eq!(position.is_some(), e.position().is_some(), "{v:?} {q}");
                    if let (Some(got), Some(p)) = (position, e.position()) {
                        for (k, n) in [("line", i64::from(p.line)), ("column", i64::from(p.column)), ("offset", p.offset as i64)] {
                            assert_eq!(at(got, k), Some(&Value::Int(n)), "{v:?} {q}: {k}");
                        }
                    }
                } else {
                    assert_eq!(keys(&m), ["code", "message"], "{v:?} {q}");
                }
                p.ask(tag::RESET, &[]).await.success();
            }
        }
        db.close().await.unwrap();
    }
}
