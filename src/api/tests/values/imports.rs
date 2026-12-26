//! The declared lengths of a closed graph and the bulk import: rmp #557.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{
    ConstraintKind, Entity, ExportScope, Format, ImportMode, ImportRequest, ImportTarget,
    InputFile, OnInvalid,
};

/// The values of `c CHAR(3)`, unique, in input order: what is stored, or
/// `None` for one that is too long or equal to an earlier one once padded.
const VALUES: [(&str, Option<&str>); 6] = [
    ("a", Some("a  ")),
    ("a ", None),
    ("abc ", Some("abc")),
    ("abcd", None),
    ("éé", Some("éé ")),
    ("", Some("   ")),
];

/// The files of `format` with [`VALUES`] as nodes `1`, `2`, …
fn input(format: Format) -> String {
    let each = |f: &dyn Fn(usize, &str) -> String| -> String {
        VALUES
            .iter()
            .enumerate()
            .map(|(i, v)| f(i + 1, v.0))
            .collect()
    };
    match format {
        Format::Csv => format!(
            ":ID,c:string,:LABEL\n{}",
            each(&|i, v| format!("{i},\"{v}\",P\n"))
        ),
        Format::JsonLines => each(&|i, v| {
            format!(
                "{{\"type\":\"node\",\"id\":\"{i}\",\"labels\":[\"P\"],\"properties\":{{\"c\":\"{v}\"}}}}\n"
            )
        }),
        _ => format!(
            "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\
             <key id=\"labels\" for=\"node\" attr.name=\"labels\"/>\
             <key id=\"c\" for=\"node\" attr.name=\"c\" attr.type=\"string\"/>\
             <graph edgedefault=\"directed\">{}</graph></graphml>",
            each(&|i, v| format!(
                "<node id=\"{i}\"><data key=\"labels\">:P</data><data key=\"c\">{v}</data></node>"
            ))
        ),
    }
}

lpg_test! {
    /// An import stores what INSERT stores and refuses what it refuses, in
    /// every format and mode, and a dump gives the same values back.
    async fn an_import_assigns_as_insert_does(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH TYPE ty {(:P {c CHAR(3)})}").await;
        let want: Vec<Vec<Value>> = {
            let mut v: Vec<&str> = VALUES.iter().filter_map(|v| v.1).collect();
            v.sort_unstable();
            v.into_iter().map(|v| vec![string(v)]).collect()
        };
        let new_graph = async |name: &str| {
            let graph = format!("/public/{name}");
            rows(&s, &format!("CREATE GRAPH {graph} TYPED ty")).await;
            s.create_constraint(&graph, ConstraintKind::Unique, Entity::Node, "P", &["c"])
                .await
                .unwrap();
            graph
        };
        let stored = async |graph: &str| {
            rows(&s, &format!("USE {graph} MATCH (n:P) RETURN n.c AS c ORDER BY c")).await
        };
        let graph = new_graph("inserted").await;
        for (v, kept) in VALUES {
            let r = rows_with(&s, &format!("USE {graph} INSERT (:P {{c: $c}})"), param("c", string(v))).await;
            assert_eq!(r.is_ok(), kept.is_some(), "{v:?}: {r:?}");
        }
        assert_eq!(stored(&graph).await, want);
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        for (format, name) in [(Format::Csv, "csv"), (Format::JsonLines, "jsonl"), (Format::GraphMl, "graphml")] {
            std::fs::write(dir.join(name), input(format)).unwrap();
            for (mode, m) in [(ImportMode::FastLoad, "fast"), (ImportMode::Transactional, "tx")] {
                let what = format!("{name}_{m}");
                let graph = new_graph(&what).await;
                let mut req = match format {
                    Format::Csv => ImportRequest::csv(&graph, &dir, vec![InputFile::new(name)], Vec::new(), &what),
                    _ => ImportRequest::new(format, ImportTarget::Graph(graph.clone()), &dir, name, &what),
                };
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                let n = s.import(req).await.unwrap();
                assert_eq!((n.nodes, n.invalid), (4, 2), "{what}");
                assert_eq!(stored(&graph).await, want, "{what}");
            }
        }
        s.export(ExportScope::Graph("/public/inserted".into()), Format::Dump, &dir, &["dump"])
            .await
            .unwrap();
        let graph = new_graph("again").await;
        let to = ImportTarget::Graph(graph.clone());
        let n = s.import(ImportRequest::new(Format::Dump, to, &dir, "dump", "again")).await.unwrap();
        assert_eq!((n.nodes, n.invalid), (4, 0));
        assert_eq!(stored(&graph).await, want);
    }
}

lpg_test! {
    /// A fixed length far above the memory cap fails the import with a
    /// memory error, and nothing is stored.
    async fn an_import_of_a_huge_fixed_length_fails_within_the_cap(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g {(:P {c CHAR(4000000000)})}").await;
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("n.csv"), ":ID,c:string,:LABEL\n1,a,P\n").unwrap();
        for (mode, name) in [(ImportMode::FastLoad, "fast"), (ImportMode::Transactional, "tx")] {
            let nodes = vec![InputFile::new("n.csv")];
            let mut req = ImportRequest::csv("/public/g", &dir, nodes, Vec::new(), name);
            req.mode = mode;
            let e = s.import(req).await.unwrap_err();
            assert!(["51N72", "51N73"].contains(&e.code()), "{mode:?}: {e}");
            assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 0, "{mode:?}");
        }
    }
}
