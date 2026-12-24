//! Maintenance tasks (TS-30 Tasks: Maintenance; rmp #119), after Lucene's
//! `CommitIndexTask` and luceneutil's `checkIndex` (`nightlyBench.py:321`
//! @ `0617f58`, Apache-2.0).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `Commit` | `begin` and `commit` of an empty serializable transaction on a session of the run | 1 |
//! | `Checkpoint` | `lpg::bench::checkpoint` of the run's database: a checkpoint run now, returning once it is durable (TS-11) | 1 |
//! | `CreateIndex(kind, entity, label, props)` | `Session::create_index`, then the online build, polled every millisecond until `show_indexes` shows the index `ONLINE` | 1 |
//! | `CreateConstraint(kind, entity, label, props)` | `Session::create_constraint` (validates the data) | 1 |
//! | `Backup` | `Database::backup` into `<LPG_BENCH_WORK_DIR>/backup` | 1 |
//! | `Restore` | `lpg::bench::tuning::restore` (`Database::restore` with the run's `tuning.*`) of that backup into `<LPG_BENCH_WORK_DIR>/restore`, which becomes the run's database | 1 |
//! | `Migrate` | `Database::migrate` of the closed database | 1 |
//! | `CheckIntegrity` | `Database::check_integrity`; a problem is a wrong result and fails the run | 1 |
//! | `Recover(N)` | the open of a database whose writer was killed (`SIGKILL`) after *N* committed transactions | 1 |
//!
//! `Recover`: in the unmeasured `setup`, the run's database is closed and
//! a child process (`lpg-bench __recover-child`) opens it with the run's
//! cap and `tuning.*`, commits *N* transactions of one `INSERT
//! (:LpgBenchRecover {i})` each, prints that it is done and waits; it is
//! killed with `SIGKILL`. The commits are durable in the WAL and their
//! pages are not checkpointed unless `tuning.*` makes a checkpoint run, so
//! the measured open replays them (TS-13). The nodes it inserts stay in the
//! graph, under their own label.

use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use super::db::{cap_for, close_open, location, open_at};
use super::{GRAPH, OWNER, database, fatal, lease, lpg_err, options, split_params, tuning};
use crate::run::PerfRunData;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// The backup directory under the work directory.
pub const BACKUP_DIR: &str = "backup";

/// The restore target under the work directory.
pub const RESTORE_DIR: &str = "restore";

fn work_path(run: &PerfRunData, name: &str) -> Result<PathBuf, TaskError> {
    Ok(run
        .work_dir()
        .ok_or_else(|| fatal("the maintenance tasks need LPG_BENCH_WORK_DIR"))?
        .join(name))
}

fn fresh_dir(p: &Path) -> Result<(), TaskError> {
    if p.exists() {
        std::fs::remove_dir_all(p).map_err(|e| fatal(format!("delete {}: {e}", p.display())))?;
    }
    std::fs::create_dir_all(p).map_err(|e| fatal(format!("create {}: {e}", p.display())))
}

#[derive(Clone)]
struct Commit;

impl PerfTask for Commit {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = lease(ctx.run)?;
        let r = ctx.run.block_on(async {
            let tx = l
                .session()
                .begin(lpg::TransactionOptions::default())
                .await?;
            tx.commit().await
        });
        l.release(ctx.run);
        r.map_err(|e| lpg_err("Commit", &e))?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Checkpoint;

impl PerfTask for Checkpoint {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let db = database(ctx.run)?;
        ctx.run
            .block_on(lpg::bench::checkpoint(&db))
            .map_err(|e| lpg_err("Checkpoint", &e))?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// `kind, entity, label, props` of `CreateIndex` and `CreateConstraint`:
/// named (`kind=range, entity=node, label=N, props=id`) or positional in
/// that order; `props` separated by `;`.
#[derive(Debug, Clone)]
struct Schema {
    kind: String,
    entity: lpg::Entity,
    label: String,
    props: Vec<String>,
}

fn schema(spec: &TaskSpec, kinds: &[&str]) -> Result<Schema, String> {
    let (pos, named) = split_params(spec.params.as_deref());
    let get = |i: usize, k: &str| named.get(k).cloned().or_else(|| pos.get(i).cloned());
    let kind = get(0, "kind").ok_or("needs kind")?.to_ascii_lowercase();
    if !kinds.contains(&kind.as_str()) {
        return Err(format!("kind {kind:?} is not one of {}", kinds.join(", ")));
    }
    let entity = match get(1, "entity")
        .unwrap_or_else(|| "node".into())
        .to_ascii_lowercase()
        .as_str()
    {
        "node" => lpg::Entity::Node,
        "edge" | "relationship" => lpg::Entity::Relationship,
        o => return Err(format!("entity {o:?} is neither node nor edge")),
    };
    let label = get(2, "label").unwrap_or_default();
    let props: Vec<String> = get(3, "props")
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Schema {
        kind,
        entity,
        label,
        props,
    })
}

#[derive(Clone)]
struct CreateIndex {
    s: Schema,
}

/// Whether index `id` is `ONLINE` (`Some(true)`), populating
/// (`Some(false)`) or gone (`None`), from `CALL show_indexes()`.
fn index_state(
    run: &PerfRunData,
    session: &lpg::Session,
    id: u64,
) -> Result<Option<bool>, lpg::Error> {
    run.block_on(async {
        let mut st = session
            .execute("CALL show_indexes()", lpg::Parameters::new())
            .await?;
        let mut state = None;
        while let Some(r) = st.next().await? {
            if r.first() == Some(&lpg::Value::Int(i64::try_from(id).unwrap_or(-1))) {
                state = Some(r.get(2) == Some(&lpg::Value::string("ONLINE")));
            }
        }
        Ok(state)
    })
}

impl PerfTask for CreateIndex {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let kind = match self.s.kind.as_str() {
            "range" => lpg::IndexKind::Range,
            "lookup" => lpg::IndexKind::Lookup,
            "point" => lpg::IndexKind::Point,
            "composite" => lpg::IndexKind::Composite,
            _ => lpg::IndexKind::SingleProperty,
        };
        let props: Vec<&str> = self.s.props.iter().map(String::as_str).collect();
        let l = lease(ctx.run)?;
        let r = (|| {
            let id = ctx
                .run
                .block_on(l.session().create_index(
                    GRAPH,
                    kind,
                    self.s.entity,
                    &self.s.label,
                    &props,
                ))
                .map_err(|e| lpg_err("CreateIndex", &e))?;
            loop {
                match index_state(ctx.run, l.session(), id)
                    .map_err(|e| lpg_err("show_indexes", &e))?
                {
                    Some(true) => return Ok(()),
                    Some(false) => std::thread::sleep(std::time::Duration::from_millis(1)),
                    None => {
                        return Err(TaskError::Failed(format!(
                            "index {id} left show_indexes before it was ONLINE"
                        )));
                    }
                }
            }
        })();
        l.release(ctx.run);
        r?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct CreateConstraint {
    s: Schema,
}

impl PerfTask for CreateConstraint {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let kind = match self.s.kind.as_str() {
            "unique" => lpg::ConstraintKind::Unique,
            "exists" => lpg::ConstraintKind::Exists,
            _ => lpg::ConstraintKind::NodeKey,
        };
        let props: Vec<&str> = self.s.props.iter().map(String::as_str).collect();
        let l = lease(ctx.run)?;
        let r = ctx.run.block_on(l.session().create_constraint(
            GRAPH,
            kind,
            self.s.entity,
            &self.s.label,
            &props,
        ));
        l.release(ctx.run);
        r.map_err(|e| lpg_err("CreateConstraint", &e))?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Backup;

impl PerfTask for Backup {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        fresh_dir(&work_path(ctx.run, BACKUP_DIR)?)
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let db = database(ctx.run)?;
        let target = work_path(ctx.run, BACKUP_DIR)?;
        ctx.run
            .block_on(db.backup(&target))
            .map_err(|e| lpg_err("Backup", &e))?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Restore {
    cap: Option<crate::ext::CapRecord>,
}

impl PerfTask for Restore {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let backup = work_path(ctx.run, BACKUP_DIR)?;
        if !backup.is_dir() {
            return Err(fatal("Restore: no backup in this run; run Backup first"));
        }
        close_open(ctx.run)?;
        let target = work_path(ctx.run, RESTORE_DIR)?;
        if target.exists() {
            std::fs::remove_dir_all(&target)
                .map_err(|e| fatal(format!("delete {}: {e}", target.display())))?;
        }
        std::fs::create_dir_all(&target)
            .map_err(|e| fatal(format!("create {}: {e}", target.display())))?;
        self.cap = Some(cap_for(ctx.run, &backup)?);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let backup = work_path(ctx.run, BACKUP_DIR)?;
        let target = work_path(ctx.run, RESTORE_DIR)?;
        let cap = self.cap.take().ok_or_else(|| fatal("setup did not run"))?;
        let t = tuning(ctx.run)?;
        let db = ctx
            .run
            .block_on(lpg::bench::tuning::restore(
                &backup,
                &target,
                crate::digest::SinkStorage::wrap(ctx.run.storage()),
                cap.cap,
                options(ctx.run),
                t,
            ))
            .map_err(|e| lpg_err("Restore", &e))?;
        *ctx.run.database() = Some(db);
        ctx.run.ext().set_location(Some(target));
        ctx.run.ext().set_procs_registered(false);
        ctx.run.ext().bump_data();
        ctx.run.ext().push_cap(cap);
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(Restore { cap: None })
    }
}

#[derive(Clone)]
struct Migrate;

impl PerfTask for Migrate {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        close_open(ctx.run).map(drop)
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = location(ctx.run)?;
        let changed = ctx
            .run
            .block_on(lpg::Database::migrate(&l, ctx.run.storage()))
            .map_err(|e| lpg_err("Migrate", &e))?;
        crate::ext::record(ctx, "migrated", f64::from(u8::from(changed)));
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct CheckIntegrity;

impl PerfTask for CheckIntegrity {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let db = database(ctx.run)?;
        let r = ctx
            .run
            .block_on(db.check_integrity())
            .map_err(|e| lpg_err("CheckIntegrity", &e))?;
        if !r.is_ok() {
            return Err(TaskError::Fatal(format!(
                "CheckIntegrity found {} problem(s): {}",
                r.problems.len(),
                r.problems.join("; ")
            )));
        }
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Recover {
    n: u64,
    cap: Option<crate::ext::CapRecord>,
}

/// The first argument of the child process of `Recover`.
pub const RECOVER_CHILD: &str = "__recover-child";

impl PerfTask for Recover {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let run = ctx.run;
        close_open(run)?;
        let l = location(run)?;
        let cap = cap_for(run, &l)?;
        let t = tuning(run)?;
        let exe = std::env::current_exe().map_err(|e| fatal(format!("the executable: {e}")))?;
        let mut child = std::process::Command::new(exe)
            .arg(RECOVER_CHILD)
            .arg(&l)
            .arg(cap.cap.to_string())
            .arg(self.n.to_string())
            .arg(t.checkpoint_interval.as_nanos().to_string())
            .arg(t.checkpoint_commits.to_string())
            .arg(t.checkpoint_wal_bytes.to_string())
            .arg(t.gc_interval.as_nanos().to_string())
            .arg(t.cleaner.to_string())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| fatal(format!("start the Recover child: {e}")))?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| fatal("no child stdout"))?;
        let mut line = String::new();
        let read = std::io::BufReader::new(out).read_line(&mut line);
        // SIGKILL: the child gets no chance to close or checkpoint.
        let _ = child.kill();
        let _ = child.wait();
        match read {
            Ok(_) if line.trim() == format!("committed {}", self.n) => {}
            _ => {
                return Err(fatal(format!(
                    "the Recover child did not report its {} commits (it printed {:?})",
                    self.n,
                    line.trim()
                )));
            }
        }
        self.cap = Some(cap);
        run.ext().bump_data();
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = location(ctx.run)?;
        let cap = self.cap.take().ok_or_else(|| fatal("setup did not run"))?;
        open_at(ctx.run, &l, cap, false)?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(Recover {
            n: self.n,
            cap: None,
        })
    }
}

/// The child process of `Recover` (`lpg-bench __recover-child <location>
/// <cap> <N> <checkpoint_interval_ns> <checkpoint_commits>
/// <checkpoint_wal_bytes> <gc_interval_ns> <cleaner>`): opens the
/// database, commits `N` transactions, prints `committed N` and waits to
/// be killed.
///
/// # Errors
///
/// Malformed arguments, or lpg's error.
pub fn recover_child(args: &[String]) -> Result<(), String> {
    let [loc, cap, n, ci, cc, cw, gi, cl] = args else {
        return Err(format!(
            "{RECOVER_CHILD} takes 8 arguments, got {}",
            args.len()
        ));
    };
    let num = |s: &String| s.parse::<u64>().map_err(|e| format!("{s:?}: {e}"));
    let t = lpg::bench::tuning::Tuning {
        checkpoint_interval: std::time::Duration::from_nanos(num(ci)?),
        checkpoint_commits: num(cc)?,
        checkpoint_wal_bytes: num(cw)?,
        gc_interval: std::time::Duration::from_nanos(num(gi)?),
        cleaner: cl.parse().map_err(|e| format!("{cl:?}: {e}"))?,
    };
    let (cap, n) = (num(cap)?, num(n)?);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .map_err(|e| format!("tokio: {e}"))?;
    rt.block_on(async {
        let opts = lpg::Options::new(std::sync::Arc::new(super::AllowAll));
        let db = lpg::bench::tuning::open(
            Path::new(loc),
            std::sync::Arc::new(lpg::storage::FsStorage),
            cap,
            opts,
            t,
        )
        .await
        .map_err(|e| format!("open: {e}"))?;
        let s = db
            .session(OWNER, None, None)
            .await
            .map_err(|e| format!("session: {e}"))?;
        for i in 0..n {
            let p = lpg::Parameters::from([(
                "i".to_owned(),
                lpg::Value::Int(i64::try_from(i).unwrap_or(i64::MAX)),
            )]);
            let mut st = s
                .execute(
                    &format!("USE {GRAPH} INSERT (:LpgBenchRecover {{i: $i}})"),
                    p,
                )
                .await
                .map_err(|e| format!("commit {i}: {e}"))?;
            while st
                .next()
                .await
                .map_err(|e| format!("commit {i}: {e}"))?
                .is_some()
            {}
        }
        println!("committed {n}");
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        // Killed here by the parent; the handle is never closed.
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        #[allow(unreachable_code)]
        Ok::<(), String>(())
    })
}

/// Registers the maintenance tasks.
pub fn register(r: &mut Registry) {
    r.register("Commit", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Commit) as Box<dyn PerfTask>)
    });
    r.register("Checkpoint", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Checkpoint) as Box<dyn PerfTask>)
    });
    r.register("CreateIndex", |s: &TaskSpec| {
        let sc = schema(s, &["range", "lookup", "point", "composite", "single"])?;
        Ok(Box::new(CreateIndex { s: sc }) as Box<dyn PerfTask>)
    });
    r.register("CreateConstraint", |s: &TaskSpec| {
        let sc = schema(s, &["unique", "exists", "key"])?;
        Ok(Box::new(CreateConstraint { s: sc }) as Box<dyn PerfTask>)
    });
    r.register("Backup", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Backup) as Box<dyn PerfTask>)
    });
    r.register("Restore", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Restore { cap: None }) as Box<dyn PerfTask>)
    });
    r.register("Migrate", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Migrate) as Box<dyn PerfTask>)
    });
    r.register("CheckIntegrity", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(CheckIntegrity) as Box<dyn PerfTask>)
    });
    r.register("Recover", |s: &TaskSpec| {
        let (pos, _) = split_params(s.params.as_deref());
        let n: u64 = pos
            .first()
            .ok_or("needs N, the commits before the kill: Recover(1000)")?
            .parse()
            .map_err(|e| format!("N: {e}"))?;
        Ok(Box::new(Recover { n, cap: None }) as Box<dyn PerfTask>)
    });
}
