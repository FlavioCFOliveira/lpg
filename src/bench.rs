//! Internals for the benchmark framework (`tools/lpg-bench`; TS-30
//! Benchmark framework, Place), compiled only with the `bench` feature and
//! hidden from the documentation. Not a stable API: it changes with the
//! internals it exposes. It adds no dependency and changes no behaviour of
//! the crate.
//!
//! Pattern: Turso's `core` feature `bench`, which exposes internals to its
//! benchmark crates (R-TURSO @ `1ce6968` `core/Cargo.toml:59`,
//! `core/lib.rs:21-93`).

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
    use crate::algo::mem::Mem;
    use crate::algo::{AlgoMode, Projected};
    use crate::error::Error;
    use crate::gqlstatus::codes;
    use crate::proc::{Body, ReadContext, Rows, WriteContext};
    use crate::query::exec::Held;

    pub use crate::algo::Phase;

    /// A built projection of one algorithm call: the first step. It holds
    /// the projection's files in `tmp/` and its memory reservation until
    /// it is dropped. It must be dropped before the statement whose
    /// context built it ends.
    pub struct Projection {
        /// `None` once a compute step failed: the run's reservation was
        /// released with the error, so the projection was dropped too.
        run: Option<Projected>,
        /// The run's reservation: dropped after the projection.
        held: Held,
        /// The bytes of `held` that the projection step left.
        level: u64,
    }

    impl Projection {
        /// The figures of the projection step.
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
        if let Some(k) = parameters
            .keys()
            .find(|k| !r.sig.params.iter().any(|p| p.name == **k))
        {
            return Err(Error::new(
                codes::C22N11,
                format!("invalid argument: the procedure {procedure} has no parameter {k}"),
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
        let run = crate::algo::project(e, mode, &mut mem, &g, &args)?;
        let level = mem.used();
        let held = mem.keep(usize::try_from(level).unwrap_or(usize::MAX));
        Ok(Projection {
            run: Some(run),
            held,
            level,
        })
    }

    /// The second step of a stream-mode run on `projection`: the entry's
    /// computation, measured as the compute phase, and the rows a `CALL`
    /// returns. The projection is kept for the next compute step.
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
        let Some(p) = projection.run.as_ref() else {
            return Err(crate::api::internal(
                "a compute step on a projection whose last compute step failed",
            ));
        };
        let held = std::mem::take(&mut projection.held);
        let mut mem = Mem::with_held(cx.tx, cx.st, held);
        let r = crate::algo::compute(p, &mut mem);
        let used = mem.used();
        let held = mem.keep(usize::try_from(used).unwrap_or(usize::MAX));
        let (out, phase) = match r {
            Ok(x) => x,
            Err(e) => {
                // The projection goes before the reservation that covers it.
                projection.run = None;
                drop(held);
                return Err(e);
            }
        };
        match crate::algo::bench_rows(p, cx, held, projection.level, out, phase) {
            Ok((rows, kept)) => {
                projection.held = kept;
                Ok((rows, phase))
            }
            Err(e) => {
                // The run's reservation went with the error: the projection
                // it covered goes too.
                projection.run = None;
                Err(e)
            }
        }
    }
}
