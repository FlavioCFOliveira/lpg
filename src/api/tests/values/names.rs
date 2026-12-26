//! Long identifiers (GB01): rmp #545.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{ExportScope, Format};

lpg_test! {
    /// A name of up to 16 383 characters is a variable, a label, an edge
    /// type, a property, a graph, a graph type and a schema, and names that
    /// share a long prefix stay apart, also after a reopen and in an export.
    async fn names_of_every_length(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let lengths = [128, 129, 988, 989, 990, 1_014, 1_015, 1_024, 4_096, 16_383];
        let name = |n: usize, last: char| format!("{}{last}", "n".repeat(n - 1));
        for n in lengths {
            let (a, b) = (name(n, 'a'), name(n, 'b'));
            assert_eq!(rows(&s, &format!("LET {a} = 1 RETURN {a}")).await, [[Value::Int(1)]]);
            for (x, v) in [(&a, 1), (&b, 2)] {
                rows(&s, &format!("INSERT (:{x} {{{x}: {v}}})-[:{x} {{{x}: {v}}}]->(:{x}&Z)")).await;
                rows(&s, &format!("CREATE SCHEMA /{x}")).await;
                rows(&s, &format!("CREATE GRAPH /{x}/{x} ANY")).await;
                rows(&s, &format!("CREATE GRAPH TYPE /{x}/t{x} {{(:{x} {{{x} INT}})}}")).await;
                rows(&s, &format!("USE /{x}/{x} INSERT (:{x} {{{x}: {v}}})")).await;
            }
        }
        let location = db.inner.location.clone();
        for reopened in [false, true] {
            let db = if reopened { ctx.open_database(&location).await } else { db.clone() };
            let s = session(&db, OWNER).await;
            for n in lengths {
                for (x, v) in [(name(n, 'a'), 1), (name(n, 'b'), 2)] {
                    let what = format!("{n}, reopened {reopened}");
                    let q = format!("MATCH (m:{x} {{{x}: {v}}})-[e:{x}]->(o:{x}&Z) RETURN e.{x} AS v");
                    assert_eq!(rows(&s, &q).await, [[Value::Int(v)]], "{what}");
                    let q = format!("USE /{x}/{x} MATCH (m:{x}) RETURN m.{x} AS v");
                    assert_eq!(rows(&s, &q).await, [[Value::Int(v)]], "{what}");
                    let q = format!("MATCH (m:{x}) WHERE NOT m IS LABELED Z RETURN COUNT(*) AS c");
 assert_eq!(int(&s, &q).await, 1, "{what}");
                }
            }
            if reopened {
                for n in lengths {
                    let (a, b) = (name(n, 'a'), name(n, 'b'));
                    rows(&s, &format!("DROP GRAPH TYPE /{a}/t{a}")).await;
                    rows(&s, &format!("DROP GRAPH /{a}/{a}")).await;
                    rows(&s, &format!("DROP SCHEMA /{a}")).await;
                    assert_eq!(error(&s, &format!("USE /{a}/{a} MATCH (n) RETURN n")).await.code(), "42002");
                    assert_eq!(int(&s, &format!("USE /{b}/{b} MATCH (n) RETURN COUNT(*) AS c")).await, 1);
                }
                let problems = db.check_integrity().await.unwrap().problems;
                assert!(problems.is_empty(), "{problems:?}");
            }
            drop(s);
            if !reopened {
                db.close().await.unwrap();
            }
        }
    }
}

lpg_test! {
    /// A label of 16 383 characters leaves in an export.
    async fn a_long_name_is_exported(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let label = "é".repeat(16_383);
        rows(&s, &format!("INSERT (:`{label}` {{`{label}`: 1}})")).await;
        let dir = ctx.temp_dir().join("out");
        std::fs::create_dir(&dir).unwrap();
        let scope = ExportScope::Graph("/public/lpg".into());
        s.export(scope, Format::JsonLines, &dir, &["out"]).await.unwrap();
        let text = std::fs::read_to_string(dir.join("out")).unwrap();
        assert_eq!(text.matches(&label).count(), 2);
    }
}
