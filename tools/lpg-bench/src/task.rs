//! The task contract and the registry (TS-30 Benchmark framework, Task
//! contract; rmp #114).
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/tasks/PerfTask.java` @ `3d903e3` (Apache-2.0, Copyright
//! The Apache Software Foundation): `setup` and `tear_down` are not
//! measured; `do_logic` is measured and returns its record count
//! (`runAndMaybeStats`, `:129`). Lucene finds a task class by reflection
//! (`<Name>Task`); here tasks are registered by name, and the name is the
//! command in the file. Later blocks (#119, #120, #192) register their
//! tasks in the same [`Registry`].

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rand::rngs::ChaCha8Rng;

use crate::run::PerfRunData;
use crate::stats::Label;

/// Why a task did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// A source is exhausted (Lucene `NoMoreDataException`): ends `: *`.
    NoMoreData,
    /// The task failed; recorded in the report and the run continues
    /// (Reporting honesty, rule 2).
    Failed(String),
    /// lpg refused the task (51N72, 51N73); recorded, the run continues.
    Refused(String),
    /// The task ran past its time limit; recorded, the run continues.
    TimedOut(String),
    /// The run cannot continue: a wrong or unstable result (Reporting
    /// honesty, rule 5), a missing input or a malformed task.
    Fatal(String),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskError::NoMoreData => f.write_str("no more data"),
            TaskError::Failed(m) => write!(f, "failed: {m}"),
            TaskError::Refused(m) => write!(f, "refused: {m}"),
            TaskError::TimedOut(m) => write!(f, "timed out: {m}"),
            TaskError::Fatal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TaskError {}

thread_local! {
    /// Whether the run on this thread carries the planted wrong result
    /// (`planted.wrong`, rmp #121).
    static PLANTED_WRONG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Sets the planted wrong result of the run on this thread (the executor).
pub(crate) fn set_planted_wrong(on: bool) {
    PLANTED_WRONG.set(on);
}

/// Whether this run carries the planted wrong result.
pub(crate) fn planted_wrong() -> bool {
    PLANTED_WRONG.get()
}

/// What a task sees while it runs.
pub struct TaskCtx<'a> {
    /// The run context.
    pub run: &'a PerfRunData,
    /// This thread's generator: one `ChaCha8Rng` stream per thread
    /// (Feeds, Seeds).
    pub rng: &'a mut ChaCha8Rng,
    /// The thread path (`0` is the main thread; `0.2.1` the second clone
    /// of the third execution of a parallel sequence, and so on).
    pub thread: &'a str,
    pub(crate) stop: &'a AtomicBool,
    pub(crate) label: &'a mut Option<Label>,
}

impl TaskCtx<'_> {
    /// Whether the task was asked to stop (Lucene `stopNow`,
    /// `PerfTask.java:88-91`) or ran past its time limit (`task.timeout`,
    /// the parameter `timeout=`; the executor): a long task checks it
    /// between units of work.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
            || self
                .deadline()
                .is_some_and(|d| crate::probes::mono_ns() >= d)
    }

    /// The deadline of this run (`CLOCK_MONOTONIC`, ns), when it has a
    /// time limit.
    #[must_use]
    pub fn deadline(&self) -> Option<u64> {
        crate::tasks::deadline()
    }

    /// Labels this run with what it executed: `category` and `task` (the
    /// same text for the same query and parameters). The competition
    /// runner takes the median per task and the mean per category (TS-30
    /// Statistics); without a label the task's name is its identity.
    pub fn set_label(&mut self, category: &str, task: &str) {
        *self.label = Some(Label {
            category: category.to_owned(),
            task: task.to_owned(),
        });
    }

    /// Records a result check of this run (TS-30 Correctness): `key` names
    /// the result (the task, the query and its parameters, the round when
    /// the data changes between rounds) and `value` its checksum, row
    /// count or graph digest. The competition runner requires every key
    /// to have the same value in every process of both competitors
    /// (luceneutil `verifySame`).
    ///
    /// # Errors
    ///
    /// [`TaskError::Fatal`] when the key already holds another value in
    /// this run: a result that changed within a run voids its figures
    /// (Reporting honesty, rule 5).
    pub fn check(&self, key: &str, value: &str) -> Result<(), TaskError> {
        if PLANTED_WRONG.get() {
            // `planted.wrong` (rmp #121 acceptance tests): the result this
            // run reports differs from the true one.
            return self
                .run
                .record_check(key, &format!("{value} (planted wrong result)"));
        }
        self.run.record_check(key, value)
    }
}

/// A statement a task may execute, as `lpg-bench run --check` sees it
/// (rmp #124): the check sends each one through lpg's `EXPLAIN` on an
/// empty database, without running the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckItem {
    /// A GQL text the task executes. With `bind`, its `$name`
    /// placeholders are bound per execution (to typed dummy values in the
    /// check); without, it runs with no parameters.
    Gql {
        /// What the text is (`sample=`, `gql=`, …).
        what: String,
        /// The GQL text.
        text: String,
        /// Whether the task binds its placeholders.
        bind: bool,
    },
    /// The entries of a task file: `file` when given, else the value of
    /// the property `property`, else `default`; one category or every
    /// entry; `params` says where the task takes the values of the
    /// placeholders from.
    TaskFile {
        /// The property naming the file.
        property: &'static str,
        /// The file when the property is not set.
        default: Option<&'static str>,
        /// The file the task names itself.
        file: Option<String>,
        /// The one category the task runs, if not every one.
        category: Option<String>,
        /// The parameter source of the placeholders.
        params: TaskParams,
    },
    /// A call of an algorithm routine (`Session::run_algorithm`), its
    /// parameters as written in the task (literals or `gql:<query>`).
    Algorithm {
        /// The routine.
        routine: String,
        /// Whether the routine is a function (no `configuration`).
        function: bool,
        /// The `configuration` keys and values.
        config: Vec<(String, String)>,
        /// The routine arguments outside the configuration.
        args: Vec<(String, String)>,
    },
    /// A statement the check cannot send without the data, and why.
    NotCheckable {
        /// What the statement is.
        what: String,
        /// Why it needs the data.
        reason: String,
    },
}

/// Where a task takes the values of a task file's `$name` placeholders
/// from, as `lpg-bench run --check` checks it (rmp #124).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskParams {
    /// None: the statement runs with no parameters (`GqlWrite`).
    Unbound,
    /// `QueryMaker`: per category, `tasks.params.<Category>` or
    /// `tasks.sample.<Category>` (`crate::feeds::query_maker`).
    QueryMaker,
    /// The SNB tasks: the operations of the validation file and the update
    /// streams, renamed per category (`crate::workloads::snb::category_params`).
    Snb,
}

/// A task of an algorithm.
pub trait PerfTask: Send {
    /// Unmeasured preparation, before each run.
    ///
    /// # Errors
    ///
    /// As [`PerfTask::do_logic`].
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let _ = ctx;
        Ok(())
    }

    /// The measured work; returns its record count.
    ///
    /// # Errors
    ///
    /// [`TaskError`].
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError>;

    /// Unmeasured clean-up, after each run.
    ///
    /// # Errors
    ///
    /// As [`PerfTask::do_logic`].
    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let _ = ctx;
        Ok(())
    }

    /// A copy for another thread of a parallel sequence (Lucene `clone`).
    fn clone_task(&self) -> Box<dyn PerfTask>;

    /// Releases what the task holds (databases, pools, files) once the
    /// serial sequence that runs it has ended its repetitions; if that
    /// sequence runs again (inside another repeated sequence), the task
    /// prepares again. Lucene's `PerfTask.close` (`PerfTask.java:122`) runs
    /// only when the whole algorithm ends (`Algorithm.close`,
    /// `TaskSequence.close`), so every task kept its state, and a
    /// micro-benchmark its database and pool, until the run ended (rmp
    /// #122 FINDING: 11 databases at once in `algs/micro/btree.alg`).
    /// Clones of parallel and background tasks are dropped when their
    /// thread ends. Nothing by default.
    fn close(&mut self) {}

    /// Publishes the counters that the task's own engines keep and publish
    /// only on request (the buffer pool's hits and faults) to the run's
    /// metrics sink. The executor calls it at both ends of each of the
    /// task's measured runs, outside the measured figures, as it does for
    /// the run's database (`crate::ext::publish_pool_metrics`), so that
    /// those counters are the run's own (rmp #122, #192). Nothing by
    /// default.
    fn publish_metrics(&self) {}

    /// Whether the run records no statistics (Lucene
    /// `shouldNotRecordStats`: report and some control tasks).
    fn should_not_record_stats(&self) -> bool {
        false
    }

    /// Whether the start is never logged (Lucene `shouldNeverLogAtStart`).
    fn should_never_log_at_start(&self) -> bool {
        false
    }

    /// Whether this is `ResetInputs`, which clears the exhaustion of the
    /// sequence that runs it (`TaskSequence.updateExhausted`).
    fn resets_inputs(&self) -> bool {
        false
    }

    /// The statements this task may execute, for `run --check` (rmp
    /// #124); none by default.
    fn check_items(&self) -> Vec<CheckItem> {
        Vec::new()
    }

    /// The progress message every `log.step` runs (Lucene
    /// `getLogMessage`).
    fn log_message(&self, runs: u64) -> String {
        format!("processed {runs} records")
    }
}

/// A task as the file names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    /// The command.
    pub name: String,
    /// `Task(params)`.
    pub params: Option<String>,
    /// The prefix of the prefix report tasks.
    pub prefix: Option<String>,
    /// The file line.
    pub line: usize,
}

/// Makes a task from its spec; an error names what is wrong with it
/// (parameters it does not accept, for example).
pub type Factory = Arc<dyn Fn(&TaskSpec) -> Result<Box<dyn PerfTask>, String> + Send + Sync>;

/// The tasks by name.
#[derive(Clone, Default)]
pub struct Registry {
    factories: BTreeMap<String, Factory>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn empty() -> Registry {
        Registry::default()
    }

    /// The built-in tasks: the control tasks (#114) and the report tasks
    /// (#116).
    #[must_use]
    pub fn builtin() -> Registry {
        let mut r = Registry::empty();
        crate::control::register(&mut r);
        crate::report::register(&mut r);
        crate::tasks::register(&mut r);
        crate::cache::register(&mut r);
        crate::micro::register(&mut r);
        crate::workloads::register(&mut r);
        r
    }

    /// Registers `factory` under `name`, replacing any task of that name.
    pub fn register(
        &mut self,
        name: &str,
        factory: impl Fn(&TaskSpec) -> Result<Box<dyn PerfTask>, String> + Send + Sync + 'static,
    ) {
        self.factories.insert(name.to_owned(), Arc::new(factory));
    }

    /// The task names, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.factories.keys().map(String::as_str).collect()
    }

    /// Makes the task of `spec`.
    ///
    /// # Errors
    ///
    /// An unknown name, or the factory's error, with the file line.
    pub fn make(&self, spec: &TaskSpec) -> Result<Box<dyn PerfTask>, String> {
        let f = self.factories.get(&spec.name).ok_or_else(|| {
            format!(
                "line {}: unknown task {:?}; known tasks: {}",
                spec.line,
                spec.name,
                self.names().join(", ")
            )
        })?;
        f(spec).map_err(|e| format!("line {}: {}: {e}", spec.line, spec.name))
    }
}

/// Fails for a task that takes no parameters but was given some (Lucene
/// `PerfTask.setParams`: "does not support command line parameters").
///
/// # Errors
///
/// When `spec` has parameters.
pub fn no_params(spec: &TaskSpec) -> Result<(), String> {
    match &spec.params {
        Some(p) => Err(format!("does not support parameters, got ({p})")),
        None => Ok(()),
    }
}
