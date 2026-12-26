//! Records and unions as values: rmp #559 and #566.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

lpg_test! {
    /// rmp #559: constructors, fields, equality and types of records.
    async fn records(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1, city: 'L'}), (:P {x: 2, city: 'L'}), (:P {x: 3, city: 'M'})").await;
        check(&s, &[
            ("RETURN {a: 1, b: {c: 2}}.b.c, {a: 1}.z, RECORD {a: 1}.a", "2, NULL, 1"),
            ("RETURN {a: 1, b: 2} = {b: 2, a: 1}, {a: 1} = {a: 1E0}, {a: 1} = {a: 2}, {a: NULL} = {a: NULL}, {a: 1, b: NULL} = {a: 2, b: 3}", "TRUE, TRUE, FALSE, NULL, FALSE"),
            ("RETURN {}, {a: []}, {a: {}}", "RECORD {}, RECORD {a: []}, RECORD {a: RECORD {}}"),
            ("RETURN {a: 1, a: 2}", "!42000"),
            ("RETURN {a: 1} = {b: 1}", "!22G0U"),
            ("LET r = {a: 1}, q = {b: 1} RETURN r = q, r <> q", "FALSE, TRUE"),
            ("RETURN {`a b`: 1, `é`: 2}.`a b`", "1"),
            ("LET r = NULL RETURN r.a", "NULL"),
            ("LET r = {a: 1} RETURN r.a.b", "!22G03<22N27"),
            // Types.
            ("RETURN {a: 1} IS TYPED RECORD {a INT}, {a: 1, b: 2} IS TYPED RECORD {a INT}, {a: 1, b: 2} IS TYPED RECORD, {a: 1} IS TYPED ANY RECORD", "TRUE, FALSE, TRUE, TRUE"),
            ("RETURN {a: 1, b: 'x'} IS TYPED {b :: STRING, a INT}, {a: 'x'} IS TYPED {a INT}, {} IS TYPED RECORD {}, {a: 1} IS TYPED RECORD {}", "TRUE, FALSE, TRUE, FALSE"),
            ("RETURN {a: {b: 1}} IS TYPED RECORD {a RECORD {b INT}}, {a: {b: 'x'}} IS TYPED RECORD {a RECORD {b INT}}, {a: NULL} IS TYPED RECORD {a INT NOT NULL}", "TRUE, FALSE, FALSE"),
            ("RETURN {a: [{b: 1}, {b: 2}]} IS TYPED RECORD {a LIST<RECORD {b INT}>}, [{b: 1}, 2] IS TYPED LIST<RECORD {b INT}>", "TRUE, FALSE"),
            ("RETURN 1 IS TYPED RECORD, [1] IS TYPED RECORD, NULL IS TYPED RECORD {a INT}", "FALSE, FALSE, TRUE"),
            ("RETURN {a: 1} IS TYPED RECORD {a INT, a INT}", "!42000"),
            // In lists, and through the operators that keep rows.
            ("LET l = [{a: 1, b: [1, {c: 2}]}, {a: 3}] FOR r IN l RETURN r.a, r.b", "1, [1, RECORD {c: 2}]; 3, NULL"),
            ("RETURN [{a: 1, b: 2}] = [{b: 2, a: 1}], [{a: 1}] || [{b: 2}]", "TRUE, [RECORD {a: 1}, RECORD {b: 2}]"),
            ("FOR r IN [{a: 1, b: 2}, {b: 2, a: 1}, {a: 1}, {a: 1E0}, {a: NULL}, {a: NULL}] RETURN COUNT(DISTINCT r)", "3"),
            ("FOR r IN [{a: 1, b: 2}, {b: 2, a: 1}, {a: 1}, {a: 1E0}, {a: NULL}, {a: NULL}] RETURN DISTINCT r NEXT RETURN COUNT(*)", "3"),
            ("FOR r IN [{a: 1, b: 2}, {b: 2, a: 1}, {a: 1}] RETURN r, COUNT(*) AS k GROUP BY r NEXT RETURN k ORDER BY k", "1; 2"),
            // By the number of fields, their names, then their values.
            ("FOR r IN [{b: 1}, {a: 2}, {a: 1, b: 0}, {a: 1}, {}, {a: NULL}] RETURN r ORDER BY r", "RECORD {}; RECORD {a: 1}; RECORD {a: 2}; RECORD {a: NULL}; RECORD {b: 1}; RECORD {a: 1, b: 0}"),
            ("FOR r IN [[{a: 2}], [{a: 1}, 1], [{a: 1}]] RETURN r ORDER BY r DESC", "[RECORD {a: 2}]; [RECORD {a: 1}, 1]; [RECORD {a: 1}]"),
            ("MATCH (p:P) RETURN {c: p.city} AS r, SUM(p.x) AS s GROUP BY r ORDER BY s", "RECORD {c: 'L'}, 3; RECORD {c: 'M'}, 3"),
            ("MATCH (p:P) RETURN COLLECT_LIST({x: p.x}) AS l NEXT FOR r IN l RETURN SUM(r.x)", "6"),
            ("MATCH (p:P) LET r = {x: p.x, d: {y: p.x * 2}} FILTER r.d.y > 2 RETURN r.x ORDER BY r.x", "2; 3"),
            ("MATCH (p:P) ORDER BY {k: -p.x} LIMIT 1 RETURN p.x", "3"),
            // Not a value of a property (IV011).
            ("INSERT (:P {x: {a: 1}})", "!22G03<22N27"),
            ("INSERT (:P {x: [{a: 1}]})", "!22G03<22N27"),
            ("MATCH (p:P) SET p.x = {a: 1}", "!22G03<22N27"),
            // As the properties of an element.
            ("INSERT (n:Q) SET n = {a: 1, b: 'x'} RETURN n.a, n.b", "1, 'x'"),
        ]).await;
        let mut p = param("r", Value::Record([("a".into(), Value::Int(1)), ("b".into(), string("x"))].into()));
        p.insert("t".into(), Value::Record([("month".into(), Value::Int(2)), ("year".into(), Value::Int(2024)), ("day".into(), Value::Int(29))].into()));
        check_with(&s, &p, &[
            ("RETURN $r.a, $r.b, $r.z, $r = {b: 'x', a: 1}", "1, 'x', NULL, TRUE"),
            ("RETURN $r IS TYPED RECORD {a INT, b STRING}, $r = {a: 1}", "TRUE, FALSE"),
            (r#"RETURN DATE({"year": 2024, "month": 2, "day": 29}) = DATE('2024-02-29')"#, "TRUE"),
            // YEAR is a reserved word.
            ("RETURN DATE({year: 2024})", "!42001<42I06"),
            // GQL.g4 `dateFunctionParameters`: a literal or a record constructor.
            ("RETURN DATE($t)", "!42001<42I06"),
        ]).await;
    }
}

lpg_test! {
    /// rmp #559: a record literal is an argument of a procedure.
    async fn a_record_configures_a_procedure(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (a:A)-[:R]->(b:A)-[:R]->(c:A), (a)-[:R]->(c)").await;
        let config = Value::Record([("maxIterations".into(), Value::Int(5))].into());
        let call = "CALL gds.pageRank.stream(CONF) YIELD nodeId, score RETURN nodeId, score ORDER BY nodeId";
        let given = rows_with(&s, &call.replace("CONF", "$c"), param("c", config)).await.unwrap();
        assert_eq!(given.len(), 3);
        assert_eq!(rows(&s, &call.replace("CONF", "{maxIterations: 5}")).await, given);
    }
}

lpg_test! {
    /// rmp #566: `IS TYPED` over unions, paths and property values.
    async fn unions_and_paths(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:A {k: 1})-[:R]->(:B)").await;
        check(&s, &[
            ("RETURN 1 IS TYPED INT | STRING, 'a' IS TYPED INT | STRING, TRUE IS TYPED INT | STRING, 1E0 IS TYPED INT | STRING", "TRUE, TRUE, FALSE, FALSE"),
            ("RETURN 1 IS TYPED ANY<INT | STRING>, 1 IS TYPED ANY VALUE<INT | STRING>, TRUE IS TYPED ANY VALUE<INT | STRING>", "TRUE, TRUE, FALSE"),
            ("RETURN 'a' IS TYPED ANY, {a: 1} IS TYPED ANY VALUE, [1] IS TYPED ANY, NULL IS TYPED ANY, NULL IS TYPED ANY NOT NULL", "TRUE, TRUE, TRUE, TRUE, FALSE"),
            ("RETURN 1 IS TYPED ANY PROPERTY VALUE, {a: 1} IS TYPED PROPERTY VALUE, [1, 2] IS TYPED PROPERTY VALUE, [1, {a: 1}] IS TYPED PROPERTY VALUE", "TRUE, FALSE, TRUE, FALSE"),
            ("RETURN X'00' IS TYPED PROPERTY VALUE, DATE '2024-01-01' IS TYPED PROPERTY VALUE, 1.5M IS TYPED PROPERTY VALUE", "TRUE, TRUE, TRUE"),
            ("RETURN NULL IS TYPED INT | STRING, NULL IS TYPED INT NOT NULL | STRING NOT NULL, NULL IS TYPED INT NOT NULL | STRING", "TRUE, FALSE, TRUE"),
            ("MATCH p = (a:A)-[]->(b) RETURN p IS TYPED PATH, a IS TYPED PATH, [a] IS TYPED PATH, p IS TYPED ANY, p IS TYPED PROPERTY VALUE, p IS TYPED PATH | INT, a IS TYPED PATH | NODE", "TRUE, FALSE, FALSE, TRUE, FALSE, TRUE, TRUE"),
            ("RETURN [1, 'a'] IS TYPED LIST<INT | STRING>, [1, TRUE] IS TYPED LIST<INT | STRING>, {a: 1} IS TYPED RECORD {a INT | STRING}", "TRUE, FALSE, TRUE"),
            ("RETURN [1, 2] IS TYPED LIST<INT> | LIST<STRING>, [1, 'a'] IS TYPED LIST<INT> | LIST<STRING>", "TRUE, FALSE"),
            ("LET VALUE x :: INT | STRING(2) = 'ab  ' RETURN x", "'ab'"),
            ("LET VALUE x :: INT | STRING = TRUE RETURN x", "!22G03"),
            // The types in either order, and what one contains.
            ("RETURN 1 IS TYPED STRING | INT, 1 IS TYPED INT | INT, 1 IS TYPED INT | (STRING | BOOL)", "!42001<42I06"),
            ("RETURN 1 IS TYPED STRING | INT, 1 IS TYPED INT | INT, 1 IS TYPED INT | ANY<STRING | BOOL>", "TRUE, TRUE, TRUE"),
            ("RETURN CAST('1' AS STRING | INT), CAST(1 AS BOOL | STRING), CAST(NULL AS INT | STRING)", "'1', '1', NULL"),
        ]).await;
    }
}
