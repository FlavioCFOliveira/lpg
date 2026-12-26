//! Every form of data that format version 5 adds, through each way a
//! database is copied, moved or opened again (rmp #556, #575, #576, #577,
//! #592): undirected edges, numbers of every type and their indexes, closed
//! graph types with key and implied labels, and property type constraints of
//! a declared type.
//!
//! One database is made and its content written down: what queries return,
//! the catalog, the constraints, and what each graph still refuses. The same
//! must be read after a crash, a clean reopen, an online backup and its
//! restore, and a dump and its import. The full run is on the lab file systems
//! ([`super::suite_dirs`]).

use std::path::Path;

use crate::storage::FsStorage;
use crate::sync::Arc;
use crate::test_support::OWNER;
use crate::test_support::algo::AllowAll;
use crate::types::Value;
use crate::{
    ConstraintKind, Database, Entity, ExportScope, Format, ImportRequest, ImportTarget, IndexKind,
    Options, Parameters, Session, TypeSpec,
};

const CAP: u64 = 64 << 20;

fn options() -> Options {
    Options::new(Arc::new(AllowAll))
}

/// Every row of `gql`, or the GQLSTATUS of its failure.
async fn run(s: &Session, gql: &str) -> Result<Vec<Vec<Value>>, String> {
    let code = |e: crate::Error| format!("{}: {e}", e.code());
    let mut st = s.execute(gql, Parameters::new()).await.map_err(code)?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await.map_err(code)? {
        out.push(r);
    }
    Ok(out)
}

async fn rows(s: &Session, gql: &str) -> Vec<Vec<Value>> {
    run(s, gql).await.unwrap_or_else(|e| panic!("{gql}: {e}"))
}

/// The statements that make the data; the graphs are the default one and the
/// typed `/public/family`.
const DATA: [&str; 7] = [
    "INSERT (a:N {uid: 1, v: 18446744073709551615, d: CAST('12.50' AS DECIMAL(10, 2))}), \
     (b:N {uid: 2, v: 340282366920938463463374607431768211455, d: CAST('-0.01' AS DECIMAL(10, 2))}), \
     (c:N {uid: 3, v: CAST('0.1' AS FLOAT128), d: CAST('12.5' AS DECIMAL(10, 2))}), \
     (d:N {uid: 4, v: 18446744073709551615, d: 12.50M}), \
     (a)~[:U {uid: 1, w: 1.5M}]~(b), (c)~[:U {uid: 2}]~(b), (b)~[:U {uid: 3}]~(b), \
     (b)-[:U {uid: 4}]->(a), (b)-[:U {uid: 5}]->(b)",
    // Its record is written again: the mark stays.
    "MATCH ~[e:U WHERE e.uid = 2]~ SET e.w = CAST('1E400' AS FLOAT256)",
    // An edge that a later statement deletes.
    "MATCH (a:N {uid: 1}), (c:N {uid: 3}) INSERT (c)~[:U {uid: 6}]~(a)",
    "MATCH ~[e:U WHERE e.uid = 6]~ DELETE e",
    "CREATE GRAPH TYPE /public/gt AS {(p:Person => :Named {name STRING(5) NOT NULL, age UINT8, \
     pay DECIMAL(6, 2)}), (t:Town {name STRING}), (p)-[:LIVES {since INT}]->(t), \
     (p)~[:MARRIED {since INT}]~(p)}",
    "CREATE GRAPH /public/family TYPED /public/gt",
    "USE /public/family INSERT (a:Person&Named {name: 'Ann', age: 255, pay: 1234.56}), \
     (b:Person&Named {name: 'Bob'}), (t:Town {name: 'Porto'}), (a)-[:LIVES {since: 1}]->(t), \
     (b)~[:MARRIED {since: 2}]~(a)",
];

/// What reads the data back.
const READS: [&str; 14] = [
    "MATCH (n:N) RETURN n.uid AS u, n.v AS v, n.d AS d ORDER BY u",
    "MATCH (a)~[e]~(b) RETURN e.uid AS u, a.uid AS a, b.uid AS b, e.w AS w ORDER BY u, a, b",
    "MATCH (a)-[e]->(b) RETURN e.uid AS u, a.uid AS a, b.uid AS b ORDER BY u, a, b",
    "MATCH (a)<-[e]-(b) RETURN e.uid AS u, a.uid AS a, b.uid AS b ORDER BY u, a, b",
    "MATCH (a)-[e]-(b) RETURN e.uid AS u, a.uid AS a, b.uid AS b ORDER BY u, a, b",
    // Through the index on `v`: one entry for equal numbers of any type.
    "MATCH (n:N) WHERE n.v = 18446744073709551615 RETURN n.uid AS u ORDER BY u",
    "MATCH (n:N) WHERE n.v > 1 RETURN n.uid AS u ORDER BY u",
    "MATCH (n:N) WHERE n.d = 12.5 RETURN n.uid AS u ORDER BY u",
    "MATCH (n:N) WHERE n.d < 0 RETURN n.uid AS u ORDER BY u",
    "USE /public/family MATCH (n:Named) RETURN n.name AS n, n.age AS a, n.pay AS p ORDER BY n",
    "USE /public/family MATCH (a)~[e:MARRIED]~(b) RETURN a.name AS a, b.name AS b, e.since AS s \
     ORDER BY a",
    "USE /public/family MATCH (a)-[e:LIVES]->(b) RETURN a.name AS a, b.name AS b, e.since AS s",
    "CALL show_catalog() YIELD name, type RETURN name, type ORDER BY name, type",
    "CALL show_constraints() YIELD type, entityType, labelsOrTypes, properties, propertyType, graph \
     RETURN type, entityType, labelsOrTypes, properties, propertyType, graph \
     ORDER BY propertyType, type",
];

/// What the graphs refuse, each with its GQLSTATUS.
const REFUSED: [(&str, &str); 11] = [
    // The constraints of the default graph.
    ("INSERT (:N {uid: 9, d: 1.234M})", "22N78"),
    ("INSERT (:N {uid: 9, code: 'abcd'})", "22N78"),
    ("INSERT (:N {uid: 1})", "22N79"),
    // Equal numbers of other types are the same key.
    ("INSERT (:N {uid: 1.0M})", "22N79"),
    ("INSERT (:N {uid: 1E0})", "22N79"),
    // The closed graph type.
    (
        "USE /public/family INSERT (:Person&Named {name: 'Annabel'})",
        "22001",
    ),
    (
        "USE /public/family INSERT (:Person&Named {name: 'Al', pay: 10000.00M})",
        "22003",
    ),
    (
        "USE /public/family INSERT (:Person&Named {age: 1})",
        "G2000",
    ),
    ("USE /public/family INSERT (:Other)", "G2000"),
    (
        "USE /public/family MATCH (a:Person {name: 'Ann'}), (b:Person {name: 'Bob'}) \
         INSERT (a)-[:MARRIED]->(b)",
        "G2000",
    ),
    (
        "USE /public/family MATCH (a:Person {name: 'Ann'}), (t:Town) INSERT (a)~[:LIVES]~(t)",
        "G2000",
    ),
];

/// The content of the database of `s`, one line per read, and that it refuses
/// what it must. The refusals leave nothing: the content is read after them.
async fn state(s: &Session, what: &str) -> Vec<String> {
    for (gql, want) in REFUSED {
        match run(s, gql).await {
            Ok(r) => panic!("{what}: {gql} was accepted: {r:?}"),
            Err(e) => assert!(
                e.starts_with(want),
                "{what}: {gql}: {want} expected, got {e}"
            ),
        }
    }
    let mut out = Vec::new();
    for gql in READS {
        out.push(format!("{gql}\n    {:?}", rows(s, gql).await));
    }
    out
}

/// `state` of the database, whose checks pass, against `want`.
async fn verify(db: &Database, want: &[String], what: &str) {
    let s = db.session(OWNER, None, None).await.expect("session");
    let got = state(&s, what).await;
    for (g, w) in got.iter().zip(want) {
        assert_eq!(g, w, "{what}");
    }
    let report = db.check_integrity().await.expect("check");
    assert!(report.is_ok(), "{what}: {report:?}");
}

/// Copies the files of a database directory, as a crash leaves them: the
/// database is open and idle.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        let target = to.join(f.file_name());
        if f.file_type().unwrap().is_dir() {
            copy_dir(&f.path(), &target);
        } else {
            std::fs::copy(f.path(), target).unwrap();
        }
    }
}

async fn survive(base: &Path) {
    let d = tempfile::tempdir_in(base).expect("a directory");
    let dir = |name: &str| {
        let p = d.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let fs = || Arc::new(FsStorage);
    let live = dir("live");
    let db = Database::create(&live, fs(), CAP, OWNER, options())
        .await
        .expect("create");
    let s = db.session(OWNER, None, None).await.expect("session");
    let graph = "/public/lpg";
    let declared = |t: &str| ConstraintKind::PropertyType(vec![TypeSpec::Declared(t.to_owned())]);
    // Half of the data before the constraints and the index, half after.
    rows(&s, DATA[0]).await;
    let node = Entity::Node;
    for (kind, prop) in [
        (declared("DECIMAL(10, 2)"), "d"),
        (declared("STRING(3)"), "code"),
        (ConstraintKind::Unique, "uid"),
    ] {
        s.create_constraint(graph, kind, node, "N", &[prop])
            .await
            .unwrap_or_else(|e| panic!("the constraint on {prop}: {e}"));
    }
    s.create_index(graph, IndexKind::SingleProperty, node, "N", &["v"])
        .await
        .expect("the index");
    for gql in &DATA[1..] {
        rows(&s, gql).await;
    }
    let want = state(&s, "as written").await;
    // The reads are not vacuous: three undirected edges, one of them a loop.
    assert_eq!(rows(&s, READS[1]).await.len(), 5);
    assert_eq!(rows(&s, READS[2]).await.len(), 2);
    assert_eq!(rows(&s, READS[4]).await.len(), 8);
    assert_eq!(rows(&s, READS[5]).await.len(), 2);
    verify(&db, &want, "live").await;

    // A crash: the log alone holds the data.
    let crashed = d.path().join("crashed");
    copy_dir(&live, &crashed);
    let db2 = Database::open(&crashed, fs(), CAP, options())
        .await
        .expect("open after the crash");
    verify(&db2, &want, "after a crash").await;
    db2.close().await.expect("close");

    // An online backup, and its restore.
    let backup = dir("backup");
    db.backup(&backup).await.expect("backup");
    let db2 = Database::restore(&backup, &dir("restored"), fs(), CAP, options())
        .await
        .expect("restore");
    verify(&db2, &want, "restored").await;
    db2.close().await.expect("close");

    // A dump of the database, and its import into an empty one.
    let files = dir("files");
    s.export(ExportScope::Database, Format::Dump, &files, &["db.dump"])
        .await
        .expect("dump");
    let db2 = Database::create(&dir("imported"), fs(), CAP, OWNER, options())
        .await
        .expect("create");
    let s2 = db2.session(OWNER, None, None).await.expect("session");
    s2.import(ImportRequest::new(
        Format::Dump,
        ImportTarget::Database,
        &files,
        "db.dump",
        "report",
    ))
    .await
    .expect("import");
    verify(&db2, &want, "imported").await;
    drop(s2);
    db2.close().await.expect("close");

    // A clean close.
    drop(s);
    db.close().await.expect("close");
    let db = Database::open(&live, fs(), CAP, options())
        .await
        .expect("open");
    verify(&db, &want, "reopened").await;
    db.close().await.expect("close");
}

/// See the module documentation.
#[test]
fn every_new_form_of_data_survives_each_copy() {
    let (dirs, _) = super::suite_dirs();
    super::each_dir(&dirs, |_, base| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .expect("a runtime")
            .block_on(survive(base));
    });
}
