//! `lpg-bench`, the benchmark framework of `lpg` (TS-30 Benchmark
//! framework; rmp #113 to #129).
//!
//! A measuring tool only: it measures the CPU, memory, I/O and lpg
//! resources of graph workloads declared in algorithm files, and reports
//! the data as it is (Reporting honesty). It follows the architecture of
//! Apache Lucene's `lucene/benchmark` ("benchmarking by tasks") and of
//! luceneutil, read at Lucene @ `3d903e3` and luceneutil @ `0617f58`
//! (both Apache-2.0, Copyright The Apache Software Foundation and the
//! luceneutil authors); each module names the files it ports.
//!
//! * [`config`], [`alg`]: the algorithm file (properties, properties by
//!   round, grammar) and its tree, which a program can also build
//!   ([`Benchmark::from_tree`]).
//! * [`task`], `exec`, [`run`], [`control`]: the task contract, the
//!   registry, the sequence executor, the run context, the control tasks.
//! * [`probes`], [`stats`]: the measurement model.
//! * [`report`], [`results`]: the report tasks and the results file.
//! * [`env`](mod@env), [`profile`]: the fingerprint, noise warnings, affinity,
//!   samplers and profilers.
//! * [`feeds`]: graph sources, element and query makers.
//! * [`tasks`], [`ext`], [`digest`]: the database, ingestion, maintenance,
//!   read, query and algorithm tasks, their per-run state, result
//!   checksums and the graph digest (rmp #119, #120).
//! * [`cache`], [`attrib`]: the cache diagnosis, the hot spot attribution
//!   and the opportunity list printed at the end of each run (rmp #192,
//!   #193).
//! * [`competition`], [`compare`]: the competition runner's statistics and
//!   report, and `lpg-bench compare` (builds, process iterations).
//! * [`history`]: `history.jsonl`, the trend report and `history --check`.

pub mod alg;
pub mod attrib;
pub mod cache;
pub mod check;
pub mod compare;
pub mod competition;
pub mod config;
pub mod control;
pub mod digest;
pub mod env;
pub(crate) mod exec;
pub mod ext;
pub mod feeds;
pub mod history;
pub mod micro;
pub mod probes;
pub mod profile;
pub mod report;
pub mod results;
pub mod run;
pub mod seeds;
pub mod spool;
pub mod stats;
pub mod task;
pub mod tasks;
pub mod workloads;

use std::fmt;

use crate::alg::{AlgError, Node};
use crate::config::{Config, ConfigError};
use crate::run::{PerfRunData, RunOptions};
use crate::task::{Registry, TaskError};

/// The process-wide counting allocator (mod-alloc 1.1.0; rmp #115
/// DECISION). Every binary and test that links `lpg-bench` allocates
/// through it.
#[global_allocator]
pub static ALLOCATOR: mod_alloc::ModAlloc = mod_alloc::ModAlloc::new();

/// Why a benchmark could not run.
#[derive(Debug)]
pub enum BenchError {
    /// A malformed properties header.
    Config(ConfigError),
    /// A malformed algorithm.
    Parse(AlgError),
    /// An unknown task or invalid task parameters (with the line).
    Build(String),
    /// The run context could not be built.
    Setup(String),
    /// A fatal task error: a wrong result, a missing input.
    Task(TaskError),
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BenchError::Config(e) => write!(f, "properties: {e}"),
            BenchError::Parse(e) => write!(f, "algorithm: {e}"),
            BenchError::Build(e) | BenchError::Setup(e) => f.write_str(e),
            BenchError::Task(e) => write!(f, "run failed: {e}"),
        }
    }
}

impl std::error::Error for BenchError {}

/// A benchmark: a run context and the executable tree of its algorithm
/// (Lucene `Benchmark.java`).
pub struct Benchmark {
    run: PerfRunData,
    tree: Node,
    root: exec::RunNode,
}

impl Benchmark {
    /// A benchmark from the text of an algorithm file and `--set`
    /// overrides.
    ///
    /// # Errors
    ///
    /// A malformed file (with its line), an unknown task, or a run context
    /// that cannot be built.
    pub fn from_text(
        text: &str,
        overrides: &[(String, String)],
        registry: &Registry,
        opts: RunOptions,
    ) -> Result<Benchmark, BenchError> {
        let config = Config::parse(text, overrides).map_err(BenchError::Config)?;
        let tree =
            alg::parse(config.algorithm(), config.algorithm_line()).map_err(BenchError::Parse)?;
        Benchmark::from_tree(config, tree, registry, opts)
    }

    /// A benchmark from a configuration and a tree built in code: the
    /// programmatic form (Lucene `programmatic/Sample.java`).
    ///
    /// # Errors
    ///
    /// An unknown task, or a run context that cannot be built.
    pub fn from_tree(
        config: Config,
        tree: Node,
        registry: &Registry,
        opts: RunOptions,
    ) -> Result<Benchmark, BenchError> {
        let quiet = opts.quiet;
        let print = config
            .get("print.props", true)
            .map_err(BenchError::Config)?;
        if print && !quiet {
            println!("------------> config properties:");
            for (k, v) in config.resolved() {
                println!("{k} = {v}");
            }
            println!("-------------------------------");
        }
        let root = exec::build(&tree, registry, &config, 0).map_err(BenchError::Build)?;
        let mut run = PerfRunData::new(config, opts).map_err(BenchError::Setup)?;
        let width = exec::max_width(&root);
        run.calibrate_edges(width);
        run.calibrate_exits(exec::unsectioned_exits(&root, false), width);
        Ok(Benchmark { run, tree, root })
    }

    /// Runs the algorithm; returns its record count.
    ///
    /// # Errors
    ///
    /// A fatal task error. Failed, refused and timed-out tasks do not end
    /// the run: they are in the statistics.
    pub fn execute(&mut self) -> Result<u64, BenchError> {
        let mut th = exec::Thread::main(&self.run);
        let r = match exec::run_and_maybe_stats(&mut self.root, true, &mut th, None, &mut None) {
            Ok(d) => Ok(d.count),
            // An exhausted source at the top level ends the run normally.
            Err(TaskError::NoMoreData) => Ok(0),
            Err(e) => Err(BenchError::Task(e)),
        };
        // The cache diagnosis, the attribution and the opportunity list
        // (rmp #192, #193); a failed run reports no figure (Reporting
        // honesty, rule 5).
        if r.is_ok() {
            attrib::end_of_run(&self.run);
        }
        tasks::ingest::cleanup(&self.run);
        r
    }

    /// The run context.
    #[must_use]
    pub fn run_data(&self) -> &PerfRunData {
        &self.run
    }

    /// The algorithm tree.
    #[must_use]
    pub fn tree(&self) -> &Node {
        &self.tree
    }
}
