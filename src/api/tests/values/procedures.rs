//! Tables and graphs as arguments of an application's procedures: rmp #586.

use super::*;
use crate::auth::{Action, Object};
use crate::proc::{
    Parameter, ReadContext, ReadProcedure, Rows, Signature, WriteContext, WriteProcedure,
};
use crate::test_support::env::Suppress;
use crate::test_support::{graph_dir, lpg_test};

fn one(row: Vec<Value>) -> Rows {
    Box::new(std::iter::once(Ok(row)))
}

/// The rows and the sum of the column `x` of its table; NULL for NULL.
struct Total;

impl ReadProcedure for Total {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let Value::Table(t) = &args[0] else {
            return Ok(one(vec![Value::Null, Value::Null]));
        };
        let at = t.columns().iter().position(|c| &**c == "x").unwrap();
        let (mut rows, mut sum) = (0, 0);
        for row in cx.rows(t)? {
            if let Value::Int(x) = row?[at] {
                sum += x;
            }
            rows += 1;
        }
        Ok(one(vec![Value::Int(rows), Value::Int(sum)]))
    }
}

/// The nodes of its graph; NULL for NULL.
struct Order(AtomicUsize);

impl ReadProcedure for Order {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        if args[0] == Value::Null {
            return Ok(one(vec![Value::Null]));
        }
        let r = cx.query_on(
            &args[0],
            "MATCH (n) RETURN count(*) AS c",
            &Parameters::new(),
        )?;
        Ok(Box::new(r.into_iter().map(Ok)))
    }
}

/// Inserts into its graph, though it is read-only.
struct Sneaky;

impl ReadProcedure for Sneaky {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        cx.query_on(&args[0], "INSERT (:Sneaky)", &Parameters::new())?;
        Ok(one(vec![Value::Null]))
    }
}

/// Copies the column `x` of its table to nodes of its graph.
struct Load;

impl WriteProcedure for Load {
    fn call(&self, cx: &mut WriteContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let gql = "FOR r IN $t INSERT (:Loaded {x: r.x}) RETURN COUNT(*) AS c";
        let r = cx.execute_on(&args[0], gql, &param("t", args[1].clone()))?;
        Ok(Box::new(r.into_iter().map(Ok)))
    }
}

fn register(db: &Database) -> Arc<Order> {
    let order = Arc::new(Order(AtomicUsize::new(0)));
    let sum = ["rows", "total"];
    let x = [("x", "INT64")];
    for (sig, p) in [
        (
            Signature::new("test.total", vec![Parameter::table("t", &[])], &sum),
            None,
        ),
        (
            Signature::new("test.columns", vec![Parameter::table("t", &x)], &sum),
            None,
        ),
        (
            Signature::new(
                "test.maybe",
                vec![Parameter::table("t", &x).or_null()],
                &sum,
            ),
            None,
        ),
        (
            Signature::new("test.nodes", vec![Parameter::graph("g")], &["c"]),
            Some(order.clone()),
        ),
        (
            Signature::new(
                "test.nodesOr",
                vec![Parameter::graph("g").or_null()],
                &["c"],
            ),
            Some(order.clone()),
        ),
    ] {
        match p {
            None => db.register_procedure(sig, Arc::new(Total)).unwrap(),
            Some(o) => db.register_procedure(sig, o).unwrap(),
        }
    }
    let sig = Signature::new("test.sneaky", vec![Parameter::graph("g")], &["x"]);
    db.register_procedure(sig, Arc::new(Sneaky)).unwrap();
    let params = vec![Parameter::graph("g"), Parameter::table("t", &x)];
    db.register_write_procedure(Signature::new("test.load", params, &["c"]), Arc::new(Load))
        .unwrap();
    order
}

lpg_test! {
    /// Every form of an argument, and the ones refused.
    async fn arguments(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        register(&db);
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2}), (:P {x: 3})").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        rows(&s, "USE g2 INSERT (:P {x: 10}), (:P {x: 20})").await;
        let mut p = param("g", s.graph("/public/g2").await.unwrap());
        let t = rows(&s, "RETURN TABLE { FOR x IN [5, 6] RETURN 'a' AS y, x } AS t").await;
        p.insert("t".into(), t[0][0].clone());
        check_with(&s, &p, &[
            ("CALL test.total(TABLE { MATCH (p:P) RETURN p.x AS x })", "3, 6"),
            ("CALL test.total($t)", "2, 11"),
            ("CALL test.total(TABLE $t)", "2, 11"),
            ("TABLE t = { MATCH (p:P) RETURN p.x AS x } CALL test.total(t) YIELD total RETURN total", "6"),
            ("CALL test.columns(TABLE { RETURN 7 AS x })", "1, 7"),
            ("CALL test.columns($t)", "!22N11<22G03"),
            ("CALL test.columns(TABLE { RETURN 'a' AS x })", "!22N11<22G03"),
            ("CALL test.columns(TABLE { RETURN NULL AS x })", "1, 0"),
            ("CALL test.columns(NULL)", "!22N11<22004"),
            ("CALL test.maybe(NULL)", "NULL, NULL"),
            ("CALL test.maybe()", "NULL, NULL"),
            ("CALL test.total(1)", "!22N11<22G03<22N27"),
            ("CALL test.total(GRAPH g2)", "!22N11<22G03<22N27"),
            ("CALL test.total(NULL)", "!22N11<22G03<22N27"),
            ("CALL test.nodes(GRAPH g2)", "2"),
            ("CALL test.nodes($g)", "2"),
            ("CALL test.nodes(GRAPH CURRENT_GRAPH)", "3"),
            ("GRAPH g = g2 CALL test.nodes(g) YIELD c RETURN c", "2"),
            ("CALL test.nodes(1)", "!22N11<22G03<22N27"),
            ("CALL test.nodes(NULL)", "!22N11<22G03<22N27"),
            ("CALL test.nodesOr(NULL)", "NULL"),
            ("CALL test.nodesOr()", "NULL"),
            // One that depends on the row.
            ("FOR i IN [0, 1] LET g = CASE i WHEN 0 THEN GRAPH g2 ELSE GRAPH CURRENT_GRAPH END CALL test.nodes(g) YIELD c RETURN i, c", "0, 2; 1, 3"),
            ("MATCH (p:P) CALL test.total(TABLE { FOR i IN [1, 2] RETURN p.x * i AS x }) YIELD total RETURN p.x, total ORDER BY total", "1, 3; 2, 6; 3, 9"),
            // Its writes are the caller's.
            ("CALL test.load(GRAPH g2, TABLE { MATCH (p:P) RETURN p.x AS x }) ;; USE g2 MATCH (n:Loaded) RETURN SUM(n.x)", "6"),
            ("CALL test.load(GRAPH g2, TABLE { RETURN 1 AS x }) YIELD c RETURN c", "!42N02"),
            ("CALL test.sneaky(GRAPH g2)", "!42N02"),
            ("CALL test.sneaky(GRAPH CURRENT_GRAPH)", "!42N02"),
            ("RETURN 1 AS a NEXT CALL test.none(GRAPH g2) YIELD label RETURN label", "!42N08"),
        ]).await;
        rows(&s, "DROP GRAPH g2").await;
        check_with(&s, &p, &[("CALL test.nodes($g)", "!22G11"), ("CALL test.nodesOr($g)", "!22G11")]).await;
    }
}

lpg_test! {
    /// A table of 100 000 rows, in memory or in a file, within the cap.
    async fn a_large_table_is_streamed(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        register(&db);
        let l = Value::List((0..100_000).map(Value::Int).collect());
        let q = "CALL test.columns(TABLE { FOR x IN $l RETURN x })";
        let r = rows_with(&s, q, param("l", l.clone())).await.unwrap();
        assert_eq!(r, [[Value::Int(100_000), Value::Int(4_999_950_000)]]);
        let q = "TABLE t = { FOR x IN $l RETURN x, 'a text that makes the row longer' AS y } \
                 CALL test.total(t) YIELD rows, total RETURN rows, total, CARDINALITY(t) AS c";
        let r = rows_with(&s, q, param("l", l)).await.unwrap();
        assert_eq!(r, [[Value::Int(100_000), Value::Int(4_999_950_000), Value::Int(100_000)]]);
        let engine = db.engine_handle();
        let acc = engine.accountant();
        assert!(acc.peak() <= acc.cap(), "peak {} over cap {}", acc.peak(), acc.cap());
    }
}

/// A signature that names no type, a column twice or a reference as a default
/// is refused.
#[test]
fn signatures() {
    current(async {
        let dir = graph_dir();
        let db = create(dir.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let g = s.graph("/public/lpg").await.unwrap();
        for (i, p) in [
            Parameter::table("t", &[("x", "NOPE")]),
            Parameter::table("t", &[("x", "INT64; DROP")]),
            Parameter::table("t", &[("x", "")]),
            Parameter::table("t", &[("x", "INT64"), ("x", "INT64")]),
            Parameter::with_default("t", Value::List([g].into())),
        ]
        .into_iter()
        .enumerate()
        {
            let sig = Signature::new("test.bad", vec![p], &["rows", "total"]);
            let e = db.register_procedure(sig, Arc::new(Total)).unwrap_err();
            assert_eq!(e.code(), "22N11", "{i}: {e}");
        }
        drop(s);
        db.close().await.unwrap();
    });
}

/// The action READ is asked for a graph argument before the procedure starts,
/// also by `EXPLAIN`.
#[test]
fn a_graph_argument_is_authorised_before_the_call() {
    both(|| async {
        let dir = graph_dir();
        let auth = TestAuth::new();
        let db = create(dir.path(), &auth).await;
        let owner = session(&db, OWNER).await;
        let order = register(&db);
        rows(&owner, "CREATE GRAPH g2 ANY").await;
        let g2 = Object::Catalog("/public/g2".into());
        auth.refuse(Some("bob"), Action::Read, Some(g2));
        let bob = session(&db, "bob").await;
        let g = owner.graph("/public/g2").await.unwrap();
        for q in [
            "CALL test.nodes(GRAPH g2)",
            "CALL test.nodes($g)",
            "GRAPH v = $g CALL test.nodes(v) YIELD c RETURN c",
            "FOR i IN [1] LET v = CASE i WHEN 1 THEN GRAPH g2 ELSE NULL END CALL test.nodes(v) YIELD c RETURN c",
        ] {
            let e = rows_with(&bob, q, param("g", g.clone())).await.unwrap_err();
            assert_eq!(e.code(), "42NFF", "{q}: {e}");
        }
        assert_eq!(order.0.load(Ordering::SeqCst), 0);
        let e = bob
            .explain("CALL test.nodes(GRAPH g2)", Parameters::new())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "42NFF");
        assert_eq!(
            rows(&owner, "CALL test.nodes(GRAPH g2)").await,
            [[Value::Int(0)]]
        );
        drop((owner, bob));
        db.close().await.unwrap();
    });
}
