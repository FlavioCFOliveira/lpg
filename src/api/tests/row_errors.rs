//! rmp #523: the rows before an error, through the public API (TS-20 Errors of
//! a row).

use super::*;
#[cfg(feature = "bolt")]
use crate::api::session::Remote;
use crate::proc::{
    Function, Parameter, ReadContext, ReadProcedure, Rows, Signature, WriteContext, WriteProcedure,
};
use crate::query::exec::Params;
use crate::test_support::graph_dir;

/// The integers of the first column that `text` returns, and the code of the
/// error after them.
async fn drain(s: &Session, text: &str) -> (Vec<i64>, Option<&'static str>) {
    let mut out = Vec::new();
    let mut st = match s.execute(text, Parameters::new()).await {
        Ok(st) => st,
        Err(e) => return (out, Some(e.code())),
    };
    loop {
        match st.next().await {
            Ok(Some(r)) => match r[0] {
                Value::Int(i) => out.push(i),
                ref other => panic!("{text}: {other:?}"),
            },
            Ok(None) => {
                assert!(st.summary().is_some(), "{text}");
                return (out, None);
            }
            Err(e) => return (out, Some(e.code())),
        }
    }
}

/// The four statements of the task, with the results of Neo4j 2026.09.0 for
/// their Cypher equivalents.
#[test]
fn statements_return_the_rows_before_an_error_as_neo4j_does() {
    both(|| async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let l = "FOR x IN [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0]";
        for (text, rows, code) in [
            ("RETURN 1 / x AS y LIMIT 5", 5, None),
            ("RETURN 1 / x AS y NEXT RETURN y LIMIT 2", 2, None),
            ("FILTER 1 / x = 1 RETURN x LIMIT 2", 2, None),
            ("RETURN 1 / x AS y", 10, Some("22012")),
        ] {
            let got = drain(&s, &format!("{l} {text}")).await;
            assert_eq!(got, (vec![1; rows], code), "{text}");
        }
        db.close().await.unwrap();
    });
}

/// Returns 1 and 2, then fails.
struct Part;

impl ReadProcedure for Part {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        Ok(Box::new((1..=3).map(|i| match i {
            3 => Err(Error::new(crate::gqlstatus::codes::C22012, "the third row")),
            i => Ok(vec![Value::Int(i)]),
        })))
    }
}

fn zero(args: &[Value]) -> Result<(), Error> {
    match args[0] {
        Value::Int(0) => Err(Error::new(crate::gqlstatus::codes::C22012, "a zero")),
        _ => Ok(()),
    }
}

/// `x`, or an error for 0.
struct NotZero;

impl Function for NotZero {
    fn call(&self, _: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
        zero(args).map(|()| args[0].clone())
    }
}

/// `1 / x`, computed by a statement of its own, whose failure ends the
/// transaction.
struct Nested;

impl Function for Nested {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
        let p = Params::from([("x".to_string(), args[0].clone())]);
        Ok(cx.query("RETURN 1 / $x AS y", &p)?.remove(0).remove(0))
    }
}

/// Inserts a node and returns 1, then fails.
struct Writes;

impl WriteProcedure for Writes {
    fn call(&self, cx: &mut WriteContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.execute("INSERT (:ByProc)", &Params::new())?;
        Ok(Box::new((1..=2).map(|i| {
            zero(&[Value::Int(2 - i)]).map(|()| vec![Value::Int(i)])
        })))
    }
}

/// The rows of a call come before its error, those of the calls before a
/// failing one too. A call that wrote and failed ends the transaction at once,
/// even if the application stops at a row before it.
#[test]
fn the_rows_of_calls_come_before_the_error_of_a_later_one() {
    both(|| async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let x = || vec![Parameter::new("x")];
        db.register_procedure(Signature::new("test.part", vec![], &["y"]), Arc::new(Part))
            .unwrap();
        db.register_function("test.not_zero", x(), "y", Arc::new(NotZero))
            .unwrap();
        db.register_function("test.nested", x(), "y", Arc::new(Nested))
            .unwrap();
        db.register_write_procedure(
            Signature::new("test.writes", vec![], &["y"]),
            Arc::new(Writes),
        )
        .unwrap();
        let s = session(&db, OWNER).await;
        let e = Some("22012");
        let l = "FOR x IN [1, 2, 0]";
        for (text, want) in [
            ("CALL test.part() YIELD y RETURN y".into(), (vec![1, 2], e)),
            (
                "CALL test.part() YIELD y RETURN y LIMIT 2".into(),
                (vec![1, 2], None),
            ),
            (
                format!("{l} CALL test.not_zero(x) YIELD y RETURN y"),
                (vec![1, 2], e),
            ),
            (
                format!("{l} CALL test.not_zero(x) YIELD y RETURN y LIMIT 2"),
                (vec![1, 2], None),
            ),
            // An argument that fails.
            (
                format!("{l} CALL test.not_zero(x + 0 * (1 / x)) YIELD y RETURN y"),
                (vec![1, 2], e),
            ),
            // The error, never that of the transaction it ended (25N05).
            (
                format!("{l} CALL test.nested(x) YIELD y RETURN y LIMIT 1"),
                (vec![], e),
            ),
            ("CALL test.writes()".into(), (vec![], e)),
        ] {
            assert_eq!(drain(&s, &text).await, want, "{text}");
        }
        assert_eq!(
            drain(&s, "MATCH (n) RETURN COUNT(*) AS n").await,
            (vec![0], None)
        );
        db.close().await.unwrap();
    });
}

/// The rows of the Bolt endpoint: whether there is another row is answered
/// without giving the error of that row, which the request for it gives, as
/// Neo4j 2026.09.0 does; a caller that passes the row, as `DISCARD` and
/// `COMMIT` do, gets the error at once, and so does one that asks again.
#[cfg(feature = "bolt")]
#[test]
fn a_row_that_fails_counts_as_one_more_row() {
    both(|| async {
        let d = graph_dir();
        let db = create(d.path(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let open = || async {
            let q = "FOR x IN [1, 1, 0] RETURN 1 / x AS y";
            let st = s.execute_with_contents(q, Parameters::new(), Remote::default());
            let mut st = st.await.unwrap();
            for _ in 0..2 {
                assert!(st.more().await.unwrap());
                assert!(st.row().await.unwrap().is_some());
                st.advance();
            }
            // Asked twice, the answer is the same.
            assert!(st.more().await.unwrap());
            assert!(st.more().await.unwrap());
            st
        };
        let code = |e: Error| e.code();
        let mut st = open().await;
        assert_eq!(
            st.row().await.map(|r| r.is_some()).map_err(code),
            Err("22012")
        );
        let mut st = open().await;
        st.skip(1);
        assert_eq!(st.more().await.map_err(code), Err("22012"));
        let mut st = open().await;
        st.skip(u64::MAX);
        assert_eq!(st.more().await.map_err(code), Err("22012"));
        let mut st = open().await;
        assert_eq!(st.drain().await.map_err(code), Err("22012"));
        // Passed before anything was read.
        for (n, want) in [(2, Ok(true)), (3, Err("22012")), (u64::MAX, Err("22012"))] {
            let q = "FOR x IN [1, 1, 0] RETURN 1 / x AS y";
            let st = s.execute_with_contents(q, Parameters::new(), Remote::default());
            let mut st = st.await.unwrap();
            st.skip(n);
            assert_eq!(st.more().await.map_err(code), want, "{n} rows passed");
        }
        db.close().await.unwrap();
    });
}
