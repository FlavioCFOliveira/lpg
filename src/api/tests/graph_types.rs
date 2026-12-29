//! Closed graph types with implied labels and with types that share labels,
//! and a uniqueness constraint over numbers of several types (rmp #575, #576,
//! #592), as the acceptance criteria state them. The seeded comparison with a
//! model is in `src/ops/bulk/tests/keyed_types.rs`.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{ConstraintKind, Entity};

/// `ok`, or the GQLSTATUS of the failure of `gql`.
async fn status(s: &Session, gql: &str) -> String {
    match rows_with(s, gql, Parameters::new()).await {
        Ok(_) => "ok".into(),
        Err(e) => e.code().to_string(),
    }
}

lpg_test! {
    /// rmp #575: a node has the key labels of a type, and the implied ones or
    /// not; two edge types of one label join different node types.
    async fn a_node_needs_the_key_labels_of_its_type(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH TYPE /public/t AS {NODE TYPE P (:Person => :Employee {name STRING}), \
                  NODE TYPE T (:Town), (P)-[:KNOWS]->(P), (P)-[:KNOWS]->(T)}").await;
        rows(&s, "CREATE GRAPH /public/g TYPED /public/t").await;
        for (elements, want) in [
            ("(:Person&Employee {name: 'a'})", "ok"),
            ("(:Person)", "ok"),
            ("(:Employee)", "G2000"),
            ("(:Person&Other)", "G2000"),
            ("(:Person)-[:KNOWS]->(:Person&Employee)", "ok"),
            ("(:Person)-[:KNOWS]->(:Town)", "ok"),
            ("(:Town)-[:KNOWS]->(:Person)", "G2000"),
            ("(:Town)-[:KNOWS]->(:Town)", "G2000"),
        ] {
            let q = format!("USE /public/g INSERT {elements}");
            assert_eq!(status(&s, &q).await, want, "{elements}");
        }
    }
}

lpg_test! {
    /// rmp #578: an undirected edge is of no directed edge type, nor the
    /// reverse; the ends of an undirected edge type have no order.
    async fn an_edge_needs_a_type_of_its_kind(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH TYPE /public/t AS {(:P), (:Q), (:P)-[:D]->(:Q), (:P)~[:U]~(:Q)}").await;
        rows(&s, "CREATE GRAPH /public/g TYPED /public/t").await;
        for (elements, want) in [
            ("(:P)-[:D]->(:Q)", "ok"),
            ("(:Q)-[:D]->(:P)", "G2000"),
            ("(:P)~[:D]~(:Q)", "G2000"),
            ("(:P)~[:U]~(:Q)", "ok"),
            ("(:Q)~[:U]~(:P)", "ok"),
            ("(:P)-[:U]->(:Q)", "G2000"),
            ("(:P)<-[:U]-(:Q)", "G2000"),
        ] {
            let q = format!("USE /public/g INSERT {elements}");
            assert_eq!(status(&s, &q).await, want, "{elements}");
        }
        let q = "USE /public/g MATCH -[e]- RETURN e IS DIRECTED AS d, COUNT(*) AS n GROUP BY d ORDER BY d";
        // Each directed edge is matched from both ends, as is each undirected one.
        let want = [[Value::Bool(false), Value::Int(4)], [Value::Bool(true), Value::Int(2)]];
        assert_eq!(rows(&s, q).await, want);
    }
}

lpg_test! {
    /// rmp #576: a node is of one of the types that share its label. One
    /// statement may move it from one to the other; one that ends in neither
    /// fails and changes nothing.
    async fn a_node_moves_between_the_types_of_its_label(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH TYPE /public/t AS {(:P {name STRING}), (:P {age INT}), \
                  (:A {c STRING}), (:B {c INT})}").await;
        rows(&s, "CREATE GRAPH /public/g TYPED /public/t").await;
        for (gql, want) in [
            ("INSERT (:P {name: 'a'})", "ok"),
            ("INSERT (:P {age: 1})", "ok"),
            ("INSERT (:P {name: 1})", "G2000"),
            ("INSERT (:P {name: 'a', age: 1})", "G2000"),
            ("INSERT (:A {c: 'c'}), (:B {c: 1})", "ok"),
            ("INSERT (:A {c: 1})", "G2000"),
            ("INSERT (:B {c: 'c'})", "G2000"),
            ("MATCH (n:P) WHERE n.name = 'a' SET n.age = 2", "G2000"),
        ] {
            assert_eq!(status(&s, &format!("USE /public/g {gql}")).await, want, "{gql}");
        }
        let read = "USE /public/g MATCH (n:P) RETURN n.name AS name, n.age AS age ORDER BY age";
        let (a, null) = (Value::string("a"), Value::Null);
        assert_eq!(rows(&s, read).await, [[null.clone(), Value::Int(1)], [a, null.clone()]]);
        let moved = "USE /public/g MATCH (n:P) WHERE n.name = 'a' SET n.name = NULL, n.age = 2";
        rows(&s, moved).await;
        let want = [[null.clone(), Value::Int(1)], [null, Value::Int(2)]];
        assert_eq!(rows(&s, read).await, want);
    }
}

lpg_test! {
    /// rmp #592: a uniqueness constraint takes equal numbers of different types
    /// for one value.
    async fn equal_numbers_of_two_types_are_not_unique(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        s.create_constraint("/public/lpg", ConstraintKind::Unique, Entity::Node, "N", &["v"])
            .await
            .unwrap();
        for (v, want) in [
            ("1", "ok"),
            ("1.0M", "22N79"),
            ("CAST(1 AS UINT256)", "22N79"),
            ("CAST(1 AS FLOAT128)", "22N79"),
            ("1.5M", "ok"),
            ("1.5e0", "22N79"),
            ("18446744073709551616", "ok"),
            ("18446744073709551616.0M", "22N79"),
        ] {
            assert_eq!(status(&s, &format!("INSERT (:N {{v: {v}}})")).await, want, "{v}");
        }
    }
}

lpg_test! {
    /// rmp #575, IV003: the definition that `show_catalog` gives for a graph
    /// type of each form re-creates it, and is the same for the new one.
    async fn the_listed_definition_recreates_each_graph_type(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let listed = "CALL show_catalog() YIELD name, type, definition \
                      RETURN name, definition ORDER BY name";
        for (what, ty, data) in crate::ops::bulk::tests::graph_types::TYPES {
            rows(&s, &format!("CREATE GRAPH TYPE /public/t {{{ty}}}")).await;
            rows(&s, &format!("CREATE GRAPH /public/g {{{ty}}}")).await;
            let before = rows(&s, listed).await;
            let of = |name: &str| match before.iter().find(|r| r[0] == string(name)) {
                Some(r) => r[1].clone(),
                None => panic!("{name}: {before:?}"),
            };
            assert_eq!(of("/public/g"), Value::Null);
            let Value::String(text) = of("/public/t") else { panic!("{what}: no text") };
            assert_eq!(of("/public/$graph type of g"), string(&text), "{what}");
            rows(&s, "DROP GRAPH /public/g").await;
            rows(&s, "DROP GRAPH TYPE /public/t").await;
            rows(&s, &format!("CREATE GRAPH TYPE /public/t {text}")).await;
            rows(&s, &format!("CREATE GRAPH /public/g {text}")).await;
            assert_eq!(rows(&s, listed).await, before, "{what}: {text}");
            rows(&s, &format!("USE /public/g INSERT {data}")).await;
            rows(&s, "DROP GRAPH /public/g").await;
            rows(&s, "DROP GRAPH TYPE /public/t").await;
        }
    }
}
