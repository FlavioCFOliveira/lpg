//! What the predicates of elements and the type tests ask the authoriser
//! (rmp #546, #555; FR-AUTH-001): an element that comes in a parameter tells
//! its labels, its properties and its ends only to a principal that may read
//! its graph.

use super::*;
use crate::test_support::graph_dir;

const P: &str = "p";
const G: &str = "/public/lpg";

#[test]
fn a_predicate_of_an_element_asks_read() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let db = create(d.path(), &auth).await;
        let owner = session(&db, OWNER).await;
        let p = session(&db, P).await;
        rows(&owner, "INSERT (:P {v: 1})-[:R]->(:P {v: 2})").await;
        let found = rows(&owner, "MATCH (a:P)-[e]->(b) RETURN a, e, b").await;
        let given = || -> Parameters {
            ["a", "e", "b"]
                .into_iter()
                .zip(&found[0])
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect()
        };
        // Every test names its elements by variables.
        let lets = "a = $a, e = $e, b = $b";
        let on = |action| (action, Object::Catalog(G.into()));
        let mut wrong = Vec::new();
        for (test, want) in [
            ("a IS LABELED P", true),
            ("CASE a WHEN IS LABELED P THEN TRUE ELSE FALSE END", true),
            ("a IS TYPED (:P)", true),
            ("a IS TYPED (:P {v STRING})", false),
            ("e IS TYPED (:P)-[:R]->(:P)", true),
            ("PROPERTY_EXISTS(a, v)", true),
            ("a IS SOURCE OF e", true),
            ("b IS SOURCE OF e", false),
            ("b IS DESTINATION OF e", true),
            ("e IS DIRECTED", true),
        ] {
            let gql = format!("LET {lets} INSERT (:X) RETURN {test} AS x");
            auth.allow_only(&[on(Action::Create), on(Action::Read)]);
            match rows_with(&p, &gql, given()).await {
                Ok(r) if r == [[Value::Bool(want)]] => {}
                other => wrong.push(format!("{test}: {other:?}")),
            }
            auth.allow_only(&[on(Action::Create)]);
            match rows_with(&p, &gql, given()).await {
                Err(e) if e.code() == "42NFF" => {}
                other => wrong.push(format!("{test}, without READ: {other:?}")),
            }
        }
        // The rest of the statement asks no READ.
        let gql = format!("LET {lets} INSERT (:X) RETURN TRUE AS x");
        assert_eq!(
            rows_with(&p, &gql, given()).await.unwrap(),
            [[Value::Bool(true)]]
        );
        assert!(wrong.is_empty(), "{wrong:#?}");
        db.close().await.unwrap();
    });
}
