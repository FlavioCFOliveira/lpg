//! Durations through the public API (rmp #451): every way a value leaves a
//! database and comes back keeps the four components.

use std::path::Path;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::bulk::Mkdir;
use super::*;
use crate::test_support::lpg_test;
use crate::{
    Entity, ExportScope, Format, ImportRequest, ImportTarget, IndexKind, InputFile, IsoDuration,
};

const GRAPH: &str = "/public/lpg";

/// Durations of every shape: none, some or all components, either sign, up
/// to the limits; and different ones of the same average length.
fn durations(rng: &mut ChaCha8Rng) -> Vec<IsoDuration> {
    let mut out: Vec<IsoDuration> = [
        (0, 0, 0, 0),
        (0, 1, 0, 0),
        (0, 0, 86_400, 0),
        (1, 0, 0, 0),
        (0, 30, 37_746, 0),
        (0, 0, 2_629_746, 0),
        (12, 0, 0, 0),
        (1, -1, 1, -1),
        (0, 0, i64::MAX, 999_999_999),
        (0, 0, i64::MIN, 0),
        (i64::MAX / 2_629_746, 0, 0, 0),
        (0, i64::MIN / 86_400, 0, 0),
    ]
    .map(|(m, d, s, n)| IsoDuration::new(m, d, s, n).unwrap())
    .into();
    while out.len() < 150 {
        let mut n = |bits: u32| {
            if rng.random_bool(0.3) {
                0
            } else {
                rng.random::<i64>() >> rng.random_range(64 - bits..64)
            }
        };
        let (m, d, s, n) = (n(41), n(45), n(62), n(31));
        out.extend(IsoDuration::new(m, d, s, n));
    }
    out
}

/// Asserts that the session's graph holds `all`, each under its position
/// `k`, that the index finds each and its equals alone, and their order.
async fn holds(db: &Database, s: &Session, all: &[IsoDuration], what: &str) {
    let got = rows(s, "MATCH (n:T) RETURN n.k AS k, n.d AS d ORDER BY k").await;
    let want: Vec<Vec<Value>> = (0i64..)
        .zip(all)
        .map(|(k, d)| vec![Value::Int(k), (*d).into()])
        .collect();
    assert_eq!(got, want, "{what}");
    let seek = "MATCH (n:T) WHERE n.d = $x RETURN n.k AS k ORDER BY k";
    let plan = s.explain(seek, param("x", all[0].into())).await.unwrap();
    assert!(
        format!("{plan:?}").contains("NodeIndexSeek"),
        "{what}: {plan:?}"
    );
    for d in all {
        let got = rows_with(s, seek, param("x", (*d).into())).await.unwrap();
        let equal = (0i64..).zip(all).filter(|(_, x)| *x == d);
        let want: Vec<_> = equal.map(|(k, _)| vec![Value::Int(k)]).collect();
        assert_eq!(got, want, "{what}: the nodes with {d:?}");
    }
    let sorted = rows(s, "MATCH (n:T) RETURN n.d AS d ORDER BY d").await;
    let mut want: Vec<Vec<Value>> = all.iter().map(|d| vec![(*d).into()]).collect();
    want.sort_by(|a, b| crate::types::total_cmp(&a[0], &b[0]));
    assert_eq!(sorted, want, "{what}: the order");
    let report = db.check_integrity().await.unwrap();
    assert!(report.is_ok(), "{what}: {:?}", report.problems);
}

/// Creates the range index on `T.d` and waits until it is built.
async fn index(db: &Database, s: &Session) {
    let id = s
        .create_index(GRAPH, IndexKind::Range, Entity::Node, "T", &["d"])
        .await
        .unwrap();
    db.engine_handle().wait_index(id).unwrap();
}

async fn open(dir: &Path) -> Database {
    let options = Options::new(TestAuth::new());
    Database::open(dir, no_flush(), CAP, options).await.unwrap()
}

lpg_test! {
    /// A duration is the same after a write, a reopen, an export and import
    /// in each format, and a backup and restore; the index finds it each
    /// time.
    async fn a_duration_survives_every_round_trip(ctx) {
        let all = durations(&mut ctx.stream("durations"));
        let root = ctx.temp_dir().to_path_buf();
        let dir = |name: &str| root.join(name).tap_mkdir();
        let db = create(&dir("db"), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        index(&db, &s).await;
        for (k, d) in (0i64..).zip(&all) {
            let mut p = param("d", (*d).into());
            p.insert("k".to_string(), Value::Int(k));
            rows_with(&s, "INSERT (:T {k: $k, d: $d})", p).await.unwrap();
        }
        holds(&db, &s, &all, "written").await;
        drop(s);
        db.close().await.unwrap();

        let db = open(&dir("db")).await;
        let s = session(&db, OWNER).await;
        holds(&db, &s, &all, "reopened").await;
        let (out, backup) = (dir("out"), dir("backup"));
        for (format, files) in [
            (Format::Csv, &["n.csv", "e.csv"][..]),
            (Format::JsonLines, &["g.jsonl"]),
            (Format::GraphMl, &["g.graphml"]),
            (Format::Dump, &["g.dump"]),
        ] {
            let scope = ExportScope::Graph(GRAPH.to_string());
            s.export(scope, format, &out, files).await.unwrap();
        }
        db.backup(&backup).await.unwrap();
        drop(s);
        db.close().await.unwrap();

        let options = Options::new(TestAuth::new());
        let to = dir("restored");
        let db = Database::restore(&backup, &to, no_flush(), CAP, options).await.unwrap();
        let s = session(&db, OWNER).await;
        holds(&db, &s, &all, "restored").await;
        drop(s);
        db.close().await.unwrap();

        for (format, file) in [
            (Format::Csv, "n.csv"),
            (Format::JsonLines, "g.jsonl"),
            (Format::GraphMl, "g.graphml"),
            (Format::Dump, "g.dump"),
        ] {
            let db = create(&dir(&format!("from-{file}")), &TestAuth::new()).await;
            let s = session(&db, OWNER).await;
            let report = format!("report-{file}");
            let req = if format == Format::Csv {
                let nodes = vec![InputFile::new(file)];
                ImportRequest::csv(GRAPH, &out, nodes, Vec::new(), &report)
            } else {
                let graph = ImportTarget::Graph(GRAPH.to_string());
                ImportRequest::new(format, graph, &out, file, &report)
            };
            if format != Format::Dump {
                index(&db, &s).await;
            }
            let n = s.import(req).await.unwrap();
            assert_eq!((n.nodes, n.invalid), (all.len() as u64, 0), "{format:?}");
            if format == Format::Dump {
                index(&db, &s).await;
            }
            holds(&db, &s, &all, file).await;
            drop(s);
            db.close().await.unwrap();
        }
    }
}
