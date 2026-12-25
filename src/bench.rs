//! Internals for the benchmark framework (`tools/lpg-bench`; TS-30
//! Benchmark framework, Place), compiled only with the `bench` feature and
//! hidden from the documentation. Not a stable API: it changes with the
//! internals it exposes. It adds no dependency and changes no behaviour of
//! the crate.
//!
//! Pattern: Turso's `core` feature `bench`, which exposes internals to its
//! benchmark crates (R-TURSO @ `1ce6968` `core/Cargo.toml:59`,
//! `core/lib.rs:21-93`).

// The micro-benchmark layer's components (rmp #122), each in its own
// file under `src/bench/`.
#[cfg(feature = "bolt")]
pub mod bolt;
pub mod btree;
pub mod engine;
pub mod gql;
pub mod obs;
pub mod pool;
pub mod sort;
pub mod spill;
pub mod value;
pub mod wal;

/// Constructors of the property values whose fields are private to the
/// crate (TS-21): a zoned time and an offset-only zoned date-time, for the
/// benchmark's property writes (`UpdateProps`, rmp #207). Every other property value type has public
/// constructors.
pub mod values {
    use crate::types::{Value, ZonedDateTime, ZonedTime};

    /// A zoned time of local time `time` at `offset_seconds` from UTC;
    /// `None` for an offset outside `jiff`'s range.
    #[must_use]
    pub fn zoned_time(time: jiff::civil::Time, offset_seconds: i32) -> Option<Value> {
        let offset = jiff::tz::Offset::from_seconds(offset_seconds).ok()?;
        Some(Value::ZonedTime(ZonedTime {
            time,
            offset: offset.seconds(),
        }))
    }

    /// The zoned date-time at `ts` with only the offset `offset` (no
    /// zone name).
    #[must_use]
    pub fn zoned_datetime(ts: jiff::Timestamp, offset: jiff::tz::Offset) -> Value {
        Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, offset)))
    }
}

/// The two steps of an algorithm run as separate calls (TS-25 Phases; rmp
/// #196): [`algo::project`] builds the projection of a call, and
/// [`algo::compute`] (stream mode) or [`algo::compute_write`] (write mode)
/// runs the entry on it, as often as wanted. They are the steps a `CALL`
/// of the same routine runs ([`crate::algo::invoke`]), so a compute step
/// returns the rows that `CALL` returns, write-mode times aside.
///
/// The steps run inside an application procedure ([`crate::proc`]), in
/// the caller's transaction, snapshot and statement, on the statement's
/// working graph: the context of that procedure is passed to each step. A
/// stream-mode run needs only a [`ReadContext`]; a write-mode run writes
/// through a [`WriteContext`]. The routine's privileges (TS-23) are not
/// checked: the procedure that hosts the steps was authorised by its own
/// `CALL`.
pub mod algo {
    use crate::algo::mem::{Mem, Share};
    use crate::algo::{AlgoMode, Projected};
    use crate::error::Error;
    use crate::gqlstatus::codes;
    use crate::proc::{Body, ReadContext, Rows, WriteContext};
    use crate::query::exec::Held;
    use crate::types::Value;

    pub use crate::algo::Phase;

    /// A built projection of one algorithm call: the first step. It holds
    /// the projection's files in `tmp/` and its memory reservation until
    /// it is dropped. It must be dropped before the statement whose
    /// context built it ends.
    pub struct Projection {
        /// `None` once a compute step failed: the run's reservation was
        /// released with the error, so the projection was dropped too.
        run: Option<Projected>,
        /// The routine's arguments, to build the projection again.
        args: Vec<Value>,
        /// The run's reservation: dropped after the projection.
        held: Held,
        /// The bytes of `held` that the projection step left.
        level: u64,
        /// The run's use of the free part of the cap: off once it was
        /// projected again on disk.
        share: Share,
    }

    impl Projection {
        /// The figures of the projection step, or, once a compute step
        /// projected again on disk ([`compute`]), of that second projection.
        #[must_use]
        pub fn phase(&self) -> Option<Phase> {
            self.run.as_ref().map(|p| p.phase)
        }
    }

    impl std::fmt::Debug for Projection {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Projection")
                .field("entry", &self.run.as_ref().map(|p| p.entry))
                .field("level", &self.level)
                .finish_non_exhaustive()
        }
    }

    /// The first step of a call of algorithm routine `procedure` with
    /// `parameters`, named by the signature's parameter names as
    /// [`crate::Session::run_algorithm`] takes them: the parameters are
    /// filled in as a `CALL` fills them (defaults for those not given),
    /// and the configuration is parsed and the projections built, measured
    /// as the projection phase.
    ///
    /// # Errors
    ///
    /// 42N08 if no algorithm routine is named `procedure`; 22N11 for a key
    /// of `parameters` that is no parameter of the routine, or a missing
    /// required one; the errors of [`crate::algo::project`].
    pub fn project(
        cx: &mut ReadContext<'_>,
        procedure: &str,
        mut parameters: crate::Parameters,
    ) -> Result<Projection, Error> {
        let no_such = || Error::new(codes::C42N08, format!("no such procedure: {procedure}"));
        let routine = cx.st.session.procs.get(procedure).ok_or_else(no_such)?;
        let r = routine.get();
        let Body::Algo(e, mode) = r.body else {
            return Err(no_such());
        };
        if parameters
            .keys()
            .any(|k| !r.sig.params.iter().any(|p| p.name == *k))
        {
            return Err(Error::new(
                codes::C22N11,
                format!("invalid argument: unknown parameter of the procedure {procedure}"),
            ));
        }
        let mut args = Vec::with_capacity(r.sig.params.len());
        for p in &r.sig.params {
            match parameters.remove(&p.name).or_else(|| p.default.clone()) {
                Some(v) => args.push(v),
                None => {
                    return Err(Error::new(
                        codes::C22N11,
                        format!(
                            "invalid argument: the procedure {procedure} needs its argument {}",
                            p.name
                        ),
                    ));
                }
            }
        }
        let g = cx.st.graphs[cx.graph];
        let mut mem = Mem::new(cx.tx, cx.st);
        let run = mem.or_on_disk(|mem| crate::algo::project(e, mode, mem, &g, &args))?;
        let level = mem.used();
        let share = mem.share();
        let held = mem.keep(usize::try_from(level).unwrap_or(usize::MAX));
        Ok(Projection {
            run: Some(run),
            args,
            held,
            level,
            share,
        })
    }

    /// The second step of a stream-mode run on `projection`: the entry's
    /// computation, measured as the compute phase, and the rows a `CALL`
    /// returns. The projection is kept for the next compute step.
    ///
    /// A computation that fails with 51N72 or 51N73 after the run took memory
    /// from the free part of the cap is run again on a new projection on
    /// disk, as a `CALL` does (TS-25 Retry on disk; rmp #254). The new
    /// projection replaces `projection`: it is a projection phase of its own,
    /// whose figures [`Projection::phase`] returns from then on, and the
    /// figures returned here are the second computation's alone.
    ///
    /// # Errors
    ///
    /// 42N02 for a write-mode projection ([`compute_write`] runs it); 50N00
    /// after a failed compute step; the errors of
    /// [`crate::algo::compute`].
    pub fn compute(
        cx: &mut ReadContext<'_>,
        projection: &mut Projection,
    ) -> Result<(Rows, Phase), Error> {
        if projection.run.as_ref().map(|p| p.mode) == Some(AlgoMode::Write) {
            return Err(Error::new(
                codes::C42N02,
                "writing in read access mode: a write-mode algorithm run needs a write context",
            ));
        }
        run(cx, projection)
    }

    /// [`compute`] for a write-mode or a stream-mode projection: a write
    /// mode writes its result in the caller's transaction and returns its
    /// summary row.
    ///
    /// # Errors
    ///
    /// As [`compute`], without 42N02; the write-back's errors.
    pub fn compute_write(
        cx: &mut WriteContext<'_>,
        projection: &mut Projection,
    ) -> Result<(Rows, Phase), Error> {
        run(&mut cx.read, projection)
    }

    /// The compute step and the rows (module documentation).
    fn run(cx: &mut ReadContext<'_>, projection: &mut Projection) -> Result<(Rows, Phase), Error> {
        let g = cx.st.graphs[cx.graph];
        let held = std::mem::take(&mut projection.held);
        let mut mem = Mem::resume(cx.tx, cx.st, held, projection.share.clone());
        // Back in `projection` only once the step succeeds: an error drops
        // it, then the run's reservation that covers it, declared before it.
        let Some(mut p) = projection.run.take() else {
            return Err(crate::api::internal(
                "a compute step on a projection whose last compute step failed",
            ));
        };
        let (out, phase) = match crate::algo::compute(&p, &mut mem) {
            Err(e) if mem.retries(&e) => {
                let (entry, mode) = (p.entry, p.mode);
                // The projection goes before the reservation that covers it.
                drop(p);
                mem.no_free();
                p = crate::algo::project(entry, mode, &mut mem, &g, &projection.args)?;
                projection.level = mem.used();
                projection.share = mem.share();
                crate::algo::compute(&p, &mut mem)?
            }
            r => r?,
        };
        let used = mem.used();
        let held = mem.keep(usize::try_from(used).unwrap_or(usize::MAX));
        let (rows, kept) = crate::algo::bench_rows(&p, cx, held, projection.level, out, phase)?;
        projection.held = kept;
        projection.run = Some(p);
        Ok((rows, phase))
    }
}

/// Runs a checkpoint of the open database `db` now (TS-11 trigger "on
/// request", the engine's checkpoint that backup runs) and returns once
/// it is durable: the data file synced and the next `CONTROL` slot
/// written (TS-11 steps 4 and 5). It runs one at a time with the
/// engine's own checkpoints.
///
/// # Errors
///
/// 08N09 after `close` or once the database is unusable; 50N00 for I/O
/// errors, which make the database unusable (TS-11).
pub async fn checkpoint(db: &crate::Database) -> Result<engine::Checkpointed, crate::Error> {
    db.inner.check_open()?;
    let inner = db.inner.clone();
    crate::api::blocking(move || {
        let st = inner.engine_handle()?.checkpoint()?;
        Ok(engine::Checkpointed {
            pages_written: st.pages_written,
            recycled: st.recycled,
            removed: st.removed,
            duration: st.duration,
        })
    })
    .await?
}

/// Test-only switches of the competition runner's acceptance tests (rmp
/// #121): a planted extra cost and a planted wrong result on one named
/// task, which `tools/lpg-bench` sets from the properties `planted.task`,
/// `planted.cost` and `planted.wrong` that `lpg-bench compare
/// --candidate-set` gives the candidate's processes only. They change
/// nothing until [`planted::set`] is called; no code of the crate outside
/// this module reads them.
pub mod planted {
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    /// The planted task, its extra cost and whether its result is wrong.
    static STATE: Mutex<Option<(String, Duration, bool)>> = Mutex::new(None);

    /// Plants `extra` CPU time and, when `wrong`, a wrong result on the
    /// task named `task`; replaces any earlier plant.
    pub fn set(task: &str, extra: Duration, wrong: bool) {
        *STATE.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((task.to_owned(), extra, wrong));
    }

    /// Removes the plant.
    pub fn clear() {
        *STATE.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// When `task` is the planted task: spins for its extra cost (CPU
    /// time, not a sleep) and returns whether its result must be made
    /// wrong. Otherwise returns `false` at once.
    #[must_use]
    pub fn apply(task: &str) -> bool {
        let plant = STATE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(t, _, _)| t == task)
            .map(|(_, d, w)| (*d, *w));
        let Some((extra, wrong)) = plant else {
            return false;
        };
        let end = Instant::now() + extra;
        let mut x = 0u64;
        while Instant::now() < end {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        wrong
    }
}

/// Sends the buffer pool's hits and misses counted since the last
/// publication to the metrics sink of `db` (`page_cache.hits`,
/// `page_cache.page_faults`), as each checkpoint does (FR-OBS-001). The
/// benchmark framework calls it at each task boundary, outside the
/// measured interval, so that a task's pool counters are its own and not
/// those of the last checkpoint (rmp #192). It reads counters only: it
/// changes no state of the engine.
///
/// # Errors
///
/// 08N09 after `close` or once the database is unusable.
pub fn publish_metrics(db: &crate::Database) -> Result<(), crate::Error> {
    db.inner.check_open()?;
    db.inner.engine_handle()?.pool().publish_metrics();
    Ok(())
}

/// The engine's checkpoint, garbage-collection and cleaner settings
/// (`Tuning`, TS-11, TS-14, TS-08 Cleaner), set from the `tuning.*`
/// properties of `tools/lpg-bench` (TS-30 Benchmark framework, Properties;
/// DECISION 1571 on rmp #113, rmp #119) and taken by the engine-level
/// micro-benchmarks ([`super::engine::Engine`], rmp #122). [`create`],
/// [`open`] and [`restore`] are [`crate::Database::create`],
/// [`crate::Database::open`] and [`crate::Database::restore`] with these
/// settings instead of the defaults; nothing else differs.
pub mod tuning {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::api::{Database, Options, blocking};
    use crate::error::Error;
    use crate::obs::MetricsSink;
    use crate::storage::Storage;
    use crate::storage::engine::{self, Engine};

    /// The settings; [`Tuning::default`] gives the engine's defaults.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Tuning {
        /// Time between periodic checkpoints.
        pub checkpoint_interval: Duration,
        /// Commits between checkpoints.
        pub checkpoint_commits: u64,
        /// WAL bytes since the redo point that start a checkpoint.
        pub checkpoint_wal_bytes: u64,
        /// Time between periodic garbage-collection passes.
        pub gc_interval: Duration,
        /// Whether the buffer cleaner runs.
        pub cleaner: bool,
    }

    impl Default for Tuning {
        /// The engine's defaults (`Tuning::default` of the engine).
        fn default() -> Tuning {
            Tuning::from(engine::Tuning::default())
        }
    }

    impl Tuning {
        /// No periodic checkpoint: an interval of one hour and no commit
        /// trigger, as the laboratory's commit workloads ran; the other
        /// settings are the defaults.
        #[must_use]
        pub fn no_trigger() -> Tuning {
            Tuning {
                checkpoint_interval: Duration::from_secs(3600),
                checkpoint_commits: u64::MAX,
                ..Tuning::default()
            }
        }
    }

    impl From<engine::Tuning> for Tuning {
        fn from(t: engine::Tuning) -> Tuning {
            Tuning {
                checkpoint_interval: t.checkpoint_interval,
                checkpoint_commits: t.checkpoint_commits,
                checkpoint_wal_bytes: t.checkpoint_wal_bytes,
                gc_interval: t.gc_interval,
                cleaner: t.cleaner,
            }
        }
    }

    impl From<Tuning> for engine::Tuning {
        fn from(t: Tuning) -> engine::Tuning {
            engine::Tuning {
                checkpoint_interval: t.checkpoint_interval,
                checkpoint_commits: t.checkpoint_commits,
                checkpoint_wal_bytes: t.checkpoint_wal_bytes,
                gc_interval: t.gc_interval,
                cleaner: t.cleaner,
            }
        }
    }

    /// The sink of a database opened without one.
    struct NullSink;

    impl MetricsSink for NullSink {
        fn counter(&self, _: &'static str, _: u64) {}
        fn gauge(&self, _: &'static str, _: u64) {}
        fn histogram(&self, _: &'static str, _: u64) {}
    }

    fn sink(options: &Options) -> Arc<dyn MetricsSink> {
        options
            .metrics
            .clone()
            .unwrap_or_else(|| Arc::new(NullSink) as Arc<dyn MetricsSink>)
    }

    fn open_error(e: &crate::storage::error::Error) -> Error {
        Error::new(e.open_gqlstatus(), e.to_string())
    }

    /// [`crate::Database::create`] with `tuning`.
    ///
    /// # Errors
    ///
    /// As [`crate::Database::create`].
    pub async fn create(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        owner: &str,
        options: Options,
        tuning: Tuning,
    ) -> Result<Database, Error> {
        let (loc, owner_s, s) = (location.to_path_buf(), owner.to_string(), sink(&options));
        let engine = blocking(move || {
            Engine::create_tuned(&loc, storage, memory_cap, &owner_s, s, tuning.into())
        })
        .await?
        .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }

    /// [`crate::Database::open`] with `tuning`.
    ///
    /// # Errors
    ///
    /// As [`crate::Database::open`].
    pub async fn open(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        options: Options,
        tuning: Tuning,
    ) -> Result<Database, Error> {
        let (loc, s) = (location.to_path_buf(), sink(&options));
        let engine =
            blocking(move || Engine::open_tuned(&loc, storage, memory_cap, s, tuning.into()))
                .await?
                .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }

    /// [`crate::Database::restore`] with `tuning`.
    ///
    /// # Errors
    ///
    /// As [`crate::Database::restore`].
    pub async fn restore(
        artefact: &Path,
        target: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        options: Options,
        tuning: Tuning,
    ) -> Result<Database, Error> {
        let (a, t, s) = (artefact.to_path_buf(), target.to_path_buf(), sink(&options));
        let engine = blocking(move || {
            crate::ops::restore::restore_tuned(&a, &t, storage, memory_cap, s, tuning.into())
        })
        .await?
        .map_err(|e| open_error(&e))?;
        Ok(Database::wrap(engine, options))
    }
}
