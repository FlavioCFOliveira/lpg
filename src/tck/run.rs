//! The steps of a scenario, run through the public API (own code).
//!
//! Each scenario gets a new database under `/tmp/lpgram` and one session of
//! [`OWNER`], which every request may act as (an authoriser that allows
//! everything: authorisation is not what the scenarios test).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::scan::{Scenario, Step};
use super::value::{self, Element, Expected};
use crate::api::{Counters, Summary};
use crate::auth::{Action, Authoriser, BoxFuture, Object};
use crate::catalog::{Definition, Kind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
use crate::query::exec::graph_type_of;
use crate::query::graph_type::GraphType;
use crate::storage::graph::{decode_edge, element_of};
use crate::sync::Arc;
use crate::test_support::{OWNER, no_flush};
use crate::tx::Isolation;
use crate::types::{Table, Value, lexical, record};
use crate::{Database, Options, Parameters, Session};

/// Statements profiled to completion, and the highest number of operators
/// any of them ran at once (NFR-PERF-007), over a test process. Plain
/// `std` atomics: only counted, never used to order other memory.
pub(super) static PROFILED: AtomicUsize = AtomicUsize::new(0);
pub(super) static MAX_RUNNING: AtomicUsize = AtomicUsize::new(0);

/// The memory cap of a scenario's database: 32 MiB.
const CAP: u64 = 32 << 20;

/// Allows every request.
struct AllowAll;

impl Authoriser for AllowAll {
    fn authorise<'a>(
        &'a self,
        _principal: &'a str,
        _action: Action,
        _object: &'a Object,
        _owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

/// What the last executed statement gave.
enum Outcome {
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        summary: Option<Box<Summary>>,
    },
    Failed(Error),
}

/// The GQLSTATUS an openCypher error detail maps to: the code lpg's
/// specification assigns to that failure (`interfaces.md` "GQLSTATUS
/// codes"; binder codes of rmp #43). A type error may be found when the
/// statement is compiled (a syntax rule, class 42) or when it runs (a data
/// exception, 22G03), as the openCypher TCK itself allows both phases.
pub(super) fn detail_codes(detail: &str) -> Option<&'static [&'static str]> {
    Some(match detail {
        "UndefinedVariable" => &["42002"],
        "VariableAlreadyBound"
        | "VariableTypeConflict"
        | "RelationshipUniquenessViolation"
        | "InvalidAggregation"
        | "NestedAggregation"
        | "AmbiguousAggregationExpression"
        | "ColumnNameConflict"
        | "NoVariablesInScope"
        | "InvalidClauseComposition"
        | "DifferentColumnsInUnion" => &["42000"],
        "InvalidArgumentType" | "InvalidDelete" => &["42000", "22G03"],
        "InvalidNumberOfArguments" => &["22N11"],
        "IntegerOverflow" | "FloatingPointOverflow" => &["22003"],
        "ProcedureNotFound" => &["42N08"],
        _ => return None,
    })
}

/// The side-effect keys of the TCK.
const EFFECTS: [&str; 22] = [
    "+nodes",
    "-nodes",
    "+relationships",
    "-relationships",
    "+properties",
    "-properties",
    "+labels",
    "-labels",
    "+graphs",
    "-graphs",
    "+schemas",
    "-schemas",
    "+directories",
    "-directories",
    "+graph-types",
    "-graph-types",
    "+node-types",
    "-node-types",
    "+edge-types",
    "-edge-types",
    "+node-type-keys",
    "-node-type-keys",
];

/// The quantities of a statement's side effects that are not zero.
type Effects = BTreeMap<&'static str, usize>;

/// What the openCypher TCK observes of a database: each metric is a set of
/// records, and a side effect is a record that a statement adds or removes
/// (`tck/README.adoc` "Observability of side effects" @ `677cbaf`). A
/// property is an element, a key and a value, so a changed value is one
/// removal and one addition; a label is a label of some node. The catalog
/// objects of opengql/tck are read in the same way.
///
/// It does not depend on the statement's own counters, which had hidden a
/// removed property (rmp #471).
#[derive(Debug, Clone, Default, PartialEq)]
struct Observed([BTreeSet<String>; 11]);

impl Observed {
    /// The latest committed state of every graph of `db`.
    fn of(db: &Database) -> Result<Observed, String> {
        let read = || -> Result<Observed, Error> {
            let e = db.engine_handle();
            let mut tx = e.begin(Isolation::Snapshot)?;
            let mut o = Observed::default();
            for g in tx.graph_ids()? {
                let graph = tx.graph(g)?;
                let (mut nodes, mut edges) = (Vec::new(), Vec::new());
                tx.scan_prefix(graph.nodes, b"", |k, v| {
                    nodes.push((element_of(k), record::decode(v)));
                    true
                })?;
                tx.scan_prefix(graph.edges, b"", |k, v| {
                    edges.push((element_of(k), decode_edge(v)));
                    true
                })?;
                let [node_ids, edge_ids, properties, labelled, ..] = &mut o.0;
                let mut property = |el: &str, k: u64, v: &Value| {
                    properties.insert(format!(
                        "{el} {k} {}",
                        lexical::annotated(v, &lexical::NoContents)
                    ));
                };
                for (id, r) in nodes {
                    let id = format!("{g} node {:?}", id.expect("an element key"));
                    let (labels, props) = r.expect("a node record");
                    props.iter().for_each(|(k, v)| property(&id, *k, v));
                    node_ids.insert(id);
                    labelled.extend(labels.iter().map(u64::to_string));
                }
                for (id, r) in edges {
                    let id = format!("{g} edge {:?}", id.expect("an element key"));
                    let props = r.expect("an edge record").props;
                    props.iter().for_each(|(k, v)| property(&id, *k, v));
                    edge_ids.insert(id);
                }
            }
            for (id, object) in e.core().catalog.objects().iter() {
                // The type of `CREATE GRAPH g {…}` belongs to its graph (TS-17).
                if object.name.starts_with("$graph type of ") {
                    continue;
                }
                let i = match object.kind {
                    Kind::Graph => 4,
                    Kind::Schema => 5,
                    Kind::Directory => 6,
                    Kind::GraphType => 7,
                };
                o.0[i].insert(id.to_string());
                if let Definition::GraphType(bytes) = &object.definition {
                    let t = GraphType::decode(bytes).expect("a graph type");
                    o.0[8].extend(t.nodes.iter().map(|n| format!("{id} {n:?}")));
                    let keys = t.nodes.iter().filter(|n| !n.key.is_empty());
                    o.0[10].extend(keys.map(|n| format!("{id} {n:?}")));
                    o.0[9].extend(t.edges.iter().map(|e| format!("{id} {e:?}")));
                }
            }
            Ok(o)
        };
        read().map_err(|e| format!("the state of the database: {e}"))
    }

    /// The side effects that turn `self` into `after`.
    fn effects(&self, after: &Observed) -> Effects {
        let mut out = Effects::new();
        for (i, (a, b)) in self.0.iter().zip(&after.0).enumerate() {
            for (key, n) in [
                (EFFECTS[2 * i], b.difference(a).count()),
                (EFFECTS[2 * i + 1], a.difference(b).count()),
            ] {
                if n > 0 {
                    out.insert(key, n);
                }
            }
        }
        out
    }
}

/// Whether the summary `c` reports the effects `e`, as far as the two count
/// the same: nodes, edges and catalog objects, and whether a property or a
/// label changed at all.
fn summary_agrees(c: Counters, e: &Effects) -> bool {
    let of = |k: &str| e.get(k).copied().unwrap_or(0) as u64;
    let catalog: u64 = EFFECTS[8..16].iter().map(|k| of(k)).sum();
    c.nodes_created == of("+nodes")
        && c.nodes_deleted == of("-nodes")
        && c.edges_created == of("+relationships")
        && c.edges_deleted == of("-relationships")
        && c.catalog_updates == catalog
        && (!e.is_empty() || c == Counters::default())
}

/// A procedure of the step `there exists a procedure …`: its table, with
/// the input values of each row selecting its outputs (openCypher TCK
/// semantics). The registry has no parameter types (rmp #50), so the
/// procedure checks them and fails with 22G03, invalid value type.
struct TableProcedure {
    inputs: Vec<(String, String)>,
    rows: Vec<(Vec<Value>, Vec<Value>)>,
}

impl ReadProcedure for TableProcedure {
    fn call(&self, _cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let mut coerced = Vec::with_capacity(args.len());
        for ((_, ty), a) in self.inputs.iter().zip(args) {
            let ok = matches!(
                (ty.trim_end_matches('?'), a),
                (_, Value::Null)
                    | ("ANY", _)
                    | ("INTEGER", Value::Int(_))
                    | ("FLOAT" | "NUMBER", Value::Float(_))
                    | ("FLOAT" | "NUMBER", Value::Numeric(_))
                    | ("NUMBER", Value::Int(_))
                    | ("STRING", Value::String(_))
                    | ("BOOLEAN", Value::Bool(_))
            ) || matches!((ty.trim_end_matches('?'), a), ("FLOAT", Value::Int(_)));
            if !ok {
                return Err(Error::new(
                    codes::C22G03,
                    "an argument does not have its parameter's type",
                ));
            }
            coerced.push(match (ty.trim_end_matches('?'), a) {
                #[allow(clippy::cast_precision_loss)]
                ("FLOAT", Value::Int(i)) => Value::Float(*i as f64),
                // The table's cells are integers and floats.
                (_, Value::Numeric(n)) => Value::Float(n.to_f64()),
                _ => a.clone(),
            });
        }
        let out: Vec<Result<Vec<Value>, Error>> = self
            .rows
            .iter()
            .filter(|(ins, _)| *ins == coerced)
            .map(|(_, outs)| Ok(outs.clone()))
            .collect();
        Ok(Box::new(out.into_iter()))
    }
}

/// Parses `name(a :: T, …) :: (x :: T, …)`, the text before the final
/// `:`: name, inputs and outputs, each `(name, type)`.
type Sig = (String, Vec<(String, String)>, Vec<(String, String)>);

fn parse_signature(text: &str) -> Result<Sig, String> {
    let text = text.trim().trim_end_matches(':').trim();
    let open = text.find('(').ok_or("no '(' in the signature")?;
    let name = text[..open].trim().to_string();
    let close = text.find(')').ok_or("no ')' in the signature")?;
    let ins = &text[open + 1..close];
    let rest = text[close + 1..].trim();
    let rest = rest
        .strip_prefix("::")
        .ok_or("no '::' in the signature")?
        .trim();
    let outs = rest
        .strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .ok_or("no output list in the signature")?;
    let list = |s: &str| -> Result<Vec<(String, String)>, String> {
        s.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (n, t) = p.split_once("::").ok_or("a field without '::'")?;
                Ok((n.trim().to_string(), t.trim().to_string()))
            })
            .collect()
    };
    Ok((name, list(ins)?, list(outs)?))
}

/// An expected value as a parameter or procedure value.
fn to_value(e: &Expected) -> Result<Value, String> {
    Ok(match e {
        Expected::Null => Value::Null,
        Expected::Bool(b) => Value::Bool(*b),
        Expected::Int(i) => Value::Int(*i),
        Expected::Float(f) => Value::Float(*f),
        Expected::BigInt(digits) => {
            Value::integer(digits).ok_or_else(|| format!("{digits} is no integer of lpg"))?
        }
        Expected::String(s) => Value::string(s),
        Expected::List(items) => Value::List(
            items
                .iter()
                .map(to_value)
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        ),
        Expected::Map(m) => Value::Record(
            m.iter()
                .map(|(k, v)| Ok((Arc::from(k.as_str()), to_value(v)?)))
                .collect::<Result<Vec<_>, String>>()?
                .into(),
        ),
        Expected::Table(columns, rows) => {
            let rows = rows
                .iter()
                .map(|r| r.iter().map(to_value).collect())
                .collect::<Result<Vec<Vec<Value>>, _>>()?;
            Value::Table(Table::new(columns.clone(), rows).map_err(|e| format!("table: {e}"))?)
        }
        Expected::Node { .. } | Expected::Edge { .. } | Expected::Graph(_) => {
            return Err(format!("{e:?} is not a value of a parameter"));
        }
    })
}

/// The columns, rows and summary of a statement that succeeded.
type Produced<'a> = (&'a [String], &'a [Vec<Value>], Option<&'a Summary>);

/// The state of one scenario.
struct World<'a> {
    dir: &'a Path,
    data: &'a Path,
    db: Option<Database>,
    session: Option<Session>,
    params: Parameters,
    outcome: Option<Outcome>,
    /// The text of the statement of `outcome`.
    gql: String,
    /// The side effects of the statement of `outcome`.
    effects: Effects,
    procedures: Vec<(Signature, TableProcedure)>,
}

impl World<'_> {
    async fn session(&mut self) -> Result<&Session, String> {
        if self.db.is_none() {
            let db = Database::create(
                self.dir,
                no_flush(),
                CAP,
                OWNER,
                Options::new(Arc::new(AllowAll)),
            )
            .await
            .map_err(|e| format!("create: {e}"))?;
            self.db = Some(db);
        }
        let db = self.db.as_ref().expect("created above");
        for (sig, p) in self.procedures.drain(..) {
            db.register_procedure(sig, Arc::new(p))
                .map_err(|e| format!("register: {e}"))?;
        }
        if self.session.is_none() {
            self.session = Some(
                db.session(OWNER, None, None)
                    .await
                    .map_err(|e| format!("session: {e}"))?,
            );
        }
        Ok(self.session.as_ref().expect("opened above"))
    }

    /// Runs `gql` profiled, so that the number of its operators running at
    /// once is measured (NFR-PERF-007): more than one fails the scenario.
    /// PROFILE returns the same rows and counters as a plain run.
    async fn execute(&mut self, gql: &str) -> Result<Outcome, String> {
        let params = self.params.clone();
        let s = self.session().await?;
        let mut st = match s.profile(gql, params).await {
            Ok(st) => st,
            Err(e) => return Ok(Outcome::Failed(e)),
        };
        let columns = st.columns().to_vec();
        let mut rows = Vec::new();
        loop {
            match st.next().await {
                Ok(Some(r)) => rows.push(r),
                Ok(None) => break,
                Err(e) => return Ok(Outcome::Failed(e)),
            }
        }
        let running = st.max_running();
        PROFILED.fetch_add(1, Ordering::Relaxed);
        MAX_RUNNING.fetch_max(running, Ordering::Relaxed);
        if running > 1 {
            return Err(format!("{running} operators ran at once (NFR-PERF-007)"));
        }
        Ok(Outcome::Rows {
            columns,
            rows,
            summary: st.summary().cloned().map(Box::new),
        })
    }

    /// Runs the statement under test, whose result and side effects the
    /// next steps check. A statement that fails has no side effect (the
    /// TCK's rule for negative tests).
    async fn test(&mut self, gql: &str) -> Result<(), String> {
        self.session().await?;
        let state = |w: &Self| Observed::of(w.db.as_ref().expect("opened above"));
        let before = state(self)?;
        self.gql = gql.to_string();
        let outcome = self.execute(gql).await?;
        self.effects = before.effects(&state(self)?);
        match &outcome {
            Outcome::Failed(e) if !self.effects.is_empty() => Err(format!(
                "failed with {e}, but changed the database: {:?}",
                self.effects
            )),
            _ => {
                self.outcome = Some(outcome);
                Ok(())
            }
        }
    }

    /// The labels and properties of the node or edge `v`, read from the
    /// latest committed state of whichever graph holds it.
    fn element(&self, v: &Value) -> Option<Element> {
        let (id, node) = match v {
            Value::Node(id) => (*id, true),
            Value::Edge(id) => (*id, false),
            _ => return None,
        };
        let e = self.db.as_ref()?.engine_handle();
        let mut tx = e.begin(Isolation::Snapshot).ok()?;
        let name = |t: u64| e.token_name(t).map(|(_, n)| n);
        for g in tx.graph_ids().ok()? {
            let graph = tx.graph(g).ok()?;
            let (labels, props) = if node {
                match tx.node(&graph, id).ok()? {
                    Some(r) => r,
                    None => continue,
                }
            } else {
                match tx.edge(&graph, id).ok()? {
                    Some(r) => (vec![r.ty], r.props),
                    None => continue,
                }
            };
            let labels = labels.into_iter().map(name).collect::<Option<Vec<_>>>()?;
            let props = props
                .into_iter()
                .map(|(k, v)| name(k).map(|k| (k, v)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            return Some((labels, props));
        }
        None
    }

    fn rows(&self) -> Result<Produced<'_>, String> {
        match &self.outcome {
            Some(Outcome::Rows {
                columns,
                rows,
                summary,
            }) => Ok((columns, rows, summary.as_deref())),
            Some(Outcome::Failed(e)) => Err(format!("the statement failed: {e}")),
            None => Err("no statement was executed".into()),
        }
    }

    /// The graph that `reference` names, as a statement writes it.
    async fn graph(&mut self, reference: &str) -> Result<Value, String> {
        match self
            .execute(&format!("RETURN GRAPH {reference} AS g"))
            .await?
        {
            Outcome::Rows { mut rows, .. } if rows.len() == 1 => Ok(rows.remove(0).remove(0)),
            Outcome::Rows { rows, .. } => Err(format!("graph {reference}: {rows:?}")),
            Outcome::Failed(e) => Err(format!("graph {reference}: {e}")),
        }
    }

    fn compare_table(&self, table: &[Vec<String>], ordered: bool) -> Result<(), String> {
        let (columns, rows, _) = self.rows()?;
        let (header, expected) = table.split_first().ok_or("an empty result table")?;
        if header.as_slice() != columns {
            return Err(format!("columns {columns:?}, expected {header:?}"));
        }
        let expected: Vec<Vec<Expected>> = expected
            .iter()
            .map(|r| r.iter().map(|c| value::parse(c)).collect())
            .collect::<Result<_, _>>()?;
        let mut element = |v: &Value| self.element(v);
        let same =
            |e: &[Expected], a: &[Value], element: &mut dyn FnMut(&Value) -> Option<Element>| {
                e.len() == a.len() && e.iter().zip(a).all(|(e, a)| value::equals(e, a, element))
            };
        let ok = if ordered {
            expected.len() == rows.len()
                && expected
                    .iter()
                    .zip(rows)
                    .all(|(e, a)| same(e, a, &mut element))
        } else {
            // A matching of expected rows to actual rows, one to one.
            let mut used = vec![false; rows.len()];
            expected.len() == rows.len()
                && expected.iter().all(|e| {
                    rows.iter().enumerate().any(|(i, a)| {
                        if !used[i] && same(e, a, &mut element) {
                            used[i] = true;
                            true
                        } else {
                            false
                        }
                    })
                })
        };
        if ok {
            Ok(())
        } else {
            Err(format!("rows {rows:?}, expected {expected:?}"))
        }
    }

    fn check_error(&self, wanted: &[&str]) -> Result<(), String> {
        match &self.outcome {
            Some(Outcome::Failed(e)) if wanted.contains(&e.code()) => Ok(()),
            Some(Outcome::Failed(e)) => Err(format!("failed with {e}, expected {wanted:?}")),
            Some(Outcome::Rows { rows, .. }) => {
                Err(format!("succeeded with {rows:?}, expected {wanted:?}"))
            }
            None => Err("no statement was executed".into()),
        }
    }

    fn check_effects(&self, expected: &Effects) -> Result<(), String> {
        let (_, _, summary) = self.rows()?;
        // Every node type of lpg has a key label set, as one without `=>`
        // has its labels for its key; opengql/tck counts the written ones.
        let mut got = self.effects.clone();
        for key in ["+node-type-keys", "-node-type-keys"] {
            if !expected.contains_key(key) {
                got.remove(key);
            }
        }
        if got != *expected {
            return Err(format!("side effects {got:?}, expected {expected:?}"));
        }
        let got = summary.ok_or("no summary")?.counters;
        if summary_agrees(got, expected) {
            Ok(())
        } else {
            Err(format!("the summary {got:?}, side effects {expected:?}"))
        }
    }

    /// lpg's own step `the summary should be:`: every counter of the
    /// summary that is not zero, by its name.
    fn check_summary(&self, table: &[Vec<String>]) -> Result<(), String> {
        let (_, _, summary) = self.rows()?;
        let got = summary.ok_or("no summary")?.counters;
        let mut want = Counters::default();
        for r in table {
            let [k, n] = r.as_slice() else {
                return Err(format!("a summary row {r:?}"));
            };
            let field = match k.as_str() {
                "nodes_created" => &mut want.nodes_created,
                "nodes_deleted" => &mut want.nodes_deleted,
                "edges_created" => &mut want.edges_created,
                "edges_deleted" => &mut want.edges_deleted,
                "properties_set" => &mut want.properties_set,
                "labels_added" => &mut want.labels_added,
                "labels_removed" => &mut want.labels_removed,
                "catalog_updates" => &mut want.catalog_updates,
                _ => return Err(format!("unknown counter {k}")),
            };
            *field = n.parse().map_err(|_| "a count")?;
        }
        if got == want {
            Ok(())
        } else {
            Err(format!("the summary {got:?}, expected {want:?}"))
        }
    }

    /// lpg's own step `the diagnostic record should hold:` (gql-compat's
    /// `diagnostic`): `schema` is `CURRENT_SCHEMA`, `position` whether the
    /// error has one, and `subject` a name that the statement `gql` holds at
    /// the error's position (GA08 has no field for it; its `subject_kind` is
    /// not observable).
    fn check_record(&self, table: &[Vec<String>]) -> Result<(), String> {
        let Some(Outcome::Failed(e)) = &self.outcome else {
            return Err("the statement did not fail".into());
        };
        let record = e.record();
        for r in table {
            let [k, want] = r.as_slice() else {
                return Err(format!("a diagnostic row {r:?}"));
            };
            let ok = match k.as_str() {
                "schema" => record.current_schema() == want,
                "position" => record.position().is_some().to_string() == *want,
                "subject" => record
                    .position()
                    .and_then(|p| self.gql.get(p.offset..))
                    .and_then(|t| t.strip_prefix(want.as_str()))
                    .is_some_and(|t| !t.starts_with(|c: char| c.is_alphanumeric() || c == '_')),
                "subject_kind" => true,
                _ => return Err(format!("unknown diagnostic field {k}")),
            };
            if !ok {
                return Err(format!("the record {record:?}, expected {k} {want:?}"));
            }
        }
        Ok(())
    }

    async fn step(&mut self, step: &Step) -> Result<(), String> {
        let text = step.text.as_str();
        let doc = || step.doc.as_deref().ok_or("the step has no docstring");
        match text {
            "an empty graph" | "any graph" | "the omitted graph" | "an empty catalog" => {
                self.session().await?;
            }
            "having executed:" | "having executed the program:" => {
                let gql = doc()?.to_string();
                if let Outcome::Failed(e) = self.execute(&gql).await? {
                    return Err(format!("setup failed: {e}"));
                }
            }
            "executing query:" | "executing the program:" | "executing control query:" => {
                let gql = doc()?.to_string();
                self.test(&gql).await?;
            }
            "parameters are:" => {
                for r in &step.table {
                    let [name, v] = r.as_slice() else {
                        return Err(format!("a parameter row {r:?}"));
                    };
                    let v = match value::parse(v)? {
                        Expected::Graph(g) => self.graph(&g).await?,
                        v => to_value(&v)?,
                    };
                    self.params.insert(name.clone(), v);
                }
            }
            "the result should be, in any order:" => self.compare_table(&step.table, false)?,
            "the result should be, in order:" => self.compare_table(&step.table, true)?,
            "the result should be empty" | "result should be empty" => {
                let (_, rows, _) = self.rows()?;
                if !rows.is_empty() {
                    return Err(format!("rows {rows:?}, expected none"));
                }
            }
            "no side effects" => self.check_effects(&Effects::new())?,
            "the side effects should be:" => {
                let mut want = Effects::new();
                for r in &step.table {
                    let [k, n] = r.as_slice() else {
                        return Err(format!("a side-effect row {r:?}"));
                    };
                    let key = EFFECTS
                        .iter()
                        .find(|e| *e == k)
                        .ok_or_else(|| format!("unknown side effect {k}"))?;
                    let n: usize = n.parse().map_err(|_| "a count")?;
                    if n > 0 {
                        want.insert(key, n);
                    }
                }
                self.check_effects(&want)?;
            }
            "the diagnostic record should hold:" => self.check_record(&step.table)?,
            "the summary should be:" => self.check_summary(&step.table)?,
            _ => return self.other_step(step).await,
        }
        Ok(())
    }

    /// Runs the statement of `step` in a scenario that must do `want`
    /// instead of what it expects: whether it did.
    async fn instead(&mut self, step: &Step, want: Instead) -> Result<bool, String> {
        let gql = step.doc.clone().unwrap_or_default();
        if is_setup(&step.text) {
            return match (self.execute(&gql).await?, want) {
                (Outcome::Failed(e), Instead::SetupFails(code)) if e.code() == code => Ok(true),
                (Outcome::Failed(e), Instead::Rejected) if e.code() == "42001" => Ok(true),
                (Outcome::Failed(e), _) => Err(format!("setup failed: {e}")),
                (Outcome::Rows { .. }, _) => Ok(false),
            };
        }
        self.test(&gql).await?;
        match (self.outcome.as_ref().expect("just run"), want) {
            (Outcome::Failed(e), Instead::Fails(code)) if e.code() == code => Ok(true),
            (Outcome::Failed(e), Instead::Rejected) if e.code() == "42001" => Ok(true),
            (Outcome::Failed(e), Instead::FailsCaused(code, cause))
                if is_caused(e, code, cause) =>
            {
                Ok(true)
            }
            (Outcome::Failed(e), _) => Err(format!("failed with {e}")),
            (Outcome::Rows { columns, .. }, Instead::Returns(rows)) => {
                let cells = |r: &&str| r.split(" | ").map(str::to_string).collect();
                let mut table = vec![columns.clone()];
                table.extend(rows.iter().map(cells));
                self.compare_table(&table, false)?;
                self.check_effects(&Effects::new())?;
                Ok(true)
            }
            (Outcome::Rows { .. }, _) => Ok(false),
        }
    }

    /// Whether the graphs named by `names` hold equal elements (`contents`:
    /// nodes by labels and properties, edges by type, properties and ends)
    /// and have equal graph types (`types`).
    async fn compare_graphs(
        &mut self,
        names: &[String],
        contents: bool,
        types: bool,
    ) -> Result<(), String> {
        let mut seen = Vec::new();
        for name in names {
            // A name without a path is in the home schema.
            let path = match name.strip_prefix('/') {
                Some(_) => name.clone(),
                None => format!("/public/{name}"),
            };
            let g = self.session().await?.graph(&path).await;
            let Value::Graph(id) = g.map_err(|e| format!("graph {path}: {e}"))? else {
                return Err(format!("{path} is no graph"));
            };
            let read = || -> Result<_, Error> {
                let e = self.db.as_ref().expect("opened above").engine_handle();
                let mut tx = e.begin(Isolation::Snapshot)?;
                let graph = tx.graph(id)?;
                let (mut nodes, mut edges) = (BTreeMap::new(), Vec::new());
                tx.scan_prefix(graph.nodes, b"", |k, v| {
                    nodes.insert(element_of(k), format!("{:?}", record::decode(v)));
                    true
                })?;
                tx.scan_prefix(graph.edges, b"", |_, v| {
                    let e = decode_edge(v).expect("an edge record");
                    let end = |n: u64| nodes.get(&Some(n)).cloned();
                    let ends = (end(e.src), end(e.dst), e.directed);
                    edges.push(format!("{:?} {:?} {ends:?}", e.ty, e.props));
                    true
                })?;
                let mut nodes: Vec<String> = nodes.into_values().collect();
                nodes.sort();
                edges.sort();
                Ok((nodes, edges, graph_type_of(&mut tx, id)?))
            };
            seen.push(read().map_err(|e| format!("graph {path}: {e}"))?);
        }
        for w in seen.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if contents && (&a.0, &a.1) != (&b.0, &b.1) || types && a.2 != b.2 {
                return Err(format!("the graphs {names:?} differ: {a:?}, {b:?}"));
            }
        }
        Ok(())
    }

    /// Runs the statement of the file `name` of the artefact's data.
    async fn script(&mut self, name: &str) -> Result<(), String> {
        let path = self.data.join(name);
        let gql = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        match self.execute(&gql).await? {
            Outcome::Failed(e) => Err(format!("{name}: {e}")),
            Outcome::Rows { .. } => Ok(()),
        }
    }

    async fn other_step(&mut self, step: &Step) -> Result<(), String> {
        let text = step.text.as_str();
        if let Some(spec) = text.strip_prefix("an exception condition should be raised: ") {
            // One code, or alternatives joined by ` or ` (gql-compat's
            // `also_gqlstatus`); `X caused by Y`: the code X with a cause
            // whose code is Y (lpg's own form, for a cause lpg decided).
            let (codes, cause) = match spec.split_once(" caused by ") {
                Some((codes, cause)) => (codes, Some(cause.trim())),
                None => (spec, None),
            };
            let codes: Vec<&str> = codes.split(" or ").map(str::trim).collect();
            self.check_error(&codes)?;
            return match (cause, &self.outcome) {
                (None, _) => Ok(()),
                (Some(want), Some(Outcome::Failed(e))) => match e.cause() {
                    Some(c) if c.code() == want => Ok(()),
                    Some(c) => Err(format!("failed with the cause {c}, expected {want}")),
                    None => Err(format!("failed with {e} without a cause, expected {want}")),
                },
                (Some(_), _) => Err("no statement failed".into()),
            };
        }
        if text == "the statement succeeds" {
            return self.rows().map(|_| ());
        }
        if let Some(sig) = text.strip_prefix("there exists a procedure ") {
            let (name, inputs, outputs) = parse_signature(sig)?;
            let (header, rows) = step.table.split_first().ok_or("no procedure table")?;
            let mut parsed = Vec::new();
            for r in rows {
                let vals: Vec<Value> = r
                    .iter()
                    .map(|c| value::parse(c).and_then(|e| to_value(&e)))
                    .collect::<Result<_, _>>()?;
                let (ins, outs) = vals.split_at(inputs.len());
                parsed.push((ins.to_vec(), outs.to_vec()));
            }
            if !header.iter().all(String::is_empty) && header.len() != inputs.len() + outputs.len()
            {
                return Err(format!("procedure table header {header:?}"));
            }
            let sig = Signature::new(
                &name,
                inputs.iter().map(|(n, _)| Parameter::new(n)).collect(),
                &outputs.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            );
            self.procedures.push((
                sig,
                TableProcedure {
                    inputs,
                    rows: parsed,
                },
            ));
            if self.db.is_some() {
                self.session().await?;
            }
            return Ok(());
        }
        if let Some(rest) = text.strip_suffix(" catalog") {
            return self.script(&format!("catalogs/{rest}.gql")).await;
        }
        let (contents, types) = match text {
            "these graphs should have equivalent graph types:" => (false, true),
            "these graphs should be equivalent:" => (true, false),
            "these graphs and their types should be equivalent:" => (true, true),
            _ => (false, false),
        };
        if contents || types {
            for r in &step.table {
                self.compare_graphs(r, contents, types).await?;
            }
            return Ok(());
        }
        if let Some(name) = text
            .strip_prefix("the ")
            .and_then(|t| t.strip_suffix(" graph"))
        {
            return self.script(&format!("graphs/{name}-creator.gql")).await;
        }
        // `a <Type> should be raised at <phase>: <Detail>`.
        if let Some((_, detail)) = text
            .strip_prefix("a ")
            .filter(|t| t.contains(" should be raised at "))
            .and_then(|t| t.rsplit_once(": "))
        {
            let codes =
                detail_codes(detail.trim()).ok_or_else(|| format!("unmapped error {detail}"))?;
            return self.check_error(codes);
        }
        Err(format!("unknown step {text:?}"))
    }
}

/// Whether `e` has the code `code` and a cause with the code `cause`.
fn is_caused(e: &Error, code: &str, cause: &str) -> bool {
    e.code() == code && e.cause().is_some_and(|c| c.code() == cause)
}

/// What a scenario listed in `super::EXCEPTIONS` must do instead of its
/// own expectations: its statements run in order.
#[derive(Debug, Clone, Copy)]
pub(super) enum Instead {
    /// A statement fails with this GQLSTATUS.
    Fails(&'static str),
    /// A statement fails with the first GQLSTATUS and a cause with the
    /// second.
    FailsCaused(&'static str, &'static str),
    /// The set-up fails with this GQLSTATUS.
    SetupFails(&'static str),
    /// A statement, of the set-up or the one under test, fails with 42001:
    /// `GQL.g4` rejects it.
    Rejected,
    /// The statement under test gives these rows, in any order, each its
    /// cells in the notation of the TCK's tables, joined by ` | `.
    Returns(&'static [&'static str]),
}

/// Whether the step `text` runs a statement.
fn is_statement(text: &str) -> bool {
    is_setup(text) || matches!(text, "executing query:" | "executing the program:")
}

/// Whether the step `text` runs a statement of the set-up.
fn is_setup(text: &str) -> bool {
    matches!(text, "having executed:" | "having executed the program:")
}

/// Whether the step `text` states what a scenario expects.
fn is_expectation(text: &str) -> bool {
    text.starts_with("the result")
        || text.starts_with("result should")
        || text.contains("side effect")
        || text.starts_with("these graphs")
        || text.contains("should be raised")
        || matches!(
            text,
            "the statement succeeds" | "the diagnostic record should hold:"
        )
}

/// Runs `scenario` with its database in `dir`; `data` is its artefact's
/// `data/` directory. `Err` names the failing step.
///
/// With `instead`, the scenario's expectations are not checked: its
/// statements run in order, and it passes when the statement under test
/// (or the set-up, if `instead` names it) does what `instead` says.
pub(super) fn run(
    scenario: &Scenario,
    dir: &Path,
    data: &Path,
    instead: Option<Instead>,
) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a current_thread runtime");
    rt.block_on(async {
        let mut w = World {
            dir,
            data,
            db: None,
            session: None,
            params: Parameters::new(),
            outcome: None,
            gql: String::new(),
            effects: Effects::new(),
            procedures: Vec::new(),
        };
        let mut result = match instead {
            None => Ok(()),
            Some(i) => Err(format!("no statement did {i:?}")),
        };
        for (i, step) in scenario.steps.iter().enumerate() {
            let text = step.text.as_str();
            let r = match instead {
                Some(want) if is_statement(text) => match w.instead(step, want).await {
                    Ok(false) => continue,
                    Ok(true) => {
                        result = Ok(());
                        break;
                    }
                    Err(e) => Err(e),
                },
                Some(_) if is_expectation(text) => continue,
                _ => w.step(step).await,
            };
            if let Err(e) = r {
                result = Err(format!("step {} {:?}: {e}", i + 1, step.text));
                break;
            }
        }
        if let Some(db) = w.db.take() {
            drop(w.session.take());
            db.close().await.map_err(|e| format!("close: {e}"))?;
        }
        result
    })
}
