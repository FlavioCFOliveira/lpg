//! Import and export through the session API (rmp #57, #59): query-result
//! exports, the scope matrix and authorisation.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{
    Entity, ExportScope, Format, ImportMode, ImportRequest, ImportTarget, IndexKind, InputFile,
    OnInvalid, TransactionOptions,
};

fn query(gql: &str) -> ExportScope {
    ExportScope::Query {
        gql: gql.into(),
        parameters: Parameters::new(),
    }
}

/// FR-IMP-003 acceptance: a query result with a node column and an
/// integer column exported to GraphML holds the node and not the integer;
/// exported to CSV and JSON Lines, each row holds both. A query-result
/// export to the native dump and a database export to CSV fail with
/// 22N11 and write no file.
#[test]
fn a_query_result_with_a_node_and_an_integer_column() {
    both(|| async {
        let d = crate::test_support::graph_dir();
        let auth = TestAuth::new();
        let db = create(&d.path().join("db").tap_mkdir(), &auth).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {name: 'a'}), (:P {name: 'b'})").await;
        let out = d.path().join("out").tap_mkdir();
        let q = "MATCH (n:P) RETURN n, 7 AS k";
        s.export(query(q), Format::GraphMl, &out, &["r.graphml"])
            .await
            .unwrap();
        let g = std::fs::read_to_string(out.join("r.graphml")).unwrap();
        assert_eq!(g.matches("<node ").count(), 2, "{g}");
        assert!(g.contains(">a<") && g.contains(">b<"), "{g}");
        assert!(!g.contains(">7<"), "{g}");
        let summary = s
            .export(query(q), Format::Csv, &out, &["r.csv"])
            .await
            .unwrap();
        assert_eq!(summary.rows, 2);
        let c = std::fs::read_to_string(out.join("r.csv")).unwrap();
        let lines: Vec<&str> = c.lines().collect();
        assert_eq!(lines[0], "n:lpg:NODE,k:long", "{c}");
        assert_eq!(lines.len(), 3);
        assert!(
            lines[1].contains("labels: [\\'P\\']") || lines[1].contains("labels: ['P']"),
            "{c}"
        );
        assert!(lines[1].ends_with(",7") && lines[2].ends_with(",7"), "{c}");
        s.export(query(q), Format::JsonLines, &out, &["r.jsonl"])
            .await
            .unwrap();
        let j = std::fs::read_to_string(out.join("r.jsonl")).unwrap();
        for line in j.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["k"], 7);
            assert_eq!(v["n"]["$lpg_type"], "NODE");
            assert!(
                v["n"]["$value"]
                    .as_str()
                    .unwrap()
                    .contains("properties: RECORD {name: ")
            );
        }
        assert_eq!(j.lines().count(), 2);
        let err = s
            .export(query(q), Format::Dump, &out, &["r.dump"])
            .await
            .unwrap_err();
        assert_eq!(err.code(), "22N11");
        let err = s
            .export(
                ExportScope::Database,
                Format::Csv,
                &out,
                &["n.csv", "e.csv"],
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "22N11");
        assert!(!out.join("r.dump").exists() && !out.join("n.csv").exists());
        db.close().await.unwrap();
    });
}

/// rmp #459: in the CSV of a single column of strings a null and an empty
/// string differ, although `""` is written for an empty field that is a
/// whole record.
#[test]
fn a_null_and_an_empty_string_differ_in_a_single_csv_column() {
    both(|| async {
        let d = crate::test_support::graph_dir();
        let auth = TestAuth::new();
        let db = create(&d.path().join("db").tap_mkdir(), &auth).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {s: 'a'}), (:P)").await;
        let out = d.path().join("out").tap_mkdir();
        let q = "MATCH (n:P) RETURN n.s AS s";
        for (i, insert) in ["", "INSERT (:P {s: ''})"].into_iter().enumerate() {
            if !insert.is_empty() {
                rows(&s, insert).await;
            }
            let (csv, report) = (format!("r{i}.csv"), format!("rep{i}"));
            s.export(query(q), Format::Csv, &out, &[&csv])
                .await
                .unwrap();
            rows(&s, &format!("CREATE GRAPH /public/g{i} ANY")).await;
            let nodes = vec![InputFile::new(&csv)];
            let req = ImportRequest::csv(&format!("/public/g{i}"), &out, nodes, vec![], &report);
            s.import(req).await.unwrap();
            let count = |of: &str| format!("USE /public/g{i} MATCH (n) WHERE {of} RETURN count(n)");
            assert_eq!(int(&s, &count("n.s IS NULL")).await, 1);
            assert_eq!(int(&s, &count("n.s = ''")).await, i as i64);
        }
        db.close().await.unwrap();
    });
}

pub(super) trait Mkdir {
    fn tap_mkdir(self) -> Self;
}

impl Mkdir for std::path::PathBuf {
    fn tap_mkdir(self) -> Self {
        std::fs::create_dir_all(&self).unwrap();
        self
    }
}

/// TS-26 Authorisation: an export asks `TRAVERSE` and `READ` on its graph;
/// an import asks `CREATE`, `SET LABEL` and `SET PROPERTY` on its target;
/// a refusal fails with 42NFF and writes nothing.
#[test]
fn export_and_import_ask_their_actions() {
    current(async {
        let d = crate::test_support::graph_dir();
        let auth = TestAuth::new();
        let db = create(&d.path().join("db").tap_mkdir(), &auth).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {name: 'a'})-[:R]->(:P {name: 'b'})").await;
        let out = d.path().join("out").tap_mkdir();
        auth.clear();
        s.export(
            ExportScope::Graph("/public/lpg".into()),
            Format::JsonLines,
            &out,
            &["g.jsonl"],
        )
        .await
        .unwrap();
        let asked: Vec<Action> = auth.requests().iter().map(|r| r.1).collect();
        assert_eq!(asked, vec![Action::Traverse, Action::Read]);
        rows(&s, "CREATE GRAPH /public/g2 ANY").await;
        auth.clear();
        let mut req = ImportRequest::new(
            Format::JsonLines,
            crate::ImportTarget::Graph("/public/g2".into()),
            &out,
            "g.jsonl",
            "rep",
        );
        req.on_invalid = OnInvalid::Skip;
        let summary = s.import(req.clone()).await.unwrap();
        assert_eq!((summary.nodes, summary.edges, summary.invalid), (2, 1, 0));
        let mut asked: Vec<Action> = auth
            .requests()
            .iter()
            .filter(|r| r.2 == Object::Catalog("/public/g2".into()))
            .map(|r| r.1)
            .collect();
        asked.sort();
        assert_eq!(
            asked,
            vec![Action::Create, Action::SetLabel, Action::SetProperty]
        );
        auth.refuse(None, Action::Create, None);
        req.report = "rep2".into();
        let err = s.import(req).await.unwrap_err();
        assert_eq!(err.code(), "42NFF");
        assert_eq!(int(&s, "USE /public/g2 MATCH (n) RETURN count(n)").await, 2);
        auth.refuse(None, Action::Read, None);
        let err = s
            .export(
                ExportScope::Graph("/public/lpg".into()),
                Format::Csv,
                &out,
                &["n.csv", "e.csv"],
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "42NFF");
        assert!(!out.join("n.csv").exists());
        let _ = InputFile::new("unused");
        db.close().await.unwrap();
    });
}

lpg_test! {
    /// FR-IMP-003: an export of a graph holds the data of its scope, so no
    /// file of it holds a name of another graph, nor one that only a
    /// transaction that was rolled back or a deleted element used.
    async fn an_export_of_a_graph_holds_no_name_of_another(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = create(&ctx.temp_dir().join("db").tap_mkdir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for text in [
            "CREATE GRAPH g ANY",
            "CREATE GRAPH h ANY",
            "CREATE GRAPH t {(:OwnA {ownp INT, unused STRING}), (:OwnB), (:OwnA)-[:OWNK {ownq INT}]->(:OwnB)}",
            "USE h INSERT (:ForeignA {foreignp: 1})-[:FOREIGNK {foreignq: 2}]->(:ForeignB)",
            "USE g INSERT (:GoneA {gonep: 1})",
            "USE g MATCH (n) DELETE n",
        ] {
            rows(&s, text).await;
        }
        for g in ["g", "t"] {
            rows(&s, &format!("USE {g} INSERT (:OwnA {{ownp: 1}})-[:OWNK {{ownq: 2}}]->(:OwnB)")).await;
        }
        let tx = s.begin(TransactionOptions::default()).await.unwrap();
        tx.execute("USE g INSERT (:GoneB)-[:GONEK {goneq: 1}]->()", Parameters::new()).await.unwrap();
        tx.rollback().await.unwrap();
        // Names that no element of the graph has, but one of its definitions.
        s.create_index("/public/g", IndexKind::Range, Entity::Node, "OwnIndexed", &["ownr"]).await.unwrap();
        s.create_index("/public/h", IndexKind::Range, Entity::Node, "ForeignC", &["foreignr"]).await.unwrap();

        let out = ctx.temp_dir().join("out").tap_mkdir();
        let mut found = Vec::new();
        for (graph, format, files) in [
            ("g", Format::Dump, &["a"][..]),
            ("g", Format::Csv, &["a", "b"]),
            ("g", Format::JsonLines, &["a"]),
            ("g", Format::GraphMl, &["a"]),
            ("t", Format::Dump, &["a"]),
            ("t", Format::Csv, &["a", "b"]),
            ("t", Format::JsonLines, &["a"]),
            ("t", Format::GraphMl, &["a"]),
        ] {
            let scope = ExportScope::Graph(format!("/public/{graph}"));
            let names: Vec<String> = files.iter().map(|f| format!("{graph}-{format:?}-{f}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            s.export(scope, format, &out, &names).await.unwrap();
            let mut text = String::new();
            for n in &names {
                text += &String::from_utf8_lossy(&std::fs::read(out.join(n)).unwrap());
            }
            for own in ["OwnA", "OwnB", "OWNK", "ownp", "ownq"] {
                assert!(text.contains(own), "{graph} {format:?}: no {own}");
            }
            // The index is a definition of `g`, which only its dump holds.
            let mut others = vec!["Foreign", "FOREIGN", "foreign", "Gone", "GONE", "gone"];
            if graph == "g" && format == Format::Dump {
                assert!(text.contains("OwnIndexed") && text.contains("ownr"));
            } else {
                others.extend(["OwnIndexed", "ownr"]);
            }
            for other in others {
                if text.contains(other) {
                    found.push(format!("{graph} {format:?}: {other}"));
                }
            }
        }
        assert!(found.is_empty(), "{found:#?}");

        // A dump of the database keeps every name.
        s.export(ExportScope::Database, Format::Dump, &out, &["all"]).await.unwrap();
        let all = std::fs::read(out.join("all")).unwrap();
        let all = String::from_utf8_lossy(&all);
        for name in ["OwnA", "unused", "ForeignA", "foreignr", "GoneB", "goneq"] {
            assert!(all.contains(name), "no {name}");
        }

        // The identifiers of the names have gaps: another database reads them.
        let other = create(&ctx.temp_dir().join("other").tap_mkdir(), &TestAuth::new()).await;
        let r = session(&other, OWNER).await;
        rows(&r, "INSERT (:Before {before: 1})").await;
        for mode in [ImportMode::Transactional, ImportMode::FastLoad] {
            for graph in ["g", "t"] {
                let to = format!("{graph}{}", u8::from(mode == ImportMode::FastLoad));
                rows(&r, &format!("CREATE GRAPH {to} ANY")).await;
                let mut request = ImportRequest::new(
                    Format::Dump,
                    ImportTarget::Graph(format!("/public/{to}")),
                    &out,
                    &format!("{graph}-Dump-a"),
                    &format!("report-{to}"),
                );
                request.mode = mode;
                r.import(request).await.unwrap();
                let read = format!("USE {to} MATCH (a:OwnA)-[e:OWNK]->(b:OwnB) RETURN a.ownp AS p, e.ownq AS q");
                assert_eq!(rows(&r, &read).await, [[Value::Int(1), Value::Int(2)]], "{to}");
            }
        }
        db.close().await.unwrap();
        other.close().await.unwrap();
    }
}
