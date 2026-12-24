//! NaN under a uniqueness constraint, through the public API (rmp #450):
//! a write accepts any number of NaN, as Neo4j 2026.09.0 does (observed),
//! and a database that holds two of them is reopened, backed up, restored,
//! exported and imported whole. Creation over two NaN is refused, as in
//! Neo4j. `src/index/nan_tests.rs` tests the commit paths, composite keys
//! and lists.

use std::path::Path;

use super::bulk::Mkdir;
use super::*;
use crate::test_support::{graph_dir, lpg_test};
use crate::{
    ConstraintKind, Entity, ExportScope, Format, ImportMode, ImportRequest, ImportTarget,
    InputFile, OnInvalid,
};

const GRAPH: &str = "/public/lpg";

fn x(v: f64) -> Parameters {
    param("x", Value::Float(v))
}

/// Creates the uniqueness constraint on `U.v` of `graph`.
async fn unique(s: &Session, graph: &str) -> Result<u64, Error> {
    s.create_constraint(graph, ConstraintKind::Unique, Entity::Node, "U", &["v"])
        .await
}

/// The error code of `gql` with `$x` = `v`.
async fn refused(s: &Session, gql: &str, v: f64) -> String {
    match rows_with(s, gql, x(v)).await {
        Ok(r) => panic!("{gql} with {v}: expected an error, got {r:?}"),
        Err(e) => e.code().to_string(),
    }
}

/// Asserts that the session's graph has `nan` nodes `U` with NaN and
/// `other` with another value, that no comparison finds the NaN, and that
/// the integrity check of `db` is clean.
async fn holds(db: &Database, s: &Session, nan: usize, other: usize, what: &str) {
    let got = rows(s, "MATCH (n:U) RETURN n.v").await;
    let is_nan = |r: &Vec<Value>| matches!(r[0], Value::Float(f) if f.is_nan());
    let n = got.iter().filter(|r| is_nan(r)).count();
    assert_eq!((n, got.len() - n), (nan, other), "{what}: {got:?}");
    let found = rows_with(s, "MATCH (n:U) WHERE n.v = $x RETURN n", x(f64::NAN)).await;
    assert_eq!(found.unwrap().len(), 0, "{what}: NaN equals nothing");
    let report = db.check_integrity().await.unwrap();
    assert!(report.is_ok(), "{what}: {:?}", report.problems);
}

/// Creates a database with the constraint at `dir`, and stores two NaN by
/// `INSERT`, two by `SET`, one infinity and one number.
async fn with_nans(dir: &Path) -> (Database, Session) {
    let db = create(dir, &TestAuth::new()).await;
    let s = session(&db, OWNER).await;
    unique(&s, GRAPH).await.unwrap();
    for _ in 0..2 {
        rows_with(&s, "INSERT (:U {v: $x})", x(f64::NAN))
            .await
            .unwrap();
    }
    rows(&s, "INSERT (:U {v: 1}), (:U {v: 2})").await;
    let set = "MATCH (n:U) WHERE n.v = 1 OR n.v = 2 SET n.v = $x";
    rows_with(&s, set, x(f64::NAN)).await.unwrap();
    rows_with(&s, "INSERT (:U {v: $x})", x(f64::INFINITY))
        .await
        .unwrap();
    rows(&s, "INSERT (:U {v: 3})").await;
    (db, s)
}

lpg_test! {
    /// Two NaN stored by `INSERT` and two by `SET` are there after a
    /// reopen; a second infinity and a second equal number are refused by
    /// both statements, before and after it.
    async fn two_nan_by_insert_and_by_set_survive_a_reopen(ctx) {
        let dir = ctx.temp_dir().join("db").tap_mkdir();
        let (db, s) = with_nans(&dir).await;
        let twice = "INSERT (:U {v: $x}), (:U {v: $x})";
        let set = "MATCH (n:U {v: 3}) SET n.v = $x";
        let equal = async |s: &Session| {
            assert_eq!(refused(s, "INSERT (:U {v: $x})", f64::INFINITY).await, "22N79");
            assert_eq!(refused(s, "INSERT (:U {v: $x})", 3.0).await, "22N79");
            assert_eq!(refused(s, twice, 4.0).await, "22N79");
            assert_eq!(refused(s, set, f64::INFINITY).await, "22N79");
        };
        equal(&s).await;
        rows_with(&s, twice, x(f64::NAN)).await.unwrap();
        holds(&db, &s, 6, 2, "before the reopen").await;
        drop(s);
        db.close().await.unwrap();
        let options = Options::new(TestAuth::new());
        let db = Database::open(&dir, no_flush(), CAP, options).await.unwrap();
        let s = session(&db, OWNER).await;
        holds(&db, &s, 6, 2, "after the reopen").await;
        equal(&s).await;
        rows_with(&s, "INSERT (:U {v: $x})", x(f64::NAN)).await.unwrap();
        holds(&db, &s, 7, 2, "a write after the reopen").await;
        drop(s);
        db.close().await.unwrap();
    }
}

/// The constraint cannot be created over two nodes that hold NaN, and is
/// not there afterwards; over one, it can.
#[test]
fn creation_over_two_nan_is_refused() {
    current(async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let two = "INSERT (:U {k: 1, v: $x}), (:U {k: 2, v: $x})";
        rows_with(&s, two, x(f64::NAN)).await.unwrap();
        assert_eq!(unique(&s, GRAPH).await.unwrap_err().code(), "22N79");
        rows(&s, "INSERT (:U {v: 1}), (:U {v: 1})").await;
        rows(&s, "MATCH (n:U) WHERE n.v = 1 OR n.k = 2 DELETE n").await;
        unique(&s, GRAPH).await.unwrap();
        holds(&db, &s, 1, 0, "created over one NaN").await;
        drop(s);
        db.close().await.unwrap();
    });
}

/// A restored backup, and a database imported from a dump that carries the
/// constraint, hold every NaN, and their constraint still refuses a second
/// infinity.
#[test]
fn a_backup_and_a_database_dump_keep_every_nan() {
    current(async {
        let d = graph_dir();
        let dir = |name: &str| d.path().join(name).tap_mkdir();
        let (db, s) = with_nans(&dir("db")).await;
        let (backup, out) = (dir("backup"), dir("out"));
        db.backup(&backup).await.unwrap();
        s.export(ExportScope::Database, Format::Dump, &out, &["db.dump"])
            .await
            .unwrap();
        drop(s);
        db.close().await.unwrap();

        let options = Options::new(TestAuth::new());
        let restored = Database::restore(&backup, &dir("restored"), no_flush(), CAP, options)
            .await
            .unwrap();
        let imported = create(&dir("imported"), &TestAuth::new()).await;
        let s = session(&imported, OWNER).await;
        let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &out, "db.dump", "r");
        let n = s.import(req).await.unwrap();
        assert_eq!((n.nodes, n.invalid), (6, 0));
        drop(s);
        for (db, what) in [(restored, "restored"), (imported, "imported")] {
            let s = session(&db, OWNER).await;
            holds(&db, &s, 4, 2, what).await;
            let code = refused(&s, "INSERT (:U {v: $x})", f64::INFINITY).await;
            assert_eq!(code, "22N79", "{what}: the constraint is there");
            drop(s);
            db.close().await.unwrap();
        }
    });
}

/// Both import modes load every NaN into a graph that has the constraint,
/// and report the second infinity as an invalid record.
#[test]
fn both_import_modes_keep_every_nan_and_refuse_a_second_infinity() {
    current(async {
        let d = graph_dir();
        let db = create(&d.path().join("db").tap_mkdir(), &TestAuth::new()).await;
        let files = d.path().join("files").tap_mkdir();
        let csv = ":ID,v:double,:LABEL\n1,NaN,U\n2,Infinity,U\n3,NaN,U\n4,Infinity,U\n5,1,U\n";
        std::fs::write(files.join("n.csv"), csv).unwrap();
        let s = session(&db, OWNER).await;
        for (mode, name) in [
            (ImportMode::FastLoad, "fast"),
            (ImportMode::Transactional, "tx"),
        ] {
            let graph = format!("/public/{name}");
            rows(&s, &format!("CREATE GRAPH {graph} ANY")).await;
            unique(&s, &graph).await.unwrap();
            let nodes = vec![InputFile::new("n.csv")];
            let mut req = ImportRequest::csv(&graph, &files, nodes, Vec::new(), name);
            req.mode = mode;
            req.on_invalid = OnInvalid::Skip;
            let n = s.import(req).await.unwrap();
            assert_eq!((n.nodes, n.invalid), (4, 1), "{mode:?}");
            rows(&s, &format!("SESSION SET GRAPH {graph}")).await;
            holds(&db, &s, 2, 2, name).await;
        }
        drop(s);
        db.close().await.unwrap();
    });
}
