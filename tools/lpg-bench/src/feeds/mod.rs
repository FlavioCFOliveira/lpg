//! Graph inputs (TS-30 Benchmark framework, Feeds; rmp #118), after Apache
//! Lucene's content sources, doc makers and query makers
//! (`lucene/benchmark/src/java/org/apache/lucene/benchmark/byTask/feeds/
//! ContentSource.java`, `DocMaker.java`, `QueryMaker.java`,
//! `NoMoreDataException.java` @ `3d903e3`, Apache-2.0) and luceneutil's
//! task files (`tasks/*.tasks`, `src/main/perf/LocalTaskSource.java`,
//! `src/main/perf/TaskParser.java` @ `0617f58`, Apache-2.0).
//!
//! * [`graph_source::GraphSource`]: the converted lpg CSV files of the
//!   sprint 9 dataset harness, found through the manifest the harness
//!   writes into `LPG_DATASETS_DIR/prepared/bench/` (rmp #118 DECISION);
//!   property `graph.source=<dataset>[:tier]`.
//! * [`synthetic`]: the seeded Zipf generator of lpg's `src/lab/
//!   generator.rs`, ported (`graph.source=synthetic`).
//! * [`subgraph`]: a seeded random-walk subgraph sample of a dataset
//!   (`graph.source=<dataset>:subgraph(n=…, seed=…)`, rmp #207), or the
//!   BFS-closed prefix of a Graphalytics graph
//!   (`graph.source=graphalytics:<graph>:prefix(n=…)`, rmp #211).
//! * [`scale`]: `graph.scale=dev|full`, the development subsets or the
//!   full data for every suite file (rmp #211).
//! * [`element_maker::ElementMaker`]: batches of nodes and edges for write
//!   tasks (`batch.size`), `source.forever`, the exhaustion signal
//!   ([`crate::task::TaskError::NoMoreData`]) and `ResetInputs`.
//! * [`query_maker::QueryMaker`]: `<name>.tasks` files in luceneutil's form.
//!
//! Sources read their files when a task's unmeasured `setup` asks for the
//! next batch or query, outside the measured interval (the role of
//! Lucene's `WriteLineDocTask`). No dataset content enters the repository:
//! task files hold templates only and parameter values stay in the cache.

pub mod element_maker;
pub mod graph_source;
pub mod query_maker;
pub mod scale;
pub mod subgraph;
pub mod synthetic;

use std::path::PathBuf;

use crate::run::PerfRunData;
use crate::task::TaskError;

/// The dataset cache: `LPG_DATASETS_DIR`, else `~/.cache/lpg/datasets`
/// (TS-30 Variables).
#[must_use]
pub fn datasets_dir() -> PathBuf {
    std::env::var_os("LPG_DATASETS_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/lpg/datasets")))
        .unwrap_or_else(|| PathBuf::from(".cache/lpg/datasets"))
}

/// The sources of a run, made on first use from the properties.
#[derive(Default)]
pub struct Sources {
    elements: Option<element_maker::ElementMaker>,
    /// The properties the element maker was made with ([`shape`]).
    elements_shape: String,
    queries: Option<query_maker::QueryMaker>,
}

/// The properties that shape the element feed, as they are now: a change
/// of any of them by round or by `SetProp` makes a new element maker
/// (rmp #207), as `BulkImport` reloads a by-round synthetic shape.
fn shape(run: &PerfRunData) -> String {
    let cfg = run.config();
    let mut s = String::new();
    // The source as the scale maps it: a change of `graph.scale` is a new
    // source.
    s.push_str(&format!("graph.source={:?}\n", scale::source(&cfg)));
    for k in [
        "batch.size",
        "source.forever",
        "synthetic.nodes",
        "synthetic.edges",
        "synthetic.types",
        "synthetic.skew",
        "synthetic.props",
        "tasks.static.seed",
    ] {
        s.push_str(k);
        s.push('=');
        s.push_str(cfg.get_str(k).unwrap_or("-"));
        s.push('\n');
    }
    // The size of a subgraph sample may come from a by-round property.
    if let Some(Ok(sp)) = scale::source(&cfg)
        .ok()
        .flatten()
        .as_deref()
        .and_then(subgraph::parse)
    {
        s.push_str(&format!("subgraph n={:?}\n", sp.n_in(&cfg, cfg.round())));
    }
    s
}

impl Sources {
    /// `ResetInputs`: every source made so far starts again.
    pub fn reset(&mut self) {
        if let Some(e) = &mut self.elements {
            e.reset();
        }
        if let Some(q) = &mut self.queries {
            q.reset();
        }
    }

    /// The element maker, made on first use (`graph.source`, `batch.size`,
    /// `source.forever`), and made again when one of the properties that
    /// shape it changed since (`shape`): the feed's shape can change by
    /// round. A new maker starts from the source's first element.
    ///
    /// # Errors
    ///
    /// A missing or invalid property, or a missing dataset (fatal: a
    /// missing input fails the run).
    pub fn elements(
        &mut self,
        run: &PerfRunData,
    ) -> Result<&mut element_maker::ElementMaker, TaskError> {
        let now = shape(run);
        if self.elements.is_none() || self.elements_shape != now {
            self.elements = Some(element_maker::ElementMaker::from_config(run)?);
            self.elements_shape = now;
        }
        Ok(self.elements.as_mut().expect("just made"))
    }

    /// The query maker, made on first use (`tasks.file` and the `tasks.*`
    /// properties).
    ///
    /// # Errors
    ///
    /// A missing or malformed task file or parameter source (fatal).
    pub fn queries(
        &mut self,
        run: &PerfRunData,
    ) -> Result<&mut query_maker::QueryMaker, TaskError> {
        if self.queries.is_none() {
            self.queries = Some(query_maker::QueryMaker::from_config(run)?);
        }
        Ok(self.queries.as_mut().expect("just made"))
    }
}

/// A required property, or a fatal error naming it.
pub(crate) fn required(run: &PerfRunData, name: &str) -> Result<String, TaskError> {
    run.config()
        .get_str(name)
        .map(str::to_owned)
        .ok_or_else(|| TaskError::Fatal(format!("the property {name} is required and not set")))
}

/// `graph.source` at the run's scale ([`scale`]), or a fatal error when it
/// is not set or `graph.scale` is invalid.
pub(crate) fn scaled_source(run: &PerfRunData) -> Result<String, TaskError> {
    scale::source(&run.config())
        .map_err(TaskError::Fatal)?
        .ok_or_else(|| {
            TaskError::Fatal("the property graph.source is required and not set".to_owned())
        })
}

/// A typed property with a default, or a fatal error.
pub(crate) fn prop<T: std::str::FromStr>(
    run: &PerfRunData,
    name: &str,
    default: T,
) -> Result<T, TaskError>
where
    T::Err: std::fmt::Display,
{
    run.config()
        .get(name, default)
        .map_err(|e| TaskError::Fatal(e.to_string()))
}
