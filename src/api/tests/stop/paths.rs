//! The path matcher (rmp #570) ends within the bound of the other loops of a
//! statement ([`super::long_loops_of_a_statement_stop`]) when it is stopped.

use super::*;

/// A search with 2^40 matches, with and without a selector, ends within a
/// second of its time limit, of `cancel` and of `terminate_transaction`.
#[test]
fn a_path_match_stops() {
    current(async {
        let f = Fixture::new().await;
        let s = f.session().await;
        rows(&s, &diamonds(40)).await;
        let tmp = f.path.join("tmp");
        let kept = files_under(&tmp);
        for select in ["", "ALL SHORTEST"] {
            let gql = format!(
                "MATCH p = {select} (a:D {{id: 0}}) ((x)-[:E]->{{2,2}}(y))+ (b:D {{id: 40}}) \
                 RETURN COUNT(p) AS n"
            );
            let plan = s.explain(&gql, Parameters::new()).await.unwrap();
            let mut plans = vec![plan];
            let mut names = Vec::new();
            while let Some(p) = plans.pop() {
                names.push(p.name.clone());
                plans.extend(p.children.iter().cloned());
            }
            assert!(names.iter().any(|n| n == "PathMatch"), "{gql}: {names:?}");
            for how in ["timed out", "cancelled", "terminated"] {
                let limit = ms(500);
                let s = f.session().await;
                if how == "timed out" {
                    s.set_limits(Limits {
                        time: Some(limit),
                        ..Limits::default()
                    });
                }
                let mut due = Instant::now() + limit;
                let (text, runner) = (gql.clone(), s.clone());
                let run = tokio::spawn(async move {
                    let r = rows_with(&runner, &text, Parameters::new()).await;
                    (r.map(drop), Instant::now())
                });
                if how != "timed out" {
                    tokio::time::sleep(limit).await;
                    let l = f.session().await;
                    let ids = l.list_transactions().await.unwrap();
                    assert_eq!(ids.len(), 1, "{gql} still runs");
                    due = Instant::now();
                    if how == "cancelled" {
                        assert!(s.cancel());
                    } else {
                        assert!(l.terminate_transaction(ids[0].id).await.unwrap());
                    }
                }
                let (r, at) = tokio::time::timeout(WAIT_BOUND, run)
                    .await
                    .unwrap_or_else(|_| panic!("{gql} {how} never ended"))
                    .unwrap();
                let e = r.expect_err(&gql);
                assert_eq!(e.code(), "25N14", "{gql} {how}: {e}");
                assert!(e.message().contains(how), "{gql}: {}", e.message());
                let late = at.saturating_duration_since(due);
                assert!(late <= ms(1_000), "{gql} {how}: {late:?} late");
                assert_eq!(files_under(&tmp), kept, "{gql} {how}");
            }
        }
        f.db.close().await.unwrap();
    });
}
