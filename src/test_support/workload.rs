//! The random graph workload driver (TS-30 Test framework, Workload
//! driver; rmp #105).
//!
//! [`RandomGraphWorkload`] drives a framework database through the public
//! API (`Database`, `Session`, `Transaction`) with seeded steps, the way an
//! application uses it, and checks every result against a
//! [`GraphModel`]. It follows Lucene's `RandomIndexWriter`, which wraps the
//! writer of a test and adds random flushes, commits, merges and reader
//! reopenings between the test's own operations
//! (`lucene/test-framework/src/java/org/apache/lucene/tests/index/RandomIndexWriter.java`,
//! Lucene @ `3d903e3`, Apache-2.0), and Turso's simulator, whose
//! interaction plans mix statements, transactions, faults and reopenings
//! and check properties against a shadow model after them
//! (`testing/simulator/generation/plan.rs`, `generation/property.rs`;
//! Turso @ `1ce6968`, MIT, studied only).
//!
//! Step classes ([`StepClass`]), each drawn with a fixed weight:
//!
//! * a generated statement ([`super::r#gen::gql`]) in its own
//!   transaction; its expected effect is applied to the model, its rows
//!   are compared with the model's answer, an intended error must carry
//!   its GQLSTATUS;
//! * an explicit transaction under either isolation, of one to five
//!   statements, committed or rolled back; a failed statement aborts it
//!   (TS-20), so its effects are dropped;
//! * index and constraint DDL through `Session::create_index`,
//!   `create_constraint`, `drop_index` and `drop_constraint`;
//! * a transactional import of a generated graph into a new graph;
//! * a checkpoint and a garbage-collection wake-up (and the environment's
//!   `Tuning`, usually made small here, triggers checkpoints by itself);
//! * a close and reopen, with a migration of the closed database one time
//!   in three (no migration path exists for the current format, so it
//!   must change nothing, FR-OPS-004);
//! * a backup, restored into a new framework database that must equal the
//!   model, which becomes the database driven next one time in two; the
//!   database left behind is closed, passes its check on close at once and
//!   is removed ([`TestContext::check_on_close_of`]), so that its files do
//!   not hold RAM-backed space until the end of the test.
//!
//! After every step the oracle reads every graph of the database and
//! compares it with the model (labels, edge types, properties, value
//! types, floats by bits; indexes and constraints). The generated
//! statements add and remove labels and delete nodes and edges (rmp #194,
//! #195); a `NODETACH` delete of a node that has an edge must fail with
//! G1001, which the model decides (`GraphModel::refusal`). Every step is written to the step log, which the failure output
//! prints (`ctx.life.step_log`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::TestContext;
use super::env::{EnvTuning, Suppress};
use super::r#gen::gql::{self, Effect, GqlSchema, Statement};
use super::r#gen::graph::{GraphSpec, graph};
use super::r#gen::import::{FORMATS, import_files};
use super::r#gen::names::quote;
use super::model::{DEFAULT_GRAPH_PATH, GraphModel, ModelDef, ModelGraph, graph_path, same_rows};
use crate::api::{
    ConstraintKind, Database, Entity as ApiEntity, IndexKind, Session, TransactionOptions, TypeSpec,
};
use crate::index::{Entity, PropertyType};
use crate::tx::Isolation;
use crate::types::Value;

/// A planted defect of the workload's self-test, behind a test-only
/// switch of the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plant {
    /// [`crate::storage::wal::TestPoints::drop_property_write`]: the first
    /// `SET` or `REMOVE` of a node property after the database opens is
    /// dropped while its commit succeeds.
    DropPropertyWrite,
}

/// A class of workload step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StepClass {
    Statement,
    Transaction,
    Schema,
    Import,
    Checkpoint,
    Reopen,
    Backup,
}

/// Each class with its weight in 100.
const WEIGHTS: [(StepClass, u32); 7] = [
    (StepClass::Statement, 48),
    (StepClass::Transaction, 25),
    (StepClass::Schema, 7),
    (StepClass::Import, 5),
    (StepClass::Checkpoint, 7),
    (StepClass::Reopen, 6),
    (StepClass::Backup, 2),
];

/// The workload of one run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RandomGraphWorkload {
    /// Steps of the run.
    pub(crate) steps: usize,
    /// The planted defect, if any.
    pub(crate) plant: Option<Plant>,
    /// Whether its values are only those that Bolt carries.
    pub(crate) bolt_values: bool,
}

/// What a run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    /// Steps by class.
    pub(crate) classes: BTreeMap<StepClass, usize>,
    /// Explicit transactions committed, rolled back, and aborted by a
    /// failed statement.
    pub(crate) committed: usize,
    pub(crate) rolled_back: usize,
    pub(crate) aborted: usize,
    /// Statements that failed with their intended GQLSTATUS.
    pub(crate) errors: usize,
    /// Indexes and constraints created and dropped.
    pub(crate) created: usize,
    pub(crate) dropped: usize,
    /// Migrations run on a closed database.
    pub(crate) migrations: usize,
    /// Restored backups the run went on with.
    pub(crate) switched: usize,
    /// Planted dropped writes nothing could see (rolled back), planted
    /// again ([`Plant::DropPropertyWrite`]).
    pub(crate) replanted: usize,
}

/// Where a statement runs.
enum Exec<'a> {
    Auto(&'a Session),
    Tx(&'a crate::api::Transaction),
    /// Over Bolt, in the transaction that is open or its own.
    #[cfg(feature = "bolt")]
    Bolt(&'a super::bolt::Remote),
}

/// An explicit transaction.
enum Explicit {
    Api(crate::api::Transaction),
    #[cfg(feature = "bolt")]
    Bolt(super::bolt::Remote),
}

impl Explicit {
    fn exec(&self) -> Exec<'_> {
        match self {
            Explicit::Api(t) => Exec::Tx(t),
            #[cfg(feature = "bolt")]
            Explicit::Bolt(b) => Exec::Bolt(b),
        }
    }

    async fn commit(self) -> Result<(), crate::Error> {
        match self {
            Explicit::Api(t) => t.commit().await,
            #[cfg(feature = "bolt")]
            Explicit::Bolt(b) => b.control(crate::bolt::tag::COMMIT).await.map(drop),
        }
    }

    /// Rolls back; `aborted` by a statement that failed, whose `RESET` has
    /// done so over Bolt.
    async fn rollback(self, aborted: bool) -> Result<(), crate::Error> {
        let _ = aborted;
        match self {
            Explicit::Api(t) => t.rollback().await,
            #[cfg(feature = "bolt")]
            Explicit::Bolt(_) if aborted => Ok(()),
            #[cfg(feature = "bolt")]
            Explicit::Bolt(b) => b.control(crate::bolt::tag::ROLLBACK).await.map(drop),
        }
    }
}

/// Runs `st` and reads all its rows.
async fn rows_of(exec: &Exec<'_>, st: &Statement) -> Result<Vec<Vec<Value>>, crate::Error> {
    let mut stream = match exec {
        Exec::Auto(s) => s.execute(&st.text, st.params.clone()).await?,
        Exec::Tx(t) => t.execute(&st.text, st.params.clone()).await?,
        #[cfg(feature = "bolt")]
        Exec::Bolt(b) => return b.rows(&st.text, &st.params).await,
    };
    let mut rows = Vec::new();
    while let Some(r) = stream.next().await? {
        rows.push(r);
    }
    Ok(rows)
}

/// Checks the outcome of `st` against `model`, which it updates. Returns
/// whether the statement succeeded (an intended error, or a refusal the
/// model predicts, is `false`).
fn check_statement(
    model: &mut GraphModel,
    st: &Statement,
    got: &Result<Vec<Vec<Value>>, crate::Error>,
) -> Result<bool, String> {
    let refused = model
        .refusal(DEFAULT_GRAPH_PATH, &st.effect)
        .map(|code| Effect::Error { code });
    match (refused.as_ref().unwrap_or(&st.effect), got) {
        (Effect::Error { code }, Err(e)) if e.code() == *code => Ok(false),
        (Effect::Error { code }, Err(e)) => Err(format!(
            "`{}` failed with {} ({e}), expected {code}",
            st.text,
            e.code()
        )),
        (Effect::Error { code }, Ok(_)) => Err(format!("`{}` succeeded, expected {code}", st.text)),
        (_, Err(e)) => Err(format!(
            "`{}` failed with {} ({e}), expected it to succeed",
            st.text,
            e.code()
        )),
        (Effect::Read(r), Ok(rows)) => {
            let want = model.answer(DEFAULT_GRAPH_PATH, r);
            if same_rows(&want, rows) {
                Ok(true)
            } else {
                Err(format!(
                    "`{}` returned {rows:?}, the model says {want:?}",
                    st.text
                ))
            }
        }
        (effect, Ok(rows)) => {
            if !rows.is_empty() {
                return Err(format!("`{}` returned rows {rows:?}", st.text));
            }
            model.apply(DEFAULT_GRAPH_PATH, effect);
            Ok(true)
        }
    }
}

/// The state of a run.
struct Run {
    db: Database,
    /// The session of `db`; `None` only while `db` is being replaced.
    session: Option<Session>,
    /// The connection that runs the statements, if they run over Bolt.
    #[cfg(feature = "bolt")]
    bolt: Option<(super::bolt::Remote, rand::rngs::ChaCha8Rng)>,
    location: PathBuf,
    /// The committed state.
    model: GraphModel,
    gql: GqlSchema,
    imports: u64,
    backups: u64,
    report: Report,
}

impl Run {
    fn session(&self) -> &Session {
        self.session.as_ref().expect("a session")
    }

    /// Where a statement of its own transaction runs.
    fn auto(&self) -> Exec<'_> {
        #[cfg(feature = "bolt")]
        if let Some((b, _)) = &self.bolt {
            return Exec::Bolt(b);
        }
        Exec::Auto(self.session())
    }

    /// Closes the connection, before `db` is closed.
    async fn hang_up(&self) {
        #[cfg(feature = "bolt")]
        if let Some((b, _)) = &self.bolt {
            b.leave().await;
        }
    }

    /// Connects again, to the `db` that replaced the one before.
    async fn call_again(&mut self) {
        #[cfg(feature = "bolt")]
        if let Some((b, rng)) = &mut self.bolt {
            *b = super::bolt::Remote::to(&self.db, rng).await;
        }
    }
}

/// The text of a statement in the step log, cut to 160 characters.
fn shown(text: &str) -> String {
    let mut s: String = text.chars().take(160).collect();
    if s.len() < text.len() {
        s.push('…');
    }
    s
}

impl RandomGraphWorkload {
    /// Runs the workload on a new framework database of `ctx` and closes
    /// it; the check on close then runs at the end of the test.
    ///
    /// # Panics
    ///
    /// On the first result that differs from the model, naming the step;
    /// the failure output prints the step log.
    pub(crate) fn run(&self, ctx: &mut TestContext) -> Report {
        // Every statement must succeed or fail as generated: no refused
        // reservation, and no cap below what `CREATE GRAPH` needs (rmp
        // #103 FINDING).
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        if ctx.config.overrides.tuning.is_none() && ctx.next_in(0..2u8) == 0 {
            // Small `Tuning`: checkpoints triggered by commits and WAL
            // bytes happen within a run.
            let t = ctx.env().tuning;
            let commits = ctx.next_in(2..=16u64);
            ctx.env().tuning = EnvTuning {
                checkpoint_commits: commits,
                checkpoint_wal_bytes: t.checkpoint_wal_bytes.min(64 << 10),
                ..t
            };
        }
        ctx.life.step_log.clear();
        let rt = ctx.runtime();
        rt.block_on(self.run_async(ctx, false)).0
    }

    /// [`RandomGraphWorkload::run`], whose statements and transactions go
    /// over a Bolt connection if `bolt`. The connection draws from a
    /// stream of its own, so the steps of a seed are the same. Returns the
    /// final graphs too.
    #[cfg(feature = "bolt")]
    pub(crate) fn run_over(&self, ctx: &mut TestContext, bolt: bool) -> (Report, GraphModel) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        ctx.life.step_log.clear();
        let rt = ctx.runtime();
        rt.block_on(self.run_async(ctx, bolt))
    }

    async fn run_async(&self, ctx: &mut TestContext, bolt: bool) -> (Report, GraphModel) {
        let db = ctx.new_database().await;
        let location = db.inner.location.clone();
        if self.plant == Some(Plant::DropPropertyWrite) {
            db.engine_handle()
                .core()
                .wal
                .points
                .drop_property_write
                .store(true, crate::sync::atomic::Ordering::SeqCst);
        }
        let session = db.session(super::OWNER, None, None).await.unwrap();
        let mut gql = GqlSchema::random(ctx.rng());
        gql.wide = !self.bolt_values;
        assert!(!bolt || cfg!(feature = "bolt"));
        #[cfg(feature = "bolt")]
        let bolt = {
            // Drawn for both, so that their seeds stay alike.
            let mut rng = ctx.stream("bolt");
            if bolt {
                let b = super::bolt::Remote::to(&db, &mut rng).await;
                Some((b, rng))
            } else {
                None
            }
        };
        let mut run = Run {
            db,
            session: Some(session),
            #[cfg(feature = "bolt")]
            bolt,
            location,
            model: GraphModel::new(),
            gql,
            imports: 0,
            backups: 0,
            report: Report::default(),
        };
        for step in 0..self.steps {
            let mut pick = ctx.next_in(0..100u32);
            let class = WEIGHTS
                .iter()
                .find(|(_, w)| {
                    if pick < *w {
                        true
                    } else {
                        pick -= w;
                        false
                    }
                })
                .map(|(c, _)| *c)
                .expect("the weights sum to 100");
            *run.report.classes.entry(class).or_default() += 1;
            let r = match class {
                StepClass::Statement => statement_step(ctx, &mut run).await,
                StepClass::Transaction => transaction_step(ctx, &mut run).await,
                StepClass::Schema => schema_step(ctx, &mut run).await,
                StepClass::Import => import_step(ctx, &mut run).await,
                StepClass::Checkpoint => checkpoint_step(&run),
                StepClass::Reopen => reopen_step(ctx, &mut run).await,
                StepClass::Backup => backup_step(ctx, &mut run).await,
            };
            let r = r.and_then(|desc| {
                let got = GraphModel::observe(&run.db.engine_handle())?;
                match run.model.diff(&got) {
                    Some(d) => Err(format!(
                        "{desc}; then the database differs from the model: {d}"
                    )),
                    None => Ok(desc),
                }
            });
            if r.is_ok() && self.plant == Some(Plant::DropPropertyWrite) {
                // The dropped write was in a transaction that rolled back,
                // so nothing could see it: plant it again.
                let points = &run.db.engine_handle().core_arc();
                let armed = &points.wal.points.drop_property_write;
                if !armed.swap(true, crate::sync::atomic::Ordering::SeqCst) {
                    run.report.replanted += 1;
                }
            }
            match r {
                Ok(desc) => ctx
                    .life
                    .step_log
                    .push(format!("{step:3} {class:?}: {desc}")),
                Err(e) => {
                    ctx.life
                        .step_log
                        .push(format!("{step:3} {class:?}: FAILED: {e}"));
                    panic!(
                        "workload step {step} ({class:?}) failed at {}: {e}",
                        run.location.display()
                    );
                }
            }
        }
        run.hang_up().await;
        let Run {
            db,
            session,
            report,
            model,
            ..
        } = run;
        drop(session);
        db.close().await.unwrap();
        (report, model)
    }
}

/// One generated statement in its own transaction.
async fn statement_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    let st = gql::statement(ctx.rng(), &mut run.gql);
    let got = rows_of(&run.auto(), &st).await;
    let ok = check_statement(&mut run.model, &st, &got)?;
    if !ok {
        run.report.errors += 1;
    }
    Ok(format!(
        "`{}` -> {}",
        shown(&st.text),
        match &got {
            Ok(rows) => format!("{} rows", rows.len()),
            Err(e) => e.code().to_owned(),
        }
    ))
}

/// An explicit transaction of one to five statements.
async fn transaction_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    let isolation = if ctx.next_in(0..2u8) == 0 {
        Isolation::Serializable
    } else {
        Isolation::Snapshot
    };
    let options = TransactionOptions {
        isolation,
        ..TransactionOptions::default()
    };
    // Over Bolt every transaction is serializable.
    let tx = match run.auto() {
        #[cfg(feature = "bolt")]
        Exec::Bolt(b) => {
            let b = b.clone();
            let begun = b.control(crate::bolt::tag::BEGIN).await;
            begun.map(|_| Explicit::Bolt(b))
        }
        _ => run.session().begin(options).await.map(Explicit::Api),
    }
    .map_err(|e| format!("begin {isolation:?}: {} {e}", e.code()))?;
    let mut pending = run.model.clone();
    let graphs = run.gql.graphs.clone();
    let n = ctx.next_in(1..=5usize);
    let mut texts = Vec::new();
    let mut aborted = false;
    for _ in 0..n {
        let st = gql::statement(ctx.rng(), &mut run.gql);
        texts.push(shown(&st.text));
        let got = rows_of(&tx.exec(), &st).await;
        match check_statement(&mut pending, &st, &got) {
            Ok(true) => {}
            Ok(false) => {
                // TS-20: a failed statement aborts its transaction.
                run.report.errors += 1;
                aborted = true;
                break;
            }
            Err(e) => {
                let _ = tx.rollback(true).await;
                return Err(format!("{isolation:?} transaction: {e}"));
            }
        }
    }
    let end = if aborted {
        tx.rollback(true)
            .await
            .map_err(|e| format!("rollback of an aborted transaction: {} {e}", e.code()))?;
        run.report.aborted += 1;
        "aborted by its failed statement, rolled back"
    } else if ctx.next_in(0..4u8) == 0 {
        tx.rollback(false)
            .await
            .map_err(|e| format!("rollback: {} {e}", e.code()))?;
        run.report.rolled_back += 1;
        "rolled back"
    } else {
        tx.commit()
            .await
            .map_err(|e| format!("commit: {} {e}", e.code()))?;
        run.model = pending;
        run.report.committed += 1;
        "committed"
    };
    if end != "committed" {
        // The graphs a rolled-back `CREATE GRAPH` or `DROP GRAPH` named
        // are as before.
        run.gql.graphs = graphs;
    }
    Ok(format!("{isolation:?} [{}] {end}", texts.join("; ")))
}

/// Creates an index or a constraint on the default graph, or drops one.
async fn schema_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    let s = run.session.as_ref().expect("a session");
    if !run.model.schema.is_empty() && ctx.next_in(0..3u8) == 0 {
        let ids: Vec<u64> = run.model.schema.keys().copied().collect();
        let id = *ctx.pick(&ids);
        let def = run.model.schema[&id].clone();
        let index = matches!(def.kind.as_str(), "Range" | "Point");
        // A drop may overlap the index's build at any step, its ONLINE
        // commit included, which it supersedes (TS-18 Stop; rmp #160).
        let r = if index {
            s.drop_index(DEFAULT_GRAPH_PATH, id).await
        } else {
            s.drop_constraint(DEFAULT_GRAPH_PATH, id).await
        };
        r.map_err(|e| format!("drop {def:?} ({id}): {} {e}", e.code()))?;
        run.model.schema.remove(&id);
        run.report.dropped += 1;
        return Ok(format!("dropped {} {id}", def.kind));
    }
    let labels = run.gql.labels.clone();
    let keys = run.gql.keys.clone();
    let label = ctx.pick(&labels).clone();
    let (kind, entity, label, props): (&str, Entity, String, Vec<String>) =
        match ctx.next_in(0..6u8) {
            0 => {
                let mut p = vec![ctx.pick(&keys).clone()];
                let second = ctx.pick(&keys).clone();
                if ctx.next_in(0..2u8) == 0 && !p.contains(&second) {
                    p.push(second);
                }
                ("Range", Entity::Node, label, p)
            }
            1 => {
                let types = run.gql.edge_types.clone();
                let ty = ctx.pick(&types).clone();
                ("Range", Entity::Edge, ty, vec![ctx.pick(&keys).clone()])
            }
            // Constraints on `uid` only: every node a statement inserts has a
            // fresh integer `uid` and no statement changes it, so they hold
            // for the data and for every later write, a label added to a
            // node included.
            2 => ("Unique", Entity::Node, label, vec!["uid".to_owned()]),
            3 => ("Exists", Entity::Node, label, vec!["uid".to_owned()]),
            4 => ("NodeKey", Entity::Node, label, vec!["uid".to_owned()]),
            _ => ("Type", Entity::Node, label, vec!["uid".to_owned()]),
        };
    if run
        .model
        .schema
        .values()
        .any(|d| d.entity == entity && d.label == label && d.props == props)
    {
        return Ok(format!(
            "skipped {kind} on {label:?} {props:?}: one on the same properties exists"
        ));
    }
    let api_entity = match entity {
        Entity::Node => ApiEntity::Node,
        Entity::Edge => ApiEntity::Relationship,
    };
    let refs: Vec<&str> = props.iter().map(String::as_str).collect();
    let r = match kind {
        "Range" => {
            let k = match (refs.len(), ctx.next_in(0..2u8)) {
                (1, 0) => IndexKind::SingleProperty,
                (1, _) | (_, 0) => IndexKind::Range,
                _ => IndexKind::Composite,
            };
            s.create_index(DEFAULT_GRAPH_PATH, k, api_entity, &label, &refs)
                .await
        }
        other => {
            let c = match other {
                "Unique" => ConstraintKind::Unique,
                "Exists" => ConstraintKind::Exists,
                "NodeKey" => ConstraintKind::NodeKey,
                _ => ConstraintKind::PropertyType(vec![TypeSpec::Of(PropertyType::Integer)]),
            };
            s.create_constraint(DEFAULT_GRAPH_PATH, c, api_entity, &label, &refs)
                .await
        }
    };
    let id = r.map_err(|e| format!("create {kind} on {label:?} {props:?}: {} {e}", e.code()))?;
    run.model.schema.insert(
        id,
        ModelDef {
            graph: DEFAULT_GRAPH_PATH.to_owned(),
            kind: kind.to_owned(),
            entity,
            label: label.clone(),
            props: props.clone(),
        },
    );
    run.report.created += 1;
    Ok(format!(
        "created {kind} {id} on {entity:?} {label:?} {props:?}"
    ))
}

/// A transactional import of a generated graph into a new graph.
async fn import_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    run.imports += 1;
    let name = format!("imp{}", run.imports);
    let create = Statement {
        text: format!("CREATE GRAPH {} ANY", quote(&name)),
        params: crate::api::Parameters::new(),
        effect: Effect::CreateGraph { name: name.clone() },
    };
    let got = rows_of(&run.auto(), &create).await;
    check_statement(&mut run.model, &create, &got)?;
    let spec = GraphSpec::random(ctx.rng(), 12, 16);
    let g = graph(ctx.rng(), &spec);
    let format = FORMATS[ctx.next_in(0..FORMATS.len())];
    let files = import_files(ctx.rng(), format, &g, &name, 0);
    let dir = ctx.temp_dir().join(format!("import-{}", run.imports));
    std::fs::create_dir(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    files.write_to(&dir);
    let req = files.request(&graph_path(&name), &dir, "report.jsonl");
    let r = run.session().import(req).await;
    let _ = std::fs::remove_dir_all(&dir);
    r.map_err(|e| format!("import {format:?} into {name}: {} {e}", e.code()))?;
    run.model
        .graphs
        .insert(graph_path(&name), ModelGraph::generated(&g.0, &g.1));
    run.gql.graphs.push(name.clone());
    Ok(format!(
        "imported {format:?} into {name}: {} nodes, {} edges",
        g.0.len(),
        g.1.len()
    ))
}

/// A checkpoint and a garbage-collection wake-up.
fn checkpoint_step(run: &Run) -> Result<String, String> {
    let e = run.db.engine_handle();
    // Its statistics depend on the background checkpoints, so the step
    // log, which must be the same for a seed, leaves them out.
    e.checkpoint().map_err(|e| format!("checkpoint: {e}"))?;
    e.core().mvcc.notify_gc();
    Ok("checkpoint and a collector wake-up".to_owned())
}

/// Closes and reopens the database, migrating it one time in three.
async fn reopen_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    run.session = None;
    run.hang_up().await;
    run.db
        .close()
        .await
        .map_err(|e| format!("close: {} {e}", e.code()))?;
    let mut desc = "closed and reopened".to_owned();
    if ctx.next_in(0..3u8) == 0 {
        let storage: crate::sync::Arc<dyn crate::storage::Storage> =
            ctx.life.storages[&run.location].clone();
        let changed = Database::migrate(&run.location, storage)
            .await
            .map_err(|e| format!("migrate: {} {e}", e.code()))?;
        if changed {
            return Err("a migration of a database of the current format changed it".to_owned());
        }
        run.report.migrations += 1;
        desc = "closed, migrated (no change) and reopened".to_owned();
    }
    let db = ctx.open_database(&run.location).await;
    run.session = Some(
        db.session(super::OWNER, None, None)
            .await
            .map_err(|e| format!("session: {e}"))?,
    );
    run.db = db;
    run.call_again().await;
    Ok(desc)
}

/// Backs up the database and restores the backup into a new framework
/// database, which must equal the model; the run goes on with it one time
/// in two.
async fn backup_step(ctx: &mut TestContext, run: &mut Run) -> Result<String, String> {
    run.backups += 1;
    let target = ctx.temp_dir().join(format!("backup-{}", run.backups));
    std::fs::create_dir(&target).map_err(|e| format!("create {}: {e}", target.display()))?;
    run.db
        .backup(&target)
        .await
        .map_err(|e| format!("backup: {} {e}", e.code()))?;
    let restored = ctx.restore_database(&target).await;
    let _ = std::fs::remove_dir_all(&target);
    let got = GraphModel::observe(&restored.engine_handle())?;
    if let Some(d) = run.model.diff(&got) {
        let _ = restored.close().await;
        return Err(format!("the restored backup differs from the model: {d}"));
    }
    if ctx.next_in(0..2u8) == 0 {
        let at = restored.inner.location.clone();
        restored
            .close()
            .await
            .map_err(|e| format!("close the restored database: {} {e}", e.code()))?;
        ctx.check_on_close_of(&at)?;
        return Ok("backed up and restored; the restore equals the model".to_owned());
    }
    let session = restored
        .session(super::OWNER, None, None)
        .await
        .map_err(|e| format!("session of the restore: {e}"))?;
    run.session = None;
    run.hang_up().await;
    run.db
        .close()
        .await
        .map_err(|e| format!("close: {} {e}", e.code()))?;
    ctx.check_on_close_of(&run.location)?;
    run.location = restored.inner.location.clone();
    run.db = restored;
    run.session = Some(session);
    run.call_again().await;
    run.report.switched += 1;
    Ok(format!(
        "backed up and restored into {}; the run goes on there",
        run.location.display()
    ))
}
