//! The framework-driven test of authorisation (rmp #112 coverage matrix):
//! seeded statements of one principal under seeded refusal sets, checked
//! against the requests the module documentation says each plan makes
//! (TS-23; FR-AUTH-001, FR-AUTH-002).

use std::collections::{BTreeMap, BTreeSet};

use super::{Action, Authoriser, BoxFuture, Object, ask_all};
use crate::api::{Database, Options, Session};
use crate::sync::{Arc, Mutex};
use crate::test_support::env::Suppress;
use crate::test_support::{OWNER, lpg_test};
use crate::types::Value;

/// The principal whose requests are refused at random.
const P: &str = "p";

/// The two graphs the statements use.
const GRAPHS: [&str; 2] = ["/public/lpg", "/public/g"];

/// An authoriser that records every request of [`P`] and refuses those
/// in its current refusal set; every other principal is allowed.
#[derive(Default)]
struct SeededAuth {
    refused: Mutex<BTreeSet<(Action, String)>>,
    asked: Mutex<Vec<(Action, String, String)>>,
}

impl SeededAuth {
    fn refuse(&self, set: BTreeSet<(Action, String)>) {
        *self.refused.lock().expect("refused") = set;
        self.asked.lock().expect("asked").clear();
    }

    fn asked(&self) -> Vec<(Action, String, String)> {
        self.asked.lock().expect("asked").clone()
    }
}

impl Authoriser for SeededAuth {
    fn authorise<'a>(
        &'a self,
        principal: &'a str,
        action: Action,
        object: &'a Object,
        owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        let allowed = principal != P || {
            let Object::Catalog(path) = object else {
                panic!("a statement asked about {object}")
            };
            self.asked
                .lock()
                .expect("asked")
                .push((action, path.clone(), owner.to_owned()));
            !self
                .refused
                .lock()
                .expect("refused")
                .contains(&(action, path.clone()))
        };
        Box::pin(async move { allowed })
    }
}

/// Runs `text` in `s` and reads every row.
async fn run(s: &Session, text: &str) -> Result<Vec<Vec<Value>>, crate::Error> {
    let mut stream = s.execute(text, BTreeMap::new()).await?;
    let mut rows = Vec::new();
    while let Some(r) = stream.next().await? {
        rows.push(r);
    }
    Ok(rows)
}

/// The single integer `text` returns to the owner's session.
async fn int(s: &Session, text: &str) -> i64 {
    match run(s, text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"))
        .as_slice()
    {
        [row] => match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("{text}: {other:?}"),
        },
        other => panic!("{text}: {other:?}"),
    }
}

/// The model of one graph: its `:N` nodes, and those whose `v` is 2.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    n: i64,
    set: i64,
}

lpg_test! {
    /// A seeded statement of one principal runs exactly when the authoriser
    /// allows every request its plan can perform (TRAVERSE and READ for a
    /// read graph, CREATE for an insert, SET PROPERTY for a `SET`, CREATE
    /// GRAPH for the created path); a refused one fails with 42NFF and
    /// changes nothing; each request is asked at most once, with the
    /// object's owner, and the asking stops at the first refusal.
    async fn a_statement_runs_iff_every_request_of_its_plan_is_allowed(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let auth = Arc::new(SeededAuth::default());
        let db: Database = ctx.new_database_with(Options::new(auth.clone())).await;
        let owner = db.session(OWNER, None, None).await.expect("owner session");
        run(&owner, "CREATE GRAPH /public/g ANY").await.expect("create g");
        let p = db.session(P, None, None).await.expect("p session");
        let mut model = [Counts::default(); 2];
        let mut created: Vec<(String, bool)> = Vec::new();
        let mut outcomes = [0usize; 2];
        for step in 0..ctx.at_least(40) {
            let gi = ctx.next_in(0..2usize);
            let g = GRAPHS[gi];
            let new_graph = format!("/public/x{step}");
            let kind = ctx.next_in(0..4u8);
            let (text, wants): (String, Vec<(Action, String)>) = match kind {
                0 => (
                    format!("USE {g} MATCH (n) RETURN count(*) AS c"),
                    vec![(Action::Traverse, g.into()), (Action::Read, g.into())],
                ),
                1 => (format!("USE {g} INSERT (:N {{v: 1}})"), vec![(Action::Create, g.into())]),
                2 => (
                    format!("USE {g} MATCH (n:N) SET n.v = 2"),
                    vec![
                        (Action::Traverse, g.into()),
                        (Action::Read, g.into()),
                        (Action::SetProperty, g.into()),
                    ],
                ),
                _ => (
                    format!("CREATE GRAPH {new_graph} ANY"),
                    vec![(Action::CreateGraph, new_graph.clone())],
                ),
            };
            // Each request that any statement of this step could make is
            // refused with probability 1/5.
            let mut universe: Vec<(Action, String)> = GRAPHS
                .iter()
                .flat_map(|g| {
                    [Action::Traverse, Action::Read, Action::Create, Action::SetProperty]
                        .map(|a| (a, (*g).to_owned()))
                })
                .collect();
            universe.push((Action::CreateGraph, new_graph.clone()));
            let refused: BTreeSet<(Action, String)> =
                universe.into_iter().filter(|_| ctx.next_in(0..5u8) == 0).collect();
            let allowed = wants.iter().all(|w| !refused.contains(w));
            auth.refuse(refused.clone());
            let got = run(&p, &text).await;
            let asked = auth.asked();
            let what = format!("step {step}: `{text}`, refused {refused:?}, asked {asked:?}");
            let pairs: Vec<(Action, String)> =
                asked.iter().map(|(a, o, _)| (*a, o.clone())).collect();
            let distinct: BTreeSet<&(Action, String)> = pairs.iter().collect();
            assert_eq!(distinct.len(), pairs.len(), "a request asked twice, {what}");
            assert!(pairs.iter().all(|r| wants.contains(r)), "a request outside the plan, {what}");
            assert!(asked.iter().all(|(_, _, o)| o == OWNER), "an owner other than {OWNER}, {what}");
            match (&got, allowed) {
                (Ok(_), true) => {
                    assert_eq!(distinct.len(), wants.len(), "a request not asked, {what}");
                }
                (Err(e), false) if e.code() == "42NFF" => {
                    let (last, before) = pairs.split_last().expect("a refusal was asked");
                    assert!(refused.contains(last), "the last request was allowed, {what}");
                    assert!(before.iter().all(|r| !refused.contains(r)), "asked after a refusal, {what}");
                }
                _ => panic!("{what}: got {got:?}, allowed {allowed}"),
            }
            outcomes[usize::from(allowed)] += 1;
            match kind {
                1 if allowed => model[gi].n += 1,
                2 if allowed => model[gi].set = model[gi].n,
                3 => created.push((new_graph, allowed)),
                _ => {}
            }
            for (i, g) in GRAPHS.iter().enumerate() {
                let n = int(&owner, &format!("USE {g} MATCH (n:N) RETURN count(*) AS c")).await;
                let set = int(&owner, &format!("USE {g} MATCH (n:N) WHERE n.v = 2 RETURN count(*) AS c")).await;
                assert_eq!(Counts { n, set }, model[i], "{g} after {what}");
            }
        }
        for (path, allowed) in created {
            let r = run(&owner, &format!("USE {path} MATCH (n) RETURN count(*) AS c")).await;
            match (r, allowed) {
                (Ok(_), true) => {}
                (Err(e), false) if e.code() == "42002" => {}
                (r, _) => panic!("{path}: allowed {allowed}, read {r:?}"),
            }
        }
        assert!(outcomes.iter().all(|&n| n > 0), "refused and allowed statements: {outcomes:?}");
        drop((owner, p));
        db.close().await.expect("close");
    }
}

/// An authoriser that allows only what `p` owns, and counts its answers.
#[derive(Default)]
struct OwnersOnly(Mutex<usize>);

impl Authoriser for OwnersOnly {
    fn authorise<'a>(
        &'a self,
        principal: &'a str,
        _: Action,
        _: &'a Object,
        owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        *self.0.lock().expect("count") += 1;
        Box::pin(async move { principal == owner })
    }
}

/// rmp #380, #394: two objects can have one path in a database that holds a
/// name with a `/`. Requests that differ only in their owner are both asked,
/// so that the principal's own object does not answer for a victim's;
/// identical ones are asked once.
#[test]
fn requests_that_differ_in_the_owner_are_both_asked() {
    let on = |owner: &str| {
        let object = Object::Catalog("/a/b/g".into());
        (Action::DropGraph, object, owner.to_owned())
    };
    let run = |requests: &[super::Request]| {
        let auth = OwnersOnly::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let r = runtime.block_on(ask_all(&auth, P, requests));
        let asked = *auth.0.lock().expect("count");
        (r.map_err(|e| e.code().to_string()), asked)
    };
    assert_eq!(run(&[on(P), on(P)]), (Ok(()), 1));
    assert_eq!(run(&[on(P), on("victim")]), (Err("42NFF".into()), 2));
}

/// Allows the owner's requests, those on what the principal owns, and
/// creating and dropping any graph; records the refused ones.
#[derive(Default)]
struct OwnedData(Mutex<Vec<(Action, String)>>);

impl Authoriser for OwnedData {
    fn authorise<'a>(
        &'a self,
        principal: &'a str,
        action: Action,
        object: &'a Object,
        owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        let allowed = principal == OWNER
            || principal == owner
            || matches!(action, Action::CreateGraph | Action::DropGraph);
        if !allowed {
            let mut refused = self.0.lock().expect("refused");
            refused.push((action, object.to_string()));
        }
        Box::pin(async move { allowed })
    }
}

lpg_test! {
    /// A program that creates a graph may use it as its owner, and never
    /// reads another principal's graph for having a statement that would
    /// create one of its name (GP18; rmp #543).
    async fn a_program_owns_only_the_graphs_it_creates(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let auth = Arc::new(OwnedData::default());
        let db: Database = ctx.new_database_with(Options::new(auth.clone())).await;
        let owner = db.session(OWNER, None, None).await.expect("owner session");
        run(&owner, "CREATE GRAPH /public/theirs ANY").await.expect("create");
        run(&owner, "USE /public/theirs INSERT (:S)").await.expect("insert");
        let p = db.session(P, None, None).await.expect("p session");
        let mine = "CREATE GRAPH /public/mine ANY \
             NEXT USE /public/mine INSERT (:A) \
             NEXT USE /public/mine MATCH (a) RETURN COUNT(*) AS n";
        assert_eq!(int(&p, mine).await, 1);
        assert!(auth.0.lock().expect("refused").is_empty());
        let count = "USE /public/theirs MATCH (s) RETURN COUNT(*) AS n";
        for text in [
            count.to_owned(),
            format!("CREATE GRAPH IF NOT EXISTS /public/theirs ANY NEXT {count}"),
            format!(
                "FOR i IN [1] FILTER FALSE \
                 CALL {{ CREATE OR REPLACE GRAPH /public/theirs ANY }} RETURN i NEXT {count}"
            ),
            // In one list: the graph is kept, so the copy would hold its data.
            "CREATE GRAPH IF NOT EXISTS /public/theirs ANY \
             CREATE GRAPH /public/twin ANY AS COPY OF /public/theirs"
                .to_owned(),
            "CREATE GRAPH IF NOT EXISTS /public/theirs ANY \
             NEXT RETURN 1 AS one \
             NEXT CREATE GRAPH /public/twin ANY AS COPY OF /public/theirs"
                .to_owned(),
        ] {
            auth.0.lock().expect("refused").clear();
            let e = run(&p, &text).await.expect_err(&text);
            assert_eq!(e.code(), "42NFF", "{text}: {e}");
            let refused = auth.0.lock().expect("refused").clone();
            assert!(
                refused.iter().all(|(a, o)| {
                    matches!(a, Action::Traverse | Action::Read) && o.contains("theirs")
                }) && !refused.is_empty(),
                "{text}: {refused:?}"
            );
        }
        drop((owner, p));
        db.close().await.expect("close");
    }
}
