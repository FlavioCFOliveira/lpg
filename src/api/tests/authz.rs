//! What each statement and operation asks the authoriser, and what a
//! refusal leaves behind (TS-23; FR-AUTH-001 to FR-AUTH-005; rmp #380,
//! #381, #394, #401, #405, #428, #429, #431).

use std::collections::BTreeMap;

use super::bulk::Mkdir;
use super::obs::{Recorder, recorded};
use super::*;
use crate::algo::config::Ty;
use crate::algo::{AlgoMode, ArgDefault};
use crate::auth::{Request, holds_element};
use crate::proc::{
    Body, Function, Parameter, Procs, ReadContext, ReadProcedure, Rows, Signature, WriteContext,
    WriteProcedure,
};
use crate::query::exec::Params;
use crate::query::functions::{self, Func};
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
    let of_type = |create| {
        let t = "/public/t";
        vec![on(Action::Traverse, t), on(Action::Read, t), create]
    };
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
            "CALL gds.pageRank.write($c)",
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
        (
            "CREATE GRAPH /public/new TYPED /public/t",
            of_type(on(Action::CreateGraph, "/public/new")),
        ),
        (
            "CREATE GRAPH TYPE /public/nt COPY OF /public/t",
            of_type(on(Action::CreateGraphType, "/public/nt")),
        ),
        (
            "CREATE OR REPLACE GRAPH TYPE /public/t COPY OF /public/t",
            [
                of_type(on(Action::CreateGraphType, "/public/t")),
                vec![on(Action::DropGraphType, "/public/t")],
            ]
            .concat(),
        ),
        ("CREATE SCHEMA /s2", create_new(Action::CreateSchema, "/s2")),
        ("DROP SCHEMA /s", vec![on(Action::DropSchema, "/s")]),
    ]
}

/// The parameters of a statement of [`writes`]: `$c` is the configuration of
/// a write mode.
fn given(gql: &str) -> Parameters {
    if gql.contains("$c") {
        param("c", record(vec![("writeProperty", string("x"))]))
    } else {
        Parameters::new()
    }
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
            assert_eq!(code(&p, gql, given(gql)).await, refused(), "{gql}");
            assert_eq!(state(&owner).await, before, "{gql}, all refused");
            for i in 0..wants.len() {
                let mut allowed = wants.clone();
                let missing = allowed.remove(i);
                auth.allow_only(&allowed);
                let why = format!("{gql} without {missing:?}");
                assert_eq!(code(&p, gql, given(gql)).await, refused(), "{why}");
                let explained = explain_code(&p, gql, given(gql)).await;
                assert_eq!(explained, refused(), "explain {why}");
                assert_eq!(state(&owner).await, before, "{why}");
            }
            auth.allow_only(&wants);
            let wants: BTreeSet<_> = wants.into_iter().collect();
            auth.clear();
            let explained = explain_code(&p, gql, given(gql)).await;
            assert_eq!(explained, None, "explain {gql}");
            assert_eq!(auth.take_pairs(P), wants, "explain {gql}");
            let tx = p.begin(TransactionOptions::default()).await.unwrap();
            drain(&tx, gql, given(gql))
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
        let no_elements = function || (FREE.contains(&&*name) && name != "show_transactions");
        assert_eq!(r.yields_elements(), !no_elements, "{name}");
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
        if let Body::Algo(e, mode) = r.get().body {
            let mut want = vec![Action::Traverse, Action::Read];
            if mode == AlgoMode::Write {
                if writes_relationships(e) {
                    want.push(Action::Create);
                }
                want.push(Action::SetProperty);
            }
            let want: BTreeSet<_> = want.into_iter().map(|a| (a, false)).collect();
            assert_eq!(
                declared.into_iter().collect::<BTreeSet<_>>(),
                want,
                "{name}"
            );
        }
    }
}

/// Whether the write mode of `e` creates relationships: it then takes their
/// type as a key.
fn writes_relationships(e: &crate::algo::Entry) -> bool {
    e.write_keys
        .iter()
        .any(|k| k.name == crate::algo::config::WRITE_RELATIONSHIP_TYPE)
}

/// Arguments that let a call of `routine` go far: each parameter's default,
/// or `node`; for an algorithm, a configuration with its required keys,
/// which are returned too.
fn arguments(
    routine: &crate::proc::Routine,
    node: &Value,
) -> (Vec<Value>, Vec<(&'static str, Value)>) {
    let params = &routine.sig.params;
    let mut good: Vec<Value> = params
        .iter()
        .map(|p| p.default.clone().unwrap_or_else(|| node.clone()))
        .collect();
    let mut required = Vec::new();
    if let Body::Algo(e, mode) = routine.body {
        for k in crate::algo::keys(e, mode) {
            if matches!(k.def, crate::algo::config::Def::Required) {
                required.push((k.name, valid(k.ty, node)));
            }
        }
        for (i, a) in e.args.iter().enumerate() {
            if let ArgDefault::Str(s) = a.default {
                good[i] = string(s);
            }
        }
        let last = good.len() - 1;
        good[last] = record(required.clone());
    }
    (good, required)
}

/// `CALL name($a0, …)` with `args` as its parameters.
fn call_of(name: &str, args: Vec<Value>) -> (String, Parameters) {
    let holes: Vec<String> = (0..args.len()).map(|i| format!("$a{i}")).collect();
    let params = args
        .into_iter()
        .enumerate()
        .map(|(i, v)| (format!("a{i}"), v))
        .collect();
    (format!("CALL {name}({})", holes.join(", ")), params)
}

/// rmp #380: the write mode of every algorithm that creates relationships
/// asks `CREATE` on the working graph, and is refused without it.
#[test]
fn every_relationship_writing_mode_asks_create() {
    current(async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let [node, ..] = nodes(&owner).await;
        let before = state(&owner).await;
        let procs = Procs::builtins();
        let names = procs.registry.read().unwrap().names();
        let mut modes = 0;
        for name in names {
            let routine = procs.get(&name).unwrap();
            let Body::Algo(e, AlgoMode::Write) = routine.get().body else {
                continue;
            };
            if !writes_relationships(e) {
                continue;
            }
            modes += 1;
            let (gql, params) = call_of(&name, arguments(routine.get(), &node).0);
            let others = reads(&[
                on(Action::SetProperty, G),
                execute(Action::ExecuteProcedure, &name),
            ]);
            auth.allow_only(&others);
            assert_eq!(code(&p, &gql, params.clone()).await, refused(), "{name}");
            assert_eq!(state(&owner).await, before, "{name}");
            let mut all = others;
            all.push(on(Action::Create, G));
            auth.allow_only(&all);
            auth.clear();
            assert_eq!(explain_code(&p, &gql, params).await, None, "{name}");
            assert_eq!(auth.take_pairs(P), all.into_iter().collect(), "{name}");
        }
        assert!(modes > 5, "{modes} modes");
        db.close().await.unwrap();
    });
}

/// rmp #381: over the whole registry, no built-in said to yield no element
/// yields one. Each of those runs and returns a row; the others are run as
/// far as their arguments let them.
#[test]
fn a_built_in_said_to_yield_no_element_yields_none() {
    current(async {
        let d = graph_dir();
        let (db, owner, _p) = fixture(d.path(), &TestAuth::new()).await;
        let [node, other, _] = nodes(&owner).await;
        owner
            .create_constraint(
                G,
                crate::ConstraintKind::Unique,
                crate::Entity::Node,
                "K",
                &["k"],
            )
            .await
            .unwrap();
        let point = rows(&owner, "CALL point(1, 2)").await[0][0].clone();
        let numbers = || list(vec![Value::Float(1.0), Value::Float(2.0)]);
        let procs = Procs::builtins();
        let names = procs.registry.read().unwrap().names();
        let mut with_elements = BTreeSet::new();
        for name in names {
            let routine = procs.get(&name).unwrap();
            let (mut args, _) = arguments(routine.get(), &node);
            match name.as_str() {
                "point" => args[..2].clone_from_slice(&[Value::Float(1.0), Value::Float(2.0)]),
                "point.distance" => args = vec![point.clone(), point.clone()],
                n if n.starts_with("gds.similarity.") => args = vec![numbers(), numbers()],
                n if n.starts_with("gds.linkprediction.") => args[1] = other.clone(),
                _ => {}
            }
            let (gql, params) = call_of(&name, args);
            let tx = owner
                .begin(TransactionOptions {
                    metadata: param("given", node.clone()),
                    ..TransactionOptions::default()
                })
                .await
                .unwrap();
            let r = collect(&tx, &gql, params).await;
            let _ = tx.rollback().await;
            if let Ok(rows) = &r
                && rows.iter().flatten().any(holds_element)
            {
                with_elements.insert(name.clone());
            }
            if !routine.yields_elements() {
                let rows = r.unwrap_or_else(|e| panic!("{name}: {e}"));
                assert!(!rows.is_empty(), "{name} returned no row");
                assert!(!with_elements.contains(&name), "{name}: {rows:?}");
            }
        }
        // The check sees elements where there are some.
        assert!(
            with_elements.contains("show_transactions"),
            "{with_elements:?}"
        );
        assert!(with_elements.len() > 10, "{with_elements:?}");
        db.close().await.unwrap();
    });
}

/// rmp #381: a field of what `point` yields asks no `READ`; one of what an
/// application's procedure yields does.
#[test]
fn a_field_of_a_built_in_without_elements_asks_no_read() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, _owner, p) = fixture(d.path(), &auth).await;
        db.register_procedure(
            Signature::new("app.proc", vec![], &["x"]),
            Arc::new(Entered::default()),
        )
        .unwrap();
        let insert = on(Action::Create, G);
        auth.allow_only(std::slice::from_ref(&insert));
        auth.clear();
        let gql = "CALL point(1, 2) YIELD `point` AS v INSERT (:X {v: v.x})";
        assert_eq!(explain_code(&p, gql, Parameters::new()).await, None);
        assert_eq!(auth.take_pairs(P), [insert.clone()].into());
        auth.allow_only(&[insert, execute(Action::ExecuteProcedure, "app.proc")]);
        let gql = "CALL app.proc() YIELD x AS v INSERT (:X {v: v.x})";
        assert_eq!(explain_code(&p, gql, Parameters::new()).await, refused());
        db.close().await.unwrap();
    });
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
            (
                "INSERT (:X) RETURN $n.secret AS v",
                vec![create.clone(), read.clone()],
            ),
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
        // A statement reads an element only from the graphs it works on. One
        // that works on none, or on others, asks nothing for the element
        // because it discloses nothing: NULL, to the owner too.
        for (gql, allowed) in [
            ("RETURN $n.secret AS v", vec![]),
            ("USE /public/lpg RETURN $n.secret AS v", vec![]),
            (
                "USE /public/h INSERT (:X) RETURN $n.secret AS v",
                vec![
                    on(Action::Create, "/public/h"),
                    on(Action::Read, "/public/h"),
                ],
            ),
        ] {
            auth.allow_only(&allowed);
            auth.clear();
            for s in [&p, &owner] {
                let got = rows_with(s, gql, used(gql)).await.unwrap();
                assert_eq!(got, [[Value::Null]], "{gql}");
            }
            let asked = auth.take_pairs(P);
            assert_eq!(asked, allowed.into_iter().collect(), "{gql}");
        }
        db.close().await.unwrap();
    });
}

/// The operands of a long chain of set operators share columns, and a variable
/// of one is not that of another: the statement asks what a short one asks,
/// and not `READ` on a graph that only an operand without a read has an
/// element of. Version 0.1.0 has no set operator, so it refuses each of these
/// statements with 42001.
#[test]
fn a_long_chain_asks_what_a_short_one_does() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let [a, ..] = nodes(&owner).await;
        const H: &str = "/public/h";
        let create = on(Action::Create, G);
        let read_h = [on(Action::Traverse, H), on(Action::Read, H)];
        // What comes before the chain, its two last operands, what it asks.
        let cases = [
            // An element of the default graph, and the read of one of `h`.
            (
                "INSERT (n:X) RETURN n NEXT",
                [
                    "LET v = [n] RETURN 1 AS x",
                    "USE /public/h MATCH (m) LET v = [m] FOR e IN v RETURN e.secret AS x",
                ],
                [&[create.clone()][..], &read_h].concat(),
            ),
            // The element of a parameter, and the field of a record.
            (
                "INSERT (n:X) RETURN 1 AS n NEXT",
                [
                    "LET v = $n RETURN 1 AS x",
                    "LET v = {secret: 7} RETURN v.secret AS x",
                ],
                vec![create.clone()],
            ),
            // The same in the body of a value query and in a nested chain.
            (
                "INSERT (n:X) RETURN n NEXT",
                [
                    "RETURN VALUE { LET v = [n] RETURN CARDINALITY(v) AS k } AS x",
                    "RETURN VALUE { LET v = [{secret: 7}] FOR e IN v RETURN e.secret AS k } AS x",
                ],
                vec![create.clone()],
            ),
            (
                "INSERT (n:X) RETURN n NEXT",
                [
                    "{ LET v = [n] RETURN 1 AS x UNION ALL LET v = [n] RETURN 2 AS x }",
                    "{ LET v = {secret: 7} RETURN v.secret AS x UNION ALL RETURN 2 AS x }",
                ],
                vec![create.clone()],
            ),
            // A pattern that joins with the element of a parameter looks for
            // it in its graph (rmp #605).
            (
                "INSERT (n:X) RETURN 1 AS n NEXT",
                [
                    "LET v = $n RETURN 1 AS x",
                    "USE /public/h LET v = $n MATCH (v) RETURN 2 AS x",
                ],
                [&[create.clone()][..], &read_h].concat(),
            ),
            // An operand that reads the element asks for it in either chain.
            (
                "INSERT (n:X) RETURN n NEXT",
                [
                    "LET v = [n] FOR e IN v RETURN e.secret AS x",
                    "LET v = {secret: 7} RETURN v.secret AS x",
                ],
                vec![create.clone(), on(Action::Read, G)],
            ),
        ];
        for (before, last, needs) in cases {
            for padding in [0, 1, 40] {
                let mut operands = vec!["RETURN 0 AS x"; padding];
                operands.extend(last);
                for turned in [false, true] {
                    if turned {
                        operands[padding..].reverse();
                    }
                    let gql = format!("{before} {}", operands.join(" UNION ALL "));
                    let params = if gql.contains("$n") {
                        param("n", a.clone())
                    } else {
                        Parameters::new()
                    };
                    auth.allow_only(&needs);
                    auth.clear();
                    let tx = p.begin(TransactionOptions::default()).await.unwrap();
                    let ran = drain(&tx, &gql, params).await;
                    let asked = auth.take_pairs(P);
                    assert!(ran.is_ok(), "{gql}: {:?}, asked {asked:?}", ran.err());
                    assert_eq!(asked, needs.iter().cloned().collect(), "{gql}");
                    tx.rollback().await.unwrap();
                }
            }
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

/// rmp #431: a statement that takes the content of a graph type asks
/// `TRAVERSE` and `READ` on it with its own owner, not that of the object it
/// creates; for a graph's inline type, on the graph too. A refusal of either
/// on either creates nothing. A type the same list creates is the
/// principal's, and a missing one fails as missing.
#[test]
fn a_graph_type_that_is_read_is_asked_with_its_own_owner() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let other = session(&db, "other").await;
        rows(&other, "CREATE GRAPH TYPE /public/ht { (:Hush {x INT}) }").await;
        rows(&other, "CREATE GRAPH /public/hg { (:Hush {x INT}) }").await;
        let before = state(&owner).await;
        let (ht, hg) = ("/public/ht", "/public/hg");
        let inline = "/public/$graph type of hg";
        let quoted = "/public/`$graph type of hg`";
        for (from, asked_on) in [(ht, vec![ht]), (quoted, vec![inline, hg])] {
            for (gql, new) in [
                (
                    format!("CREATE GRAPH /public/mine TYPED {from}"),
                    on(Action::CreateGraph, "/public/mine"),
                ),
                (
                    format!("CREATE GRAPH TYPE /public/mt COPY OF {from}"),
                    on(Action::CreateGraphType, "/public/mt"),
                ),
            ] {
                let reads: Vec<_> = asked_on
                    .iter()
                    .flat_map(|o| [on(Action::Traverse, o), on(Action::Read, o)])
                    .collect();
                for missing in &reads {
                    let mut allowed = reads.clone();
                    allowed.retain(|r| r != missing);
                    allowed.push(new.clone());
                    auth.allow_only(&allowed);
                    let why = format!("{gql} without {missing:?}");
                    let e = error(&p, &gql).await;
                    assert_eq!(e.code(), "42NFF", "{why}");
                    assert!(!e.to_string().contains("Hush"), "{why}: {e}");
                    assert_eq!(state(&owner).await, before, "{why}");
                }
                auth.allow_all();
                auth.clear();
                let tx = p.begin(TransactionOptions::default()).await.unwrap();
                drain(&tx, &gql, Parameters::new())
                    .await
                    .unwrap_or_else(|e| panic!("{gql}: {e}"));
                tx.rollback().await.unwrap();
                let want: BTreeSet<_> = reads
                    .into_iter()
                    .map(|(a, o)| (a, o, "other".to_string()))
                    .chain([(new.0, new.1, OWNER.to_string())])
                    .collect();
                let asked: BTreeSet<_> = auth
                    .requests()
                    .into_iter()
                    .filter(|r| r.0 == P)
                    .map(|r| (r.1, r.2, r.3))
                    .collect();
                assert_eq!(asked, want, "{gql}");
            }
        }
        auth.clear();
        let list = "CREATE GRAPH TYPE /public/w { (:W) } CREATE GRAPH /public/wg TYPED /public/w";
        assert_eq!(explain_code(&p, list, Parameters::new()).await, None);
        let read = (P.to_string(), Action::Read, at("/public/w"), P.to_string());
        assert!(auth.requests().contains(&read), "{:?}", auth.requests());
        auth.allow_only(&[on(Action::CreateGraphType, "/public/mt")]);
        let missing = error(&p, "CREATE GRAPH TYPE /public/mt COPY OF /public/none").await;
        let graph = error(&p, "CREATE GRAPH TYPE /public/mt COPY OF /public/hg").await;
        for e in [missing, graph] {
            // The code of the absence, 42002, is the cause (`catalog_failure`).
            assert_eq!(e.code(), "42000", "{e}");
        }
        db.close().await.unwrap();
    });
}

/// rmp #431: the message of G2000 names the labels and properties of an
/// element only to a principal that may `READ` its graph; the code is the
/// same, and the statement changes nothing either way. A `SET` or an edge
/// to a node that exists needs a `MATCH`: without `READ` it is refused
/// before it starts, and names nothing.
#[test]
fn a_type_violation_names_the_element_only_to_a_reader() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        let c = "/public/c";
        for q in [
            "CREATE GRAPH /public/c { (:Hush {hidden INT}), (:Veil), (:Hush)-[:To]->(:Veil) }",
            "USE /public/c INSERT (:Hush {hidden: 7})-[:To]->(:Veil)",
        ] {
            rows(&owner, q).await;
        }
        let kept = "USE /public/c MATCH (n)-[e]->(m) RETURN n.hidden AS h, n.y AS y";
        let nodes = "USE /public/c MATCH (n) RETURN count(*) AS c";
        let extra = "USE /public/c MATCH (n:Extra) RETURN count(*) AS c";
        let read = [on(Action::Traverse, c), on(Action::Read, c)];
        for (gql, action, matches, names) in [
            (
                "USE /public/c INSERT (:Hush {other: 1})",
                Action::Create,
                false,
                ["Hush", "other"],
            ),
            (
                "USE /public/c INSERT (:Veil)-[:To]->(:Hush)",
                Action::Create,
                false,
                ["Veil", "Hush"],
            ),
            (
                "USE /public/c MATCH (n:Hush) SET n.y = 1",
                Action::SetProperty,
                true,
                ["Hush", "hidden"],
            ),
            (
                "USE /public/c MATCH (n) WHERE n.hidden = 7 SET n:Extra",
                Action::SetLabel,
                true,
                ["Hush", "hidden"],
            ),
            (
                "USE /public/c MATCH (n)-[e]->(m) INSERT (m)-[:To]->(n)",
                Action::Create,
                true,
                ["Veil", "Hush"],
            ),
        ] {
            let write = on(action, c);
            auth.allow_only(std::slice::from_ref(&write));
            auth.clear();
            let e = error(&p, gql).await;
            let want = if matches { "42NFF" } else { "G2000" };
            assert_eq!(e.code(), want, "{gql}: {e}");
            for name in names {
                assert!(!format!("{e} {e:?}").contains(name), "{gql}: {e:?}");
            }
            if !matches {
                let asked = auth.take_pairs(P);
                assert_eq!(asked, [write.clone(), read[1].clone()].into(), "{gql}");
            }
            auth.allow_only(&[&read[..], &[write]].concat());
            let e = error(&p, gql).await;
            assert_eq!(e.code(), "G2000", "{gql}: {e}");
            for name in names {
                assert!(e.to_string().contains(name), "{gql}: {e}");
            }
            let left = rows(&owner, kept).await;
            assert_eq!(left, [[Value::Int(7), Value::Null]], "{gql}");
            assert_eq!(int(&owner, nodes).await, 2, "{gql}");
            assert_eq!(int(&owner, extra).await, 0, "{gql}");
        }
        // A write that breaks nothing asks nothing more than its action.
        let write = on(Action::Create, c);
        auth.allow_only(std::slice::from_ref(&write));
        auth.clear();
        rows(&p, "USE /public/c INSERT (:Hush {hidden: 8})").await;
        assert_eq!(auth.take_pairs(P), [write].into());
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
        rows(&owner, "CREATE GRAPH /public/closed { (:A {p STRING}) }").await;
        let listing = "CALL show_catalog() YIELD name RETURN name ORDER BY name";
        let all = rows(&owner, listing).await;
        assert!(all.len() >= 7, "{all:?}");
        assert_eq!(rows(&p, listing).await, all);
        auth.refuse(Some(P), Action::Traverse, Some(at("/public/h")));
        let mut want = all.clone();
        want.retain(|r| r[0] != string("/public/h"));
        assert_eq!(want.len(), all.len() - 1);
        assert_eq!(rows(&p, listing).await, want);
        auth.refuse(Some(P), Action::Traverse, Some(at("/public/closed")));
        let of_closed = |r: &Vec<Value>| match &r[0] {
            Value::String(s) => s.ends_with("closed"),
            _ => false,
        };
        want.retain(|r| !of_closed(r));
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
    collect(tx, gql, params).await.map(drop)
}

/// Every row of `gql` in `tx`, or its error.
async fn collect(
    tx: &crate::Transaction,
    gql: &str,
    params: Parameters,
) -> Result<Vec<Vec<Value>>, Error> {
    let mut st = tx.execute(gql, params).await?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await? {
        out.push(r);
    }
    Ok(out)
}

/// rmp #380, #394, the review's case: two objects cannot share a path,
/// since no statement creates a name with a `/`; the victim's graph stays.
/// The names in a path are the names between its separators.
#[test]
fn a_catalog_name_with_a_slash_is_refused() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        owner.create_directory("/a").await.unwrap();
        rows(&owner, "CREATE SCHEMA /a/b").await;
        rows(&owner, "CREATE GRAPH /a/b/g ANY").await;
        let before = state(&owner).await;
        for gql in [
            "CREATE SCHEMA /`a/b`",
            "CREATE GRAPH /public/`a/b` ANY",
            "CREATE OR REPLACE GRAPH /public/`a/b` ANY",
            "CREATE GRAPH /public/`a/b` { (:A {p STRING}) }",
            "CREATE GRAPH TYPE /public/`a/b` { (:A {p STRING}) }",
        ] {
            let got = code(&p, gql, Parameters::new()).await;
            assert_eq!(got.as_deref(), Some("22N11"), "{gql}");
        }
        assert_eq!(state(&owner).await, before);
        auth.refuse(Some(P), Action::DropGraph, Some(at("/a/b/g")));
        let gql = "DROP GRAPH /`a/b`/g DROP GRAPH /a/b/g";
        assert!(code(&p, gql, Parameters::new()).await.is_some());
        assert_eq!(state(&owner).await, before);
        db.close().await.unwrap();
    });
}

/// rmp #381: a query-result export that fails aborts the active
/// transaction, as a failed statement does: refused on the contents of an
/// element, or by a file that exists. Its request's write does not stay.
#[test]
fn a_failed_query_export_aborts_the_active_transaction() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(&d.path().join("db").tap_mkdir(), &auth).await;
        let out = d.path().join("out").tap_mkdir();
        std::fs::write(out.join("taken.jsonl"), "kept").unwrap();
        let hidden = rows(&owner, "USE /public/h MATCH (n) RETURN n").await[0][0].clone();
        auth.refuse(Some(P), Action::Read, Some(at("/public/h")));
        for (file, want) in [("r.jsonl", "42NFF"), ("taken.jsonl", "22N11")] {
            let tx = p.begin(TransactionOptions::default()).await.unwrap();
            let scope = ExportScope::Query {
                gql: "INSERT (:Exported) RETURN $n AS n".into(),
                parameters: param("n", hidden.clone()),
            };
            let e = p
                .export(scope, Format::JsonLines, &out, &[file])
                .await
                .unwrap_err();
            assert_eq!(e.code(), want, "{file}");
            let again = drain(&tx, "RETURN 1 AS x", Parameters::new()).await;
            assert!(again.is_err(), "{file}: the transaction goes on");
            assert!(tx.commit().await.is_err(), "{file}: committed");
            let left = "MATCH (n:Exported) RETURN count(*) AS c";
            assert_eq!(int(&owner, left).await, 0, "{file}");
        }
        assert_eq!(
            files(&out),
            [("taken.jsonl".to_string(), b"kept".to_vec())].into()
        );
        db.close().await.unwrap();
    });
}

/// rmp #405: a database-scope import names, in every request, the recorded
/// owner of an object that exists, the owner of the parent of one it
/// creates, and its principal for what lies in what it creates or in the
/// root. It asks `DROP INDEX` for the lookup indexes of the default graph,
/// which the dump's definitions replace, and is refused without it.
#[test]
fn a_database_import_names_the_owner_of_each_object() {
    current(async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, _p) = fixture(&d.path().join("db").tap_mkdir(), &auth).await;
        let out = d.path().join("out").tap_mkdir();
        owner
            .export(ExportScope::Database, Format::Dump, &out, &["db.dump"])
            .await
            .unwrap();
        let target = create(&d.path().join("target").tap_mkdir(), &auth).await;
        let q = session(&target, P).await;
        let request = || {
            ImportRequest::new(
                Format::Dump,
                ImportTarget::Database,
                &out,
                "db.dump",
                "report",
            )
        };
        let mut want: Vec<(Action, &str, &str)> = vec![
            (Action::DropIndex, G, OWNER),
            (Action::CreateGraph, "/public/h", OWNER),
            (Action::CreateGraphType, "/public/t", OWNER),
            (Action::CreateSchema, "/s", P),
        ];
        for (graph, owner) in [(G, OWNER), ("/public/h", P)] {
            for a in [
                Action::Create,
                Action::SetLabel,
                Action::SetProperty,
                Action::CreateIndex,
            ] {
                want.push((a, graph, owner));
            }
        }
        let but_drop: Vec<_> = want[1..].iter().map(|w| on(w.0, w.1)).collect();
        auth.allow_only(&but_drop);
        assert_eq!(q.import(request()).await.unwrap_err().code(), "42NFF");
        auth.allow_all();
        auth.clear();
        q.import(request()).await.unwrap();
        let asked: BTreeSet<_> = auth
            .requests()
            .into_iter()
            .map(|r| (r.0, r.1, r.2, r.3))
            .collect();
        let want: BTreeSet<_> = want
            .into_iter()
            .map(|(a, path, owner)| (P.to_string(), a, at(path), owner.to_string()))
            .collect();
        assert_eq!(asked, want);
        drop(q);
        target.close().await.unwrap();
        db.close().await.unwrap();
    });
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
            let (good, required) = arguments(routine, &node);
            let mut calls: Vec<Vec<Value>> = Vec::new();
            if let Body::Algo(e, mode) = routine.body {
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
            for args in calls {
                let (gql, params) = call_of(&name, args);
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
        // The grammar takes a parameter only inside a field of a temporal
        // function, not as its argument, so the kernel is called for that.
        let field = || record(vec![(MARK, Value::Int(1))]);
        for (f, v, code) in [
            (Func::Date, string(MARK), "22007"),
            (Func::LocalTime, string(MARK), "22007"),
            (Func::ZonedTime, string(MARK), "22007"),
            (Func::LocalDatetime, string(MARK), "22007"),
            (Func::ZonedDatetime, string(MARK), "22007"),
            (Func::Duration, string(MARK), "22G0H"),
            (Func::Date, field(), "22G05"),
            (Func::Duration, field(), "22G07"),
        ] {
            let e = functions::call(
                f,
                &[v],
                &functions::Clock {
                    now: jiff::Timestamp::UNIX_EPOCH,
                    zone: None,
                },
            )
            .unwrap_err();
            assert_eq!(e.code(), code, "{f:?}: {e}");
            assert!(!format!("{e} {e:?}").contains(MARK), "{f:?}: {e:?}");
        }
        let zone = "RETURN ZONED_DATETIME({`year`: 2026, `month`: 1, `day`: 1, `hour`: 1, `minute`: 1, \
                    `timezone`: $p}) AS x";
        let number = -77_123;
        for (gql, v, code) in [
            (zone, string(MARK), "22G06"),
            (
                "RETURN DATE({`year`: $p, `month`: 1, `day`: 1}) AS x",
                string(MARK),
                "22G06",
            ),
            (
                "RETURN DATE({`year`: 2026, `month`: $p, `day`: 1}) AS x",
                Value::Int(number),
                "22G06",
            ),
            ("RETURN DURATION({`days`: $p}) AS x", string(MARK), "22G06"),
            ("RETURN TRIM([1, 2], $p) AS x", Value::Int(number), "22G0C"),
            (
                "MATCH p = SHORTEST $p (a:P)-[:R]->{1,2}(b:P) RETURN PATH_LENGTH(p) AS x",
                Value::Int(number),
                "22G0F",
            ),
        ] {
            let e = rows_with(&owner, gql, param("p", v)).await.unwrap_err();
            assert_eq!(e.code(), code, "{gql}: {e}");
            let text = format!("{e} {e:?}");
            assert!(
                !text.contains(MARK) && !text.contains("77123"),
                "{gql}: {text}"
            );
        }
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
        let point = "CALL point(1, 2)";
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

/// Runs the statement it is given, as the caller.
struct RunText;

impl WriteProcedure for RunText {
    fn call(&self, cx: &mut WriteContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let Value::String(text) = &args[0] else {
            panic!("the statement is {args:?}");
        };
        cx.execute(text, &Params::new())?;
        Ok(Box::new(std::iter::once(Ok(vec![Value::Int(1)]))))
    }
}

/// GP18, rmp #543: a procedure of the statement can create or drop a graph
/// that the statement names. What the statement does to the new graph is
/// asked, with its owner, and the elements of the other graphs live on.
#[test]
fn a_graph_that_a_procedure_creates_is_asked_about() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, owner, p) = fixture(d.path(), &auth).await;
        db.register_write_procedure(
            Signature::new("app.run", vec![Parameter::new("text")], &["x"]),
            Arc::new(RunText),
        )
        .unwrap();
        let g = "/public/h";
        let program = "DROP GRAPH /public/h \
             NEXT CALL app.run('CREATE GRAPH /public/h ANY') \
             NEXT USE /public/h INSERT (:New {k: 4}) \
             NEXT USE /public/h MATCH (n) RETURN n.k AS k";
        let run = execute(Action::ExecuteProcedure, "app.run");
        let path = [run, on(Action::DropGraph, g), on(Action::CreateGraph, g)];
        let data = [
            on(Action::Create, g),
            on(Action::Traverse, g),
            on(Action::Read, g),
        ];
        let before = state(&owner).await;
        for left_out in 0..data.len() {
            let mut allowed = path.to_vec();
            allowed.extend(data.iter().filter(|a| **a != data[left_out]).cloned());
            auth.allow_only(&allowed);
            let got = code(&p, program, Parameters::new()).await;
            assert_eq!(got, refused(), "{:?}", data[left_out]);
            assert_eq!(state(&owner).await, before);
        }
        auth.allow_only(&[&path[..], &data[..]].concat());
        auth.take_pairs(P);
        assert_eq!(rows(&p, program).await, [[Value::Int(4)]]);
        // The new graph is the principal's; now there is none of another
        // owner, and none at all when the program starts.
        rows(&owner, "DROP GRAPH /public/h").await;
        let program = program.replace("DROP GRAPH", "DROP GRAPH IF EXISTS");
        auth.log.lock().unwrap().clear();
        assert_eq!(rows(&p, &program).await, [[Value::Int(4)]]);
        for (action, object) in &data {
            let asked = (P.to_string(), *action, object.clone(), P.to_string());
            assert!(auth.log.lock().unwrap().contains(&asked), "{asked:?}");
        }
        // The caller holds an element of its graph while the procedure
        // drops another graph that the caller has open.
        auth.allow_all();
        let held = "USE /public/h MATCH (o) RETURN COUNT(*) AS c \
             NEXT MATCH (n:Lone) CALL app.run('DROP GRAPH /public/h') YIELD x \
             SET n.w = n.v + 1, n.one = SAME(n, n)";
        rows(&owner, held).await;
        assert_eq!(
            rows(&owner, "MATCH (n:Lone) RETURN n.w AS w, n.one AS one").await,
            [[Value::Int(4), Value::Bool(true)]]
        );
        assert_eq!(
            code(&owner, "DROP GRAPH /public/h", Parameters::new()).await,
            Some("42000".into())
        );
        db.close().await.unwrap();
    });
}

/// A late graph given to a procedure is asked about as one that is known
/// before: `EXPLAIN` asks `READ` too.
#[test]
fn explain_asks_about_a_late_graph_argument() {
    both(|| async {
        let d = graph_dir();
        let auth = TestAuth::new();
        let (db, _owner, p) = fixture(d.path(), &auth).await;
        db.register_write_procedure(
            Signature::new("app.take", vec![Parameter::graph("g")], &["x"]),
            Arc::new(Eraser),
        )
        .unwrap();
        let gql = "CREATE GRAPH /public/w ANY NEXT CALL app.take(GRAPH /public/w)";
        let mut allowed = reads(&[
            execute(Action::ExecuteProcedure, "app.take"),
            on(Action::CreateGraph, "/public/w"),
            on(Action::Delete, G),
        ]);
        auth.allow_only(&allowed);
        assert_eq!(explain_code(&p, gql, Parameters::new()).await, refused());
        assert_eq!(code(&p, gql, Parameters::new()).await, refused());
        allowed.push(on(Action::Read, "/public/w"));
        auth.allow_only(&allowed);
        assert_eq!(explain_code(&p, gql, Parameters::new()).await, None);
        assert_eq!(code(&p, gql, Parameters::new()).await, None);
        db.close().await.unwrap();
    });
}
