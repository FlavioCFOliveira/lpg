//! The arguments of every algorithm routine (rmp #469): a wrong argument
//! is refused, never replaced by another value.
//!
//! The matrix is derived from the entry table, so a new entry or key is
//! covered without a change here: the valid call of each routine
//! ([`super::tests_exit::table`]) with one argument replaced.
//!
//! * [`every_wrong_argument_is_refused`]: every key and every positional
//!   argument with every value of [`wrong`] for its type, and the records
//!   that no key is wrong in: an unknown, a misspelt and a repeated key, a
//!   configuration that is no record.
//! * [`a_null_argument_is_an_absent_one`]: every key set to null gives the
//!   outcome of the record without it, as on GDS 2026.09.0 (measured).
//! * [`an_unknown_name_is_refused`], [`arguments_without_effect_are_refused`],
//!   [`invalid_flows_are_refused`]: what no type shows (rmp #480, #481).
//! * [`random_arguments_are_refused_or_kept`]: random calls with several
//!   arguments drawn from every type. One wrong argument refuses the call;
//!   a call of right ones ends with rows or a refusal, never an internal
//!   error.

use rand::RngExt;

use super::config::{COMMON, Key, SEED, Ty};
use super::tests_exit::{Call, Graph, table, text_of};
use super::tests_paths::{current, int, strs, txt};
use super::{ArgDefault, ENTRIES, Entry};
use crate::test_support::algo::{drain, record, rows, with};
use crate::test_support::{TestContext, lpg_test};
use crate::types::Value;
use crate::{Error, Parameters, TransactionOptions};

/// Codes a call of right arguments may still end with.
const REFUSALS: [&str; 6] = ["22N11", "22G03", "22003", "25N14", "51N72", "51N73"];

/// The entry of `call`, `None` for a function.
fn entry(call: &Call) -> Option<&'static Entry> {
    ENTRIES
        .iter()
        .find(|e| e.stream == call.proc || e.write == Some(call.proc))
}

/// The keys `call` accepts.
fn keys(call: &Call) -> Vec<Key> {
    let Some(e) = entry(call) else {
        return Vec::new();
    };
    let mut out: Vec<Key> = COMMON.iter().chain(e.keys).copied().collect();
    if e.randomised {
        out.push(SEED);
    }
    if e.write == Some(call.proc) {
        out.extend(e.write_keys);
    }
    out
}

/// The nodes that no graph of the test holds: one deleted, one never
/// inserted.
struct Absent {
    deleted: Value,
    foreign: Value,
}

impl Absent {
    async fn new(g: &Graph) -> Absent {
        let made = rows(&g.s, "INSERT (x:GONE) RETURN x", Parameters::new())
            .await
            .expect("a node");
        rows(&g.s, "MATCH (x:GONE) DELETE x", Parameters::new())
            .await
            .expect("its deletion");
        Absent {
            deleted: made[0][0].clone(),
            foreign: Value::Node(1 << 40),
        }
    }
}

fn list(xs: &[Value]) -> Value {
    Value::List(xs.to_vec().into())
}

/// Values of every type, for the random calls.
fn any(ctx: &mut TestContext, g: &Graph, absent: &Absent) -> Value {
    let i = ctx.rng().random_range(0..11usize);
    let pool = [
        Value::Null,
        Value::Bool(i % 2 == 0),
        int(ctx.rng().random_range(-2..6)),
        int([i64::MIN, i64::MAX, 1 << 53][i % 3]),
        Value::Float([0.5, 1.0, -0.5, 1e300, 5e-324][i % 5]),
        Value::Float([f64::NAN, f64::INFINITY, f64::NEG_INFINITY][i % 3]),
        txt(["", "weight", "G", "D", "NATURAL", "undirected", "p", "vec"][i % 8]),
        g.n(i),
        if i % 2 == 0 {
            absent.deleted.clone()
        } else {
            absent.foreign.clone()
        },
        list(&[]),
        list(&[g.n(i), g.n(0)]),
        list(&[g.n(i), absent.deleted.clone()]),
        strs(&["D", "C"]),
        list(&[int(1), Value::Null]),
        list(&[list(&[Value::Float(1.0)]), list(&[int(2)])]),
        record(&[("type", txt("MinMax"))]),
        record(&[]),
    ];
    ctx.pick(&pool).clone()
}

/// Whether `v` is no value of `ty`, with the GQLSTATUS of its refusal.
/// `None` for a right value, and for one whose domain only the graph or
/// another key decides.
fn wrong(ty: Ty, v: &Value, g: &Graph) -> Option<&'static str> {
    const TYPE: Option<&str> = Some("22G03");
    const DOMAIN: Option<&str> = Some("22N11");
    let node = |v: &Value| match v {
        Value::Node(id) if (0..11).any(|i| matches!(g.n(i), Value::Node(x) if x == *id)) => None,
        Value::Node(_) => DOMAIN,
        Value::Int(i) if (0..11).any(|k| matches!(g.n(k), Value::Node(x) if x as i64 == *i)) => {
            None
        }
        Value::Int(_) => DOMAIN,
        _ => TYPE,
    };
    // The type of every element is checked before the domain of any.
    let nodes = |v: &Value| match v {
        Value::List(xs) => {
            let codes: Vec<_> = xs.iter().filter_map(node).collect();
            codes.first().map(|_| {
                if codes.contains(&"22G03") {
                    "22G03"
                } else {
                    "22N11"
                }
            })
        }
        v => node(v),
    };
    let all = |xs: &[Value], f: fn(&Value) -> bool| xs.iter().all(f);
    let string = |v: &Value| matches!(v, Value::String(_));
    match (ty, v) {
        (_, Value::Null) => None,
        (Ty::Int { min }, Value::Int(i)) => (*i < min).then_some("22N11"),
        (Ty::Float { min, max, max_open }, Value::Int(_) | Value::Float(_)) => {
            let f = match v {
                Value::Int(i) => *i as f64,
                Value::Float(f) => *f,
                _ => unreachable!(),
            };
            let inside = f >= min && if max_open { f < max } else { f <= max };
            (!inside).then_some("22N11")
        }
        (Ty::Str, Value::String(_)) | (Ty::Bool, Value::Bool(_)) => None,
        (Ty::Choice(words), Value::String(s)) => {
            (!words.contains(&s.to_uppercase().as_str())).then_some("22N11")
        }
        (Ty::Names | Ty::NodeFilter, Value::String(_)) => None,
        (Ty::Names, Value::List(xs)) if all(xs, string) => None,
        (Ty::Node, Value::List(_)) => TYPE,
        (Ty::Node, v) => node(v),
        (Ty::Nodes | Ty::NodeFilter, v) => nodes(v),
        (Ty::Ints, Value::List(xs)) if all(xs, |x| matches!(x, Value::Int(_))) => {
            (!all(xs, |x| matches!(x, Value::Int(0..)))).then_some("22N11")
        }
        // Their own tests hold the names and the records.
        (Ty::Scaler | Ty::Props, Value::String(_) | Value::List(_) | Value::Record(_)) => None,
        (Ty::Lists, Value::List(xs)) if all(xs, |x| matches!(x, Value::List(_))) => None,
        _ => TYPE,
    }
}

/// The outcome of `call` with `config`, in a transaction rolled back.
async fn outcome(g: &Graph, call: &Call, config: Option<&Value>) -> Result<Vec<Vec<Value>>, Error> {
    let (text, ps) = text_of(call, config);
    let tx =
        g.s.begin(TransactionOptions {
            limits: Some(crate::Limits {
                time: Some(std::time::Duration::from_secs(2)),
                memory: Some(16 << 20),
                ..crate::Limits::default()
            }),
            ..TransactionOptions::default()
        })
        .await
        .expect("a transaction");
    let out = match tx.execute(&text, ps).await {
        Ok(stream) => drain(stream).await,
        Err(e) => Err(e),
    };
    let _ = tx.rollback().await;
    out
}

fn told(out: &Result<Vec<Vec<Value>>, Error>) -> String {
    match out {
        Ok(rows) => format!("{} rows", rows.len()),
        Err(e) => e.to_string(),
    }
}

/// The values [`every_wrong_argument_is_refused`] tries on every argument.
fn values(g: &Graph, absent: &Absent) -> Vec<Value> {
    vec![
        Value::Bool(true),
        int(-1),
        int(0),
        int(i64::MIN),
        int(1 << 40),
        Value::Float(1.5),
        Value::Float(-0.5),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        txt("no such word"),
        g.n(1),
        absent.deleted.clone(),
        absent.foreign.clone(),
        list(&[int(-1)]),
        list(&[Value::Null]),
        list(&[Value::Float(1.0)]),
        list(&[g.n(1), absent.deleted.clone()]),
        list(&[g.n(1), absent.foreign.clone()]),
        list(&[txt("G"), int(1)]),
        record(&[("a", int(1))]),
    ]
}

lpg_test! {
    /// rmp #469: every key of every routine with every value that its type
    /// or domain excludes is refused, with 22G03 or 22N11 (module
    /// documentation).
    fn every_wrong_argument_is_refused(_ctx) {
        current(async {
            let g = Graph::new().await;
            let absent = Absent::new(&g).await;
            let values = values(&g, &absent);
            let (mut bad, mut calls) = (Vec::new(), 0);
            for call in table(&g) {
                for key in keys(&call) {
                    for v in &values {
                        let Some(code) = wrong(key.ty, v, &g) else { continue };
                        let config = with(call.config.as_ref().expect("a record"), key.name, v.clone());
                        let out = outcome(&g, &call, Some(&config)).await;
                        calls += 1;
                        if out.as_ref().err().map(Error::code) != Some(code) {
                            bad.push(format!("{} {} = {v:?}: {}, not {code}", call.proc, key.name, told(&out)));
                        }
                    }
                }
                let Some(config) = &call.config else { continue };
                let Value::Record(fields) = config else { panic!("a record") };
                let twice = |key: &str, v: Value| {
                    let mut fields = fields.to_vec();
                    fields.push((key.into(), v));
                    Value::Record(fields.into())
                };
                let mut records = vec![
                    ("an unknown key", twice("noSuchKey", int(1)), "22N11"),
                    ("an unknown null key", twice("noSuchKey", Value::Null), "22N11"),
                    ("a misspelt key", twice("Concurrency", int(1)), "22N11"),
                    ("no record", int(1), "22G03"),
                    ("a list of records", list(std::slice::from_ref(config)), "22G03"),
                ];
                let once = with(config, "concurrency", int(1));
                let Value::Record(one) = &once else { panic!("a record") };
                let mut fields = one.to_vec();
                fields.push(("concurrency".into(), int(2)));
                records.push(("a repeated key", Value::Record(fields.into()), "22N11"));
                for (what, config, code) in records {
                    let out = outcome(&g, &call, Some(&config)).await;
                    calls += 1;
                    if out.as_ref().err().map(Error::code) != Some(code) {
                        bad.push(format!("{} with {what}: {}, not {code}", call.proc, told(&out)));
                    }
                }
            }
            assert!(calls > 5_000, "{calls} calls");
            assert!(bad.is_empty(), "{} of {calls} calls:\n{}", bad.len(), bad.join("\n"));
        });
    }
}

lpg_test! {
    /// rmp #469: a key set to null counts as absent, so a required one
    /// refuses the call and another takes its default.
    fn a_null_argument_is_an_absent_one(_ctx) {
        current(async {
            let g = Graph::new().await;
            let mut bad = Vec::new();
            for call in table(&g) {
                let Some(Value::Record(fields)) = &call.config else { continue };
                for key in keys(&call) {
                    let without: Vec<_> =
                        fields.iter().filter(|(k, _)| **k != *key.name).cloned().collect();
                    let mut null = without.clone();
                    null.push((key.name.into(), Value::Null));
                    let a = outcome(&g, &call, Some(&Value::Record(without.into()))).await;
                    let b = outcome(&g, &call, Some(&Value::Record(null.into()))).await;
                    let same = match (&a, &b) {
                        // A write mode returns its milliseconds.
                        (Ok(a), Ok(b)) if call.proc.ends_with(".write") => a.len() == b.len(),
                        (Ok(a), Ok(b)) => format!("{a:?}") == format!("{b:?}"),
                        (Err(a), Err(b)) => a.code() == b.code(),
                        _ => false,
                    };
                    if !same {
                        bad.push(format!("{} {}: {} and {}", call.proc, key.name, told(&a), told(&b)));
                    }
                }
            }
            assert!(bad.is_empty(), "{}", bad.join("\n"));
        });
    }
}

lpg_test! {
    /// rmp #469: every positional argument of the wrong type, or a node
    /// that the graph does not hold, is refused; a missing one that has no
    /// default and one too many refuse the statement.
    fn every_wrong_positional_argument_is_refused(_ctx) {
        current(async {
            let g = Graph::new().await;
            let absent = Absent::new(&g).await;
            let (mut bad, mut calls) = (Vec::new(), 0);
            for call in table(&g) {
                for i in 0..call.args.len() {
                    for v in values(&g, &absent) {
                        let same_type = std::mem::discriminant(&v)
                            == std::mem::discriminant(&call.args[i]);
                        let number = matches!(call.args[i], Value::Float(_)) && matches!(v, Value::Int(_));
                        let absent = matches!(&v, Value::Node(id) if *id != 1 && wrong(Ty::Node, &v, &g).is_some());
                        let id = matches!(call.args[i], Value::Node(_))
                            && wrong(Ty::Node, &v, &g).is_none();
                        if (same_type && !absent) || number || id {
                            continue;
                        }
                        let mut one = call.clone();
                        one.args[i] = v.clone();
                        let out = outcome(&g, &one, one.config.as_ref()).await;
                        calls += 1;
                        if !matches!(&out, Err(e) if ["22G03", "22N11"].contains(&e.code())) {
                            bad.push(format!("{} argument {i} = {v:?}: {}", call.proc, told(&out)));
                        }
                    }
                }
                let Some(e) = entry(&call) else { continue };
                let required = e.args.iter().filter(|a| matches!(a.default, ArgDefault::Required)).count();
                for n in [required.checked_sub(1), Some(e.args.len() + 2)].into_iter().flatten() {
                    let list = vec!["null"; n].join(", ");
                    let quoted: Vec<String> = call.proc.split('.').map(|x| format!("`{x}`")).collect();
                    let text = format!("CALL {}({list})", quoted.join("."));
                    let out = rows(&g.s, &text, Parameters::new()).await;
                    calls += 1;
                    if out.is_ok() {
                        bad.push(format!("{text}: {}", told(&out)));
                    }
                }
            }
            assert!(calls > 200, "{calls} calls");
            assert!(bad.is_empty(), "{} of {calls} calls:\n{}", bad.len(), bad.join("\n"));
        });
    }
}

lpg_test! {
    /// rmp #469: random calls (module documentation).
    fn random_arguments_are_refused_or_kept(ctx) {
        current(async {
            let g = Graph::new().await;
            let absent = Absent::new(&g).await;
            let calls: Vec<Call> =
                table(&g).into_iter().filter(|c| c.config.is_some()).collect();
            for _ in 0..ctx.at_least(400) {
                let call = ctx.pick(&calls).clone();
                let keys = keys(&call);
                let mut config = call.config.clone().expect("a record");
                let mut refused = None;
                let mut drawn = std::collections::BTreeMap::new();
                for _ in 0..ctx.rng().random_range(1..4usize) {
                    drawn.insert(ctx.rng().random_range(0..keys.len()), any(ctx, &g, &absent));
                }
                for (k, v) in drawn {
                    refused = refused.or(wrong(keys[k].ty, &v, &g));
                    config = with(&config, keys[k].name, v);
                }
                let out = outcome(&g, &call, Some(&config)).await;
                match &out {
                    Err(e) if REFUSALS.contains(&e.code()) => {}
                    Ok(_) if refused.is_none() => {}
                    _ => panic!("{} with {config:?}: {}", call.proc, told(&out)),
                }
            }
        });
    }
}

const fn float(x: f64) -> Value {
    Value::Float(x)
}

/// The parameters `$zero`, `$one`, `$half` and `$minus`: a literal such as
/// `1.0` needs an optional feature.
fn numbers() -> Parameters {
    Parameters::from([
        ("zero".into(), float(0.0)),
        ("one".into(), float(1.0)),
        ("half".into(), float(0.5)),
        ("minus".into(), float(-1.0)),
    ])
}

/// Every column of the rows of `gds.<name>.stream` with `config`, or the
/// code it fails with.
async fn stream(
    g: &Graph,
    name: &str,
    config: &[(&str, Value)],
) -> Result<Vec<Vec<Value>>, String> {
    let proc = format!("gds.{name}.stream");
    let entry = ENTRIES.iter().find(|e| e.stream == proc);
    let call = Call {
        alg: 0,
        proc: entry.expect("an entry").stream,
        args: Vec::new(),
        config: None,
    };
    let out = outcome(g, &call, Some(&record(config))).await;
    out.map_err(|e| e.code().to_string())
}

/// The nodes with `label`, by their property `i`.
async fn nodes(g: &Graph, label: &str) -> Vec<Value> {
    let text = format!("MATCH (n:{label}) RETURN n, n.i AS i ORDER BY i");
    let found = rows(&g.s, &text, Parameters::new()).await;
    let first = |r: Vec<Value>| r.into_iter().next().expect("a node");
    found.expect("the nodes").into_iter().map(first).collect()
}

/// Column `at` of `rows`.
fn column(rows: &[Vec<Value>], at: usize) -> Vec<Value> {
    rows.iter().map(|r| r[at].clone()).collect()
}

fn number(v: &Value) -> f64 {
    match v {
        Value::Float(x) => *x,
        other => panic!("not a FLOAT: {other:?}"),
    }
}

lpg_test! {
    /// rmp #480: a label, an edge type or a property that the database does
    /// not know is refused by every entry, as GDS's projection refuses it.
    fn an_unknown_name_is_refused(_ctx) {
        current(async {
            let g = Graph::new().await;
            let (mut bad, mut calls) = (Vec::new(), 0);
            for call in table(&g) {
                let (Some(e), Some(config)) = (entry(&call), &call.config) else { continue };
                let nope = txt("no such name");
                let mut wrong: Vec<Value> = ["nodeLabels", "relationshipTypes"]
                    .map(|k| with(config, k, list(std::slice::from_ref(&nope))))
                    .to_vec();
                if e.second {
                    wrong.push(with(config, "otherNodeLabels", list(std::slice::from_ref(&nope))));
                    wrong.push(with(config, "otherRelationshipTypes", list(std::slice::from_ref(&nope))));
                }
                for k in e.edge_props.iter().chain(e.node_props).chain(e.vector_props) {
                    wrong.push(with(config, k, nope.clone()));
                }
                for config in wrong {
                    let out = outcome(&g, &call, Some(&config)).await;
                    calls += 1;
                    if out.as_ref().err().map(Error::code) != Some("22N11") {
                        bad.push(format!("{} {config:?}: {}", call.proc, told(&out)));
                    }
                }
            }
            assert!(calls > 250, "{calls} calls");
            assert!(bad.is_empty(), "{} of {calls} calls:\n{}", bad.len(), bad.join("\n"));
        });
    }
}

lpg_test! {
    /// rmp #480: arguments that are wrong only together, or for the graph;
    /// GDS 2026.09.0 refuses each of the procedures' ones, and gives 0 for
    /// an empty list of sources (measured).
    fn arguments_without_effect_are_refused(_ctx) {
        current(async {
            let g = Graph::new().await;
            let filtered = "nodeSimilarity.filtered";
            for (proc, key, v, wrong) in [
                ("wcc", "threshold", float(1.0), true),
                ("wcc", "threshold", float(0.0), false),
                (filtered, "sourceNodeFilter", txt("Nope"), true),
                (filtered, "sourceNodeFilter", txt("A"), false),
                (filtered, "targetNodeFilter", list(&[int(99_999)]), true),
            ] {
                let got = stream(&g, proc, &[(key, v.clone())]).await;
                assert_eq!(got.err().as_deref(), wrong.then_some("22N11"), "{proc} {key} {v:?}");
            }
            for (direction, wrong) in [("sideways", true), ("out", false)] {
                let ps = Parameters::from([("c".into(), record(&[("direction", txt(direction))]))]);
                let text = "MATCH (a)-[]->(b) \
                            CALL gds.linkprediction.commonNeighbors(a, b, $c) \
                            YIELD score RETURN score";
                let got = rows(&g.s, text, ps).await;
                assert_eq!(got.err().map(|e| e.code()), wrong.then_some("22N11"), "{direction}");
            }
            for proc in ["pageRank", "articleRank"] {
                let got = stream(&g, proc, &[("sourceNodes", list(&[]))]).await.expect("rows");
                assert!(got.iter().all(|r| number(&r[1]) == 0.0), "{proc}: {got:?}");
            }
        });
    }
}

lpg_test! {
    /// rmp #480: a misspelt `objective` is refused, as GDS refuses it, and
    /// does not give the minimum tree.
    fn an_unknown_objective_is_refused(_ctx) {
        current(async {
            let g = Graph::new().await;
            let source = nodes(&g, "A").await.remove(0);
            for (objective, wrong) in
                [("max", true), ("", true), ("Maximum", false), ("minimum", false)]
            {
                let want = wrong.then_some("22N11");
                let config = [
                    ("orientation", txt("UNDIRECTED")),
                    ("sourceNode", source.clone()),
                    ("objective", txt(objective)),
                ];
                let got = stream(&g, "spanningTree", &config).await;
                assert_eq!(got.err().as_deref(), want, "{objective}");
                let mut config = config.to_vec();
                config.extend([("k", int(2)), ("writeProperty", txt("tree"))]);
                let call = Call {
                    alg: 0,
                    proc: "gds.kSpanningTree.write",
                    args: Vec::new(),
                    config: None,
                };
                let got = outcome(&g, &call, Some(&record(&config))).await;
                assert_eq!(got.err().map(|e| e.code()), want, "k {objective}");
            }
        });
    }
}

lpg_test! {
    /// rmp #481: capacities and costs that are no numbers, or have no sum,
    /// and wrong ends are refused.
    fn invalid_flows_are_refused(_ctx) {
        current(async {
            let max = f64::MAX;
            for (capacity, cost, flow, min_cost) in [
                (float(1.0), float(1.0), "", ""),
                (float(0.0), float(1.0), "", ""),
                (float(1.0), float(-1.0), "", ""),
                (Value::Null, float(1.0), "22N11", "22N11"),
                (txt("1"), float(1.0), "22N11", "22N11"),
                (float(-1.0), float(1.0), "22N11", "22N11"),
                (float(f64::NAN), float(1.0), "22N11", "22N11"),
                (float(f64::INFINITY), float(1.0), "22N11", "22N11"),
                (float(max), float(1.0), "22003", "22003"),
                (float(1.0), Value::Null, "", "22N11"),
                (float(1.0), float(f64::NAN), "", "22N11"),
                (float(1.0), float(f64::NEG_INFINITY), "", "22N11"),
                (float(1.0), float(max), "", "22003"),
            ] {
                let g = Graph::new().await;
                let mut ps = numbers();
                ps.insert("c".into(), capacity.clone());
                ps.insert("k".into(), cost.clone());
                rows(
                    &g.s,
                    "INSERT (a:Flow {i: 1})-[:F {capacity: $c, cost: $k}]->(b:Flow {i: 2}), \
                     (a)-[:F {capacity: $one, cost: $one}]->(b), \
                     (a)-[:F {capacity: $c, cost: $one}]->(b)",
                    ps,
                )
                .await
                .expect("the edges");
                let n = nodes(&g, "Flow").await;
                let (a, b) = (list(&n[..1]), list(&n[1..]));
                for (proc, want) in [("maxFlow", flow), ("maxFlow.minCost", min_cost)] {
                    let mut c = vec![
                        ("nodeLabels", strs(&["Flow"])),
                        ("sourceNodes", a.clone()),
                        ("targetNodes", b.clone()),
                        ("capacityProperty", txt("capacity")),
                    ];
                    if proc != "maxFlow" {
                        c.push(("costProperty", txt("cost")));
                    }
                    let got = stream(&g, proc, &c).await.err().unwrap_or_default();
                    assert_eq!(got, want, "{proc} {capacity:?} {cost:?}");
                }
                for (from, to) in [(&a, &a), (&list(&n), &b), (&list(&[]), &b)] {
                    let c = [("sourceNodes", from.clone()), ("targetNodes", to.clone())];
                    let got = stream(&g, "maxFlow", &c).await.err();
                    assert_eq!(got.as_deref(), Some("22N11"), "{from:?} {to:?}");
                }
            }
        });
    }
}

lpg_test! {
    /// rmp #473, #483: weights that are 0, negative or missing. The values
    /// are GDS 2026.09.0's, except the eigenvector's: GDS divides by the
    /// weight 0 and gives NaN, lpg the scores of the other edges.
    fn weights_of_zero_and_missing_ones_count_as_defined(_ctx) {
        current(async {
            let g = Graph::new().await;
            // a -0-> b -1-> a; b -> c without a weight; c -(-1)-> d.
            rows(
                &g.s,
                "INSERT (a:Zero {i: 1, k: 1})-[:Z {w: $zero}]->(b:Zero {i: 2, k: 2}), \
                 (b)-[:Z {w: $one}]->(a), (b)-[:Y]->(c:Zero {i: 3, k: 3}), \
                 (c)-[:Y {w: $minus}]->(d:Zero {i: 4, k: 4})",
                numbers(),
            )
            .await
            .expect("the edges");
            let call = async |proc: &str, extra: &[(&str, Value)]| {
                let mut c = vec![
                    ("nodeLabels", strs(&["Zero"])),
                    ("relationshipWeightProperty", txt("w")),
                ];
                c.extend(extra.iter().cloned());
                stream(&g, proc, &c).await
            };
            // Without a threshold every edge joins its nodes.
            for (threshold, want) in [(0.0, 1), (0.5, 3)] {
                let got = call("wcc", &[("threshold", float(threshold))]).await.expect("rows");
                let mut parts: Vec<_> = got.iter().map(|r| format!("{:?}", r[1])).collect();
                parts.sort();
                parts.dedup();
                assert_eq!(parts.len(), want, "threshold {threshold}: {got:?}");
            }
            let got = call("wcc", &[("threshold", float(-1.0))]).await;
            assert_eq!(got, Err("22N11".to_string()));
            let got = call("conductance", &[("communityProperty", txt("k"))]).await.expect("rows");
            assert_eq!(format!("{:?}", column(&got, 0)), "[Int(3)]");
            assert_eq!(format!("{:?}", column(&got, 1)), "[Float(1.0)]");
            let got = call("eigenvector", &[("relationshipTypes", strs(&["Z"]))]).await;
            for r in got.expect("rows") {
                assert!(number(&r[1]).is_finite(), "{r:?}");
            }
        });
    }
}

lpg_test! {
    /// rmp #485: edges of weight 0 close no cycle in a Steiner tree.
    fn a_steiner_tree_with_zero_weights_reaches_its_source(_ctx) {
        current(async {
            let g = Graph::new().await;
            // The targets have the lower identifiers: a tie went to them.
            for i in 1..=3 {
                let ps = Parameters::from([("i".into(), int(i))]);
                rows(&g.s, "INSERT (:St {i: $i})", ps).await.expect("a node");
            }
            rows(
                &g.s,
                "MATCH (u:St {i: 1}), (t:St {i: 2}), (s:St {i: 3}) \
                 INSERT (s)-[:X {w: $half}]->(t), (t)-[:X {w: $zero}]->(t), \
                 (t)-[:X {w: $zero}]->(u), (u)-[:X {w: $zero}]->(t)",
                numbers(),
            )
            .await
            .expect("the edges");
            let n = nodes(&g, "St").await;
            let c = [
                ("nodeLabels", strs(&["St"])),
                ("sourceNode", n[2].clone()),
                ("targetNodes", list(&n[..2])),
                ("relationshipWeightProperty", txt("w")),
            ];
            let got = stream(&g, "steinerTree", &c).await.expect("the tree");
            let id = |i: usize| match n[i] {
                Value::Node(id) => Value::Int(id.cast_signed()),
                ref other => panic!("not a node: {other:?}"),
            };
            assert_eq!(
                got,
                [
                    vec![id(0), id(1), float(0.0)],
                    vec![id(1), id(2), float(0.5)],
                    vec![id(2), id(2), float(0.0)],
                ]
            );
        });
    }
}

lpg_test! {
    /// rmp #483: `f64::MAX` is a cost, and not the mark of a missing path.
    fn the_largest_cost_is_a_cost(_ctx) {
        current(async {
            let g = Graph::new().await;
            let ps = Parameters::from([
                ("max".into(), float(f64::MAX)),
                ("down".into(), float(-1.0e300)),
            ]);
            rows(
                &g.s,
                "INSERT (a:Fw {i: 1})-[:R {w: $max}]->(b:Fw {i: 2})-[:R {w: $down}]->(c:Fw {i: 3})",
                ps,
            )
            .await
            .expect("the edges");
            let c = [("nodeLabels", strs(&["Fw"])), ("relationshipWeightProperty", txt("w"))];
            let want = ["0.0", "1.7976931348623157e308", "1.7976931248623157e308", "0.0", "-1e300", "0.0"];
            let n = nodes(&g, "Fw").await;
            let mut from = c.to_vec();
            from.push(("sourceNode", n[0].clone()));
            let got = stream(&g, "spfa", &from).await.expect("the paths");
            let costs: Vec<_> = got.iter().map(|r| format!("{:?}", number(&r[3]))).collect();
            assert_eq!(costs, want[..3], "spfa: {got:?}");
            for proc in ["floydWarshall", "johnson"] {
                let got = stream(&g, proc, &c).await.expect("the pairs");
                let costs: Vec<_> = got.iter().map(|r| format!("{:?}", number(&r[2]))).collect();
                assert_eq!(costs, want, "{proc}: {got:?}");
            }
        });
    }
}

lpg_test! {
    /// rmp #483: a weight that an entry cannot use is refused or leaves no
    /// row, as in the entry notes.
    fn undefined_weights_are_refused_or_leave_no_row(_ctx) {
        current(async {
            let g = Graph::new().await;
            // One graph per weight: a -w-> b -1-> c, a -1-> c.
            for (label, w) in [
                ("Missing", None),
                ("Nan", Some(f64::NAN)),
                ("Least", Some(f64::NEG_INFINITY)),
                ("Minus", Some(-1.0)),
                ("Zero", Some(0.0)),
                ("Inf", Some(f64::INFINITY)),
            ] {
                let mut ps = numbers();
                ps.insert("w".into(), w.map_or(Value::Null, float));
                let text = format!(
                    "INSERT (a:{label} {{i: 1, k: 1}})-[:R {{w: $w}}]->(b:{label} {{i: 2, k: 1}}), \
                     (b)-[:R {{w: $one}}]->(c:{label} {{i: 3}}), (a)-[:R {{w: $one}}]->(c)"
                );
                rows(&g.s, &text, ps).await.expect("the edges");
                let n = nodes(&g, label).await;
                let call = async |proc: &str, extra: &[(&str, Value)]| {
                    let mut c = vec![
                        ("nodeLabels", strs(&[label])),
                        ("relationshipWeightProperty", txt("w")),
                    ];
                    c.extend(extra.iter().cloned());
                    stream(&g, proc, &c).await
                };
                let refused = |on: bool| on.then_some("22N11");
                let undefined = ["Missing", "Nan", "Least"].contains(&label);
                let got = call("betweenness", &[]).await;
                assert_eq!(got.err().as_deref(), refused(label != "Inf"), "betweenness {label}");
                let got = call("eccentricity", &[]).await;
                assert_eq!(got.err().as_deref(), refused(undefined), "eccentricity {label}");
                let ends = [("sourceNode", n[0].clone()), ("targetNodes", list(&n[2..]))];
                let got = call("steinerTree", &ends).await;
                let negative = undefined || label == "Minus";
                assert_eq!(got.err().as_deref(), refused(negative), "steinerTree {label}");
                for proc in ["spanningTree", "prizeSteinerTree"] {
                    let extra = if proc == "spanningTree" {
                        ("sourceNode", n[0].clone())
                    } else {
                        ("prizeProperty", txt("i"))
                    };
                    let got = call(proc, &[extra]).await;
                    assert_eq!(got.err().as_deref(), refused(undefined), "{proc} {label}");
                }
                let got = call("dag.longestPath", &[]).await;
                if label == "Inf" {
                    let costs = column(got.as_deref().expect("the paths"), 3);
                    assert_eq!(format!("{costs:?}"), "[Float(0.0), Float(inf), Float(inf)]");
                }
                assert_eq!(got.err().as_deref(), refused(undefined), "longestPath {label}");
                // a and b share c; a has an edge without a weight.
                let got = call("nodeSimilarity", &[]).await.expect("the pairs");
                if ["Missing", "Nan"].contains(&label) {
                    assert!(got.is_empty(), "nodeSimilarity {label}: {got:?}");
                }
                // One of three edges is inside community 1, and all leave it.
                let c = [("nodeLabels", strs(&[label])), ("communityProperty", txt("k"))];
                let got = stream(&g, "modularity", &c).await.expect("a community");
                assert_eq!(got.len(), 1, "{got:?}");
                assert!((number(&got[0][1]) + 2.0 / 3.0).abs() < 1e-12, "{got:?}");
            }
        });
    }
}
