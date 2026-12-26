//! What the smallest memory caps do to calls that change the schema (rmp
//! #612).

use super::*;
use crate::test_support::env::MIN_CAP;
use crate::test_support::{graph_dir, lpg_test};
use crate::{ConstraintKind, Entity, IndexKind};

/// The numbers of constraints and of indexes.
async fn schema(s: &Session) -> (usize, usize) {
    let constraints = rows(s, "CALL show_constraints()").await.len();
    (constraints, rows(s, "CALL show_indexes()").await.len())
}

/// `ok`, or the GQLSTATUS of the failure of `gql`.
async fn status(s: &Session, gql: &str) -> String {
    match rows_with(s, gql, Parameters::new()).await {
        Ok(_) => "ok".into(),
        Err(e) => e.code().to_string(),
    }
}

async fn open(dir: &Path, auth: &Arc<TestAuth>, cap: u64) -> Database {
    let sink = Arc::new(RecordingSink::default());
    Database::open(dir, no_flush(), cap, options(auth, &sink))
        .await
        .expect("open")
}

/// The caps from the smallest on, on one database: the call fails with 51N72
/// and changes nothing, until a cap holds it. The number of refusals.
async fn until_it_fits(index: bool) -> u32 {
    let dir = graph_dir();
    let auth = Arc::new(TestAuth::default());
    let db = create(dir.path(), &auth).await;
    let s = session(&db, OWNER).await;
    rows(&s, "INSERT (:N {v: 1}), (:N {v: 2})").await;
    let before = schema(&s).await;
    drop((s, db));
    for n in 0.. {
        let cap = MIN_CAP << n;
        assert!(cap <= CAP, "no cap up to {CAP} is enough");
        let db = open(dir.path(), &auth, cap).await;
        let s = session(&db, OWNER).await;
        let made = if index {
            let kind = IndexKind::SingleProperty;
            s.create_index("/public/lpg", kind, Entity::Node, "N", &["v"])
                .await
        } else {
            let kind = ConstraintKind::Unique;
            s.create_constraint("/public/lpg", kind, Entity::Node, "N", &["v"])
                .await
        };
        match made {
            Ok(_) => {
                let more = usize::from(!index);
                assert_eq!(schema(&s).await, (before.0 + more, before.1 + 1));
                drop((s, db));
                // The cap that held it may not hold a statement that writes.
                let db = open(dir.path(), &auth, CAP).await;
                let s = session(&db, OWNER).await;
                let want = if index { "ok" } else { "22N79" };
                assert_eq!(status(&s, "INSERT (:N {v: 1})").await, want);
                return n;
            }
            Err(e) => assert_eq!(e.code(), "51N72", "a cap of {cap}: {e}"),
        }
        // The session goes on, without what was not created.
        assert_eq!(schema(&s).await, before, "a cap of {cap}");
        let count = rows(&s, "MATCH (n:N) RETURN COUNT(n)").await;
        assert_eq!(count, [[Value::Int(2)]], "a cap of {cap}");
        let problems = db.check_integrity().await.expect("a check").problems;
        assert!(problems.is_empty(), "a cap of {cap}: {problems:?}");
    }
    unreachable!("a cap is enough or too large")
}

lpg_test! {
    async fn a_constraint_that_the_cap_cannot_hold_leaves_nothing(_ctx) {
        let refused = until_it_fits(false).await;
        assert!(refused > 0, "the smallest cap holds the constraint");
    }
}

lpg_test! {
    async fn an_index_that_the_cap_cannot_hold_leaves_nothing(_ctx) {
        until_it_fits(true).await;
    }
}
