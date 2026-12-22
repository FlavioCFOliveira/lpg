//! What each statement and operation asks the authoriser, and what a
//! refusal leaves behind (TS-23; FR-AUTH-001 to FR-AUTH-005; rmp #380,
//! #381, #394, #401, #405, #428, #429).

use std::collections::BTreeMap;

use super::bulk::Mkdir;
use super::obs::{Recorder, recorded};
use super::*;
use crate::algo::config::Ty;
use crate::algo::{AlgoMode, ArgDefault};
use crate::auth::Request;
use crate::proc::{
    Body, Function, Procs, ReadContext, ReadProcedure, Rows, Signature, WriteContext,
    WriteProcedure,
};
use crate::query::exec::Params;
use crate::test_support::graph_dir;
use crate::{
    ExportScope, Format, ImportRequest, ImportTarget, InputFile, OnInvalid, TransactionOptions,
};

/// The principal under test; [`OWNER`] is always allowed everything.
const P: &str = "p";

/// The default graph.
const G: &str = "/public/lpg";

fn at(path: &str) -> Object {
    Object::Catalog(path.into())
}

fn on(action: Action, path: &str) -> (Action, Object) {
    (action, at(path))
}

/// `TRAVERSE` and `READ` on the default graph, then `more`.
fn reads(more: &[(Action, Object)]) -> Vec<(Action, Object)> {
    let mut out = vec![on(Action::Traverse, G), on(Action::Read, G)];
    out.extend_from_slice(more);
    out
}

fn list(items: Vec<Value>) -> Value {
    Value::List(items.into())
}

fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::Record(fields.into_iter().map(|(n, v)| (n.into(), v)).collect())
}

/// The code of the error of `gql` with `params` in `s`, or `None`.
async fn code(s: &Session, gql: &str, params: Parameters) -> Option<String> {
    rows_with(s, gql, params)
        .await
        .err()
        .map(|e| e.code().to_string())
}

/// The code of the error `explain` gives, or `None`.
async fn explain_code(s: &Session, gql: &str, params: Parameters) -> Option<String> {
    s.explain(gql, params)
        .await
        .err()
        .map(|e| e.code().to_string())
}

fn refused() -> Option<String> {
    Some("42NFF".into())
}

/// What the statements of these tests can change, as [`OWNER`] sees it.
async fn state(s: &Session) -> Vec<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    for q in [
        "MATCH (n) RETURN count(*) AS c, sum(n.v) AS v, count(n.x) AS x",
        "MATCH (n:P) RETURN count(*) AS c",
        "MATCH (n:L) RETURN count(*) AS c",
        "MATCH ()-[e]->() RETURN count(*) AS c, sum(e.w) AS w",
        "CALL show_catalog() YIELD name, type RETURN name, type ORDER BY name",
        "USE /public/h MATCH (n) RETURN count(*) AS c",
    ] {
        out.push(rows(s, q).await);
    }
    out
}

/// A database whose default graph holds two `:P` nodes joined by an `:R`
/// edge and a `:Lone` node, beside the graph `/public/h` with one node, the
/// graph type `/public/t` and the empty schema `/s`.
async fn fixture(dir: &Path, auth: &Arc<TestAuth>) -> (Database, Session, Session) {
    let db = create(dir, auth).await;
    let owner = session(&db, OWNER).await;
    for q in [
        "INSERT (:P {v: 1, secret: 41})-[:R {w: 5}]->(:P {v: 2, secret: 42})",
        "INSERT (:Lone {v: 3, secret: 43})",
        "CREATE GRAPH /public/h ANY",
        "USE /public/h INSERT (:H {secret: 44})",
        "CREATE GRAPH TYPE /public/t { (:A {p STRING}) }",
        "CREATE SCHEMA /s",
    ] {
        rows(&owner, q).await;
    }
    let p = session(&db, P).await;
    (db, owner, p)
}

/// Every kind of write statement, with exactly what it asks.
fn writes() -> Vec<(&'static str, Vec<(Action, Object)>)> {
    let create_new = |a, path| vec![on(a, path)];
    vec![
        ("INSERT (:Q {v: 1})", vec![on(Action::Create, G)]),
        (
            "MATCH (a:P {v: 1}), (b:P {v: 2}) INSERT (b)-[:R {w: 1}]->(a)",
            reads(&[on(Action::Create, G)]),
        ),
        (
            "MATCH (n:P) SET n.v = 9",
            reads(&[on(Action::SetProperty, G)]),
        ),
        (
            "MATCH (n:P) SET n = {v: 9}",
            reads(&[on(Action::SetProperty, G)]),
        ),
        ("MATCH (n:P) SET n:L", reads(&[on(Action::SetLabel, G)])),
        (
            "MATCH (n:P) REMOVE n.v",
            reads(&[on(Action::SetProperty, G)]),
        ),
        (
            "MATCH (n:P) REMOVE n:P",
            reads(&[on(Action::RemoveLabel, G)]),
        ),
        (
            "MATCH (n:P) SET n:L, n.v = 9",
            reads(&[on(Action::SetLabel, G), on(Action::SetProperty, G)]),
        ),
        (
            "MATCH (n:P) DETACH DELETE n",
            reads(&[on(Action::Delete, G)]),
        ),
        ("MATCH (n:Lone) DELETE n", reads(&[on(Action::Delete, G)])),
        (
            "MATCH ()-[e:R]->() DELETE e",
            reads(&[on(Action::Delete, G)]),
        ),
        (
            "CALL gds.pageRank.write({writeProperty: 'x'})",
            reads(&[
                on(Action::SetProperty, G),
                (
                    Action::ExecuteProcedure,
                    Object::Routine("gds.pageRank.write".into()),
                ),
            ]),
        ),
        (
            "CREATE GRAPH /public/new ANY",
            create_new(Action::CreateGraph, "/public/new"),
        ),
        (
            "CREATE OR REPLACE GRAPH /public/new ANY",
            create_new(Action::CreateGraph, "/public/new"),
        ),
        (
            "CREATE OR REPLACE GRAPH /public/h ANY",
            vec![
                on(Action::CreateGraph, "/public/h"),
                on(Action::DropGraph, "/public/h"),
            ],
        ),
        (
            "DROP GRAPH /public/h",
            vec![on(Action::DropGraph, "/public/h")],
        ),
        (
            "CREATE GRAPH TYPE /public/nt { (:A) }",
            create_new(Action::CreateGraphType, "/public/nt"),
        ),
        (
            "CREATE OR REPLACE GRAPH TYPE /public/nt { (:A) }",
            create_new(Action::CreateGraphType, "/public/nt"),
        ),
        (
            "CREATE OR REPLACE GRAPH TYPE /public/t { (:B) }",
            vec![
                on(Action::CreateGraphType, "/public/t"),
                on(Action::DropGraphType, "/public/t"),
            ],
        ),
        (
            "DROP GRAPH TYPE /public/t",
            vec![on(Action::DropGraphType, "/public/t")],
        ),
        ("CREATE SCHEMA /s2", create_new(Action::CreateSchema, "/s2")),
        ("DROP SCHEMA /s", vec![on(Action::DropSchema, "/s")]),
    ]
}

/// rmp #380, #394, #428: every kind of write statement asks exactly its
/// actions; it fails with 42NFF and changes nothing when all are refused,
/// and when any one of them is, `explain` included; it runs when they are
/// all allowed and nothing else is.
#[test]
fn every_kind_of_write_asks_its_actions_and_a_refusal_changes_nothing() {
    current(async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let before = state(&owner).await;
        for (gql, wants) in writes() {
            auth.allow_only(&[]);
            assert_eq!(code(&p, gql, Parameters::new()).await, refused(), "{gql}");
            assert_eq!(state(&owner).await, before, "{gql}, all refused");
            for i in 0..wants.len() {
                let mut allowed = wants.clone();
                let missing = allowed.remove(i);
                auth.allow_only(&allowed);
                let why = format!("{gql} without {missing:?}");
                assert_eq!(code(&p, gql, Parameters::new()).await, refused(), "{why}");
                let explained = explain_code(&p, gql, Parameters::new()).await;
                assert_eq!(explained, refused(), "explain {why}");
                assert_eq!(state(&owner).await, before, "{why}");
            }
            auth.allow_only(&wants);
            let wants: BTreeSet<_> = wants.into_iter().collect();
            auth.clear();
            let explained = explain_code(&p, gql, Parameters::new()).await;
            assert_eq!(explained, None, "explain {gql}");
            assert_eq!(auth.take_pairs(P), wants, "explain {gql}");
            let tx = p.begin(TransactionOptions::default()).await.unwrap();
            drain(&tx, gql, Parameters::new())
                .await
                .unwrap_or_else(|e| panic!("{gql}: {e}"));
            assert_eq!(auth.take_pairs(P), wants, "{gql}");
            tx.rollback().await.unwrap();
            assert_eq!(state(&owner).await, before, "{gql}, rolled back");
        }
        db.close().await.unwrap();
    });
}

/// rmp #380, the audit's cases: a principal allowed to read cannot delete;
/// one allowed to set properties cannot change labels.
#[test]
fn delete_and_label_changes_are_refused_on_their_own_actions() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let before = state(&owner).await;
        auth.allow_only(&reads(&[]));
        let gql = "MATCH (n:P) DETACH DELETE n";
        assert_eq!(code(&p, gql, Parameters::new()).await, refused());
        auth.allow_only(&reads(&[on(Action::SetProperty, G)]));
        for gql in ["MATCH (n:P) SET n:L", "MATCH (n:P) REMOVE n:P"] {
            assert_eq!(code(&p, gql, Parameters::new()).await, refused(), "{gql}");
        }
        assert_eq!(state(&owner).await, before);
        db.close().await.unwrap();
    });
}

/// Deletes every `:P` node through nested GQL.
struct Eraser;

impl WriteProcedure for Eraser {
    fn call(&self, cx: &mut WriteContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.execute("MATCH (n:P) DETACH DELETE n", &Params::new())?;
        Ok(Box::new(std::iter::empty()))
    }
}

/// Counts its calls and touches no data.
#[derive(Default)]
struct Entered(AtomicUsize);

impl ReadProcedure for Entered {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(std::iter::once(Ok(vec![Value::Int(1)]))))
    }
}

impl Function for Entered {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Value, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Value::Int(1))
    }
}

fn execute(action: Action, name: &str) -> (Action, Object) {
    (action, Object::Routine(name.into()))
}

/// rmp #429: a refused procedure or function fails with 42NFF without
/// being entered: called alone, after a match, in a subquery and by
/// `explain`. An allowed one runs, asks once, and names no owner.
#[test]
fn a_refused_routine_is_never_entered() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, _owner, p) = fixture(d.path(), &auth).await;
        let (procedure, function) = (Arc::new(Entered::default()), Arc::new(Entered::default()));
        db.register_procedure(
            Signature::new("app.proc", vec![], &["x"]),
            procedure.clone(),
        )
        .unwrap();
        db.register_function("app.func", vec![], "x", function.clone())
            .unwrap();
        for (name, action, entered) in [
            ("app.proc", Action::ExecuteProcedure, &procedure),
            ("app.func", Action::ExecuteFunction, &function),
        ] {
            let calls = [
                (format!("CALL {name}() YIELD x RETURN x"), false),
                (
                    format!("MATCH (n:Lone) CALL {name}() YIELD x RETURN x"),
                    true,
                ),
                (
                    format!(
                        "MATCH (n:Lone) RETURN VALUE {{ CALL {name}() YIELD x RETURN x }} AS x"
                    ),
                    true,
                ),
            ];
            for (gql, matches) in calls {
                let data = if matches { reads(&[]) } else { Vec::new() };
                auth.allow_only(&data);
                assert_eq!(code(&p, &gql, Parameters::new()).await, refused(), "{gql}");
                let explained = explain_code(&p, &gql, Parameters::new()).await;
                assert_eq!(explained, refused(), "explain {gql}");
                assert_eq!(entered.0.load(Ordering::SeqCst), 0, "{gql} was entered");
                let mut all = data;
                all.push(execute(action, name));
                auth.allow_only(&all);
                assert_eq!(explain_code(&p, &gql, Parameters::new()).await, None);
                assert_eq!(entered.0.load(Ordering::SeqCst), 0, "explain {gql}");
                auth.clear();
                assert_eq!(rows(&p, &gql).await, [[Value::Int(1)]], "{gql}");
                assert_eq!(entered.0.swap(0, Ordering::SeqCst), 1, "{gql}");
                let asked: Vec<_> = auth
                    .requests()
                    .into_iter()
                    .filter(|r| r.1 == action)
                    .collect();
                let want = (
                    P.into(),
                    action,
                    Object::Routine(name.into()),
                    String::new(),
                );
                assert_eq!(asked, [want], "{gql}");
            }
        }
        db.close().await.unwrap();
    });
}

/// rmp #380, #429: an allowed procedure's nested statements are authorised
/// as the caller's own; a refused one changes nothing.
#[test]
fn an_allowed_routine_still_has_its_data_checked() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        db.register_write_procedure(
            Signature::new("app.erase", vec![], &["x"]),
            Arc::new(Eraser),
        )
        .unwrap();
        let before = state(&owner).await;
        let run = execute(Action::ExecuteProcedure, "app.erase");
        let gql = "CALL app.erase()";
        for allowed in [
            vec![run.clone()],
            reads(std::slice::from_ref(&run)),
            reads(&[on(Action::Delete, G)]),
        ] {
            auth.allow_only(&allowed);
            assert_eq!(
                code(&p, gql, Parameters::new()).await,
                refused(),
                "{allowed:?}"
            );
            assert_eq!(state(&owner).await, before, "{allowed:?}");
        }
        auth.allow_only(&reads(&[run, on(Action::Delete, G)]));
        rows(&p, gql).await;
        assert_eq!(int(&owner, "MATCH (n:P) RETURN count(*) AS c").await, 0);
        db.close().await.unwrap();
    });
}

/// The routines that ask nothing to be executed, by TS-23.
const FREE: [&str; 6] = [
    "point",
    "point.distance",
    "show_catalog",
    "show_constraints",
    "show_indexes",
    "show_transactions",
];

/// rmp #381, #429: over the whole registry, every built-in routine that
/// can read the graph declares `TRAVERSE` and `READ`, and every routine but
/// [`FREE`] asks its execute action.
#[test]
fn every_built_in_routine_declares_what_it_does() {
    let procs = Procs::builtins();
    let names = procs.registry.read().unwrap().names();
    assert!(names.len() > 100, "{}", names.len());
    for name in names {
        let r = procs.get(&name).unwrap();
        let function =
            name.starts_with("gds.similarity.") || name.starts_with("gds.linkprediction.");
        // `gds.similarity.` is also a prefix of no algorithm's name.
        assert_eq!(function, matches!(r.get().body, Body::Gds(_)), "{name}");
        let want = if FREE.contains(&name.as_str()) {
            None
        } else if function {
            Some(Action::ExecuteFunction)
        } else {
            Some(Action::ExecuteProcedure)
        };
        assert_eq!(r.execute(), want, "{name}");
        let declared = r.requests();
        let reads_nothing = FREE.contains(&name.as_str()) || name.starts_with("gds.similarity.");
        for a in [Action::Traverse, Action::Read] {
            assert_eq!(
                declared.contains(&(a, false)),
                !reads_nothing,
                "{name} {a:?}"
            );
        }
    }
}

/// The nodes `(a, b, lone)` of the default graph, as values.
async fn nodes(owner: &Session) -> [Value; 3] {
    let mut out = Vec::new();
    for q in [
        "MATCH (n:P {v: 1}) RETURN n",
        "MATCH (n:P {v: 2}) RETURN n",
        "MATCH (n:Lone) RETURN n",
    ] {
        out.push(rows(owner, q).await[0][0].clone());
    }
    out.try_into().unwrap()
}

/// rmp #381, the audit's four statements and their like: an element that
/// comes in a parameter, at any depth, is neither read nor written without
/// its action.
#[test]
fn an_element_in_a_parameter_is_authorised() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let [a, b, _] = nodes(&owner).await;
        let before = state(&owner).await;
        let mut params = Parameters::new();
        params.insert("n".into(), a.clone());
        params.insert("a".into(), a.clone());
        params.insert("b".into(), b.clone());
        params.insert("l".into(), list(vec![b]));
        params.insert("rows".into(), list(vec![record(vec![("n", a)])]));
        let used = |gql: &str| -> Parameters {
            params
                .iter()
                .filter(|(k, _)| gql.contains(&format!("${k}")))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let link = |name: &str| execute(Action::ExecuteFunction, name);
        let total = "gds.linkprediction.totalNeighbors";
        let same = "gds.linkprediction.sameCommunity";
        let create = on(Action::Create, G);
        let read = on(Action::Read, G);
        // Each with what it needs, the last one refused on its own.
        let cases: Vec<(&str, Vec<(Action, Object)>)> = vec![
            ("DETACH DELETE $n", vec![on(Action::Delete, G)]),
            (
                "CALL gds.linkprediction.totalNeighbors($a, $b)",
                vec![link(total), on(Action::Traverse, G), read.clone()],
            ),
            (
                "CALL gds.linkprediction.sameCommunity($a, $b, 'secret')",
                vec![link(same), on(Action::Traverse, G), read.clone()],
            ),
            (
                "INSERT (x:X {v: $n.secret}) RETURN x.v AS v",
                vec![create.clone(), read.clone()],
            ),
            ("RETURN $n.secret AS v", vec![read.clone()]),
            (
                "FOR m IN $l INSERT (:X {v: m.secret})",
                vec![create.clone(), read.clone()],
            ),
            (
                "FOR r IN $rows INSERT (:X {v: r.n.secret})",
                vec![create, read],
            ),
        ];
        for (gql, needs) in cases {
            auth.allow_only(&[]);
            assert_eq!(code(&p, gql, used(gql)).await, refused(), "{gql}");
            assert_eq!(explain_code(&p, gql, used(gql)).await, refused(), "{gql}");
            auth.allow_only(&needs[..needs.len() - 1]);
            assert_eq!(code(&p, gql, used(gql)).await, refused(), "{gql}");
            assert_eq!(state(&owner).await, before, "{gql}");
            auth.allow_only(&needs);
            let tx = p.begin(TransactionOptions::default()).await.unwrap();
            drain(&tx, gql, used(gql))
                .await
                .unwrap_or_else(|e| panic!("{gql}: {e}"));
            tx.rollback().await.unwrap();
        }
        db.close().await.unwrap();
    });
}

/// rmp #381: parameters without an element ask no `READ`, so a principal
/// allowed only `CREATE` loads records.
#[test]
fn records_without_elements_ask_only_create() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        auth.allow_only(&[on(Action::Create, G)]);
        auth.clear();
        let row = |v: i64| record(vec![("v", Value::Int(v))]);
        let gql = "FOR r IN $rows INSERT (:Loaded {v: r.v})";
        let params = param("rows", list(vec![row(1), row(2)]));
        rows_with(&p, gql, params).await.unwrap();
        assert_eq!(auth.take_pairs(P), [on(Action::Create, G)].into());
        assert_eq!(
            int(&owner, "MATCH (n:Loaded) RETURN sum(n.v) AS v").await,
            3
        );
        db.close().await.unwrap();
    });
}

/// rmp #381: a query-result export writes the contents of an element only
/// if `TRAVERSE` and `READ` are allowed on the graph that holds it, here
/// one the statement does not name. A refusal leaves no file.
#[test]
fn an_exported_parameter_element_is_authorised_on_its_own_graph() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(&d.path().join("db").tap_mkdir(), &auth).await;
        let out = d.path().join("out").tap_mkdir();
        let hidden = rows(&owner, "USE /public/h MATCH (n) RETURN n").await[0][0].clone();
        let scope = ExportScope::Query {
            gql: "RETURN $n AS n".into(),
            parameters: param("n", hidden),
        };
        for allowed in [
            reads(&[]),
            reads(&[on(Action::Traverse, "/public/h")]),
            reads(&[on(Action::Read, "/public/h")]),
        ] {
            auth.allow_only(&allowed);
            let e = p
                .export(scope.clone(), Format::JsonLines, &out, &["r.jsonl"])
                .await
                .unwrap_err();
            assert_eq!(e.code(), "42NFF", "{allowed:?}");
            assert_eq!(files(&out), BTreeMap::new(), "{allowed:?}");
        }
        auth.allow_only(&[
            on(Action::Traverse, "/public/h"),
            on(Action::Read, "/public/h"),
        ]);
        p.export(scope, Format::JsonLines, &out, &["r.jsonl"])
            .await
            .unwrap();
        let text = std::fs::read_to_string(out.join("r.jsonl")).unwrap();
        assert!(text.contains("44"), "{text}");
        db.close().await.unwrap();
    });
}

/// The files of `dir` with their bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect()
}

/// rmp #394: `CREATE OR REPLACE` asks the drop with the replaced object's
/// own owner and the create with the parent's; within one list of
/// statements, an object the list created is the principal's.
#[test]
fn a_replacement_asks_the_drop_with_the_objects_owner() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, _owner, p) = fixture(d.path(), &auth).await;
        let other = session(&db, "other").await;
        rows(&other, "CREATE GRAPH /public/hidden ANY").await;
        rows(&other, "CREATE GRAPH TYPE /public/ht { (:A) }").await;
        rows(&other, "USE /public/hidden INSERT (:N)").await;
        for (gql, path, creates, drops) in [
            (
                "CREATE OR REPLACE GRAPH /public/hidden ANY",
                "/public/hidden",
                Action::CreateGraph,
                Action::DropGraph,
            ),
            (
                "CREATE OR REPLACE GRAPH TYPE /public/ht { (:B) }",
                "/public/ht",
                Action::CreateGraphType,
                Action::DropGraphType,
            ),
        ] {
            auth.allow_only(&[on(creates, path), on(Action::Create, path)]);
            assert_eq!(code(&p, gql, Parameters::new()).await, refused(), "{gql}");
            auth.allow_all();
            auth.clear();
            assert_eq!(explain_code(&p, gql, Parameters::new()).await, None);
            let asked: BTreeSet<_> = auth.requests().into_iter().map(|r| (r.1, r.3)).collect();
            let want = [(creates, OWNER.to_string()), (drops, "other".to_string())];
            assert_eq!(asked, want.into(), "{gql}");
        }
        let left = "USE /public/hidden MATCH (n) RETURN count(*) AS c";
        assert_eq!(int(&other, left).await, 1);
        auth.clear();
        let twice = "CREATE GRAPH /public/w ANY CREATE OR REPLACE GRAPH /public/w ANY";
        assert_eq!(explain_code(&p, twice, Parameters::new()).await, None);
        let asked = auth.requests();
        assert!(
            asked
                .iter()
                .any(|r| r.1 == Action::DropGraph && r.2 == at("/public/w") && r.3 == P),
            "{asked:?}"
        );
        db.close().await.unwrap();
    });
}

/// rmp #428: `show_catalog` leaves out what the principal may not access,
/// with the inline type of a refused graph; a deny-all authoriser gives an
/// empty list, and `explain` of a read 42NFF. FR-AUTH-005: a refused graph
/// and a missing one keep their own codes.
#[test]
fn the_catalog_listing_and_explain_respect_refusals() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        rows(&owner, "CREATE GRAPH /public/typed { (:A {p STRING}) }").await;
        let listing = "CALL show_catalog() YIELD name RETURN name ORDER BY name";
        let all = rows(&owner, listing).await;
        assert!(all.len() >= 7, "{all:?}");
        assert_eq!(rows(&p, listing).await, all);
        auth.refuse(Some(P), Action::Traverse, Some(at("/public/h")));
        let mut want = all.clone();
        want.retain(|r| r[0] != string("/public/h"));
        assert_eq!(want.len(), all.len() - 1);
        assert_eq!(rows(&p, listing).await, want);
        auth.refuse(Some(P), Action::Traverse, Some(at("/public/typed")));
        let of_typed = |r: &Vec<Value>| match &r[0] {
            Value::String(s) => s.ends_with("typed"),
            _ => false,
        };
        want.retain(|r| !of_typed(r));
        assert_eq!(want.len(), all.len() - 3, "the graph and its inline type");
        assert_eq!(rows(&p, listing).await, want);
        // An allowed graph is listed although its schema is refused.
        auth.allow_only(&[on(Action::Traverse, G)]);
        assert_eq!(rows(&p, listing).await, [[string(G)]]);
        auth.allow_only(&[]);
        assert_eq!(rows(&p, listing).await, Vec::<Vec<Value>>::new());
        let read = "MATCH (n:P) RETURN n.v AS v";
        assert_eq!(code(&p, read, Parameters::new()).await, refused());
        assert_eq!(explain_code(&p, read, Parameters::new()).await, refused());
        for (gql, want) in [
            ("USE /public/h MATCH (n) RETURN n", "42NFF"),
            ("USE /public/none MATCH (n) RETURN n", "42002"),
        ] {
            let got = code(&p, gql, Parameters::new()).await;
            assert_eq!(got.as_deref(), Some(want), "{gql}");
        }
        db.close().await.unwrap();
    });
}

/// FR-AUTH-004: the operations of the database handle succeed under an
/// authoriser that refuses everything, and ask it nothing.
#[test]
fn the_database_handle_asks_nothing() {
    both(|| async {
        let (d, b) = (graph_dir(), graph_dir());
        let auth = TestAuth::new();
        let db = create(d.path(), &auth).await;
        auth.allow_only(&[]);
        let s = session(&db, P).await;
        db.register_procedure(
            Signature::new("app.proc", vec![], &["x"]),
            Arc::new(Entered::default()),
        )
        .unwrap();
        db.register_function("app.func", vec![], "x", Arc::new(Entered::default()))
            .unwrap();
        db.register_write_procedure(
            Signature::new("app.erase", vec![], &["x"]),
            Arc::new(Eraser),
        )
        .unwrap();
        assert!(db.routines().contains(&"app.erase".to_string()));
        db.backup(b.path()).await.unwrap();
        db.check_integrity().await.unwrap();
        drop(s);
        db.close().await.unwrap();
        assert_eq!(auth.requests(), []);
    });
}

/// rmp #405: under an authoriser that refuses everything, an import of each
/// format and scope fails with 42NFF, creates no file and leaves an
/// existing report as it was.
#[test]
fn a_refused_import_touches_no_file() {
    current(async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(&d.path().join("db").tap_mkdir(), &auth).await;
        let out = d.path().join("out").tap_mkdir();
        let graph = || ExportScope::Graph(G.into());
        let target = || ImportTarget::Graph("/public/h".into());
        let mut requests = Vec::new();
        for (scope, format, target, names) in [
            (graph(), Format::Csv, target(), &["n.csv", "e.csv"][..]),
            (graph(), Format::JsonLines, target(), &["g.jsonl"]),
            (graph(), Format::GraphMl, target(), &["g.graphml"]),
            (graph(), Format::Dump, target(), &["g.dump"]),
            (
                ExportScope::Database,
                Format::Dump,
                ImportTarget::Database,
                &["db.dump"],
            ),
        ] {
            owner.export(scope, format, &out, names).await.unwrap();
            let mut r = ImportRequest::new(format, target, &out, names[0], "report");
            r.edges = names[1..].iter().map(|n| InputFile::new(n)).collect();
            requests.push(r);
        }
        // A database-scope dump needs an empty catalog.
        let empty = create(&d.path().join("empty").tap_mkdir(), &auth).await;
        let q = session(&empty, P).await;
        auth.allow_only(&[]);
        for existing in [false, true] {
            if existing {
                std::fs::write(out.join("report"), "an earlier report").unwrap();
            }
            let before = files(&out);
            for r in &requests {
                for on_invalid in [OnInvalid::Abort, OnInvalid::Skip] {
                    let mut r = r.clone();
                    r.on_invalid = on_invalid;
                    let s = if r.target == ImportTarget::Database {
                        &q
                    } else {
                        &p
                    };
                    let e = s.import(r.clone()).await.unwrap_err();
                    assert_eq!(e.code(), "42NFF", "{r:?}");
                    assert_eq!(files(&out), before, "{r:?}");
                }
            }
        }
        drop(q);
        empty.close().await.unwrap();
        db.close().await.unwrap();
    });
}

/// Runs `gql` in `tx` and reads every row.
async fn drain(tx: &crate::Transaction, gql: &str, params: Parameters) -> Result<(), Error> {
    let mut st = tx.execute(gql, params).await?;
    while st.next().await?.is_some() {}
    Ok(())
}

/// The text no message or event may hold.
const MARK: &str = "marker-7f3a";

/// A value a key of type `ty` takes, for the keys that must be given.
fn valid(ty: Ty, node: &Value) -> Value {
    match ty {
        Ty::Int { min } => Value::Int(min.max(1)),
        Ty::Float { min, max, .. } => {
            Value::Float(if min.is_finite() { min } else { max.min(1.0) })
        }
        Ty::Str => string("v"),
        Ty::Choice(words) => string(words[0]),
        Ty::Names => string("P"),
        Ty::Node => node.clone(),
        Ty::Nodes | Ty::NodeFilter => list(vec![node.clone()]),
        Ty::Bool => Value::Bool(false),
        Ty::Ints => list(vec![Value::Int(1)]),
        Ty::Scaler => string("minmax"),
        Ty::Props => string("v"),
        Ty::Lists => list(vec![list(vec![Value::Float(0.0)])]),
    }
}

/// The marker in every shape a string can take in a value.
fn marked() -> [Value; 5] {
    let mark = || string(MARK);
    [
        mark(),
        list(vec![mark()]),
        record(vec![(MARK, mark())]),
        record(vec![("v", mark())]),
        record(vec![("type", mark())]),
    ]
}

/// rmp #401, FR-OBS-002: over every built-in routine, a marker string given
/// as each parameter, as each configuration field, as an unknown field and
/// as an unknown parameter appears in no error message and no `tracing`
/// event.
#[test]
fn no_routine_error_or_event_holds_configuration_content() {
    let r = Recorder::default();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let errs = errors.clone();
    recorded(&r, async move {
        let d = graph_dir();
        let (db, owner, _p) = fixture(d.path(), &TestAuth::new()).await;
        let [node, ..] = nodes(&owner).await;
        let procs = Procs::builtins();
        let names = procs.registry.read().unwrap().names();
        for name in names {
            let routine = procs.get(&name).unwrap();
            let routine = routine.get();
            let count = routine.sig.params.len();
            // The arguments that let the call go furthest, then the
            // configuration, if the routine has one.
            let mut good: Vec<Value> = routine
                .sig
                .params
                .iter()
                .map(|p| p.default.clone().unwrap_or_else(|| node.clone()))
                .collect();
            let mut calls: Vec<Vec<Value>> = Vec::new();
            if let Body::Algo(e, mode) = routine.body {
                let mut required: Vec<(&str, Value)> = Vec::new();
                for k in crate::algo::keys(e, mode) {
                    if matches!(k.def, crate::algo::config::Def::Required) {
                        required.push((k.name, valid(k.ty, &node)));
                    }
                }
                for (i, a) in e.args.iter().enumerate() {
                    if let ArgDefault::Str(s) = a.default {
                        good[i] = string(s);
                    }
                }
                good[count - 1] = record(required.clone());
                let mut with = |key: &str, v: Value| {
                    let mut fields = required.clone();
                    fields.retain(|(k, _)| *k != key);
                    fields.push((key, v));
                    let mut args = good.clone();
                    args[count - 1] = record(fields);
                    calls.push(args);
                };
                with(MARK, Value::Int(1));
                for k in crate::algo::keys(e, mode) {
                    // A write mode only adds the keys of what it writes.
                    if mode == AlgoMode::Write && !e.write_keys.iter().any(|w| w.name == k.name) {
                        continue;
                    }
                    for v in marked() {
                        with(k.name, v);
                    }
                }
            }
            for i in 0..count {
                for v in marked() {
                    let mut args = good.clone();
                    args[i] = v;
                    calls.push(args);
                }
            }
            let holes: Vec<String> = (0..count).map(|i| format!("$a{i}")).collect();
            let gql = format!("CALL {name}({})", holes.join(", "));
            for args in calls {
                let params = args
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| (format!("a{i}"), v))
                    .collect();
                // Rolled back, so that no write mode grows the graph.
                let tx = owner.begin(TransactionOptions::default()).await.unwrap();
                if let Err(e) = drain(&tx, &gql, params).await {
                    errs.lock().unwrap().push(format!("{name}: {e} {e:?}"));
                }
                // A failed statement has already ended the transaction.
                let _ = tx.rollback().await;
            }
            if matches!(routine.body, Body::Algo(..) | Body::Gds(_)) {
                let unknown = param(MARK, Value::Int(1));
                let Err(e) = owner.run_algorithm(&name, unknown).await else {
                    panic!("{name} took an unknown parameter");
                };
                errs.lock().unwrap().push(format!("{name}: {e} {e:?}"));
            }
        }
        db.close().await.unwrap();
    });
    let errors = errors.lock().unwrap();
    assert!(errors.len() > 500, "{} errors", errors.len());
    for e in errors.iter() {
        assert!(!e.contains(MARK), "{e}");
    }
    for l in r.lines() {
        assert!(!l.contains(MARK), "{l}");
    }
}

/// rmp #401: neither does the content of a parameter that a temporal or
/// string function, or a path selector, refuses.
#[test]
fn no_function_error_holds_a_parameter_value() {
    both(|| async {
        let d = graph_dir();
        let (db, owner, _p) = fixture(d.path(), &TestAuth::new()).await;
        let mark = || string(MARK);
        let field = || record(vec![(MARK, Value::Int(1))]);
        let zone = record(vec![
            ("year", Value::Int(2026)),
            ("month", Value::Int(1)),
            ("day", Value::Int(1)),
            ("hour", Value::Int(1)),
            ("minute", Value::Int(1)),
            ("timezone", mark()),
        ]);
        for (gql, v, code) in [
            ("RETURN DATE($p) AS x", mark(), "22007"),
            ("RETURN LOCAL_TIME($p) AS x", mark(), "22007"),
            ("RETURN LOCAL_DATETIME($p) AS x", mark(), "22007"),
            ("RETURN ZONED_DATETIME($p) AS x", mark(), "22007"),
            ("RETURN DURATION($p) AS x", mark(), "22G0H"),
            ("RETURN DATE($p) AS x", field(), "22G05"),
            ("RETURN DURATION($p) AS x", field(), "22G07"),
            ("RETURN ZONED_DATETIME($p) AS x", zone, "22G06"),
        ] {
            let e = rows_with(&owner, gql, param("p", v)).await.unwrap_err();
            assert_eq!(e.code(), code, "{gql}: {e}");
            assert!(!format!("{e} {e:?}").contains(MARK), "{gql}: {e:?}");
        }
        let gql = "MATCH p = SHORTEST $p (a:P)-[:R]->{1,2}(b:P) RETURN p";
        let e = rows_with(&owner, gql, param("p", Value::Int(-77_123)))
            .await
            .unwrap_err();
        assert!(!format!("{e} {e:?}").contains("77123"), "{e:?}");
        db.close().await.unwrap();
    });
}

/// The requests of a plan that only transforms rows: none.
#[test]
fn a_statement_without_graph_access_asks_nothing() {
    current(async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, _owner, p) = fixture(d.path(), &auth).await;
        auth.allow_only(&[]);
        auth.clear();
        let got = rows(&p, "FOR x IN [3, 1, 2] RETURN x ORDER BY x LIMIT 1").await;
        assert_eq!(got, [[Value::Int(1)]]);
        let point = "CALL point(1.0, 2.0)";
        assert_eq!(code(&p, point, Parameters::new()).await, None);
        let asked: Vec<Request> = auth
            .requests()
            .into_iter()
            .map(|r| (r.1, r.2, r.3))
            .collect();
        assert_eq!(asked, []);
        db.close().await.unwrap();
    });
}
