//! Order comparisons through the public API (rmp #474): the rows that a
//! `WHERE` keeps are those of Neo4j 2026.09.0, with an index and without.
//! One differs: `NOT a > b` of equal points is NULL here, as `a > b` is.
//! Neo4j answers TRUE, but NULL when `a > b` is computed before the `NOT`.

use super::*;
use crate::storage::page::PAGE_SIZE;
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::values::point;
use crate::test_support::lpg_test;
use crate::types::Srid;
use crate::{Entity, IndexKind};

lpg_test! {
    async fn points_compare_as_in_neo4j(ctx) {
        // The statements and the index builds need 86 to 90 pages: 86 fail with
        // 51N72, 90 pass (measured on x86-64 on 2026-12-26, the same before
        // and after sprint 14).
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::CapBelow(90 * PAGE_SIZE as u64));
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let mut both = param("p", point(Srid::Cartesian2D, &[1.0, 2.0]));
        both.insert("q".into(), point(Srid::Cartesian2D, &[1.0, 3.0]));
        let insert = "INSERT (a:P {uid: 0, pt: $p}), (b:P {uid: 1, pt: $q}), (:P {uid: 2}), \
                      (a)-[:R]->(b)";
        rows_with(&s, insert, both).await.unwrap();
        let at = param("p", point(Srid::Cartesian2D, &[1.0, 2.0]));
        for index in [None, Some(IndexKind::Range), Some(IndexKind::SingleProperty)] {
            if let Some(kind) = index {
                let id = s.create_index("/public/lpg", kind, Entity::Node, "P", &["pt"]).await;
                db.engine_handle().wait_index(id.unwrap()).unwrap();
            }
            for (text, want) in [
                ("MATCH (n:P) WHERE n.pt >= $p RETURN n.uid AS i ORDER BY i", &[0][..]),
                ("MATCH (n:P) WHERE n.pt <= $p RETURN n.uid AS i ORDER BY i", &[0]),
                ("MATCH (n:P) WHERE n.pt < $p OR n.pt > $p RETURN n.uid AS i ORDER BY i", &[]),
                ("MATCH (n:P) WHERE NOT n.pt > $p RETURN n.uid AS i ORDER BY i", &[]),
                ("MATCH (n:P) WHERE n.pt >= n.pt RETURN n.uid AS i ORDER BY i", &[0, 1]),
            ] {
                let got = rows_with(&s, text, at.clone()).await.unwrap();
                let want: Vec<Vec<Value>> = want.iter().map(|i| vec![Value::Int(*i)]).collect();
                assert_eq!(got, want, "{index:?}: {text}");
            }
        }
        drop(s);
        db.close().await.unwrap();
    }
}
