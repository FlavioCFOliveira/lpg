//! Zone names that a host may set to any zone (rmp #519): no way into the
//! database takes them, and a value that an earlier version stored with one
//! stays readable.

use std::path::Path;

use super::bulk::Mkdir;
use super::*;
use crate::storage::FsStorage;
use crate::test_support::lpg_test;
use crate::types::ZonedDateTime;
use crate::{ExportScope, Format, ImportRequest, ImportTarget, InputFile, OnInvalid};

const GRAPH: &str = "/public/lpg";
const NAMES: [&str; 2] = ["localtime", "posixrules"];

/// 2026-07-01T10:00Z in the zone `name`, at two hours from UTC, as the
/// record of an earlier version holds it ([`ZonedDateTime::stored`]).
fn stored(name: &str) -> Value {
    let ts = "2026-07-01T10:00:00Z".parse().unwrap();
    let z = ZonedDateTime::stored(ts, name, jiff::tz::offset(2));
    Value::ZonedDateTime(Box::new(z))
}

async fn open(dir: &Path) -> Database {
    let options = Options::new(TestAuth::new());
    Database::open(dir, no_flush(), CAP, options).await.unwrap()
}

/// Asserts that `db` holds one node for each of [`NAMES`] with the value of
/// [`stored`], and passes the integrity check.
async fn holds(db: &Database, what: &str) {
    let s = session(db, OWNER).await;
    let gql = "MATCH (n:T) LET z = n.z \
               RETURN n.k AS k, z, z.timezone AS t, z.offsetSeconds AS o ORDER BY k";
    let got = rows(&s, gql).await;
    let want: Vec<Vec<Value>> = (0i64..)
        .zip(NAMES)
        .map(|(k, n)| vec![Value::Int(k), stored(n), string(n), Value::Int(7_200)])
        .collect();
    assert_eq!(got, want, "{what}");
    let report = db.check_integrity().await.unwrap();
    assert!(report.is_ok(), "{what}: {:?}", report.problems);
}

lpg_test! {
    /// A stored value keeps its name, instant and offset through the replay
    /// of the log, a reopen, a backup and restore, a migration, and an export
    /// and import as a dump. The text formats export it, and their import
    /// refuses the name.
    async fn a_stored_value_with_a_host_dependent_zone_stays_readable(ctx) {
        let root = ctx.temp_dir().to_path_buf();
        let dir = |name: &str| root.join(name).tap_mkdir();
        let db = create(&dir("db"), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for (k, name) in (0i64..).zip(NAMES) {
            let mut p = param("z", stored(name));
            p.insert("k".to_string(), Value::Int(k));
            rows_with(&s, "INSERT (:T {k: $k, z: $z})", p).await.unwrap();
        }
        holds(&db, "written").await;

        // The files of a crash: the log, copied last, holds the commits.
        let (from, to) = (dir("db"), dir("crashed"));
        for name in ["LOCK", "CONTROL", "data-1", "wal-1-0000000000000000"] {
            std::fs::copy(from.join(name), to.join(name)).unwrap();
        }
        let crashed = open(&to).await;
        assert!(crashed.engine_handle().recovered().groups > 0, "precondition: a replay");
        holds(&crashed, "recovered").await;
        crashed.close().await.unwrap();
        drop(s);
        db.close().await.unwrap();

        let db = open(&dir("db")).await;
        holds(&db, "reopened").await;
        let (out, backup) = (dir("out"), dir("backup"));
        let s = session(&db, OWNER).await;
        for (format, files) in [
            (Format::Csv, &["n.csv", "e.csv"][..]),
            (Format::JsonLines, &["g.jsonl"]),
            (Format::GraphMl, &["g.graphml"]),
            (Format::Dump, &["g.dump"]),
        ] {
            let scope = ExportScope::Graph(GRAPH.to_string());
            s.export(scope, format, &out, files).await.unwrap();
            if format != Format::Dump {
                let text = std::fs::read_to_string(out.join(files[0])).unwrap();
                for name in NAMES {
                    let value = format!("2026-07-01T12:00:00+02:00[{name}]");
                    assert!(text.contains(&value), "{format:?}: {text}");
                }
            }
        }
        db.backup(&backup).await.unwrap();
        drop(s);
        db.close().await.unwrap();

        let options = Options::new(TestAuth::new());
        let to = dir("restored");
        let db = Database::restore(&backup, &to, no_flush(), CAP, options).await.unwrap();
        holds(&db, "restored").await;
        db.close().await.unwrap();

        use crate::ops::migrate::migrate_with;
        use crate::ops::migrate::tests::{TEST_FORMATS, downgrade_to_format_0};
        downgrade_to_format_0(&dir("db"));
        let done = migrate_with(&dir("db"), &FsStorage, &TEST_FORMATS).unwrap();
        assert!(done.is_some(), "precondition: a migration");
        let db = open(&dir("db")).await;
        holds(&db, "migrated").await;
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
            let mut req = if format == Format::Csv {
                let nodes = vec![InputFile::new(file)];
                ImportRequest::csv(GRAPH, &out, nodes, Vec::new(), &report)
            } else {
                let graph = ImportTarget::Graph(GRAPH.to_string());
                ImportRequest::new(format, graph, &out, file, &report)
            };
            req.on_invalid = OnInvalid::Skip;
            let n = s.import(req).await.unwrap();
            if format == Format::Dump {
                assert_eq!((n.nodes, n.invalid), (2, 0), "{format:?}");
                holds(&db, "imported").await;
            } else {
                assert_eq!((n.nodes, n.invalid), (0, 2), "{format:?}");
            }
            drop(s);
            db.close().await.unwrap();
        }
    }
}

/// Every form of a statement that reads a zone name fails with these names,
/// in any case, as it fails with a name of no zone.
#[test]
fn a_statement_with_a_host_dependent_zone_fails_as_with_an_unknown_one() {
    both(|| async {
        let d = crate::test_support::graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for gql in [
            "RETURN DATETIME '2020-01-01T10:00[Z]' AS x",
            "RETURN ZONED_DATETIME('2020-01-01T10:00[Z]') AS x",
            "RETURN ZONED_DATETIME({\"year\": 2020, \"timezone\": 'Z'}) AS x",
            "RETURN ZONED_DATETIME({\"epochMillis\": 0, \"timezone\": 'Z'}) AS x",
            "RETURN ZONED_TIME({\"hour\": 12, \"timezone\": 'Z'}) AS x",
        ] {
            let of = async |zone: &str| {
                let text = gql.replace("[Z]", &format!("[{zone}]"));
                let text = text.replace("'Z'", &format!("'{zone}'"));
                let r = rows_with(&s, &text, Parameters::new()).await;
                r.map_err(|e| (e.code().to_owned(), e.to_string().replace(zone, "Z")))
            };
            of("Europe/Lisbon").await.unwrap();
            let unknown = of("Mars/Phobos").await.unwrap_err();
            for zone in ["localtime", "posixrules", "LocalTime", "POSIXRULES"] {
                assert_eq!(of(zone).await.unwrap_err(), unknown, "{gql}: {zone}");
            }
        }
        db.close().await.unwrap();
    });
}
