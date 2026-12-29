//! Lifecycle, cold and warm tasks (TS-30 Tasks: Lifecycle, Cold and warm;
//! rmp #119), after Lucene's `CreateIndexTask`, `OpenIndexTask`,
//! `CloseIndexTask`, `ResetSystemEraseTask` and `ResetSystemSoftTask`
//! (`lucene/benchmark/.../byTask/tasks/` @ `3d903e3`, Apache-2.0).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `CreateDatabase` | `create` of `<LPG_BENCH_WORK_DIR>/db` | 1 |
//! | `OpenDatabase` | `open` of the run's database location | 1 |
//! | `CloseDatabase` | `close` (final checkpoint) | 1 |
//! | `ResetSystemErase` | close if open, delete the database location, `ResetInputs` | 1 |
//! | `ResetSystemSoft` | close if open, keep the files, `ResetInputs` | 1 |
//! | `EvictOsCache` | close if open, `fdatasync` and `posix_fadvise(DONTNEED)` on every database file, reopen | 1 |
//! | `Warm` | a full scan of the nodes, then of the edges | nodes + edges |
//!
//! `memory.cap` (required by create and open; no source fixes a default,
//! rmp #119 DECISION) is absolute (`256M`, bytes without a suffix) or a
//! percentage of the database files' size at the open (`10%`). The
//! engine's settings come from `tuning.*` (`lpg::bench::tuning`). lpg has
//! no durability setting (no mode turns `fsync` off), so none is read.
//! The cap is resolved in the unmeasured `setup`.

use std::path::PathBuf;

use super::{GRAPH, OWNER, database, fatal, lpg_err, options, resolve_cap, tuning};
use crate::ext::CapRecord;
use crate::run::PerfRunData;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// The default database directory under the work directory.
pub const DEFAULT_DIR: &str = "db";

/// The database location of the run.
///
/// # Errors
///
/// Fatal without `LPG_BENCH_WORK_DIR`.
pub fn location(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    if let Some(l) = run.ext().location() {
        return Ok(l);
    }
    let w = run
        .work_dir()
        .ok_or_else(|| fatal("the database tasks need LPG_BENCH_WORK_DIR"))?;
    let l = w.join(DEFAULT_DIR);
    run.ext().set_location(Some(l.clone()));
    Ok(l)
}

/// Bytes of the files under `dir` (0 when it does not exist).
#[must_use]
pub fn bytes_under(dir: &std::path::Path) -> u64 {
    crate::ext::files_under(dir)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

/// The cap of the next open of `location` (`memory.cap`), with the
/// property text and the database size it was resolved from.
///
/// # Errors
///
/// A missing or malformed `memory.cap` (fatal).
pub fn cap_for(run: &PerfRunData, location: &std::path::Path) -> Result<CapRecord, TaskError> {
    let spec = run
        .config()
        .get_str("memory.cap")
        .map(str::to_owned)
        .ok_or_else(|| {
            fatal(
                "the property memory.cap is required by the database tasks: an absolute size \
                 (256M) or a percentage of the database size (10%)",
            )
        })?;
    let db_bytes = bytes_under(location);
    let cap = resolve_cap(&spec, db_bytes).map_err(fatal)?;
    Ok(CapRecord {
        round: run.config().round(),
        cap,
        spec,
        db_bytes,
    })
}

/// Opens (or creates) the database at `location` with `cap`; it becomes
/// the run's open database.
///
/// # Errors
///
/// lpg's error, or a database already open (fatal).
pub fn open_at(
    run: &PerfRunData,
    location: &std::path::Path,
    cap: CapRecord,
    create: bool,
) -> Result<(), TaskError> {
    if run.database().is_some() {
        return Err(fatal("a database is already open: close it first"));
    }
    let t = tuning(run)?;
    let opts = options(run);
    // rmp #268: exports into a digest location reach the digest.
    let storage = crate::digest::SinkStorage::wrap(run.storage());
    let db = if create {
        run.block_on(lpg::bench::tuning::create(
            location, storage, cap.cap, OWNER, opts, t,
        ))
        .map_err(|e| lpg_err("create the database", &e))?
    } else {
        run.block_on(lpg::bench::tuning::open(
            location, storage, cap.cap, opts, t,
        ))
        .map_err(|e| lpg_err("open the database", &e))?
    };
    *run.database() = Some(db);
    run.ext().set_location(Some(location.to_path_buf()));
    run.ext().set_procs_registered(false);
    if create {
        run.ext().bump_data();
    }
    run.ext().push_cap(cap);
    Ok(())
}

/// Closes the run's database if one is open: the pooled sessions go
/// first, then `close` runs the final checkpoint. Returns whether one was
/// open.
///
/// # Errors
///
/// lpg's error.
pub fn close_open(run: &PerfRunData) -> Result<bool, TaskError> {
    let Some(db) = run.database().take() else {
        return Ok(false);
    };
    #[cfg(feature = "bolt")]
    super::bolt::close_host(run)?;
    run.sessions().clear();
    run.ext().set_procs_registered(false);
    run.block_on(db.close())
        .map_err(|e| lpg_err("close the database", &e))?;
    Ok(true)
}

#[derive(Clone)]
struct Create {
    cap: Option<CapRecord>,
}

impl PerfTask for Create {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let l = location(ctx.run)?;
        std::fs::create_dir_all(&l).map_err(|e| fatal(format!("create {}: {e}", l.display())))?;
        self.cap = Some(cap_for(ctx.run, &l)?);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = location(ctx.run)?;
        let cap = self.cap.take().ok_or_else(|| fatal("setup did not run"))?;
        open_at(ctx.run, &l, cap, true)?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Open {
    cap: Option<CapRecord>,
}

impl PerfTask for Open {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let l = location(ctx.run)?;
        self.cap = Some(cap_for(ctx.run, &l)?);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = location(ctx.run)?;
        let cap = self.cap.take().ok_or_else(|| fatal("setup did not run"))?;
        open_at(ctx.run, &l, cap, false)?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Close;

impl PerfTask for Close {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        if !close_open(ctx.run)? {
            return Err(fatal("CloseDatabase: no open database"));
        }
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Reset {
    erase: bool,
}

impl PerfTask for Reset {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        close_open(ctx.run)?;
        ctx.run.ext().set_sessions_open(false);
        if self.erase {
            ctx.run.ext().bump_data();
            let l = location(ctx.run)?;
            if l.exists() {
                std::fs::remove_dir_all(&l)
                    .map_err(|e| TaskError::Failed(format!("delete {}: {e}", l.display())))?;
            }
            // A restored database lived elsewhere: the next create uses
            // the default location again.
            ctx.run.ext().set_location(None);
            if let Some(w) = ctx.run.work_dir() {
                // After a `Restore` the location above is the restored
                // copy; the database created at the default location must
                // go too, or the next `CreateDatabase` meets it (rmp #119
                // FINDING).
                for d in [
                    DEFAULT_DIR,
                    super::maint::BACKUP_DIR,
                    super::maint::RESTORE_DIR,
                ] {
                    let p = w.join(d);
                    if p.exists() {
                        std::fs::remove_dir_all(&p).map_err(|e| {
                            TaskError::Failed(format!("delete {}: {e}", p.display()))
                        })?;
                    }
                }
            }
        }
        ctx.run.reset_inputs();
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn resets_inputs(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct EvictOsCache {
    cap: Option<CapRecord>,
}

impl PerfTask for EvictOsCache {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        // The cap of the reopen is resolved now, on the files before the
        // close's checkpoint; the close changes the size by its final
        // checkpoint only.
        self.cap = if ctx.run.database().is_some() {
            Some(cap_for(ctx.run, &location(ctx.run)?)?)
        } else {
            None
        };
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let l = location(ctx.run)?;
        let reopen = close_open(ctx.run)?;
        if l.exists() {
            crate::compare::evict_os_cache(&l).map_err(TaskError::Failed)?;
        }
        if reopen {
            let cap = self.cap.take().ok_or_else(|| fatal("setup did not run"))?;
            open_at(ctx.run, &l, cap, false)?;
        }
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Warm;

impl PerfTask for Warm {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let db = database(ctx.run)?;
        let mut total = 0u64;
        let s = ctx
            .run
            .block_on(db.session(OWNER, None, None))
            .map_err(|e| lpg_err("open a session", &e))?;
        for gql in [
            format!("USE {GRAPH} MATCH (n) RETURN count(n)"),
            format!("USE {GRAPH} MATCH ()-[e]->() RETURN count(e)"),
        ] {
            let n = ctx
                .run
                .block_on(async {
                    let mut st = s.execute(&gql, lpg::Parameters::new()).await?;
                    let mut n = 0;
                    while let Some(row) = st.next().await? {
                        if let Some(lpg::Value::Int(c)) = row.first() {
                            n = u64::try_from(*c).unwrap_or(0);
                        }
                    }
                    Ok::<u64, lpg::Error>(n)
                })
                .map_err(|e| lpg_err(&gql, &e))?;
            total += n;
        }
        Ok(total)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// Registers the lifecycle, cold and warm tasks.
pub fn register(r: &mut Registry) {
    r.register("CreateDatabase", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Create { cap: None }) as Box<dyn PerfTask>)
    });
    r.register("OpenDatabase", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Open { cap: None }) as Box<dyn PerfTask>)
    });
    r.register("CloseDatabase", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Close) as Box<dyn PerfTask>)
    });
    r.register("ResetSystemErase", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Reset { erase: true }) as Box<dyn PerfTask>)
    });
    r.register("ResetSystemSoft", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Reset { erase: false }) as Box<dyn PerfTask>)
    });
    r.register("EvictOsCache", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(EvictOsCache { cap: None }) as Box<dyn PerfTask>)
    });
    r.register("Warm", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(Warm) as Box<dyn PerfTask>)
    });
}
