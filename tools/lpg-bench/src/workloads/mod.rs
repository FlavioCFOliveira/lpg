//! The dataset tasks of the suites `algs/portal-base/`, `algs/ldbc-snb/`,
//! `algs/ldbc-bi/` and `algs/graphalytics/` (TS-30 Benchmark framework,
//! Suites; rmp #125, #126, #127, #515): the operations and result checks that need a dataset's own
//! rules, which the generic tasks of rmp #119 and #120 cannot express.
//!
//! * [`snb`]: `SnbValidate`, `SnbOp`, `SnbUpdate`: the LDBC SNB Interactive
//!   v1 operations as sprint 9 rmp #110 runs them (GQL translations, the
//!   validation file, the IC13 call, the update stages), ported from lpg's
//!   `src/test_support/datasets/ldbc_snb.rs`, which is `cfg(test)`.
//! * [`bi`]: `BiOp`, `BiPrecompute`, `BiDropPrecomputed`, `BiBatch`: the LDBC
//!   SNB Business Intelligence queries, precomputations and update batches
//!   that lpg's `src/suites/ldbc_bi/` checks against the reference.
//! * [`gql`]: no task: the results of the GQL suite (`algs/gql/`, rmp
//!   #598) computed from the synthetic graph without lpg.
//! * [`graphalytics`]: `GraphalyticsKernel`: the six kernels with the
//!   parameters of each graph's `.properties` file, checked vertex by
//!   vertex against the reference output by the Graphalytics rules, ported
//!   from lpg's `src/test_support/datasets/graphalytics.rs` (rmp #111).
//! * [`portal`]: `PortalBaseOracle`, `PortalBaseCoAward`: the figures of
//!   the rmp #109 oracle, read from the report its suite writes into the
//!   dataset cache, compared with GQL on the loaded graph.
//!
//! The datasets are found in `LPG_DATASETS_DIR` as the sprint 9 suites
//! leave them: the benchmark manifest (`prepared/bench/`, rmp #118), the
//! extracted archives (`prepared/extract/`) and the reports (`reports/`).
//! Nothing of a dataset enters the repository.

pub mod bi;
pub mod gql;
pub mod graphalytics;
pub mod portal;
pub mod snb;

use std::path::{Path, PathBuf};

use lpg::{Parameters, Session, Value};

use crate::feeds::graph_source::split_spec;
use crate::run::PerfRunData;
use crate::task::{Registry, TaskError};

/// Registers the dataset tasks.
pub fn register(r: &mut Registry) {
    snb::register(r);
    bi::register(r);
    graphalytics::register(r);
    portal::register(r);
}

/// A fatal error: a missing input or a wrong result.
pub(crate) fn fatal(text: impl Into<String>) -> TaskError {
    TaskError::Fatal(text.into())
}

/// The `(dataset, part)` of `graph.source`, which must name `dataset`.
///
/// # Errors
///
/// Fatal when the property is missing or names another dataset.
pub(crate) fn source_part(run: &PerfRunData, dataset: &str) -> Result<String, TaskError> {
    let spec = crate::feeds::scaled_source(run)?;
    if crate::feeds::subgraph::is_subgraph(&spec) {
        return Err(fatal(format!(
            "graph.source={spec}: this task reads the whole dataset {dataset} (its reference \
             outputs and parameters belong to it), not a subgraph sample"
        )));
    }
    let (d, p) = split_spec(&spec);
    if d != dataset {
        return Err(fatal(format!(
            "graph.source={spec}: this task reads the dataset {dataset}"
        )));
    }
    Ok(p.to_owned())
}

/// A session on the open database (`lpg-bench`'s principal).
///
/// # Errors
///
/// Fatal without an open database; the session's error otherwise.
pub(crate) fn session(run: &PerfRunData) -> Result<Session, TaskError> {
    let db = crate::tasks::database(run)?;
    run.block_on(async move { db.session(crate::tasks::OWNER, None, None).await })
        .map_err(|e| crate::tasks::lpg_err("open a session", &e))
}

/// The columns and every row of `gql` with `params` on `s`.
///
/// # Errors
///
/// The statement's error: 51N72 and 51N73 as refusals, others as failures.
pub(crate) fn rows(
    run: &PerfRunData,
    s: &Session,
    gql: &str,
    params: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), TaskError> {
    run.block_on(async {
        let mut st = s.execute(gql, params).await?;
        let cols = st.columns().to_vec();
        let mut out = Vec::new();
        while let Some(r) = st.next().await? {
            out.push(r);
        }
        Ok::<_, lpg::Error>((cols, out))
    })
    .map_err(|e| crate::tasks::lpg_err(&first_line(gql), &e))
}

/// The first line of a statement, for messages.
pub(crate) fn first_line(gql: &str) -> String {
    gql.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// The directories of the extracted archives in the dataset cache
/// (`prepared/extract/*`), sorted.
pub(crate) fn extract_dirs(datasets: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(datasets.join("prepared/extract"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The one path among `found` (sorted), or a fatal error naming `what`
/// and the command that prepares it.
pub(crate) fn exactly_one(
    found: Vec<PathBuf>,
    what: &str,
    prepare: &str,
) -> Result<PathBuf, TaskError> {
    match found.len() {
        1 => Ok(found.into_iter().next().expect("one")),
        0 => Err(fatal(format!(
            "{what} is not in the dataset cache; run `{prepare}`"
        ))),
        _ => Err(fatal(format!(
            "{what}: {} candidates in the dataset cache, expected one: {}",
            found.len(),
            found
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// An lpg string value.
pub(crate) fn text(s: &str) -> Value {
    Value::String(std::sync::Arc::from(s))
}

/// An lpg record value.
pub(crate) fn record(pairs: Vec<(&str, Value)>) -> Value {
    Value::Record(
        pairs
            .into_iter()
            .map(|(k, v)| (std::sync::Arc::from(k), v))
            .collect::<Vec<_>>()
            .into(),
    )
}

/// The integer of an lpg value: an `INT64`, or a `FLOAT64` with an
/// integral value below 2^53.
pub(crate) fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        #[allow(clippy::cast_possible_truncation)]
        Value::Float(x) if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 => Some(*x as i64),
        _ => None,
    }
}
