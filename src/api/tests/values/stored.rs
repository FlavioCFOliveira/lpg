//! The declared types of a closed graph and the values that it stores: rmp
//! #506, #557, #566.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{ConstraintKind, Entity, IndexKind};

lpg_test! {
    /// rmp #506, #557 and #566: a write assigns its values to the declared
    /// types, on nodes and on edges, whose type depends on their ends.
    async fn writes_fit_the_declared_types(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH TYPE ty AS { \
            (:P {x STRING(3), c CHAR(3), b BYTES(2), f BINARY(2), m STRING(2, 4), \
                 l LIST<INT>, l2 LIST<INT>[2], ls LIST<STRING(2) NOT NULL>, \
                 u INT | STRING, a ANY PROPERTY VALUE, k INT}), \
            (:Q {c CHAR(3)}), \
            (:P)-[:E {c CHAR(2)}]->(:P), \
            (:P)-[:E {c CHAR(4)}]->(:Q) }").await;
        rows(&s, "CREATE GRAPH g TYPED ty").await;
        rows(&s, "USE g INSERT (:P {k: 1, x: 'a'}), (:Q)").await;
        check(&s, &[
            ("USE g INSERT (p:P {x: 'abc  '}) RETURN p.x, CHAR_LENGTH(p.x)", "'abc', 3"),
            ("USE g INSERT (p:P {x: 'é😀a'}) RETURN p.x", "'é😀a'"),
            ("USE g INSERT (:P {x: 'abcd'})", "!22001"),
            ("USE g INSERT (:P {x: 'é😀ab'})", "!22001"),
            ("USE g INSERT (:P {x: 1})", "!G2000"),
            ("USE g INSERT (p:P {c: 'é'}) RETURN p.c", "'é  '"),
            ("USE g INSERT (p:P {c: ''}) RETURN p.c", "'   '"),
            ("USE g INSERT (p:P {c: 'abc '}) RETURN p.c", "'abc'"),
            ("USE g INSERT (:P {c: 'abcd'})", "!22001"),
            ("USE g INSERT (p:P {b: X'010000'}) RETURN p.b", "X'0100'"),
            ("USE g INSERT (:P {b: X'010203'})", "!22001"),
            ("USE g INSERT (p:P {f: X'01'}) RETURN p.f", "X'0100'"),
            ("USE g INSERT (:P {f: X'010203'})", "!22001"),
            ("USE g INSERT (p:P {m: 'ab'}), (q:P {m: 'abcd '}) RETURN p.m, q.m", "'ab', 'abcd'"),
            ("USE g INSERT (:P {m: 'a'})", "!22G03"),
            // Lists (#506).
            ("USE g INSERT (p:P {l: [1, 2]}), (q:P {l: []}), (r:P {l: [NULL]}) RETURN p.l, q.l, r.l", "!22G03<22N27"),
            ("USE g INSERT (p:P {l: [1, 2]}), (q:P {l: []}) RETURN p.l, q.l", "[1, 2], []"),
            ("USE g INSERT (:P {l: ['a']})", "!G2000"),
            ("USE g INSERT (:P {l: 1})", "!G2000"),
            ("USE g INSERT (p:P {l2: [1, 2]}) RETURN p.l2", "[1, 2]"),
            ("USE g INSERT (:P {l2: [1, 2, 3]})", "!G2000"),
            ("USE g INSERT (p:P {ls: ['ab ', 'c']}) RETURN p.ls", "['ab', 'c']"),
            ("USE g INSERT (:P {ls: ['abc']})", "!22001"),
            // Unions (#566).
            ("USE g INSERT (p:P {u: 1}), (q:P {u: 'a'}) RETURN p.u, q.u", "1, 'a'"),
            ("USE g INSERT (:P {u: TRUE})", "!G2000"),
            ("USE g INSERT (p:P {a: 1}), (q:P {a: [1, 2]}), (r:P {a: X'00'}) RETURN p.a, q.a, r.a", "1, [1, 2], X'00'"),
            ("USE g INSERT (:P {a: {b: 1}})", "!22G03<22N27"),
            // SET of a property, of all of them, and of one that is there.
            ("USE g MATCH (p:P) SET p.x = 'xy   ' RETURN p.x", "'xy '"),
            ("USE g MATCH (p:P) SET p.x = 'wxyz'", "!22001"),
            ("USE g MATCH (p:P) SET p = {c: 'a', x: 'abc   '} RETURN p.c, p.x, p.k", "'a  ', 'abc', NULL"),
            ("USE g MATCH (p:P) SET p.l2 = [1, 2, 3]", "!G2000"),
            ("USE g MATCH (p:P) SET p.u = NULL RETURN p.u", "NULL"),
            // The type of an edge is that of its ends.
            ("USE g MATCH (p:P), (q:Q) INSERT (p)-[e:E {c: 'a'}]->(p), (p)-[f:E {c: 'a'}]->(q) RETURN e.c, f.c", "'a ', 'a   '"),
            ("USE g MATCH (p:P), (q:Q) INSERT (p)-[:E {c: 'abc'}]->(p)", "!22001"),
            ("USE g MATCH (p:P), (q:Q) INSERT (p)-[e:E {c: 'abc'}]->(q) RETURN e.c", "'abc '"),
            ("USE g MATCH (p:P), (q:Q) INSERT (p)-[e:E {c: 'a'}]->(q) ;; USE g MATCH ()-[e:E]->() SET e.c = 'xy' RETURN e.c", "'xy  '"),
            ("USE g MATCH (p:P), (q:Q) INSERT (p)-[e:E {c: 'a'}]->(p) ;; USE g MATCH ()-[e:E]->() SET e.c = 'xyz'", "!22001"),
            ("USE g INSERT (:Q {c: 'a'})-[:E]->(:P)", "!G2000"),
            // A match does not fit its operand: it compares.
            ("USE g INSERT (:P {c: 'a'}) ;; USE g MATCH (p:P {c: 'a'}) RETURN COUNT(*)", "0"),
            ("USE g INSERT (:P {c: 'a'}) ;; USE g MATCH (p:P {c: 'a  '}) RETURN COUNT(*)", "1"),
        ]).await;
        // The failed statements left nothing.
        assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 2);
    }
}

lpg_test! {
    /// rmp #557: a fixed length larger than the memory fails before the pad is
    /// built, and leaves nothing.
    async fn a_huge_fixed_length_fails_within_the_cap(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g {(:P {c CHAR(4000000000)})}").await;
        let e = error(&s, "USE g INSERT (:P {c: 'a'})").await;
        assert!(["51N72", "51N73"].contains(&e.code()), "{e}");
        let e = error(&s, "LET VALUE x :: CHAR(4000000000) = 'a' RETURN CHAR_LENGTH(x)").await;
        assert!(["51N72", "51N73"].contains(&e.code()), "{e}");
        assert_eq!(int(&s, "USE g MATCH (n) RETURN COUNT(*) AS c").await, 0);
    }
}

lpg_test! {
    /// rmp #557 and #566: padded, byte string and union properties under
    /// indexes and constraints, before and after a reopen.
    async fn declared_properties_survive_indexes_and_a_reopen(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g {(:P {c CHAR(3), b BYTES, u INT | STRING | BOOL, i INT})}").await;
        let g = "/public/g";
        let mut ids = Vec::new();
        for (kind, prop) in [(IndexKind::Range, "b"), (IndexKind::Range, "u")] {
            ids.push(s.create_index(g, kind, Entity::Node, "P", &[prop]).await.unwrap());
        }
        for id in ids {
            db.engine_handle().wait_index(id).unwrap();
        }
        s.create_constraint(g, ConstraintKind::Unique, Entity::Node, "P", &["c"]).await.unwrap();
        rows(&s, "USE g INSERT (:P {i: 0, c: 'a', b: X'', u: 1}), (:P {i: 1, c: 'b', b: X'00', u: 'x'}), \
                  (:P {i: 2, c: 'abc', b: X'0000', u: TRUE}), (:P {i: 3, b: X'00FF', u: 2}), \
                  (:P {i: 4, b: X'01', u: '1'}), (:P {i: 5, b: X'FFFF', u: FALSE})").await;
        // Two values that the declared length makes equal.
        assert_eq!(error(&s, "USE g INSERT (:P {c: 'a '})").await.code(), "22N79");
        assert_eq!(error(&s, "USE g INSERT (:P {c: 'ab'}), (:P {c: 'ab '})").await.code(), "22N79");
        assert_eq!(error(&s, "USE g MATCH (p:P {i: 1}) SET p.c = 'abc  '").await.code(), "22N79");
        let cases = [
            ("USE g MATCH (p:P) WHERE p.b = X'00' RETURN p.i", "1"),
            ("USE g MATCH (p:P) WHERE p.b = X'' RETURN p.i", "0"),
            ("USE g MATCH (p:P) WHERE p.b > X'00' RETURN p.i ORDER BY p.b", "2; 3; 4; 5"),
            ("USE g MATCH (p:P) WHERE p.b >= X'00' AND p.b < X'01' RETURN p.i ORDER BY p.b", "1; 2; 3"),
            ("USE g MATCH (p:P) RETURN p.i ORDER BY p.b DESC", "5; 4; 3; 2; 1; 0"),
            ("USE g MATCH (p:P) WHERE p.u = 1 RETURN p.i", "0"),
            ("USE g MATCH (p:P) WHERE p.u = '1' RETURN p.i", "4"),
            ("USE g MATCH (p:P) WHERE p.u > 0 RETURN p.i ORDER BY p.u", "0; 3"),
            ("USE g MATCH (p:P) WHERE p.u >= '' RETURN p.i ORDER BY p.u", "4; 1"),
            ("USE g MATCH (p:P) WHERE p.u <= TRUE RETURN p.i ORDER BY p.u", "5; 2"),
            ("USE g MATCH (p:P) RETURN p.i ORDER BY p.u", "4; 1; 5; 2; 0; 3"),
            ("USE g MATCH (p:P {c: 'a  '}) RETURN p.i, p.c", "0, 'a  '"),
            ("USE g MATCH (p:P {i: 3}) SET p.b = X'AA', p.u = 'z' ;; USE g MATCH (p:P) WHERE p.b = X'AA' RETURN p.u", "'z'"),
        ];
        check(&s, &cases).await;
        let location = db.inner.location.clone();
        drop(s);
        db.close().await.unwrap();
        let db = ctx.open_database(&location).await;
        let s = session(&db, OWNER).await;
        check(&s, &cases).await;
        assert_eq!(error(&s, "USE g INSERT (:P {c: 'a '})").await.code(), "22N79");
        assert_eq!(error(&s, "USE g INSERT (:P {c: 'abcd'})").await.code(), "22001");
        assert_eq!(error(&s, "USE g INSERT (:P {u: X'00'})").await.code(), "G2000");
        let problems = db.check_integrity().await.unwrap().problems;
        assert!(problems.is_empty(), "{problems:?}");
    }
}
