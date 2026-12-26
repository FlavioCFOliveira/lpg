//! The access mode of a transaction, from GQL text and from the API (GT02;
//! rmp #550).

use super::*;
use crate::proc::{
    Function, Parameter, ReadContext, ReadProcedure, Rows, Signature, WriteContext, WriteProcedure,
};
use crate::query::exec::Params;
use crate::test_support::lpg_test;
use crate::test_support::model::DbState;
use crate::{AccessMode, IndexKind, TransactionOptions};

/// Inserts a node through its context.
struct Writes;

impl WriteProcedure for Writes {
    fn call(&self, cx: &mut WriteContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.execute("INSERT (:ByProc)", &Params::new())?;
        Ok(Box::new(std::iter::once(Ok(vec![Value::Int(1)]))))
    }
}

/// Reads through its context, or tries to write.
struct Reads(&'static str);

impl ReadProcedure for Reads {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let r = cx.query(self.0, &Params::new())?;
        Ok(Box::new(r.into_iter().map(Ok)))
    }
}

/// A function that tries to write.
struct Sneaks;

impl Function for Sneaks {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Value, Error> {
        cx.query("INSERT (:Sneaky)", &Params::new())?;
        Ok(Value::Null)
    }
}

/// Every kind of statement that writes, at the top and nested, also where it
/// would find nothing to write.
const WRITES: [&str; 32] = [
    "INSERT (:P)",
    "INSERT (:P)-[:R]->(:P)",
    "USE g INSERT (:P)",
    "MATCH (n:P) INSERT (n)-[:R]->(:P)",
    "MATCH (n:P) SET n.x = 2",
    "MATCH (n:P) SET n = {x: 2}",
    "MATCH (n:P) SET n:Q",
    "MATCH (n:P) REMOVE n.x",
    "MATCH (n:P) REMOVE n:P",
    "MATCH (n:P) DETACH DELETE n",
    "MATCH (n:None) DETACH DELETE n",
    "MATCH ()-[e]->() DELETE e",
    "MATCH (n:P) SET n.x = 2 RETURN n.x AS x",
    "FOR i IN [1, 2] INSERT (:P {x: i}) RETURN i",
    "RETURN 1 AS x NEXT INSERT (:P {x: x})",
    "MATCH (n:P) CALL (n) { SET n.x = 3 } RETURN n.x AS x",
    "CALL { CALL { INSERT (:P) } }",
    "{ INSERT (:P) }",
    "USE g { INSERT (:P) }",
    "CALL t.write()",
    "MATCH (n:P) CALL t.write() YIELD x",
    "CREATE GRAPH z ANY",
    "CREATE GRAPH IF NOT EXISTS g ANY",
    "CREATE OR REPLACE GRAPH g ANY",
    "CREATE GRAPH z ANY AS COPY OF g",
    "CREATE GRAPH TYPE z AS {(:P)}",
    "CREATE GRAPH TYPE z AS COPY OF 'urn:x'",
    "CREATE SCHEMA /z",
    "DROP GRAPH g",
    "DROP GRAPH IF EXISTS none",
    "DROP GRAPH TYPE t",
    "DROP SCHEMA IF EXISTS /none",
];

/// Statements that only read.
const READS: [&str; 7] = [
    "MATCH (n) RETURN COUNT(*) AS c",
    "USE g MATCH (n) RETURN n.x AS x",
    "CALL t.read() YIELD c RETURN c",
    "MATCH (n:P) RETURN n.x AS x UNION ALL USE g MATCH (n:P) RETURN n.x AS x",
    "RETURN EXISTS {(:P)-[:R]->()} AS x",
    "SESSION SET VALUE $p = VALUE {MATCH (n) RETURN COUNT(*) AS c}",
    "SESSION RESET",
];

async fn fixture(db: &Database) -> Session {
    db.register_write_procedure(Signature::new("t.write", vec![], &["x"]), Arc::new(Writes))
        .unwrap();
    for (name, gql) in [
        ("t.read", "MATCH (n) RETURN COUNT(*) AS c"),
        ("t.sneaky", "INSERT (:Sneaky)"),
        ("t.sneaky_catalog", "CREATE GRAPH sneaky ANY"),
    ] {
        db.register_procedure(Signature::new(name, vec![], &["c"]), Arc::new(Reads(gql)))
            .unwrap();
    }
    db.register_function("t.sneaks", vec![Parameter::new("a")], "y", Arc::new(Sneaks))
        .unwrap();
    let s = session(db, OWNER).await;
    for q in [
        "INSERT (:P {x: 1})-[:R]->(:P {x: 1})",
        "CREATE GRAPH g ANY",
        "USE g INSERT (:P {x: 5})",
        "CREATE GRAPH TYPE t AS {(:P)}",
    ] {
        rows(&s, q).await;
    }
    s
}

lpg_test! {
    /// Every writing statement fails with 25G03 in a read-only transaction,
    /// begun by text or through the API and also when its plan is cached from
    /// a transaction that may write; the transaction is then aborted, ends
    /// with `ROLLBACK`, and nothing has changed.
    async fn a_read_only_transaction_refuses_every_write(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        let before = DbState::read(&db.engine_handle()).unwrap();
        // Compiled and rolled back in a transaction that may write.
        for q in WRITES {
            rows(&s, "START TRANSACTION READ WRITE").await;
            if let Err(e) = rows_with(&s, q, Parameters::new()).await {
                // No resolver and no `RETURN`: they fail for another reason.
                assert_ne!(e.code(), "25G03", "{q}: {e}");
                assert!(q.contains("urn:"), "{q}: {e}");
            }
            rows(&s, "ROLLBACK").await;
        }
        let begin = "START TRANSACTION READ ONLY";
        for q in WRITES {
            for api in [false, true] {
                let t = if api {
                    let options = TransactionOptions { access_mode: AccessMode::ReadOnly, ..TransactionOptions::default() };
                    Some(s.begin(options).await.unwrap())
                } else {
                    rows(&s, begin).await;
                    None
                };
                let e = match &t {
                    Some(t) => t.execute(q, Parameters::new()).await.map(drop).unwrap_err(),
                    None => error(&s, q).await,
                };
                assert_eq!(e.code(), "25G03", "{q}: {e}");
                assert_eq!(error(&s, READS[0]).await.code(), "25N05", "{q}");
                match t {
                    Some(t) => t.rollback().await.unwrap(),
                    None => drop(rows(&s, "ROLLBACK").await),
                }
            }
            // One program: the transaction ends with its failure.
            let e = error(&s, &format!("{begin} {q} COMMIT")).await;
            assert_eq!(e.code(), "25G03", "{q}: {e}");
            assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000", "{q}");
        }
        for q in ["CALL t.sneaky()", "CALL t.sneaky_catalog()", "CALL t.sneaks(1)"] {
            rows(&s, begin).await;
            assert_eq!(error(&s, q).await.code(), "42N02", "{q}");
            rows(&s, "ROLLBACK").await;
        }
        let after = DbState::read(&db.engine_handle()).unwrap();
        assert_eq!(before.diff(&after), None);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Reads and session commands work in a read-only transaction, which
    /// keeps its snapshot and commits; the mode ends with it, and a plan
    /// cached for one transaction serves the other.
    async fn a_read_only_transaction_reads(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        let other = session(&db, OWNER).await;
        for round in 0..2 {
            rows(&s, "START TRANSACTION READ ONLY").await;
            for q in READS {
                rows(&s, q).await;
            }
            let n = int(&s, READS[0]).await;
            rows(&other, "INSERT (:P)").await;
            assert_eq!(int(&s, READS[0]).await, n, "{round}");
            rows(&s, "COMMIT").await;
            assert_eq!(int(&s, READS[0]).await, n + 1, "{round}");
            // Read write again.
            rows(&s, "START TRANSACTION").await;
            rows(&s, "INSERT (:P)").await;
            rows(&s, "COMMIT").await;
            assert_eq!(int(&s, READS[0]).await, n + 2, "{round}");
        }
        assert_eq!(int(&s, "START TRANSACTION READ ONLY MATCH (n:P) RETURN COUNT(*) AS c COMMIT").await, 6);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The list of modes: one, or the same one again, in any case; two that
    /// differ fail with 42000 and start nothing.
    async fn the_list_of_access_modes(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        for (list, writes) in [
            ("", true),
            ("READ WRITE", true),
            ("read write, READ WRITE", true),
            ("READ ONLY", false),
            ("READ ONLY, read only", false),
        ] {
            rows(&s, &format!("START TRANSACTION {list}")).await;
            let r = rows_with(&s, "INSERT (:P)", Parameters::new()).await;
            assert_eq!(r.err().map(|e| e.code()), (!writes).then_some("25G03"), "{list}");
            rows(&s, "ROLLBACK").await;
        }
        for list in ["READ ONLY, READ WRITE", "READ WRITE, READ ONLY", "READ ONLY, READ ONLY, READ WRITE"] {
            for rest in ["", " INSERT (:P) COMMIT"] {
                let e = error(&s, &format!("START TRANSACTION {list}{rest}")).await;
                assert_eq!(e.code(), "42000", "{list}: {e}");
                assert!(e.position().is_some(), "{list}");
                assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000", "{list}");
            }
        }
        // Only read and write: any isolation is chosen through the API.
        for list in ["ISOLATION LEVEL SERIALIZABLE", "READ", "READ ONLY READ ONLY"] {
            assert_eq!(error(&s, &format!("START TRANSACTION {list}")).await.code(), "42001", "{list}");
        }
        assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 0);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The operations of the API that write in the active transaction fail
    /// with 25G03 too when it is read only.
    async fn api_writes_in_a_read_only_transaction_fail(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        let kind = IndexKind::SingleProperty;
        let index = s
            .create_index("/public/lpg", kind, crate::Entity::Node, "P", &["x"])
            .await
            .unwrap();
        super::auth::wait_builds(&db);
        let before = DbState::read(&db.engine_handle()).unwrap();
        rows(&s, "START TRANSACTION READ ONLY").await;
        assert_eq!(s.create_directory("/d").await.unwrap_err().code(), "25G03");
        rows(&s, "ROLLBACK").await;
        rows(&s, "START TRANSACTION READ ONLY").await;
        let e = s.drop_index("/public/lpg", index).await.unwrap_err();
        assert_eq!(e.code(), "25G03");
        rows(&s, "ROLLBACK").await;
        let after = DbState::read(&db.engine_handle()).unwrap();
        assert_eq!(before.diff(&after), None);
        db.close().await.unwrap();
    }
}
