//! What lpg does where ISO/IEC 39075 leaves the choice to the
//! implementation (rmp #595): the cases behind `docs/gql-conformance.md`
//! that no other test holds. Each case stands under the codes of its items.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

lpg_test! {
    /// Texts, names and character strings.
    async fn texts_names_and_strings(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            // IV001: any Unicode scalar value.
            ("RETURN 'λ\u{1F600}\u{10FFFF}' = 'λ\u{1F600}\u{10FFFF}' AS x", "TRUE"),
            // IA019: a bidirectional control character is one of the string.
            ("RETURN CHAR_LENGTH('a\u{202E}\u{2066}b') AS x", "4"),
            // IA020: a private-use character only in a delimited identifier.
            ("RETURN 1 AS \"\u{E000}\" NEXT RETURN 2 AS x", "2"),
            ("INSERT (:\"\u{E000}\") ;; MATCH (n:\"\u{E000}\") RETURN COUNT(*)", "1"),
            ("LET \u{E000} = 1 RETURN 1 AS x", "!42001<42I06"),
            // IE003: `Pc` starts an identifier, a digit does not.
            ("LET _a\u{203F}1 = 1 RETURN _a\u{203F}1 AS x", "1"),
            // IW023: neither folded nor trimmed.
            ("LET ab = 1, AB = 2 RETURN ab, AB", "1, 2"),
            (
                "INSERT (:P {ab: 1, AB: 2, \" ab\": 3}) ;; MATCH (p:P) RETURN p.\"ab\", p.AB, p.\" ab\"",
                "1, 2, 3",
            ),
            // IW014: Latin a and Cyrillic a are two names.
            ("LET a = 1, \u{430} = 2 RETURN a, \u{430}", "1, 2"),
            // IA003 and IW017: no implicit normalisation, also over `||`.
            ("RETURN 'e\u{301}' = '\u{E9}', CHAR_LENGTH('e' || '\u{301}'), NORMALIZE('e' || '\u{301}') = '\u{E9}'", "FALSE, 2, TRUE"),
            // IA015 and IA016.
            ("RETURN 'a' = 'a ', X'01' = X'0100'", "FALSE, FALSE"),
            // ID022: the order of the code points.
            ("FOR x IN ['b', 'a', 'B', '\u{E9}', 'z', '\u{1F600}', '\u{FFFD}'] RETURN x ORDER BY x", "'B'; 'a'; 'b'; 'z'; '\u{E9}'; '\u{FFFD}'; '\u{1F600}'"),
            // IL009: as long as the operands together.
            ("RETURN CHAR_LENGTH('abc' || 'de'), BYTE_LENGTH(X'0102' || X'03')", "5, 3"),
            // ID068.
            ("LET a = CHAR_LENGTH('ab'), b = OCTET_LENGTH('ab') RETURN a IS TYPED INT64, b IS TYPED INT64", "TRUE, TRUE"),
        ]).await;
        // IL010: no limit on the digits of an approximate literal.
        let digits = format!("RETURN 0.{}1E0 = 0E0 AS x", "0".repeat(400));
        check(&s, &[(&digits, "TRUE")]).await;
        // IA023: U+000D ends a comment, but only U+000A counts a line.
        let e = error(&s, "RETURN 1 // x\r\n + missing").await;
        assert_eq!(e.position().map(|p| p.line), Some(2), "{e}");
        let e = error(&s, "RETURN 1 // x\r + missing").await;
        assert_eq!(e.position().map(|p| p.line), Some(1), "{e}");
        // IE005: the place of a syntax error.
        let e = error(&s, "RETURN 1 +").await;
        assert_eq!((e.code(), e.position().is_some()), ("42001", true), "{e}");
    }
}

lpg_test! {
    /// Numbers, durations and what holds them.
    async fn numbers_and_times(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            // IA004 and IA006: to nearest, ties to even.
            ("RETURN 9007199254740993E0 = 9007199254740992E0, 9007199254740995E0 = 9007199254740996E0", "TRUE, TRUE"),
            // IA005 and IA021: half away from zero for decimals, ties to even for floats.
            ("LET VALUE a :: DECIMAL(3, 1) = 1.25, VALUE b :: DECIMAL(3, 1) = -1.25, VALUE c :: FLOAT32 = 16777217E0 RETURN a, b, c = 16777216", "1.3, -1.3, TRUE"),
            ("LET VALUE a :: DECIMAL(3, 1) = 123.4 RETURN a", "!22003"),
            ("LET VALUE a :: FLOAT16 = 1E9 RETURN a", "!22003"),
            ("LET VALUE a :: INT8 = 128 RETURN a", "!22G03"),
            // IA010.
            ("RETURN 9223372036854775807 + 1", "!22003"),
            ("RETURN CAST('-9223372036854775808' AS INT64) / -1", "!22003"),
            // IA011 and ID067.
            ("RETURN 7 / 2, -7 / 2, 1.0 / 3, -2.0 / 3", "3, -3, 0.3333333, -0.6666667"),
            // IA025.
            ("RETURN 1E0 / 0, 0E0 / 0", "Infinity, NaN"),
            // IA026: no leap second.
            ("RETURN TIMESTAMP '2016-12-31T23:59:60'", "!22007"),
            // IL024: nine digits.
            ("RETURN TIME '10:00:00.123456789', DURATION 'PT0.123456789S'", "10:00:00.123456789, PT0.123456789S"),
            // ID034 and ID079.
            ("RETURN 1.5 IS TYPED DECIMAL(2, 1), 1.5 IS TYPED DECIMAL, 15M IS TYPED DECIMAL", "TRUE, FALSE, TRUE"),
            ("RETURN 1.5E0 IS TYPED FLOAT64, 1.5 IS TYPED FLOAT64", "TRUE, FALSE"),
            // ID063 to ID066 and ID074.
            ("LET a = 1 + 1E0, b = 1 + 1, c = 1 + 1.5 RETURN a IS TYPED FLOAT64, b IS TYPED INT64, c IS TYPED DECIMAL(2, 1)", "TRUE, TRUE, TRUE"),
            ("RETURN 1.25 + 1.5, 1.25 * 1.5", "2.75, 1.875"),
            // ID059, ID095, ID096, ID097 and ID098.
            ("FOR x IN [1, 2] RETURN COUNT(x), SUM(x), AVG(x), STDDEV_POP(x)", "2, 3, 1.5, 0.5"),
            ("FOR x IN [9223372036854775807, 1] RETURN SUM(x) IS TYPED FLOAT64", "TRUE"),
            ("FOR x IN [1.5, 2.5] RETURN SUM(x), AVG(x)", "4.0, 2.0000000"),
            // ID069 and ID099.
            ("RETURN SIN(0), POWER(2, 3), LN(1), LOG10(100)", "0.0, 8.0, 0.0, 2.0"),
            ("FOR x IN [1, 2] RETURN PERCENTILE_CONT(x, 0.5), PERCENTILE_DISC(x, 0.5)", "1.5, 1"),
            // ID062.
            ("FOR x IN [1, 2] RETURN x LIMIT 9223372036854775808", "!22003"),
            // UV014: durations are subtracted component by component, with no
            // start datetime.
            ("RETURN DURATION 'P1M' - DURATION 'P30D' = DURATION 'P1M-30D'", "TRUE"),
        ]).await;
    }
}

lpg_test! {
    /// Types, constructed values and comparisons.
    async fn types_and_constructed_values(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            // IV002 and IV010.
            ("RETURN 1 = 'a', 1 < 'a', 1 = 1.0", "FALSE, NULL, TRUE"),
            // IS001.
            ("FOR x IN [NULL, 1, 'a'] RETURN x ORDER BY x", "'a'; 1; NULL"),
            ("FOR x IN [NULL, 1, 'a'] RETURN x ORDER BY x DESC", "NULL; 1; 'a'"),
            // IA014 and ID085.
            ("RETURN NULL, NULL IS TYPED NULL", "NULL, TRUE"),
            // ID004.
            ("RETURN [], [] IS TYPED LIST<ANY>, [] IS TYPED LIST<INT>", "[], TRUE, TRUE"),
            // ID070.
            ("LET c = CARDINALITY([1, 2]) RETURN c IS TYPED INT64, SIZE([1, 2])", "TRUE, 2"),
            // IV012 and IV014.
            ("RETURN 1 IS TYPED ANY, [1] IS TYPED ANY, {a: 1} IS TYPED ANY, NULL IS TYPED ANY", "TRUE, TRUE, TRUE, TRUE"),
            // IV011: a record is no property, nor a list of two types.
            ("INSERT (:P {x: {a: 1}})", "!22G03<22N27"),
            ("INSERT (:P {x: [1, NULL]})", "!22G03<22N27"),
            ("INSERT (:P {x: [1, 2]}) ;; MATCH (p:P) RETURN p.x", "[1, 2]"),
            // IW018: a site adjusts a value and casts none.
            ("LET VALUE x :: INT = '1' RETURN x", "!22G03"),
            ("RETURN CAST('1' AS INT)", "1"),
            // IW022: null removes the property.
            ("INSERT (:P {x: 1}) ;; MATCH (p:P) SET p.x = NULL ;; MATCH (p:P) RETURN PROPERTY_EXISTS(p, x)", "FALSE"),
            // ID057 and ID058.
            ("FOR x IN ['a'] WITH ORDINALITY i RETURN i, i IS TYPED INT64", "1, TRUE"),
            ("FOR x IN ['a'] WITH OFFSET i RETURN i, i IS TYPED INT64", "0, TRUE"),
        ]).await;
    }
}

lpg_test! {
    /// Patterns, writes, and what the standard leaves dependent on the
    /// implementation.
    async fn patterns_writes_and_evaluation(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            // IA017 and UV009: a condition, never an arbitrary value.
            ("INSERT (:P) ;; MATCH (p:P) SET p.x = 1, p.x = 2", "!22G0M"),
            // IL001: a node may have no label; an edge has one.
            ("INSERT () ;; MATCH (n) RETURN COUNT(*)", "1"),
            ("INSERT ()-[:A&B]->()", "!42007"),
            // ID086: one edge is not matched twice.
            ("INSERT (:P)-[:R]->(:P) ;; MATCH (a)-[e]->(b), (c)-[f]->(d) RETURN COUNT(*)", "0"),
            ("INSERT (:P)-[:R]->(:P) ;; MATCH REPEATABLE ELEMENTS (a)-[e]->(b), (c)-[f]->(d) RETURN COUNT(*)", "1"),
            // IW011 and IW012: the open node and edge types.
            ("INSERT (:P)-[:R]->(:Q) ;; MATCH (a)-[e]->() RETURN a IS TYPED NODE, e IS TYPED EDGE", "TRUE, TRUE"),
            // ID005: the elements of a path in order.
            ("INSERT (:P)-[:R]->(:Q) ;; MATCH p = (a)-[e]->(b) RETURN ELEMENTS(p) = [a, e, b]", "TRUE"),
            // ID076, UV001 and UV004: the identifier as a string, the same
            // each time.
            ("INSERT (:P) ;; MATCH (p:P) RETURN ELEMENT_ID(p) IS TYPED STRING, ELEMENT_ID(p) = ELEMENT_ID(p)", "TRUE, TRUE"),
            // IE006, IE007 and IW025: catalog and data statements in one
            // transaction.
            ("CREATE GRAPH g ANY ;; CREATE GRAPH h ANY ;; USE g INSERT (:P) ;; USE g MATCH (n) RETURN COUNT(*)", "1"),
            // IW016: a new schema is empty.
            ("CREATE SCHEMA /s ;; CALL show_catalog() YIELD name FILTER name = '/s' OR LEFT(name, 3) = '/s/' RETURN name", "'/s'"),
            // UA004 and US008: from left to right, no further than needed.
            ("RETURN FALSE AND 1 / 0 = 1, TRUE OR 1 / 0 = 1, CASE WHEN TRUE THEN 1 ELSE 1 / 0 END, COALESCE(1, 1 / 0)", "FALSE, TRUE, 1, 1"),
            ("RETURN 1 / 0 = 1 AND FALSE", "!22012<22N28"),
            // UW001: the first that is raised.
            ("RETURN 1 / 0, CAST('a' AS INT)", "!22012<22N28"),
            ("RETURN CAST('a' AS INT), 1 / 0", "!22018"),
            // US006: peers keep the order of the input.
            ("FOR r IN [{k: 1, v: 'b'}, {k: 0, v: 'c'}, {k: 1, v: 'a'}] RETURN r.v AS v ORDER BY r.k", "'c'; 'b'; 'a'"),
            // US007: no comparison of the sort order is unknown.
            ("FOR x IN [DURATION 'P1D', DURATION 'PT1H', DURATION 'P1M'] RETURN x ORDER BY x", "PT1H; P1D; P1M"),
            // US009: one timestamp for a statement.
            ("FOR i IN [1, 2, 3] CALL { RETURN CURRENT_TIMESTAMP AS t } RETURN COUNT(DISTINCT t), COUNT(DISTINCT CURRENT_TIMESTAMP)", "1, 1"),
        ]).await;
    }
}

lpg_test! {
    /// The rules that are the choice of the project ("Limits of this
    /// statement" of `docs/gql-conformance.md`), one or more cases for each.
    async fn rules_that_the_project_chose(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let two = "INSERT (:P {g: 1}) ;; CREATE GRAPH g ANY ;; USE g INSERT (:P {g: 2}) ;; ";
        let two = |text: &str| format!("{two}{text}");
        let three = |hops: &str| {
            format!(
                "INSERT (:P)-[:R]->(:P)-[:R]->(:P)-[:R]->(:P) ;; MATCH p = (:P){hops}(:P) \
                 FILTER PATH_LENGTH(p) = 3 RETURN COUNT(*)"
            )
        };
        let cases = [
            // One set operator in a composite query, ALL and DISTINCT apart.
            ("RETURN 1 AS x UNION RETURN 2 AS x EXCEPT RETURN 2 AS x".into(), "!42000"),
            ("RETURN 1 AS x UNION RETURN 2 AS x UNION ALL RETURN 2 AS x".into(), "!42000"),
            ("RETURN 1 AS x UNION RETURN 2 AS x OTHERWISE RETURN 2 AS x".into(), "!42000"),
            ("{ RETURN 1 AS x UNION RETURN 2 AS x } EXCEPT RETURN 2 AS x".into(), "1"),
            // USE ends with its statement.
            (two("USE g MATCH (p) RETURN p.g AS a NEXT MATCH (p) RETURN a, p.g"), "2, 1"),
            // The last graph of FROM.
            (two("SELECT p.g FROM CURRENT_GRAPH MATCH (p), g MATCH (q) WHERE EXISTS { (r {g: 2}) }"), "1"),
            // An element of another graph: no write, and no match.
            (two("USE g MATCH (p) RETURN p NEXT SET p.g = 3"), "!22G03<22N27"),
            (two("USE g MATCH (p) RETURN p NEXT MATCH (p) RETURN COUNT(*)"), "0"),
            // A pattern joins with the elements that a variable holds.
            ("INSERT (:P {i: 1}), (:P {i: 2}) ;; MATCH (p) RETURN COLLECT_LIST(p) AS l NEXT FOR x IN l MATCH (x {i: 2}) RETURN COUNT(*)".into(), "1"),
            // A selection shares only its end nodes.
            ("MATCH (m:B) MATCH ANY (a)-[]->(m)-[]->(b) RETURN 1 AS x".into(), "!42000"),
            // A union gives equal matches once, and a multiset alternation
            // once for each operand.
            ("INSERT (:P)-[:R]->(:P) ;; MATCH (a) (-[:R]-> | -[:R]->) (b) RETURN COUNT(*)".into(), "1"),
            ("INSERT (:P)-[:R]->(:P) ;; MATCH (a) (-[:R]-> |+| -[:R]->) (b) RETURN COUNT(*)".into(), "2"),
            // One row for each path and binding, and not for each way to
            // divide the path among the quantifiers; nested lists differ.
            (three("->{1,2}->{1,2}"), "1"),
            (three("((-[e]->){1,2}){2}"), "2"),
            // The place of the operand counts too.
            ("INSERT (:P)-[:R]->(:P)-[:R]->(:P) ;; MATCH ((-[:R]-> |+| -[:S]->) | -[:R]->){2} RETURN COUNT(*)".into(), "4"),
            // A statement sees the catalog that those before it left.
            ("CREATE GRAPH n ANY NEXT USE n INSERT (:P) ;; USE n MATCH (p) RETURN COUNT(*)".into(), "1"),
            // IF EXISTS: an object of another kind is not the one named.
            ("CREATE GRAPH TYPE t {(:A)} ;; DROP GRAPH IF EXISTS t ;; CREATE GRAPH u t ;; USE u INSERT (:A) ;; USE u MATCH (n) RETURN COUNT(*)".into(), "1"),
            // A copied graph type, and not a graph named TYPE.
            ("CREATE GRAPH TYPE t {(:A)} ;; CREATE GRAPH TYPE v AS COPY OF t ;; CREATE GRAPH u v ;; USE u INSERT (:B)".into(), "!G2000"),
            // Records with other fields.
            ("RETURN {a: 1} = {b: 1} AS x".into(), "!22G0U"),
            ("LET a = {a: 1}, b = {b: 1} RETURN a = b AS x".into(), "FALSE"),
        ];
        let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w): &(String, &str)| (t.as_str(), *w)).collect();
        check(&s, &cases).await;
    }
}

lpg_test! {
    /// Sessions, transactions and what a request returns.
    async fn sessions_and_outcomes(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        // IW015: the schema and the graph of a new database.
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("CALL show_catalog() YIELD name RETURN name ORDER BY name", "'/public'; '/public/lpg'"),
            // ID001 and ID061.
            ("RETURN SESSION_USER, SESSION_USER IS TYPED STRING", &format!("'{OWNER}', TRUE")),
            // ID048.
            ("RETURN CAST(TIME '10:00:00' AS ZONED TIME) = TIME '10:00:00+00:00'", "TRUE"),
        ]).await;
        assert_eq!(s.time_zone(), "+00:00");
        // ID049: a new session has no parameter.
        assert_eq!(error(&s, "RETURN $p AS x").await.code(), "42002");
        rows(&s, "SESSION SET VALUE $p = 1").await;
        assert_eq!(int(&s, "RETURN $p AS x").await, 1);
        // IW006: a parameter of the request comes first.
        let given = rows_with(&s, "RETURN $p AS x", param("p", Value::Int(2))).await.unwrap();
        assert_eq!(given, [[Value::Int(2)]]);
        let other = session(&db, OWNER).await;
        assert_eq!(error(&other, "RETURN $p AS x").await.code(), "42002");
        // ID002: the home schema and graph.
        rows(&s, "INSERT (:Home)").await;
        assert_eq!(int(&s, "USE /public/lpg MATCH (n:Home) RETURN COUNT(*) AS c").await, 1);
        // IA001: a result has the names of its columns, and no type.
        let mut r = s.execute("RETURN 1 AS a, 'x' AS b", Parameters::new()).await.unwrap();
        assert_eq!(r.columns(), ["a", "b"]);
        while r.next().await.unwrap().is_some() {}
        // IE010, IW005 and IW007.
        assert_eq!(summary(&s, "INSERT (:P)").await.gqlstatus.code(), "00001");
        // IA002 and IV016: the cause of an error; neither tells the value.
        let e = error(&s, "RETURN 1 / 0 AS x").await;
        assert_eq!(codes_of(&e), ("22012", Some("22N28")));
        let e = error(&s, "RETURN CAST('secret' AS INT) AS x").await;
        assert!(!e.to_string().contains("secret"), "{e}");
        // IE001 and GH01 without a resolver, and IW003: a closed session.
        rows(&other, "SESSION CLOSE").await;
        assert_eq!(error(&other, "RETURN 1 AS x").await.code(), "08000");
        drop((r, s, other));
        db.close().await.unwrap();
    }
}
