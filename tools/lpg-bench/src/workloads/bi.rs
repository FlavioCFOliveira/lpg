//! LDBC SNB Business Intelligence operations (TS-30 Benchmark framework,
//! Suites, `ldbc-bi/`; rmp #515).
//!
//! **Origin.** The GQL texts are the translations of lpg's
//! `src/suites/ldbc_bi/bi-<n>.gql` and the statements of the precomputations
//! and updates, in `algs/ldbc-bi/{bi,precompute,updates}.tasks`, which name
//! their source and licence (`ldbc/ldbc_snb_bi` @ `47dd38b`, Apache-2.0,
//! Copyright `[2020-]2026` Linked Data Benchmark Council). The readers of the
//! parameter and batch files are ported from lpg's
//! `src/suites/ldbc_bi/data.rs`, which is `cfg(test)`. That suite proves the
//! results against the reference; these tasks measure.
//!
//! **Tasks.**
//!
//! | Task | Measured work | Check | Records |
//! |---|---|---|---|
//! | `BiOp(variant)` | one query of `variant` (`1`, `2a`, `2b`, … `20b`) with official parameters | a checksum per variant, parameter row and data version, equal on every run; a query during which a write committed is not checked and is counted (`unchecked_reads`) | 1 |
//! | `BiOp(variant, explain)` | `Session::explain` of the query: parse, bind and plan only | the plan is produced | 1 |
//! | `BiPrecompute` | the auxiliary paths of BI19 and BI20, on a graph without them | every weight of BI20 fits its chain | elements created |
//! | `BiDropPrecomputed` | the removal of those paths: needed before `BiBatch` | no auxiliary node is left | elements deleted |
//! | `BiBatch(date)` | the batch of one day (`2012-11-29` …): inserted nodes and edges, then deleted nodes and edges, one transaction per statement of at most 1000 rows | every inserted node row creates one node; the edge rows without an endpoint are counted (`unmatched_rows`) | rows of the batch |
//!
//! `BiOp` records `empty_results`: 1 for a result without a row, so that a
//! figure never hides that a query found nothing.
//!
//! The reference counts the precomputation in the time of a batch
//! (`neo4j/benchmark.py`); so do `BiDropPrecomputed`, `BiBatch` and
//! `BiPrecompute` together.
//!
//! **Inputs.** `graph.source=snb-bi:monster` (SF1). The parameter files are
//! the directory the benchmark manifest names; the batches are read from the
//! extracted archive of the dataset cache, outside the measured interval.
//! Per variant, `tasks.per.category` rows of its first [`ROWS`] (the number a
//! run of the reference uses) are selected and ordered as `SnbOp` selects its
//! operations. The properties `bi.tasks.file`, `bi.precompute.file` and
//! `bi.updates.file` name other task files, relative to the algorithm file.
//!
//! BI15 has no task: lpg's GQL cannot express it (`bi-15.gql`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use lpg::{Counters, Parameters, Session, Value};
use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::snb::Gql;
use super::{exactly_one, extract_dirs, fatal, int_of, source_part, text};
use crate::digest::{RowDigest, orders_rows};
use crate::run::PerfRunData;
use crate::task::{
    CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskParams, TaskSpec, no_params,
};

/// The rows of a parameter file that a run of the reference executes
/// (`neo4j/queries.py`, `i == 30`).
const ROWS: usize = 30;

/// The rows of one statement of a batch.
const BATCH_ROWS: usize = 1000;

/// The persons of one statement of a precomputation.
const PERSONS: usize = 64;

/// The largest weight the chains of BI20 hold (`precompute.tasks`).
const MAX_WEIGHT_20: i64 = 31;

/// The variants of the queries: one parameter file each.
const VARIANTS: [&str; 26] = [
    "1", "2a", "2b", "3", "4", "5", "6", "7", "8a", "8b", "9", "10a", "10b", "11", "12", "13",
    "14a", "14b", "16a", "16b", "17", "18", "19a", "19b", "20a", "20b",
];

/// The category of a variant in `bi.tasks`: `10a` is `BI10`.
fn category(variant: &str) -> String {
    format!("BI{}", variant.trim_end_matches(['a', 'b']))
}

/// The task files and the properties that name others.
const FILES: [(&str, &str); 3] = [
    ("bi.tasks.file", "bi.tasks"),
    ("bi.precompute.file", "precompute.tasks"),
    ("bi.updates.file", "updates.tasks"),
];

/// The statements of the task file `FILES[file]`.
fn statements(run: &PerfRunData, file: usize) -> Result<Gql, TaskError> {
    let (property, default) = FILES[file];
    let config = run.config();
    let name = config.get_str(property).unwrap_or(default);
    Gql::read(&run.base_dir().join(name)).map_err(fatal)
}

/// The statements of these tasks for `run --check`.
fn check_items(files: &[usize]) -> Vec<CheckItem> {
    files
        .iter()
        .map(|i| CheckItem::TaskFile {
            property: FILES[*i].0,
            default: Some(FILES[*i].1),
            file: None,
            category: None,
            // The values are bound by these tasks, as the SNB tasks bind
            // theirs: the check names no property for them.
            params: TaskParams::Snb,
        })
        .collect()
}

// ---------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------

/// The type of a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ty {
    Int,
    Text,
    /// A list of texts, separated by `;`.
    Texts,
    /// A `ZONED DATETIME`.
    Datetime,
    Date,
}

/// The value of a field; an empty one is null.
fn value(ty: Ty, field: &str) -> Result<Value, String> {
    if field.is_empty() {
        return Ok(Value::Null);
    }
    let bad = |e: &dyn std::fmt::Display| format!("{field:?}: {e}");
    Ok(match ty {
        Ty::Int => Value::Int(field.parse::<i64>().map_err(|e| bad(&e))?),
        Ty::Text => text(field),
        Ty::Texts => Value::List(field.split(';').map(text).collect::<Vec<_>>().into()),
        Ty::Datetime => lpg::bench::values::zoned_datetime(
            field.parse::<jiff::Timestamp>().map_err(|e| bad(&e))?,
            jiff::tz::Offset::UTC,
        ),
        Ty::Date => Value::Date(field.parse::<jiff::civil::Date>().map_err(|e| bad(&e))?),
    })
}

/// The records of the `|`-delimited file at `path`, decompressed by
/// `gzip -dc` if its name ends in `.gz`.
fn records(path: &Path) -> Result<Vec<csv::StringRecord>, String> {
    let at = |e: String| format!("{}: {e}", path.display());
    let read = |input: Box<dyn Read>| -> Result<Vec<csv::StringRecord>, String> {
        csv::ReaderBuilder::new()
            .delimiter(b'|')
            .has_headers(false)
            .from_reader(input)
            .records()
            .collect::<Result<_, _>>()
            .map_err(|e| at(e.to_string()))
    };
    if path.extension().is_none_or(|e| e != "gz") {
        let file = std::fs::File::open(path).map_err(|e| at(e.to_string()))?;
        return read(Box::new(std::io::BufReader::new(file)));
    }
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| at(format!("run gzip: {e}")))?;
    let out = child
        .stdout
        .take()
        .ok_or_else(|| at("gzip stdout".to_owned()))?;
    let rows = read(Box::new(out));
    let status = child.wait().map_err(|e| at(format!("gzip: {e}")))?;
    let rows = rows?;
    if status.success() {
        Ok(rows)
    } else {
        Err(at(format!("gzip -dc: {status}")))
    }
}

/// The parameters of each row of a parameter file, whose header gives
/// `name:TYPE` per column; a `DATE` is a midnight in UTC, as the reference
/// passes it (`neo4j/queries.py`).
fn parameter_rows(rows: &[csv::StringRecord]) -> Result<Vec<Parameters>, String> {
    let (header, rows) = rows.split_first().ok_or("no header")?;
    let columns: Vec<(&str, &str)> = header
        .iter()
        .map(|h| h.split_once(':').ok_or_else(|| format!("header {h:?}")))
        .collect::<Result<_, _>>()?;
    rows.iter()
        .map(|r| {
            columns
                .iter()
                .zip(r)
                .map(|((name, ty), f)| {
                    let v = match *ty {
                        "ID" | "INT" | "INT32" | "INT64" => value(Ty::Int, f)?,
                        "STRING" => text(f),
                        "STRING[]" => value(Ty::Texts, f)?,
                        "DATE" => value(Ty::Datetime, &format!("{f}T00:00:00+00:00"))?,
                        "DATETIME" => value(Ty::Datetime, f)?,
                        other => return Err(format!("parameter type {other:?}")),
                    };
                    Ok(((*name).to_owned(), v))
                })
                .collect()
        })
        .collect()
}

/// The parameter file of `variant`: in the directory the manifest names.
fn parameter_file(run: &PerfRunData, variant: &str) -> Result<PathBuf, TaskError> {
    let part = source_part(run, "snb-bi")?;
    let spec = format!("snb-bi:{part}");
    let manifest = crate::feeds::graph_source::GraphSource::open(run.datasets_dir(), &spec)?;
    let dir = manifest
        .params
        .ok_or_else(|| fatal(format!("{spec}: the manifest names no parameter directory")))?;
    Ok(dir.join(format!("bi-{variant}.csv")))
}

/// The directory of the extracted archive that holds `inserts` and
/// `deletes`: five levels below its extraction
/// (`<archive>/graphs/csv/bi/composite-projected-fk`).
fn batch_root(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let part = source_part(run, "snb-bi")?;
    let mut level = extract_dirs(run.datasets_dir());
    let mut found = Vec::new();
    for _ in 0..=5 {
        let mut next = Vec::new();
        for d in level {
            if d.join("inserts/dynamic").is_dir() && d.join("deletes/dynamic").is_dir() {
                found.push(d);
            } else if let Ok(entries) = std::fs::read_dir(&d) {
                next.extend(
                    entries
                        .filter_map(Result::ok)
                        .map(|e| e.path())
                        .filter(|p| p.is_dir()),
                );
            }
        }
        level = next;
    }
    found.sort();
    exactly_one(
        found,
        "the update batches of LDBC SNB BI (inserts/ and deletes/)",
        &crate::feeds::graph_source::prepare_command("snb-bi", &part),
    )
}

/// The columns of the insert files of a node; the first is `creationDate`.
const NODES: [(&str, &[(&str, Ty)]); 4] = [
    (
        "Comment",
        &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("content", Ty::Text),
            ("length", Ty::Int),
        ],
    ),
    (
        "Forum",
        &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("title", Ty::Text),
        ],
    ),
    (
        "Person",
        &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("firstName", Ty::Text),
            ("lastName", Ty::Text),
            ("gender", Ty::Text),
            ("birthday", Ty::Date),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("speaks", Ty::Texts),
            ("email", Ty::Texts),
        ],
    ),
    (
        "Post",
        &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("imageFile", Ty::Text),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("language", Ty::Text),
            ("content", Ty::Text),
            ("length", Ty::Int),
        ],
    ),
];

/// The columns of a statement's rows by its category in `updates.tasks`; a
/// column without a name is not used.
fn columns(category: &str) -> Vec<(&'static str, Ty)> {
    if let Some(entity) = category.strip_prefix("DEL_") {
        return if entity.starts_with("Person_knows")
            || entity.starts_with("Person_likes")
            || entity.starts_with("Forum_has")
        {
            vec![("", Ty::Text), ("startId", Ty::Int), ("endId", Ty::Int)]
        } else {
            vec![("", Ty::Text), ("id", Ty::Int)]
        };
    }
    let entity = category.strip_prefix("INS_").unwrap_or(category);
    if let Some((_, c)) = NODES.iter().find(|(n, _)| *n == entity) {
        return c.to_vec();
    }
    let mut c = vec![
        ("creationDate", Ty::Datetime),
        ("startId", Ty::Int),
        ("endId", Ty::Int),
    ];
    match entity {
        "Person_studyAt_University" => c.push(("classYear", Ty::Int)),
        "Person_workAt_Company" => c.push(("workFrom", Ty::Int)),
        _ => {}
    }
    c
}

/// The records of `rows` with the fields of `columns`.
fn batch_rows(rows: &[csv::StringRecord], columns: &[(&str, Ty)]) -> Result<Vec<Value>, String> {
    rows.iter()
        .map(|r| {
            if r.len() < columns.len() {
                return Err(format!("{} fields, expected {}", r.len(), columns.len()));
            }
            let mut fields: Vec<(Arc<str>, Value)> = Vec::with_capacity(columns.len());
            for ((name, ty), f) in columns.iter().zip(r) {
                if !name.is_empty() {
                    fields.push((Arc::from(*name), value(*ty, f)?));
                }
            }
            Ok(Value::Record(fields.into()))
        })
        .collect()
}

/// The sorted CSV files of `entity` in the batch of `date`.
fn batch_files(root: &Path, kind: &str, entity: &str, date: &str) -> Vec<PathBuf> {
    let dir = root.join(format!("{kind}/dynamic/{entity}/batch_id={date}"));
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.ends_with(".csv") || n.ends_with(".csv.gz")
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

// ---------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------

/// The counters of the write `gql` with one list parameter.
fn write(
    run: &PerfRunData,
    s: &Session,
    category: &str,
    gql: &str,
    name: &str,
    items: &[Value],
) -> Result<Counters, TaskError> {
    let params = Parameters::from([(name.to_owned(), Value::List(items.into()))]);
    run.block_on(async {
        let mut st = s.execute(gql, params).await?;
        while st.next().await?.is_some() {}
        Ok::<_, lpg::Error>(st.summary().map(|s| s.counters).unwrap_or_default())
    })
    .map_err(|e| crate::tasks::lpg_err(category, &e))
}

/// The elements a statement created and deleted.
fn elements(c: Counters) -> u64 {
    c.nodes_created + c.edges_created + c.nodes_deleted + c.edges_deleted
}

/// The integer that `gql` returns; `None` for null or no row.
fn one_int(run: &PerfRunData, s: &Session, gql: &str) -> Result<Option<i64>, TaskError> {
    let (_, rows) = super::rows(run, s, gql, Parameters::new())?;
    Ok(rows.first().and_then(|r| r.first()).and_then(int_of))
}

/// The selected parameter rows of one `BiOp` and its position.
struct OpState {
    gql: String,
    rows: Vec<(usize, Parameters)>,
    order: Vec<usize>,
    pos: usize,
    forever: bool,
}

/// `BiOp(variant[, explain])` (module documentation).
struct BiOp {
    variant: &'static str,
    explain: bool,
    state: Option<OpState>,
    /// The session, parameter row and parameters of the next run.
    next: Option<(Session, usize, Parameters)>,
}

impl BiOp {
    fn state(&mut self, ctx: &TaskCtx<'_>) -> Result<&mut OpState, TaskError> {
        if self.state.is_none() {
            let run = ctx.run;
            let gql = statements(run, 0)?.get(&category(self.variant))?.to_owned();
            let path = parameter_file(run, self.variant)?;
            let all = records(&path)
                .and_then(|r| parameter_rows(&r).map_err(|e| format!("{}: {e}", path.display())))
                .map_err(fatal)?;
            if all.is_empty() {
                return Err(fatal(format!("{}: no row", path.display())));
            }
            let config = run.config();
            let per: usize = config
                .get("tasks.per.category", 1usize)
                .map_err(|e| fatal(e.to_string()))?;
            let repeat: u64 = config
                .get("task.repeat.count", 20u64)
                .map_err(|e| fatal(e.to_string()))?;
            let forever: bool = config
                .get("source.forever", true)
                .map_err(|e| fatal(e.to_string()))?;
            let static_seed = match config.get_str("tasks.static.seed") {
                Some(s) => crate::seeds::parse_seed(s)
                    .map_err(|e| fatal(format!("tasks.static.seed: {e}")))?,
                None => crate::seeds::stream_seed(run.seed(), "ldbc-bi/static"),
            };
            let mut rows: Vec<(usize, Parameters)> =
                all.into_iter().take(ROWS).enumerate().collect();
            rows.shuffle(&mut ChaCha8Rng::seed_from_u64(crate::seeds::stream_seed(
                static_seed,
                self.variant,
            )));
            rows.truncate(per.max(1));
            let run_seed = crate::seeds::stream_seed(
                run.seed(),
                &format!("ldbc-bi/run/{}/{}", self.variant, ctx.thread),
            );
            let order = crate::feeds::query_maker::order(rows.len(), repeat, run_seed);
            self.state = Some(OpState {
                gql,
                rows,
                order,
                pos: 0,
                forever,
            });
        }
        Ok(self.state.as_mut().expect("just made"))
    }
}

impl PerfTask for BiOp {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let variant = self.variant;
        let st = self.state(ctx)?;
        if st.pos >= st.order.len() {
            if !st.forever || st.order.is_empty() {
                return Err(TaskError::NoMoreData);
            }
            st.pos = 0;
        }
        let (row, params) = st.rows[st.order[st.pos]].clone();
        st.pos += 1;
        let s = super::session(ctx.run)?;
        ctx.set_label(&format!("BI{variant}"), &format!("BI{variant} row {row}"));
        self.next = Some((s, row, params));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (s, row, params) = self
            .next
            .take()
            .ok_or_else(|| fatal("BiOp: no query prepared"))?;
        let run = ctx.run;
        let gql = &self.state.as_ref().expect("set in setup").gql;
        let what = format!("BI{} row {row}", self.variant);
        if self.explain {
            run.block_on(async { s.explain(gql, params).await })
                .map_err(|e| crate::tasks::lpg_err(&what, &e))?;
            return Ok(1);
        }
        let v0 = run.ext().data_version();
        let (_, rows) = super::rows(run, &s, gql, params)?;
        crate::ext::record(ctx, "empty_results", f64::from(u8::from(rows.is_empty())));
        if run.ext().stable_since(v0) {
            let mut d = RowDigest::new(orders_rows(gql));
            for r in &rows {
                d.add(r);
            }
            ctx.check(&format!("ldbc-bi:{what} | data v{v0}"), &d.finish())?;
            run.ext().count_read("BiOp", crate::ext::ReadCheck::Checked);
        } else {
            crate::ext::record(ctx, "unchecked_reads", 1.0);
            run.ext()
                .count_read("BiOp", crate::ext::ReadCheck::SkippedWrite);
        }
        Ok(1)
    }

    fn tear_down(&mut self, _ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.next = None;
        Ok(())
    }

    fn check_items(&self) -> Vec<CheckItem> {
        check_items(&[0])
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BiOp {
            variant: self.variant,
            explain: self.explain,
            state: None,
            next: None,
        })
    }
}

/// The categories of `precompute.tasks` that build the paths, in order.
const BUILD: [&str; 6] = [
    "PRE19_NODES",
    "PRE19_CHAINS",
    "PRE19_EDGES",
    "PRE20_NODES",
    "PRE20_CHAINS",
    "PRE20_EDGES",
];

/// The categories of `precompute.tasks` that remove the paths, in order.
const DROP: [&str; 4] = [
    "PRE19_DROP_CHAINS",
    "PRE19_DROP_EDGES",
    "PRE20_DROP_CHAINS",
    "PRE20_DROP_EDGES",
];

/// `BiPrecompute` and `BiDropPrecomputed` (module documentation).
struct BiPaths {
    build: bool,
    next: Option<(Session, Gql)>,
}

impl PerfTask for BiPaths {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.next = Some((super::session(ctx.run)?, statements(ctx.run, 1)?));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (s, gql) = self
            .next
            .take()
            .ok_or_else(|| fatal("BiPrecompute: not prepared"))?;
        let run = ctx.run;
        let _write = run.ext().write_guard();
        if self.build
            && let Some(w) = one_int(run, &s, gql.get("PRE20_MAX")?)?
            && w > MAX_WEIGHT_20
        {
            return Err(fatal(format!(
                "BI20: a weight of {w} is above the {MAX_WEIGHT_20} the chains hold"
            )));
        }
        let (_, persons) = super::rows(run, &s, gql.get("PRE_PERSONS")?, Parameters::new())?;
        let persons: Vec<Value> = persons.into_iter().flatten().collect();
        let mut done = 0;
        let categories: &[&str] = if self.build { &BUILD } else { &DROP };
        for category in categories {
            let text = gql.get(category)?;
            for ids in persons.chunks(PERSONS) {
                done += elements(write(run, &s, category, text, "personIds", ids)?);
            }
        }
        if !self.build {
            let left = "MATCH (n:Bi19Step|Bi20Step) RETURN COUNT(n) AS n";
            let left = one_int(run, &s, left)?;
            if left != Some(0) {
                return Err(fatal(format!(
                    "WRONG RESULT: BiDropPrecomputed left {left:?} auxiliary nodes"
                )));
            }
        }
        Ok(done)
    }

    fn check_items(&self) -> Vec<CheckItem> {
        check_items(&[1])
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BiPaths {
            build: self.build,
            next: None,
        })
    }
}

/// One statement of a batch: its category, its text and its rows.
struct BatchStep {
    category: String,
    gql: String,
    rows: Vec<Value>,
}

/// `BiBatch(date)` (module documentation).
struct BiBatch {
    date: String,
    next: Option<(Session, Vec<BatchStep>)>,
}

impl BiBatch {
    /// The steps of the batch, in the order of `updates.tasks`, which is the
    /// order of the reference.
    fn steps(&self, run: &PerfRunData) -> Result<Vec<BatchStep>, TaskError> {
        let gql = statements(run, 2)?;
        let root = batch_root(run)?;
        let mut out = Vec::new();
        for category in ORDER {
            let (kind, entity) = match category.split_once('_') {
                Some(("INS", e)) => ("inserts", e),
                Some((_, "Person_messages" | "Person_forums")) => ("deletes", "Person"),
                Some((_, e)) => ("deletes", e),
                None => return Err(fatal(format!("{category}: not an update"))),
            };
            for path in batch_files(&root, kind, entity, &self.date) {
                let rows = records(&path)
                    .and_then(|r| batch_rows(&r, &columns(category)))
                    .map_err(|e| fatal(format!("{}: {e}", path.display())))?;
                if !rows.is_empty() {
                    out.push(BatchStep {
                        category: category.to_owned(),
                        gql: gql.get(category)?.to_owned(),
                        rows,
                    });
                }
            }
        }
        if out.is_empty() {
            return Err(fatal(format!(
                "BiBatch({}): no file in {}",
                self.date,
                root.display()
            )));
        }
        Ok(out)
    }
}

/// The categories of `updates.tasks` in the order of the reference
/// (`neo4j/benchmark.py`). The three statements of a deleted person each run
/// for the whole file.
const ORDER: [&str; 33] = [
    "INS_Comment",
    "INS_Forum",
    "INS_Person",
    "INS_Post",
    "INS_Comment_hasCreator_Person",
    "INS_Comment_hasTag_Tag",
    "INS_Comment_isLocatedIn_Country",
    "INS_Comment_replyOf_Comment",
    "INS_Comment_replyOf_Post",
    "INS_Forum_containerOf_Post",
    "INS_Forum_hasMember_Person",
    "INS_Forum_hasModerator_Person",
    "INS_Forum_hasTag_Tag",
    "INS_Person_hasInterest_Tag",
    "INS_Person_isLocatedIn_City",
    "INS_Person_knows_Person",
    "INS_Person_likes_Comment",
    "INS_Person_likes_Post",
    "INS_Person_studyAt_University",
    "INS_Person_workAt_Company",
    "INS_Post_hasCreator_Person",
    "INS_Post_hasTag_Tag",
    "INS_Post_isLocatedIn_Country",
    "DEL_Comment",
    "DEL_Post",
    "DEL_Forum",
    "DEL_Person_messages",
    "DEL_Person_forums",
    "DEL_Person",
    "DEL_Forum_hasMember_Person",
    "DEL_Person_knows_Person",
    "DEL_Person_likes_Comment",
    "DEL_Person_likes_Post",
];

impl PerfTask for BiBatch {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let steps = self.steps(ctx.run)?;
        self.next = Some((super::session(ctx.run)?, steps));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (s, steps) = self
            .next
            .take()
            .ok_or_else(|| fatal("BiBatch: no batch prepared"))?;
        let run = ctx.run;
        let _write = run.ext().write_guard();
        let mut done = 0;
        let mut unmatched = 0u64;
        for step in &steps {
            for rows in step.rows.chunks(BATCH_ROWS) {
                let c = write(run, &s, &step.category, &step.gql, "rows", rows)?;
                let n = rows.len() as u64;
                if step.category.starts_with("INS_") {
                    let created = c.nodes_created + c.edges_created;
                    let node = NODES.iter().any(|(e, _)| step.category[4..] == **e);
                    if created > n || (node && created < n) {
                        return Err(fatal(format!(
                            "WRONG RESULT: {} of {}: {n} rows created {} nodes and {} edges",
                            step.category, self.date, c.nodes_created, c.edges_created
                        )));
                    }
                    unmatched += n - created;
                }
                // The other two statements of a deleted person read the same
                // rows.
                if !matches!(
                    step.category.as_str(),
                    "DEL_Person_messages" | "DEL_Person_forums"
                ) {
                    done += n;
                }
            }
        }
        crate::ext::record(ctx, "unmatched_rows", unmatched as f64);
        Ok(done)
    }

    fn tear_down(&mut self, _ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.next = None;
        Ok(())
    }

    fn check_items(&self) -> Vec<CheckItem> {
        check_items(&[2])
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BiBatch {
            date: self.date.clone(),
            next: None,
        })
    }
}

/// Registers `BiOp`, `BiPrecompute`, `BiDropPrecomputed` and `BiBatch`.
pub fn register(r: &mut Registry) {
    r.register("BiOp", |s: &TaskSpec| {
        let p = s
            .params
            .as_deref()
            .ok_or("BiOp needs (variant[, explain])")?;
        let mut parts = p.split(',').map(str::trim);
        let name = parts.next().unwrap_or("");
        let variant = VARIANTS
            .iter()
            .copied()
            .find(|v| *v == name)
            .ok_or_else(|| {
                format!(
                    "BiOp({name}): not a variant ({}); BI15 is not expressible in lpg's GQL",
                    VARIANTS.join(", ")
                )
            })?;
        let mut explain = false;
        for flag in parts {
            match flag {
                "explain" => explain = true,
                o => return Err(format!("BiOp: unknown flag {o:?} (explain)")),
            }
        }
        Ok(Box::new(BiOp {
            variant,
            explain,
            state: None,
            next: None,
        }) as Box<dyn PerfTask>)
    });
    r.register("BiPrecompute", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(BiPaths {
            build: true,
            next: None,
        }) as Box<dyn PerfTask>)
    });
    r.register("BiDropPrecomputed", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(BiPaths {
            build: false,
            next: None,
        }) as Box<dyn PerfTask>)
    });
    r.register("BiBatch", |s: &TaskSpec| {
        let date = s
            .params
            .as_deref()
            .ok_or("BiBatch needs (date): yyyy-mm-dd")?
            .trim();
        date.parse::<jiff::civil::Date>()
            .map_err(|e| format!("BiBatch({date}): {e}"))?;
        Ok(Box::new(BiBatch {
            date: date.to_owned(),
            next: None,
        }) as Box<dyn PerfTask>)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks(file: &str) -> Gql {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("algs/ldbc-bi");
        Gql::read(&dir.join(file)).unwrap()
    }

    #[test]
    fn every_category_the_tasks_run_has_a_statement() {
        let bi = tasks("bi.tasks");
        for v in VARIANTS {
            bi.get(&category(v)).unwrap();
        }
        let pre = tasks("precompute.tasks");
        for c in BUILD.iter().chain(&DROP) {
            assert!(pre.get(c).unwrap().contains("$personIds"), "{c}");
        }
        let updates = tasks("updates.tasks");
        for c in ORDER {
            let gql = updates.get(c).unwrap();
            for (name, _) in columns(c).iter().filter(|(n, _)| !n.is_empty()) {
                assert!(
                    gql.contains(&format!("r.{name}")),
                    "{c} does not use {name}"
                );
            }
        }
    }

    #[test]
    fn parameter_and_batch_rows_are_typed() {
        let row = |f: &[&str]| csv::StringRecord::from(f.to_vec());
        let p = parameter_rows(&[
            row(&[
                "personId:ID",
                "date:DATE",
                "languages:STRING[]",
                "tag:STRING",
            ]),
            row(&["7", "2012-11-29", "en;pt", "51"]),
        ])
        .unwrap();
        assert_eq!(p[0]["personId"], Value::Int(7));
        assert_eq!(
            p[0]["date"],
            value(Ty::Datetime, "2012-11-29T00:00:00.000+00:00").unwrap()
        );
        assert_eq!(
            p[0]["languages"],
            Value::List(vec![text("en"), text("pt")].into())
        );
        assert_eq!(p[0]["tag"], text("51"));
        let d = "2012-11-29T00:00:00.000+00:00";
        let r = batch_rows(
            &[row(&[d, "1", "2", "2009"])],
            &columns("INS_Person_workAt_Company"),
        );
        let Value::Record(fields) = &r.unwrap()[0] else {
            panic!("not a record");
        };
        assert_eq!(&*fields[3].0, "workFrom");
        assert_eq!(fields[3].1, Value::Int(2009));
        let r = batch_rows(&[row(&[d, "1", "2"])], &columns("DEL_Person_likes_Post")).unwrap();
        assert_eq!(
            r[0],
            super::super::record(vec![("startId", Value::Int(1)), ("endId", Value::Int(2))])
        );
        assert!(batch_rows(&[row(&[d])], &columns("DEL_Post")).is_err());
    }
}
