//! `random_io_errors!`: write workloads over a [`FaultStorage`] that
//! fails I/O calls at a seeded rate (TS-30 Conformance suites; rmp #104).
//!
//! The method is Lucene's `BaseIndexFileFormatTestCase.testRandomExceptions`
//! (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/index/BaseIndexFileFormatTestCase.java:620-745`):
//! random `IOException`s on reads and writes (rate 0.001) and on opens
//! (0.02) while the workload runs, every exception checked to be one the
//! test injected, then `CheckIndex`. Here each of [`ITERATIONS`] runs
//! creates a database through the framework (its storage stack topped by
//! a [`FaultStorage`]), sets an I/O error rate drawn from [`RATES`] and an
//! open error rate from [`OPEN_RATES`], runs a [`Workload`], and checks:
//!
//! * every error is one of the documented GQLSTATUS codes of an I/O
//!   failure ([`ALLOWED`]): 50N00 for the failed call, 08007 for a commit
//!   that may be stored although it failed, 08N09 for the calls after it
//!   once the unusable latch is set (`src/storage/error.rs`,
//!   `Error::gqlstatus`; `docs/technical-spec/interfaces.md` GQLSTATUS
//!   codes; TS-26 GQLSTATUS table for imports);
//! * after a seeded crash and a reopen without errors, the integrity check
//!   passes and the state equals the state after every acknowledged
//!   operation and a prefix of the failed operations that follow the last
//!   acknowledged one (TS-30 Durability, oracle of both sweeps: a failed
//!   operation that is followed by an acknowledged one must have left no
//!   trace);
//! * what the workload adds besides commits holds: an index whose
//!   creation returned exists after the reopen and its build ends ONLINE;
//!   a backup that returned restores to the state of the operations
//!   acknowledged before it; an import is all or nothing and equals its
//!   generated graph.

use std::collections::BTreeMap;
use std::path::Path;

use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::index::{Entity, SchemaKind, State};
use crate::ops::bulk::{Format, ImportMode};
use crate::storage::engine::Engine;
use crate::storage::fault::{Crash, FaultStorage};
use crate::sync::Arc;
use crate::test_support::TestContext;
use crate::test_support::r#gen::graph::{GraphSpec, graph};
use crate::test_support::r#gen::import::import_files;
use crate::tx::Isolation;
use crate::types::Value;

/// Runs per test (rmp #104 acceptance: 100 seeds per workload).
pub(crate) const ITERATIONS: usize = 100;

/// I/O error rates of `read_at`, `write_at` and `sync_data`: Lucene's
/// 0.001, and higher rates so that the short workloads here fail at an
/// early call as well as at a late one.
pub(crate) const RATES: [f64; 4] = [0.001, 0.005, 0.02, 0.05];

/// Error rates of `open` and `create`: none, or Lucene's 0.02.
pub(crate) const OPEN_RATES: [f64; 2] = [0.0, 0.02];

/// The GQLSTATUS codes of an I/O failure: 50N00 for the failing call, 08007
/// for a commit whose outcome it leaves unknown, 08N09 once the database is
/// unusable.
pub(crate) const ALLOWED: [&str; 3] = ["50N00", "08007", "08N09"];

/// Commits of each workload.
const COMMITS: u32 = 12;

/// A write workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Workload {
    /// [`COMMITS`] transactions that insert, update and delete nodes.
    Commits,
    /// The commits with a checkpoint after every fourth.
    Checkpoint,
    /// The commits with a range index created and built after the fourth.
    IndexBuild,
    /// The commits with a backup after the sixth.
    Backup,
    /// The commits with an import of a generated file, in a format and
    /// mode drawn per run, after the fourth: CSV, JSON Lines or a native
    /// dump.
    Import,
    /// [`Workload::Import`] of GraphML files: an I/O failure while a
    /// GraphML file is read surfaces as 50N00, as for the other formats
    /// (`src/ops/bulk/graphml.rs`, `xml_error`; rmp #140, found by this
    /// workload, rmp #104 FINDING).
    ImportGraphMl,
}

/// The state the oracle compares: the `v` of each workload node by
/// `uid`, and the nodes and edges of the import's graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Model {
    nodes: BTreeMap<i64, i64>,
    imported: (u64, u64),
}

/// An operation of a run and how it ended.
struct Op {
    /// The model after it, applied to the model after the operations
    /// before it that may have taken effect.
    apply: Box<dyn Fn(&mut Model)>,
    acked: bool,
}

/// The states a reopened database may hold: every acknowledged operation
/// in order, then a prefix of the failed operations after the last
/// acknowledged one.
fn candidates(ops: &[Op]) -> Vec<Model> {
    let last = ops.iter().rposition(|o| o.acked);
    let mut m = Model::default();
    for o in ops[..last.map_or(0, |l| l + 1)].iter().filter(|o| o.acked) {
        (o.apply)(&mut m);
    }
    let mut out = vec![m.clone()];
    for o in &ops[last.map_or(0, |l| l + 1)..] {
        (o.apply)(&mut m);
        out.push(m.clone());
    }
    out
}

/// What one run observed.
#[derive(Default)]
pub(crate) struct Tally {
    /// Runs in which at least one call failed.
    pub(crate) failed_runs: usize,
    /// Runs in which every operation was acknowledged.
    pub(crate) clean_runs: usize,
    /// Errors by GQLSTATUS.
    pub(crate) codes: BTreeMap<String, usize>,
}

/// Fails unless `e` has an allowed GQLSTATUS, and counts it.
fn check(tally: &mut Tally, what: &str, e: &Error) {
    assert!(
        ALLOWED.contains(&e.code()),
        "{what}: an I/O failure surfaced as {}: {e}",
        e.code()
    );
    *tally.codes.entry(e.code().to_owned()).or_default() += 1;
}

/// The workload nodes and the import graph's counts in `e`.
fn observe(e: &Engine, imp: Option<u64>) -> Model {
    let mut m = Model::default();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    crate::ops::bulk::export::each_node(e, &mut tx, &g, &mut |n| {
        let get = |k: &str| match n.props.iter().find(|(p, _)| p == k) {
            Some((_, Value::Int(i))) => *i,
            other => panic!("workload node without integer {k}: {other:?}"),
        };
        m.nodes.insert(get("uid"), get("v"));
        Ok(())
    })
    .unwrap();
    tx.abort();
    if let Some(imp) = imp {
        let c = crate::ops::bulk::tests::content(e, imp);
        m.imported = (c.nodes.len() as u64, c.edges.len() as u64);
    }
    m
}

/// How a commit of the workload ended.
struct Attempt {
    /// The inserted node's identifier, or the error.
    result: Result<u64, Error>,
    /// The operation, if the commit was attempted: a failed commit may
    /// have taken effect.
    op: Option<Op>,
    /// The `uid` of the node it deletes.
    deleted: Option<i64>,
}

/// Commit `c`: inserts node `uid = c, v = c`; every third also sets `v`
/// of node `c - 1` to `100 + c`, and every fourth deletes node `c - 2`,
/// when those nodes are in `ids` (the nodes whose insert was acknowledged
/// and that no acknowledged commit deleted).
fn commit(e: &Engine, c: u32, ids: &BTreeMap<i64, u64>) -> Attempt {
    let c = i64::from(c);
    let set = (c % 3 == 2)
        .then_some(c - 1)
        .filter(|u| ids.contains_key(u));
    let del = (c % 4 == 3)
        .then_some(c - 2)
        .filter(|u| ids.contains_key(u) && Some(*u) != set);
    let mut attempted = false;
    let result = (|| {
        let (label, uid, v) = (
            e.token(TokenKind::Label, "W")?,
            e.token(TokenKind::PropertyKey, "uid")?,
            e.token(TokenKind::PropertyKey, "v")?,
        );
        let mut tx = e.begin(Isolation::Serializable)?;
        let g = tx.graph(DEFAULT_GRAPH_ID)?;
        let id = tx.create_node(&g, &[label], &[(uid, Value::Int(c)), (v, Value::Int(c))])?;
        if let Some(u) = set {
            tx.set_property(&g, ids[&u], v, Value::Int(100 + c))?;
        }
        if let Some(u) = del {
            tx.delete_node(&g, ids[&u], true)?;
        }
        attempted = true;
        tx.commit().map(|_| id)
    })()
    .map_err(Error::from);
    let op = attempted.then(|| Op {
        apply: Box::new(move |m: &mut Model| {
            m.nodes.insert(c, c);
            if let Some(u) = set {
                m.nodes.insert(u, 100 + c);
            }
            if let Some(u) = del {
                m.nodes.remove(&u);
            }
        }),
        acked: result.is_ok(),
    });
    Attempt {
        result,
        op,
        deleted: del,
    }
}

/// One run of `workload` (see the module documentation).
fn run_once(ctx: &mut TestContext, workload: Workload, tally: &mut Tally) {
    let rate = RATES[ctx.next_in(0..RATES.len())];
    let open_rate = OPEN_RATES[ctx.next_in(0..OPEN_RATES.len())];
    let e = ctx.new_engine();
    let loc = e.core().location.clone();
    let fault: Arc<FaultStorage> = ctx.life.storages[&loc].clone();
    let what = format!(
        "{workload:?} at {} (seed {}, rates {rate} and {open_rate})",
        loc.display(),
        ctx.seed_text()
    );
    // Set-up without faults: the import's graph and files, the backup's
    // target.
    let parent = loc.parent().expect("a parent").to_path_buf();
    let n = ctx.life.next_db;
    let mut imp = None;
    let mut files = None;
    if matches!(workload, Workload::Import | Workload::ImportGraphMl) {
        imp = Some(crate::ops::bulk::tests::new_graph(&e, "imp"));
        let spec = GraphSpec::random(ctx.rng(), 15, 25);
        let g = graph(ctx.rng(), &spec);
        let format = if workload == Workload::ImportGraphMl {
            Format::GraphMl
        } else {
            [Format::Csv, Format::JsonLines, Format::Dump][ctx.next_in(0..3)]
        };
        let mode = if ctx.next_in(0..2) == 0 {
            ImportMode::Transactional
        } else {
            ImportMode::FastLoad
        };
        let f = import_files(ctx.rng(), format, &g, &format!("imp{n}"), 0);
        let dir = parent.join(format!("files-{n}"));
        std::fs::create_dir(&dir).unwrap();
        f.write_to(&dir);
        files = Some((f, g, mode, dir));
    }
    let backup_dir = parent.join(format!("backup-{n}"));
    if workload == Workload::Backup {
        std::fs::create_dir(&backup_dir).unwrap();
    }
    // The restore's storage is drawn now, whatever the backup returns, so
    // that the draws do not depend on an outcome: which I/O call fails
    // depends on the engine's background threads too (rmp #178).
    let restore_storage = (workload == Workload::Backup).then(|| ctx.new_storage());
    let crash = match ctx.next_in(0..3) {
        0 => Crash::DropAll,
        1 => Crash::KeepRandom {
            seed: ctx.next_in(0..u64::MAX),
        },
        _ => Crash::Tear {
            seed: ctx.next_in(0..u64::MAX),
        },
    };
    fault.set_error_rate(rate);
    fault.set_open_error_rate(open_rate);
    let mut ops: Vec<Op> = Vec::new();
    let mut ids: BTreeMap<i64, u64> = BTreeMap::new();
    let mut failed = false;
    let mut index: Option<(Result<u64, Error>, bool)> = None;
    let mut backup: Option<(bool, Model)> = None;
    for c in 0..COMMITS {
        let a = commit(&e, c, &ids);
        match &a.result {
            Ok(id) => {
                ids.insert(i64::from(c), *id);
                if let Some(u) = a.deleted {
                    ids.remove(&u);
                }
            }
            Err(err) => {
                failed = true;
                check(tally, &format!("{what}: commit {c}"), err);
            }
        }
        ops.extend(a.op);
        match (workload, c) {
            (Workload::Checkpoint, 3 | 7 | 11) => {
                if let Err(err) = e.checkpoint() {
                    failed = true;
                    check(
                        tally,
                        &format!("{what}: checkpoint after {c}"),
                        &Error::from(err),
                    );
                }
            }
            (Workload::IndexBuild, 3) => {
                let r = (|| {
                    let label = e.token(TokenKind::Label, "W")?;
                    let v = e.token(TokenKind::PropertyKey, "v")?;
                    e.create_index(
                        DEFAULT_GRAPH_ID,
                        SchemaKind::Range,
                        Entity::Node,
                        label,
                        &[v],
                    )
                })()
                .map_err(Error::from);
                let built = match &r {
                    Ok(id) => e.wait_index(*id).map_err(Error::from),
                    Err(_) => Ok(()),
                };
                for err in r.as_ref().err().into_iter().chain(built.as_ref().err()) {
                    failed = true;
                    check(tally, &format!("{what}: index build"), err);
                }
                index = Some((r, built.is_ok()));
            }
            (Workload::Backup, 5) => {
                let before = candidates(&ops);
                let r = e.backup(&backup_dir).map_err(Error::from);
                if let Err(err) = &r {
                    failed = true;
                    check(tally, &format!("{what}: backup"), err);
                }
                backup = Some((r.is_ok(), before[0].clone()));
            }
            (Workload::Import | Workload::ImportGraphMl, 3) => {
                let (f, _, mode, dir) = files.as_ref().expect("set up");
                let mut req = f.request("/public/imp", dir, &format!("report-{n}"));
                req.mode = *mode;
                let r = crate::ops::bulk::tests::import(&e, &req);
                let (nodes, edges) = (f.nodes, f.edges);
                let acked = match &r {
                    Ok(s) => {
                        if let Some(err) = &s.report_error {
                            check(tally, &format!("{what}: import report"), err);
                        }
                        true
                    }
                    Err(err) => {
                        failed = true;
                        check(tally, &format!("{what}: import"), err);
                        false
                    }
                };
                ops.push(Op {
                    apply: Box::new(move |m: &mut Model| m.imported = (nodes, edges)),
                    acked,
                });
            }
            _ => {}
        }
    }
    if let Err(err) = e.close() {
        failed = true;
        check(tally, &format!("{what}: close"), &Error::from(err));
    }
    if failed {
        tally.failed_runs += 1;
    }
    if ops.iter().all(|o| o.acked) && !failed {
        tally.clean_runs += 1;
    }
    fault.set_error_rate(0.0);
    fault.set_open_error_rate(0.0);
    fault
        .crash(crash)
        .unwrap_or_else(|err| panic!("{what}: crash {crash:?}: {err}"));
    let e = ctx.open_engine(&loc);
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{what}: integrity after the reopen: {p:?}");
    let got = observe(&e, imp);
    let allowed = candidates(&ops);
    assert!(
        allowed.contains(&got),
        "{what}: the reopened state {got:?} is none of the states after the acknowledged \
         operations and a prefix of the failed ones after them: {allowed:?}"
    );
    if let (Some((f, g, _, _)), Some(imp)) = (&files, imp)
        && got.imported != (0, 0)
    {
        let want = super::format::generated_content(g);
        let c = crate::ops::bulk::tests::content(&e, imp);
        crate::ops::bulk::tests::assert_same_in(&want, &c, &format!("{what}: import"), false);
        assert_eq!(got.imported, (f.nodes, f.edges));
    }
    if let Some((r, _)) = &index {
        let defs: Vec<u64> = e
            .core()
            .catalog
            .schema()
            .values()
            .filter(|d| d.graph == DEFAULT_GRAPH_ID && d.kind == SchemaKind::Range)
            .map(|d| d.id)
            .collect();
        if let Ok(id) = r {
            assert!(defs.contains(id), "{what}: the created index {id} is gone");
        }
        for id in defs {
            e.wait_index(id)
                .unwrap_or_else(|err| panic!("{what}: the build of {id} after the reopen: {err}"));
            assert_eq!(
                e.core().catalog.schema()[&id].state,
                State::Online,
                "{what}: index {id}"
            );
        }
        let p = e.check_integrity().unwrap();
        assert!(p.is_empty(), "{what}: integrity after the builds: {p:?}");
    }
    e.close().unwrap();
    if let Some((true, want)) = backup {
        let target = parent.join(format!("restored-{n}"));
        std::fs::create_dir(&target).unwrap();
        let storage = restore_storage.expect("drawn for the backup workload");
        let r = crate::ops::restore::restore(
            &backup_dir,
            &target,
            storage,
            crate::test_support::env::CAPS[2],
            Arc::new(crate::obs::recording::RecordingSink::default()),
        )
        .unwrap_or_else(|err| panic!("{what}: restore of an acknowledged backup: {err}"));
        assert_eq!(observe(&r, None), want, "{what}: the restored backup");
        r.close().unwrap();
        remove(&target);
    }
    // The run's files are no longer needed (CLAUDE.md, RAM space
    // discipline): its storage and directories go now.
    ctx.life.storages.remove(&loc);
    drop(fault);
    remove(&loc);
    remove(&backup_dir);
    if let Some((_, _, _, dir)) = files {
        remove(&dir);
    }
}

fn remove(p: &Path) {
    if p.exists() {
        std::fs::remove_dir_all(p).unwrap_or_else(|e| panic!("remove {}: {e}", p.display()));
    }
}

/// [`ITERATIONS`] runs of `workload`; at least a quarter of them must see
/// an injected failure, so the suite cannot pass without testing one.
pub(crate) fn run(ctx: &mut TestContext, workload: Workload) {
    // Only injected I/O errors may fail an operation: no refused memory
    // reservation, and no cap too small for an index build.
    ctx.env()
        .suppress(crate::test_support::env::Suppress::Cranky)
        .suppress(crate::test_support::env::Suppress::ExtremeCap);
    let mut tally = Tally::default();
    for _ in 0..ITERATIONS {
        run_once(ctx, workload, &mut tally);
    }
    eprintln!(
        "random_io_errors {workload:?}: {} of {ITERATIONS} runs failed a call, {} ran clean, \
         errors {:?}",
        tally.failed_runs, tally.clean_runs, tally.codes
    );
    assert!(
        tally.failed_runs >= ITERATIONS / 4,
        "{workload:?}: only {} of {ITERATIONS} runs saw an injected failure",
        tally.failed_runs
    );
}

/// `random_io_errors!([group G;] name, workload)`: one test named `name`
/// running [`run`] for `workload`, in the groups named, if any.
macro_rules! random_io_errors {
    (group $($group:ident),+ ; $name:ident, $workload:expr) => {
        $crate::test_support::runner::lpg_test! {
            group $($group),+ ;
            fn $name(ctx) {
                $crate::test_support::conformance::io_errors::run(ctx, $workload);
            }
        }
    };
    ($name:ident, $workload:expr) => {
        $crate::test_support::runner::lpg_test! {
            fn $name(ctx) {
                $crate::test_support::conformance::io_errors::run(ctx, $workload);
            }
        }
    };
}
pub(crate) use random_io_errors;
