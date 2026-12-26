//! Literals and the functions over strings: rmp #545, #557, #558, #590.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

lpg_test! {
    /// rmp #545: radix integers, strings without escapes and comments.
    async fn radix_integers_raw_strings_and_comments(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:R {x: 1})-[:L]->(:R {x: 2})-[:L]->(:R {x: 3})-[:L]->(:R {x: 4})").await;
        check(&s, &[
            ("RETURN 0xFF, 0o17, 0b1_01", "255, 15, 5"),
            ("RETURN 0xff = 0xFF, 0x_f, 0x0, -0x10", "TRUE, 15, 0, -16"),
            ("RETURN 0x7FFFFFFFFFFFFFFF, 0o777777777777777777777", "9223372036854775807, 9223372036854775807"),
            ("RETURN 0x8000000000000000", "9223372036854775808"),
            ("RETURN -0x8000000000000000 = -9223372036854775808", "TRUE"),
            (
                "RETURN 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF",
                "115792089237316195423570985008687907853269984665640564039457584007913129639935",
            ),
            ("RETURN 0x10000000000000000000000000000000000000000000000000000000000000000", "!22003"),
            ("RETURN 0xG", "!42001<42I06"),
            ("RETURN 0b12", "!42001<42I06"),
            ("RETURN 0o8", "!42001<42I06"),
            ("MATCH (n:R) RETURN n.x ORDER BY n.x LIMIT 0x2", "1; 2"),
            ("MATCH (n:R) RETURN n.x ORDER BY n.x OFFSET 0b1 LIMIT 0o2", "2; 3"),
            ("MATCH (n:R) RETURN n.x LIMIT 0x8000000000000000", "!22003"),
            ("MATCH (a:R {x: 0x1})-[:L]->{0x1,0b10}(b) RETURN b.x ORDER BY b.x", "2; 3"),
            ("MATCH (a:R {x: 1})-[:L]->{1,2}(b) RETURN b.x ORDER BY b.x", "2; 3"),
            ("RETURN CAST('0xFF' AS INT)", "!22018"),
            // GL11.
            (r"RETURN @'a\nb' = 'a\\nb', CHAR_LENGTH(@'a\nb')", "TRUE, 4"),
            // GQL.g4 reads `\"` as one character of the string, raw or not.
            (r#"RETURN CHAR_LENGTH(@"a\"b"), CHAR_LENGTH("a\"b")"#, "4, 3"),
            (r#"RETURN @"a\" = 'a\\'"#, "!42001<42I06"),
            (r"RETURN @'it''s' = 'it\'s'", "TRUE"),
            // GB02 and GB03: to U+000A or U+000D.
            ("RETURN 1 -- x", "1"),
            ("RETURN 1 // x", "1"),
            ("RETURN 1 -- x\n + 1", "2"),
            ("RETURN 1 // x\r + 1", "2"),
            ("RETURN 1 -- x\u{2028} + 1", "1"),
            ("RETURN 1 /* -- */ + 1 // /*", "2"),
            ("-- first\nRETURN '-- x', '// y'", "'-- x', '// y'"),
            ("RETURN 3 - -1, 3 --1", "4, 3"),
            // Not an edge: the comment takes the rest of the line.
            ("MATCH (a)--(b) RETURN 1\nRETURN COUNT(*) AS c", "4"),
        ]).await;
    }
}

lpg_test! {
    /// rmp #557: byte strings, and types with a length.
    async fn byte_strings_and_lengths(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("RETURN X'0a FF' = X'0AFF', OCTET_LENGTH('é'), BYTE_LENGTH(X'0AFF')", "TRUE, 2, 2"),
            ("RETURN x' 0 a  f F ', X'', X'  '", "X'0AFF', X'', X''"),
            ("RETURN X'0A' \n 'FF'", "!42001<42I06"),
            ("RETURN X'0AF'", "!42001<42I06"),
            ("RETURN X'0G'", "!42001<42I06"),
            ("RETURN BYTE_LENGTH(X''), OCTET_LENGTH(X'00'), OCTET_LENGTH(''), BYTE_LENGTH('😀')", "0, 1, 0, 4"),
            ("RETURN BYTE_LENGTH(NULL), OCTET_LENGTH(NULL)", "NULL, NULL"),
            ("RETURN BYTE_LENGTH(1)", "!22G03<22N27"),
            ("RETURN X'0A' || X'FF', X'' || X'', X'0A' || NULL", "X'0AFF', X'', NULL"),
            ("RETURN X'0A' || 'a'", "!22G03<22N27"),
            ("RETURN LEFT(X'010203', 2), RIGHT(X'010203', 2), LEFT(X'01', 5), RIGHT(X'01', 0)", "X'0102', X'0203', X'01', X''"),
            ("RETURN LEFT(X'01', -1)", "!22011"),
            ("RETURN X'0A' < X'0A00', X'0A00' = X'0A', X'FF' > X'0A', X'61' = 'a', X'61' < 'a'", "TRUE, FALSE, TRUE, FALSE, NULL"),
            ("FOR b IN [X'FF', X'', X'0A00', X'0A'] RETURN b ORDER BY b", "X''; X'0A'; X'0A00'; X'FF'"),
            ("FOR b IN [X'FF', X'ff', X'0A'] RETURN b, COUNT(*) AS k GROUP BY b ORDER BY b", "X'0A', 1; X'FF', 2"),
            ("RETURN 'abc' IS TYPED STRING(3), 'abcd' IS TYPED STRING(3), 'é😀' IS TYPED STRING(2)", "TRUE, FALSE, TRUE"),
            ("RETURN 'ab' IS TYPED STRING(3, 5), 'abc' IS TYPED STRING(3, 5), 'abcdef' IS TYPED STRING(3, 5)", "FALSE, TRUE, FALSE"),
            ("RETURN 'ab' IS TYPED CHAR(3), 'abc' IS TYPED CHAR(3), 'a' IS TYPED CHAR, 'ab' IS TYPED CHAR", "FALSE, TRUE, TRUE, FALSE"),
            ("RETURN 'ab' IS TYPED VARCHAR(2), 'ab' IS TYPED VARCHAR(1), '' IS TYPED VARCHAR", "TRUE, FALSE, TRUE"),
            ("RETURN X'0AFF' IS TYPED BYTES(1), X'0AFF' IS TYPED BYTES(2, 3), X'0A' IS TYPED BYTES(2, 3)", "FALSE, TRUE, FALSE"),
            ("RETURN X'0AFF' IS TYPED BINARY(2), X'0A' IS TYPED BINARY, X'0AFF' IS TYPED BINARY, X'0AFF' IS TYPED VARBINARY(1)", "TRUE, TRUE, FALSE, FALSE"),
            ("RETURN X'0A' IS TYPED STRING, 'a' IS TYPED BYTES, NULL IS TYPED STRING(3), NULL IS TYPED STRING(3) NOT NULL", "FALSE, FALSE, TRUE, FALSE"),
            ("RETURN 'a' IS TYPED STRING(4294967295), 'a' IS TYPED STRING(0xFFFFFFFF)", "TRUE, TRUE"),
            ("RETURN 'a' IS TYPED STRING(4294967296)", "!42001"),
            ("RETURN X'0A' IS TYPED BYTES(4294967296)", "!42001"),
            ("RETURN 'a' IS TYPED STRING(3, 2)", "!42001"),
            ("RETURN 'a' IS TYPED CHAR(0)", "!42001"),
            // Assignment to a variable of a declared length.
            ("LET VALUE x :: STRING(3) = 'abc  ' RETURN x", "'abc'"),
            ("LET VALUE x :: STRING(3) = 'abcd' RETURN x", "!22001"),
            ("LET VALUE x :: STRING(3) = 'ab ' RETURN x", "'ab '"),
            ("LET VALUE x :: CHAR(5) = 'é' RETURN x, CHAR_LENGTH(x)", "'é    ', 5"),
            ("LET VALUE x :: STRING(3, 5) = 'ab' RETURN x", "!22G03"),
            ("LET VALUE x :: BINARY(3) = X'01' RETURN x", "X'010000'"),
            ("LET VALUE x :: BYTES(1) = X'010000' RETURN x", "X'01'"),
            ("LET VALUE x :: BYTES(1) = X'0100FF' RETURN x", "!22001"),
            ("LET VALUE x :: LIST<STRING(2)> = ['ab  ', 'c', NULL] RETURN x", "['ab', 'c', NULL]"),
        ]).await;
    }
}

lpg_test! {
    /// rmp #558: every form of TRIM.
    async fn trim_functions(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("RETURN TRIM(LEADING 'x' FROM 'xxaxx'), TRIM(TRAILING 'x' FROM 'xxaxx'), TRIM(BOTH 'x' FROM 'xxaxx'), TRIM('x' FROM 'xxaxx')", "'axx', 'xxa', 'a', 'a'"),
            ("RETURN TRIM(BOTH FROM '  a '), TRIM(LEADING FROM '  a '), TRIM(TRAILING FROM '  a '), TRIM('  a ')", "'a', 'a ', '  a', 'a'"),
            ("RETURN BTRIM('xyaxy', 'xy'), LTRIM('xyaxy', 'yx'), RTRIM('xyaxy', 'yx'), BTRIM(' a '), LTRIM(' a '), RTRIM(' a ')", "'a', 'axy', 'xya', 'a', 'a ', ' a'"),
            ("RETURN TRIM(BOTH X'00' FROM X'000A00'), TRIM(LEADING X'00' FROM X'000A00'), TRIM(TRAILING FROM X'000A00'), TRIM(X'000A00')", "X'0A', X'0A00', X'000A', X'0A'"),
            ("RETURN TRIM('ab' FROM 'abc')", "!22027"),
            ("RETURN TRIM('' FROM 'abc')", "!22027"),
            ("RETURN TRIM(X'0001' FROM X'00')", "!22027"),
            ("RETURN TRIM(X'00' FROM 'a')", "!22G03<22N27"),
            ("RETURN TRIM('a' FROM X'00')", "!22G03<22N27"),
            ("RETURN BTRIM('abc', '')", "'abc'"),
            ("RETURN TRIM(''), TRIM('x' FROM ''), TRIM('x' FROM 'xxx'), BTRIM('xyx', 'xy'), TRIM(X'')", "'', '', '', '', X''"),
            ("RETURN TRIM('😀' FROM '😀a😀b😀'), BTRIM('é😀a😀é', '😀é')", "'a😀b', 'a'"),
            // The default is U+0020 alone.
            ("RETURN TRIM('\u{a0} a\t') = '\u{a0} a\t', TRIM(' \u{3000} ') = '\u{3000}'", "TRUE, TRUE"),
            ("RETURN TRIM(NULL), TRIM('x' FROM NULL), TRIM(NULL FROM 'x'), BTRIM('a', NULL), LTRIM(NULL, 'a'), RTRIM(NULL)", "NULL, NULL, NULL, NULL, NULL, NULL"),
            ("RETURN TRIM([1, 2, 3], 1)", "[1, 2]"),
            ("FOR c IN ['a', 'b'] RETURN TRIM(LEADING c FROM 'aba')", "'ba'; 'aba'"),
        ]).await;
    }
}

lpg_test! {
    /// rmp #590: the SQL forms of a datetime and of a duration.
    async fn sql_datetime_and_interval_literals(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        check(&s, &[
            ("RETURN TIMESTAMP '2024-01-31 10:30:00' = TIMESTAMP '2024-01-31T10:30:00'", "TRUE"),
            ("RETURN DATE '2024-01-31', TIME '10:30:00', TIME '10:30:00.25', TIMESTAMP '2024-01-31 10:30:00.123456789'", "2024-01-31, 10:30:00, 10:30:00.25, 2024-01-31T10:30:00.123456789"),
            ("RETURN TIME '10:30:00+01:00', TIME '10:30:00.5-05:30', TIMESTAMP '2024-01-31 10:30:00+01:00', TIMESTAMP '2024-01-31 10:30:00.5-05:30'", "10:30:00+01:00, 10:30:00.5-05:30, 2024-01-31T10:30:00+01:00, 2024-01-31T10:30:00.5-05:30"),
            ("RETURN TIMESTAMP '2024-01-31 10:30:00+01:00' = DATETIME '2024-01-31T10:30:00+01:00'", "TRUE"),
            ("RETURN TIMESTAMP '2024-02-30 10:30:00'", "!22007"),
            ("RETURN TIMESTAMP '2024-01-31 25:30:00'", "!22007"),
            ("RETURN TIMESTAMP '2024-01-31  10:30:00'", "!22007"),
            ("RETURN DATE '2024-13-01'", "!22007"),
            ("RETURN TIME '10:60:00'", "!22007"),
            ("RETURN INTERVAL '1-2' YEAR TO MONTH = DURATION 'P1Y2M', INTERVAL '3 04:05:06.5' DAY TO SECOND = DURATION 'P3DT4H5M6.5S'", "TRUE, TRUE"),
            ("RETURN INTERVAL '3' YEAR = DURATION 'P3Y', INTERVAL '14' MONTH = DURATION 'P14M', INTERVAL '40' DAY = DURATION 'P40D'", "TRUE, TRUE, TRUE"),
            ("RETURN INTERVAL '30' HOUR = DURATION 'PT30H', INTERVAL '90' MINUTE = DURATION 'PT90M', INTERVAL '90.25' SECOND = DURATION 'PT90.25S'", "TRUE, TRUE, TRUE"),
            ("RETURN INTERVAL '1 02' DAY TO HOUR = DURATION 'P1DT2H', INTERVAL '1 02:03' DAY TO MINUTE = DURATION 'P1DT2H3M'", "TRUE, TRUE"),
            ("RETURN INTERVAL '2:03' HOUR TO MINUTE = DURATION 'PT2H3M', INTERVAL '2:03:04' HOUR TO SECOND = DURATION 'PT2H3M4S', INTERVAL '3:04.125' MINUTE TO SECOND = DURATION 'PT3M4.125S'", "TRUE, TRUE, TRUE"),
            ("RETURN INTERVAL -'1-2' YEAR TO MONTH = DURATION '-P1Y2M', INTERVAL '-1-2' YEAR TO MONTH = DURATION '-P1Y2M', INTERVAL -'-1' DAY = DURATION 'P1D', INTERVAL +'+1' DAY = DURATION 'P1D'", "TRUE, TRUE, TRUE, TRUE"),
            ("RETURN INTERVAL -'1 02:03:04.5' DAY TO SECOND = DURATION '-P1DT2H3M4.5S'", "TRUE"),
            ("RETURN INTERVAL '123' DAY(3) = DURATION 'P123D', INTERVAL '1 00:00:00.12' DAY(1) TO SECOND(2) = DURATION 'P1DT0.12S', INTERVAL '5.123' SECOND(1, 3) = DURATION 'PT5.123S'", "TRUE, TRUE, TRUE"),
            ("RETURN INTERVAL '1-13' YEAR TO MONTH", "!22015"),
            ("RETURN INTERVAL '1 24' DAY TO HOUR", "!22015"),
            ("RETURN INTERVAL '1:60' HOUR TO MINUTE", "!22015"),
            ("RETURN INTERVAL '1:60' MINUTE TO SECOND", "!22015"),
            ("RETURN INTERVAL '123' DAY(2)", "!22015"),
            ("RETURN INTERVAL '1.123' SECOND(1, 2)", "!22015"),
            ("RETURN INTERVAL '1-2' YEAR", "!22G0H"),
            ("RETURN INTERVAL '1' YEAR TO MONTH", "!22G0H"),
            ("RETURN INTERVAL '1-2' MONTH", "!22G0H"),
            ("RETURN INTERVAL '1 2' DAY", "!22G0H"),
            ("RETURN INTERVAL '1:2' HOUR", "!22G0H"),
            ("RETURN INTERVAL '1:2' MINUTE", "!22G0H"),
            ("RETURN INTERVAL '1:2' SECOND", "!22G0H"),
            ("RETURN INTERVAL '1' DAY TO HOUR", "!22G0H"),
            ("RETURN INTERVAL '1 02' DAY TO MINUTE", "!22G0H"),
            ("RETURN INTERVAL '1 02:03' DAY TO SECOND", "!22G0H"),
            ("RETURN INTERVAL '1:02:03' HOUR TO MINUTE", "!22G0H"),
            ("RETURN INTERVAL '1:02' HOUR TO SECOND", "!22G0H"),
            ("RETURN INTERVAL '1' MINUTE TO SECOND", "!22G0H"),
            ("RETURN INTERVAL '1.5' DAY", "!22G0H"),
            ("RETURN INTERVAL '' DAY", "!22G0H"),
            ("RETURN INTERVAL 'x' DAY", "!22G0H"),
            ("RETURN INTERVAL '1' DAY TO MONTH", "!42001<42I06"),
            ("RETURN INTERVAL '1' MONTH TO DAY", "!42001<42I06"),
            ("RETURN INTERVAL '99999999999999999999' DAY", "!22015"),
            ("RETURN DATE '2024-01-31' + INTERVAL '1' MONTH", "2024-02-29"),
        ]).await;
    }
}
