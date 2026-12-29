//! Graph references as values of the Rust API (rmp #592).

use super::*;
use crate::test_support::algo::AllowAll;
use crate::{ExportScope, Format};

async fn one(s: &Session, gql: &str) -> Value {
    let mut st = s.execute(gql, Parameters::new()).await.expect(gql);
    let mut row = st.next().await.expect(gql).expect("a row");
    row.swap_remove(0)
}

/// The reference of a graph gives its path while the graph exists, in a
/// transaction too, and 22G11 once it is dropped, also when another graph has
/// its name; a value of another type is refused with 22G03.
#[test]
fn a_reference_gives_the_path_of_its_graph_until_it_is_dropped() {
    both(|| async {
        let dir = crate::test_support::test_dirs().remove(0);
        let db = Database::create(
            dir.path(),
            no_flush(),
            CAP,
            OWNER,
            Options::new(Arc::new(AllowAll)),
        )
        .await
        .unwrap();
        let s = db.session(OWNER, None, None).await.unwrap();
        for gql in [
            "CREATE GRAPH /public/g ANY",
            "USE /public/g INSERT (:N)",
            "CREATE GRAPH /public/h ANY",
        ] {
            let mut st = s.execute(gql, Parameters::new()).await.expect(gql);
            while st.next().await.expect(gql).is_some() {}
        }
        let g = s.graph("/public/g").await.unwrap();
        let of_query = one(&s, "USE /public/g RETURN GRAPH CURRENT_GRAPH AS g").await;
        assert!(
            crate::types::lexical::bit_eq(&g, &of_query),
            "{g:?} {of_query:?}"
        );
        assert_eq!(s.graph_path(&g).await.unwrap(), "/public/g");
        let t = s.begin(crate::TransactionOptions::default()).await.unwrap();
        assert_eq!(s.graph_path(&g).await.unwrap(), "/public/g");
        t.rollback().await.unwrap();
        for gql in ["DROP GRAPH /public/g", "CREATE GRAPH /public/g ANY"] {
            let mut st = s.execute(gql, Parameters::new()).await.expect(gql);
            while st.next().await.expect(gql).is_some() {}
            assert_eq!(s.graph_path(&g).await.unwrap_err().code(), "22G11", "{gql}");
        }
        for v in [Value::Null, Value::Int(1), Value::string("/public/h")] {
            assert_eq!(s.graph_path(&v).await.unwrap_err().code(), "22G03", "{v:?}");
        }
        drop(s);
        db.close().await.unwrap();
    });
}

/// A graph reference and a binding table, also in a list or a record, have no
/// form in a file: the export of a query that returns one fails with 22G03 in
/// each format.
#[test]
fn a_graph_reference_and_a_table_are_not_exported() {
    both(|| async {
        let dir = crate::test_support::test_dirs().remove(0);
        std::fs::create_dir(dir.path().join("db")).unwrap();
        let db = Database::create(
            &dir.path().join("db"),
            no_flush(),
            CAP,
            OWNER,
            Options::new(Arc::new(AllowAll)),
        )
        .await
        .unwrap();
        let s = db.session(OWNER, None, None).await.unwrap();
        for (i, (gql, ok)) in [
            ("RETURN 1 AS v", true),
            ("USE /public/lpg RETURN GRAPH CURRENT_GRAPH AS v", false),
            ("RETURN TABLE { RETURN 1 AS x } AS v", false),
            ("LET t = TABLE { RETURN 1 AS x } RETURN [t] AS v", false),
            ("LET t = TABLE { RETURN 1 AS x } RETURN {a: t} AS v", false),
        ]
        .into_iter()
        .enumerate()
        {
            for format in [Format::Csv, Format::JsonLines, Format::GraphMl] {
                let files = dir.path().join(format!("{i}{format:?}"));
                std::fs::create_dir(&files).unwrap();
                let scope = ExportScope::Query {
                    gql: gql.into(),
                    parameters: Parameters::new(),
                };
                let got = s.export(scope, format, &files, &["out"]).await;
                let code = got.err().map(|e| e.code().to_owned());
                let want = (!ok).then(|| "22G03".to_owned());
                assert_eq!(code, want, "{gql}, {format:?}");
            }
        }
        db.close().await.unwrap();
    });
}
