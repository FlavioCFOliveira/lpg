//! Results at the edges of the comparison, the casts and the graph reference
//! types, worked out by hand (independent review of sprint 14).

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::types::{Point, Srid};

lpg_test! {
    /// Texts and numbers at the ends of the ranges of the numeric types.
    async fn numeric_casts_at_the_edges(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("RETURN CAST('1e400' AS FLOAT64) AS r", "!22003"),
            ("RETURN CAST('1e400' AS FLOAT256) AS r", "1.0E400"),
            ("RETURN CAST('1e400' AS INT) AS r", "!22003"),
            ("RETURN CAST('Infinity' AS INT) AS r", "!22003"),
            ("RETURN CAST('Infinity' AS FLOAT16) AS r", "Infinity"),
            ("RETURN CAST('inf' AS FLOAT) AS r", "!22018"),
            ("RETURN CAST('1_000' AS INT) AS r", "!22018"),
            ("RETURN CAST('' AS INT) AS r", "!22018"),
            ("RETURN CAST('.' AS FLOAT) AS r", "!22018"),
            ("RETURN CAST('1.9' AS INT) AS r", "1"),
            ("RETURN CAST('-1.9' AS INT) AS r", "-1"),
            ("RETURN CAST('-0.5' AS INT) AS r", "0"),
            ("RETURN CAST('1.5e1' AS INT) AS r", "15"),
            ("RETURN CAST('12345e-3' AS INT) AS r", "12"),
            ("RETURN CAST(' +5 ' AS INT) AS r", "5"),
            ("RETURN CAST('.5' AS FLOAT) AS r", "0.5"),
            ("RETURN CAST('5.' AS FLOAT) AS r", "5.0"),
            ("RETURN CAST('9223372036854775807.9' AS INT) AS r", "9223372036854775807"),
            ("RETURN CAST('9223372036854775808' AS INT) AS r", "!22003"),
            ("RETURN CAST('-128.9' AS INT8) AS r", "-128"),
            ("RETURN CAST('-129' AS INT8) AS r", "!22003"),
            ("RETURN CAST('-0.9' AS UINT8) AS r", "0"),
            ("RETURN CAST(9007199254740993 AS FLOAT) AS r", "9007199254740992.0"),
            ("RETURN CAST(65519 AS FLOAT16) AS r", "65504.0"),
            ("RETURN CAST(65520 AS FLOAT16) AS r", "!22003"),
            ("RETURN CAST(16777217 AS FLOAT32) AS r", "16777216.0"),
            ("RETURN CAST('2.345' AS DECIMAL(5, 2)) AS r", "2.35"),
            ("RETURN CAST('-2.345' AS DECIMAL(5, 2)) AS r", "-2.35"),
            ("RETURN CAST('2.3449999' AS DECIMAL(5, 2)) AS r", "2.34"),
            ("RETURN CAST('999.995' AS DECIMAL(5, 2)) AS r", "!22003"),
            ("RETURN CAST(CAST(0.1 AS FLOAT) AS DECIMAL(20, 19)) AS r", "0.1000000000000000000"),
            ("RETURN CAST([1, 2.345M] AS LIST<DECIMAL(5, 2)>) AS r", "[DECIMAL '1.00', DECIMAL '2.35']"),
            ("RETURN CAST(1.5M AS INT | DECIMAL(5, 2)) AS r", "1.50"),
            ("RETURN CAST('12' AS INT | FLOAT) AS r", "12"),
        ]).await;
        db.close().await.expect("closed");
    }
}

lpg_test! {
    /// Numbers of different types compare by their exact values.
    async fn numbers_compare_exactly(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("RETURN CAST('0.1' AS FLOAT) = 0.1M AS r", "FALSE"),
            ("RETURN CAST('0.1' AS FLOAT) > 0.1M AS r", "TRUE"),
            ("RETURN CAST('0.5' AS FLOAT) = 0.50M AS r", "TRUE"),
            ("RETURN 9007199254740993 = CAST('9007199254740992' AS FLOAT) AS r", "FALSE"),
            ("RETURN 9007199254740993 > CAST('9007199254740992' AS FLOAT) AS r", "TRUE"),
            ("RETURN 9223372036854775807 < CAST('9223372036854775808' AS FLOAT) AS r", "TRUE"),
            ("RETURN CAST('9223372036854775808' AS INT128) = CAST('9223372036854775808' AS FLOAT) AS r", "TRUE"),
            ("RETURN CAST('1e400' AS FLOAT256) > CAST('Infinity' AS FLOAT) AS r", "FALSE"),
            ("RETURN CAST('-1e400' AS FLOAT256) < -1.0M AS r", "TRUE"),
            ("FOR x IN [1, 1.0M, CAST(1 AS FLOAT), 1.00M] RETURN DISTINCT x = 1 AS r", "TRUE"),
            ("FOR x IN [1, 1.0M, CAST(1 AS FLOAT), 1.00M] RETURN COUNT(DISTINCT x) AS r", "1"),
        ]).await;
        db.close().await.expect("closed");
    }
}

lpg_test! {
    /// Local values in a zone that skips and repeats hours.
    async fn temporal_casts_at_a_change_of_offset(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "SESSION SET TIME ZONE 'America/New_York'").await;
        check(&s, &[
            ("RETURN CAST('2024-03-10T02:30:00' AS ZONED DATETIME) AS r", "2024-03-10T03:30:00-04:00[America/New_York]"),
            ("RETURN CAST('2024-11-03T01:30:00' AS ZONED DATETIME) AS r", "2024-11-03T01:30:00-04:00[America/New_York]"),
            ("RETURN CAST(CAST('2024-11-03T01:30:00-05:00[America/New_York]' AS ZONED DATETIME) AS STRING) AS r", "'2024-11-03T01:30:00-05:00[America/New_York]'"),
            ("RETURN CAST(CAST('2024-07-01T23:00:00-04:00' AS ZONED DATETIME) AS DATE) AS r", "2024-07-01"),
            ("RETURN CAST(CAST('2024-07-01T23:00:00Z' AS ZONED DATETIME) AS LOCAL TIME) AS r", "23:00:00"),
            ("RETURN CAST('2024-07-01T10:00:00Z' AS LOCAL DATETIME) AS r", "!22007"),
            ("RETURN CAST('2023-02-29' AS DATE) AS r", "!22007"),
        ]).await;
        rows(&s, "SESSION SET TIME ZONE 'America/Sao_Paulo'").await;
        check(&s, &[
            ("RETURN CAST(DATE '2018-11-04' AS ZONED DATETIME) AS r", "2018-11-04T01:00:00-02:00[America/Sao_Paulo]"),
        ]).await;
        db.close().await.expect("closed");
    }
}

lpg_test! {
    /// A graph type is a set of element types: neither their order, nor that
    /// of the ends of an undirected edge type, nor the direction in which an
    /// arc is written, tells two of them apart.
    async fn a_graph_type_has_no_order(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g {(:A {x INT, y STRING}), (:B), (:A)-[:R]->(:B), (:A)~[:U]~(:B)}").await;
        check(&s, &[
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT, y STRING}), (:B), (:A)-[:R]->(:B), (:A)~[:U]~(:B)} AS r", "TRUE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:B), (:A {y STRING, x INT}), (:A)-[:R]->(:B), (:A)~[:U]~(:B)} AS r", "TRUE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT, y STRING}), (:B), (:A)~[:U]~(:B), (:A)-[:R]->(:B)} AS r", "TRUE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT, y STRING}), (:B), (:B)<-[:R]-(:A), (:A)~[:U]~(:B)} AS r", "TRUE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT, y STRING}), (:B), (:A)-[:R]->(:B), (:B)~[:U]~(:A)} AS r", "TRUE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT, y STRING}), (:B), (:B)-[:R]->(:A), (:A)~[:U]~(:B)} AS r", "FALSE"),
            ("RETURN (GRAPH g) IS TYPED GRAPH {(:A {x INT}), (:B), (:A)-[:R]->(:B), (:A)~[:U]~(:B)} AS r", "FALSE"),
        ]).await;
        db.close().await.expect("closed");
    }
}

lpg_test! {
    /// The distance of two opposite points of the globe is half a great
    /// circle, whatever the rounding of the haversine, and a search within it
    /// finds the point.
    async fn opposite_points_have_a_distance(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let p = |at: [f64; 2]| Value::Point(Box::new(Point::new(Srid::Wgs84_2D, &at).expect("a point")));
        let mut given = param("p", p([0.0, -87.5]));
        given.insert("q".into(), p([180.0, 87.5]));
        check_with(&s, &given, &[
            ("CALL point.distance($p, $q) YIELD distance RETURN distance > 20037500 AND distance < 20037600 AS r", "TRUE"),
            (
                "INSERT (:Place {loc: $q}) ;; CALL point.nodesWithinDistance('Place', 'loc', $p, 20100000.0) YIELD node RETURN COUNT(*) AS r",
                "1",
            ),
        ]).await;
        db.close().await.expect("closed");
    }
}
