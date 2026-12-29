//! `lpg-bench run --check <file.alg>`: parses an algorithm file, resolves
//! every task name and its parameters, and sends every GQL text the file
//! can execute through lpg's `EXPLAIN`, without running the file (rmp
//! #124 to #127). It needs no `LPG_BENCH_WORK_DIR` and reads no dataset.
//!
//! Checked without lpg: the properties header, the algorithm grammar
//! (TS-30 Algorithm files), each task's name against the registry and its
//! parameters against its factory (as `exec::build` does, but every
//! problem is listed, not only the first; the parameter `timeout=` of any
//! task is checked as the executor reads it), `: Ns` on a parallel
//! sequence, and every task file a property or a task names
//! (luceneutil's `Category: <GQL>` form).
//!
//! Checked by lpg, on a temporary empty database in
//! `/tmp/lpgram/check-<pid>-<n>` (deleted after the check), each
//! statement once ([`CheckItem`]):
//!
//! * every entry, and every reference statement (`# same as:`), of every
//!   task file the run reads (`tasks.file`,
//!   `snb.tasks.file`, default `snb.tasks` for the SNB tasks, `GqlWrite`'s
//!   `file=`), its `$name` placeholders bound to typed dummy values
//!   ([`dummy`]), also for `GqlWrite`, which binds none: that is reported
//!   as a missing parameter source (below), not as lpg's unbound
//!   parameter;
//!   A catalog statement (`CREATE`, `DROP`) is then run, so that the
//!   statements after it, in the order of the algorithm, find what it made;
//! * every `tasks.sample.<Category>` query; a sample that is the
//!   parameter source of a category with placeholders is executed, and
//!   its result columns are checked against the placeholders;
//! * the statements of the tasks: `GqlWrite(gql=…)`, each `gql:` value of
//!   an algorithm task, a primitive's start sample and statement;
//! * each algorithm task's call: its parameters are built as its `setup`
//!   builds them (`gql:` values run on the empty database), then the
//!   routine's projection step alone runs on the empty graph
//!   (`lpg_bench.algo_phases` with no computation), which checks the
//!   routine, its parameter names and its configuration; a function
//!   routine (no projection) is called. The labels, edge types and
//!   properties it names are first registered in the empty database
//!   ([`hold_names`]): whether the data holds them is not checked. A call
//!   with a `gql:` value that
//!   returns no row on an empty database is listed as not checkable.
//!
//! Parameter sources: every `$name` placeholder of a task-file entry a run
//! executes must have the source the run takes it from
//! ([`TaskParams`]): for a `QueryMaker` task, `tasks.params.<Category>`
//! (its keys are in the dataset cache, not checked, listed as not
//! checkable) or a `tasks.sample.<Category>` that returns a column of that
//! name, not both (`QueryMaker::from_config`), or else the default sample
//! `tasks.sample`; for an SNB task, a parameter `snb::category_params`
//! gives the category; a `GqlWrite`
//! category runs with no parameters, so it has none. A missing source is
//! a problem naming the file, line, category and placeholder.
//!
//! `EXPLAIN` parses, binds and plans (lpg `query::exec::prepare`): the
//! binder does not read parameter values and the planner uses them for
//! its estimates only (lpg `src/query/plan/mod.rs`, `Planner::known`), so
//! the dummy values cannot change the outcome. lpg binds labels, types
//! and property names of the default graph `/public/lpg` (an open graph)
//! without the data, so no statement of a task file needs the data to be
//! checked. Not checked: what a statement returns or how long it runs,
//! the GQL that lpg-bench's own code builds from the data (the SNB oracle,
//! the Portal BASE oracle, `GraphalyticsKernel`'s calls, which is listed
//! as not checkable), and the datasets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lpg::{Parameters, Value};

use crate::alg::{self, Node, Repeat};
use crate::config::Config;
use crate::feeds::query_maker::{COMPUTED, Entry, parse_tasks, placeholders};
use crate::task::{CheckItem, Registry, TaskError, TaskParams, TaskSpec};
use crate::tasks::algo::{call_parameters, gql_query, phases_procedure, register_procs};

/// The directory of the check databases (the project's RAM-backed graph
/// data location).
pub const CHECK_ROOT: &str = "/tmp/lpgram";

/// The outcome of a check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Every problem, with its line where it has one.
    pub problems: Vec<String>,
    /// The task names the file uses, sorted.
    pub tasks: BTreeSet<String>,
    /// The task names the registry does not know, sorted.
    pub unknown: BTreeSet<String>,
    /// The statements lpg accepted.
    pub checked: usize,
    /// The statements that cannot be checked without the data, each with
    /// its origin and the reason.
    pub not_checkable: Vec<String>,
}

impl CheckReport {
    /// Whether the file has no problem.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// A statement to send to lpg.
enum Job {
    Explain {
        origin: String,
        text: String,
        params: Parameters,
    },
    Algorithm {
        origin: String,
        routine: String,
        function: bool,
        config: Vec<(String, String)>,
        args: Vec<(String, String)>,
    },
    /// A `tasks.sample.<Category>` query that is the parameter source of
    /// placeholders: executed on the empty database, its columns must
    /// name every placeholder.
    Sample {
        origin: String,
        text: String,
        /// The origin of each entry and the placeholder it needs.
        needs: Vec<(String, String)>,
    },
}

/// The parameter-source checks done so far (module documentation).
struct Sources<'a> {
    /// The properties of the run.
    config: &'a Config,
    /// The entries checked, per kind of source.
    entries: BTreeSet<(PathBuf, usize, TaskParams)>,
    /// The `QueryMaker` categories whose properties were checked.
    categories: BTreeSet<String>,
    /// Per category, the entries (origin) and the placeholders its
    /// `tasks.sample.<Category>` must return; those of `tasks.sample`
    /// under the empty category.
    needs: BTreeMap<String, Vec<(String, String)>>,
}

impl Sources<'_> {
    /// Checks the parameter source of every placeholder of the `entries`
    /// of `path` (of `category`, or all) that the task at `origin` runs
    /// with `params`.
    fn check(
        &mut self,
        path: &Path,
        entries: &[Entry],
        category: Option<&str>,
        params: TaskParams,
        origin: &str,
        r: &mut CheckReport,
    ) {
        for e in entries {
            if category.is_some_and(|c| c != e.category)
                || !self.entries.insert((path.to_path_buf(), e.line, params))
            {
                continue;
            }
            let at = format!("{} line {}: {}", path.display(), e.line, e.category);
            let mut names = placeholders(&e.gql);
            for n in e.same_as.iter().flat_map(|g| placeholders(g)) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            if e.expected.as_deref() == Some(COMPUTED)
                && !crate::workloads::gql::computes(&e.category)
            {
                r.problems
                    .push(format!("{at}: no computed result has this name"));
            }
            let missing =
                |p: &str, why: &str| format!("{at}: ${p} has no parameter source ({why})");
            match params {
                TaskParams::Unbound => {
                    for p in &names {
                        r.problems.push(missing(
                            p,
                            &format!("{origin} runs the statement with no parameters"),
                        ));
                    }
                }
                TaskParams::Snb => {
                    let Some(known) = crate::workloads::snb::category_params(&e.category) else {
                        // No SNB task runs a category without an operation type.
                        continue;
                    };
                    for p in names.iter().filter(|p| !known.contains(&p.as_str())) {
                        r.problems.push(missing(
                            p,
                            &format!(
                                "the SNB parameters of {} are {}",
                                e.category,
                                known.join(", ")
                            ),
                        ));
                    }
                }
                TaskParams::QueryMaker => {
                    let params_key = format!("tasks.params.{}", e.category);
                    let sample_key = format!("tasks.sample.{}", e.category);
                    let first = self.categories.insert(e.category.clone());
                    match (
                        self.config.get_str(&params_key),
                        self.config.get_str(&sample_key),
                    ) {
                        (Some(_), Some(_)) => {
                            if first {
                                r.problems.push(format!(
                                    "{at}: set only one of {params_key} and {sample_key}"
                                ));
                            }
                        }
                        (Some(f), None) => {
                            if first && !names.is_empty() {
                                r.not_checkable.push(format!(
                                    "{at}: the keys of {params_key} ({f}, in the dataset cache)"
                                ));
                            }
                        }
                        (None, Some(_)) => {
                            let needs = self.needs.entry(e.category.clone()).or_default();
                            needs.extend(names.iter().map(|p| (at.clone(), p.clone())));
                        }
                        (None, None) if self.config.get_str("tasks.sample").is_some() => {
                            let needs = self.needs.entry(String::new()).or_default();
                            needs.extend(names.iter().map(|p| (at.clone(), p.clone())));
                        }
                        (None, None) => {
                            for p in &names {
                                r.problems
                                    .push(missing(p, &format!("set {params_key} or {sample_key}")));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A typed dummy value for the placeholder `$name`: an integer for an
/// identifier, a date (SNB dates are epoch milliseconds), a count or a
/// limit; a list of integers for `…Ids`; else a string. lpg's binder does
/// not read parameter values (module documentation), so the type cannot
/// change the check's outcome.
#[must_use]
pub fn dummy(name: &str) -> Value {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with("ids") {
        return Value::List(Arc::from(vec![Value::Int(0)]));
    }
    let int = [
        "id", "date", "year", "month", "day", "count", "limit", "hops",
    ];
    if int.iter().any(|w| lower.ends_with(w)) {
        Value::Int(0)
    } else {
        Value::string("")
    }
}

/// The parameters of `gql`: every placeholder bound to its dummy value
/// with `bind`, else none.
fn params_for(gql: &str, bind: bool) -> Parameters {
    if !bind {
        return Parameters::new();
    }
    placeholders(gql)
        .into_iter()
        .map(|n| {
            let v = dummy(&n);
            (n, v)
        })
        .collect()
}

/// Checks the text of an algorithm file with `--set` overrides; task files
/// are read relative to `base_dir`.
#[must_use]
pub fn check_text(
    text: &str,
    overrides: &[(String, String)],
    registry: &Registry,
    base_dir: &Path,
) -> CheckReport {
    let mut r = CheckReport::default();
    let config = match Config::parse(text, overrides) {
        Ok(c) => c,
        Err(e) => {
            r.problems.push(format!("properties: {e}"));
            return r;
        }
    };
    let mut files = TaskFiles::default();
    let mut jobs = Vec::new();
    let mut seen = BTreeSet::new();
    for key in ["tasks.file", "snb.tasks.file", "bolt.tasks.file"] {
        if let Some(f) = config.get_str(key) {
            let path = base_dir.join(f);
            if let Some(entries) = files.load(&path, key, &mut r) {
                entry_jobs(&path, entries, None, &mut seen, &mut jobs);
            }
        }
    }
    let tree = match alg::parse(config.algorithm(), config.algorithm_line()) {
        Ok(t) => t,
        Err(e) => {
            r.problems.push(format!("algorithm: {e}"));
            return r;
        }
    };
    let names: BTreeSet<&str> = registry.names().into_iter().collect();
    let mut items = Vec::new();
    walk(&tree, registry, &names, &mut r, &mut items);
    let mut sources = Sources {
        config: &config,
        entries: BTreeSet::new(),
        categories: BTreeSet::new(),
        needs: BTreeMap::new(),
    };
    for (line, task, item) in items {
        let origin = format!("line {line}: {task}");
        match item {
            CheckItem::Gql { what, text, bind } => {
                if seen.insert((PathBuf::new(), line, text.clone())) {
                    jobs.push(Job::Explain {
                        origin: format!("{origin} {what}"),
                        params: params_for(&text, bind),
                        text,
                    });
                }
            }
            CheckItem::TaskFile {
                property,
                default,
                file,
                category,
                params,
            } => {
                let Some(f) = file
                    .or_else(|| config.get_str(property).map(str::to_owned))
                    .or_else(|| default.map(str::to_owned))
                else {
                    r.problems
                        .push(format!("{origin}: needs the property {property}"));
                    continue;
                };
                let path = base_dir.join(f);
                if let Some(entries) = files.load(&path, property, &mut r) {
                    if let Some(c) = &category
                        && !entries.iter().any(|e| e.category == *c)
                    {
                        r.problems
                            .push(format!("{origin}: {}: no category {c}", path.display()));
                        continue;
                    }
                    sources.check(
                        &path,
                        &entries,
                        category.as_deref(),
                        params,
                        &origin,
                        &mut r,
                    );
                    entry_jobs(&path, entries, category.as_deref(), &mut seen, &mut jobs);
                }
            }
            CheckItem::Algorithm {
                routine,
                function,
                config,
                args,
            } => jobs.push(Job::Algorithm {
                origin: format!("{origin} {routine}"),
                routine,
                function,
                config,
                args,
            }),
            CheckItem::NotCheckable { what, reason } => {
                r.not_checkable.push(format!("{origin} {what}: {reason}"));
            }
        }
    }
    for (key, value) in config.resolved() {
        // The default sample is kept under the empty category.
        let category = match key.strip_prefix("tasks.sample") {
            Some("") => "",
            Some(rest) if rest.starts_with('.') => &rest[1..],
            _ => continue,
        };
        let line =
            property_line(text, &key).map_or_else(|| "--set".to_owned(), |l| format!("line {l}"));
        let origin = format!("{line}: {key}");
        match sources.needs.remove(category) {
            Some(needs) if !needs.is_empty() => jobs.push(Job::Sample {
                origin,
                text: value,
                needs,
            }),
            _ => jobs.push(Job::Explain {
                origin,
                text: value,
                params: Parameters::new(),
            }),
        }
    }
    run_jobs(jobs, &config, &mut r);
    r
}

/// The task files read so far, parsed once each.
#[derive(Default)]
struct TaskFiles {
    parsed: BTreeMap<PathBuf, Option<Vec<Entry>>>,
}

impl TaskFiles {
    /// The entries of `path`; a read or parse problem is reported once,
    /// named after `key`.
    fn load(&mut self, path: &Path, key: &str, r: &mut CheckReport) -> Option<Vec<Entry>> {
        self.parsed
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                let parsed = std::fs::read_to_string(path)
                    .map_err(|e| e.to_string())
                    .and_then(|t| parse_tasks(&t));
                match parsed {
                    Ok(e) => Some(e),
                    Err(e) => {
                        r.problems.push(format!("{key} {}: {e}", path.display()));
                        None
                    }
                }
            })
            .clone()
    }
}

/// Adds the jobs of the entries of `path` (of `category`, or all), each
/// entry once, its placeholders bound to dummy values (module
/// documentation).
fn entry_jobs(
    path: &Path,
    entries: Vec<Entry>,
    category: Option<&str>,
    seen: &mut BTreeSet<(PathBuf, usize, String)>,
    jobs: &mut Vec<Job>,
) {
    for e in entries {
        if category.is_some_and(|c| c != e.category) {
            continue;
        }
        let bind = !placeholders(&e.gql).is_empty();
        let key = (path.to_path_buf(), e.line, bind.to_string());
        if !seen.insert(key) {
            continue;
        }
        let origin = format!("{} line {}: {}", path.display(), e.line, e.category);
        if let Some(text) = e.same_as {
            jobs.push(Job::Explain {
                origin: format!("{origin} (same as)"),
                params: params_for(&text, bind),
                text,
            });
        }
        jobs.push(Job::Explain {
            origin,
            params: params_for(&e.gql, bind),
            text: e.gql,
        });
    }
}

/// The 1-based line of the property `key` in the header of `text`.
fn property_line(text: &str, key: &str) -> Option<usize> {
    text.lines()
        .position(|l| {
            l.trim_start()
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
        .map(|i| i + 1)
}

/// Removes the check database's directory when dropped.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fresh, empty directory under [`CHECK_ROOT`].
fn temp_dir() -> std::io::Result<TempDir> {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let d = Path::new(CHECK_ROOT).join(format!("check-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d)?;
    Ok(TempDir(d))
}

fn lpg_problem(origin: &str, e: &lpg::Error) -> String {
    format!("{origin}: {} {}", e.code(), e.message())
}

/// Sends `jobs` to lpg on a temporary empty database (module
/// documentation).
fn run_jobs(jobs: Vec<Job>, config: &Config, r: &mut CheckReport) {
    if jobs.is_empty() {
        return;
    }
    let dir = match temp_dir() {
        Ok(d) => d,
        Err(e) => {
            r.problems
                .push(format!("the check database in {CHECK_ROOT}: {e}"));
            return;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            r.problems.push(format!("start the tokio runtime: {e}"));
            return;
        }
    };
    let db_dir = dir.0.clone();
    runtime.block_on(async {
        let db = match lpg::Database::create(
            &db_dir,
            Arc::new(lpg::storage::FsStorage),
            64 << 20,
            crate::tasks::OWNER,
            lpg::Options::new(Arc::new(crate::tasks::AllowAll)),
        )
        .await
        {
            Ok(db) => db,
            Err(e) => {
                r.problems
                    .push(lpg_problem("create the check database", &e));
                return;
            }
        };
        match register_procs(&db) {
            Ok(()) => match db.session(crate::tasks::OWNER, None, None).await {
                Ok(s) => {
                    for job in jobs {
                        run_job(&s, job, config, r).await;
                    }
                }
                Err(e) => r.problems.push(lpg_problem("open a session", &e)),
            },
            Err((name, e)) => r
                .problems
                .push(lpg_problem(&format!("register {name}"), &e)),
        }
        if let Err(e) = db.close().await {
            r.problems.push(lpg_problem("close the check database", &e));
        }
    });
    drop(dir);
}

/// Every row of `gql` with `params`.
async fn rows(
    s: &lpg::Session,
    gql: &str,
    params: Parameters,
) -> Result<Vec<Vec<Value>>, lpg::Error> {
    let mut st = s.execute(gql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = st.next().await? {
        out.push(row);
    }
    Ok(out)
}

/// Makes the check database hold every string of `values` as a label, an
/// edge type and a property name, and leaves it empty. A routine refuses a
/// configuration that names one no element ever had (rmp #480). Whether
/// the data of the run holds the name is not checked: the check reads no
/// dataset.
async fn hold_names(
    s: &lpg::Session,
    values: impl Iterator<Item = &Value>,
) -> Result<(), lpg::Error> {
    let mut left: Vec<&Value> = values.collect();
    let mut names: BTreeSet<&str> = BTreeSet::new();
    while let Some(v) = left.pop() {
        match v {
            Value::String(n) if !n.is_empty() => {
                names.insert(n);
            }
            Value::List(l) => left.extend(l.iter()),
            Value::Record(f) => {
                for (k, v) in f.iter() {
                    names.insert(k);
                    left.push(v);
                }
            }
            _ => {}
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    for n in names {
        let n = n.replace('`', "``");
        let gql = format!("INSERT (a:`{n}` {{`{n}`: 1}})-[:`{n}`]->(a)");
        rows(s, &gql, Parameters::new()).await?;
    }
    rows(s, "MATCH (n) DETACH DELETE n", Parameters::new()).await?;
    Ok(())
}

/// Whether `gql` holds a statement that creates or drops a catalog object.
fn is_catalog(gql: &str) -> bool {
    gql.split_whitespace()
        .any(|w| w.eq_ignore_ascii_case("CREATE") || w.eq_ignore_ascii_case("DROP"))
}

async fn run_job(s: &lpg::Session, job: Job, config: &Config, r: &mut CheckReport) {
    match job {
        Job::Explain {
            origin,
            text,
            params,
        } => {
            let mut done = s.explain(&text, params).await.map(drop);
            // The statements after a catalog statement name what it made.
            if done.is_ok() && is_catalog(&text) {
                done = rows(s, &text, Parameters::new()).await.map(drop);
            }
            match done {
                Ok(()) => r.checked += 1,
                Err(e) => r.problems.push(lpg_problem(&origin, &e)),
            }
        }
        Job::Sample {
            origin,
            text,
            needs,
        } => {
            let columns = async {
                let mut st = s.execute(&text, Parameters::new()).await?;
                let columns = st.columns().to_vec();
                while st.next().await?.is_some() {}
                Ok::<_, lpg::Error>(columns)
            }
            .await;
            match columns {
                Ok(columns) => {
                    r.checked += 1;
                    for (at, p) in needs {
                        if !columns.contains(&p) {
                            r.problems.push(format!(
                                "{at}: ${p} has no parameter source ({origin} returns the \
                                 columns {})",
                                columns.join(", ")
                            ));
                        }
                    }
                }
                Err(e) => r.problems.push(lpg_problem(&origin, &e)),
            }
        }
        Job::Algorithm {
            origin,
            routine,
            function,
            config: cfg,
            args,
        } => {
            // The `gql:` values, resolved as the task's setup resolves them.
            let mut resolved: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in cfg.iter().chain(&args) {
                let Some(q) = gql_query(v) else { continue };
                match rows(s, q, Parameters::new()).await {
                    Ok(rs) => match rs.into_iter().next().and_then(|r| r.into_iter().next()) {
                        Some(val) => {
                            resolved.insert(v.clone(), val);
                        }
                        None => {
                            r.not_checkable.push(format!(
                                "{origin}: {k} is read from the data (gql:{q} returns no row \
                                 on an empty database)"
                            ));
                            return;
                        }
                    },
                    Err(e) => {
                        r.not_checkable.push(format!(
                            "{origin}: the query of {k} failed ({} {}, reported with its line)",
                            e.code(),
                            e.message()
                        ));
                        return;
                    }
                }
            }
            let params = call_parameters(
                function,
                &|k| config.get_str(k).map(str::to_owned),
                &cfg,
                &args,
                &mut |v| match resolved.get(v) {
                    Some(val) => Ok(val.clone()),
                    None => crate::tasks::parse_value(v).map_err(TaskError::Fatal),
                },
            );
            let params = match params {
                Ok(p) => p,
                Err(e) => {
                    r.problems.push(format!("{origin}: {e}"));
                    return;
                }
            };
            if let Err(e) = hold_names(s, params.values()).await {
                r.problems.push(lpg_problem(
                    &format!("{origin}: register its names in the check database"),
                    &e,
                ));
                return;
            }
            let outcome = if function {
                match s.run_algorithm(&routine, params).await {
                    Ok(mut st) => loop {
                        match st.next().await {
                            Ok(Some(_)) => {}
                            Ok(None) => break Ok(()),
                            Err(e) => break Err(e),
                        }
                    },
                    Err(e) => Err(e),
                }
            } else {
                let rec: Vec<(Arc<str>, Value)> = params
                    .into_iter()
                    .map(|(k, v)| (Arc::from(k.as_str()), v))
                    .collect();
                let call = Parameters::from([
                    ("procedure".to_owned(), Value::string(&routine)),
                    ("parameters".to_owned(), Value::Record(rec.into())),
                    ("computes".to_owned(), Value::Int(0)),
                ]);
                let gql = format!(
                    "CALL {}($procedure, $parameters, $computes)",
                    phases_procedure(&routine)
                );
                rows(s, &gql, call).await.map(drop)
            };
            match outcome {
                Ok(()) => r.checked += 1,
                Err(e) => r.problems.push(lpg_problem(&origin, &e)),
            }
        }
    }
}

fn walk(
    node: &Node,
    registry: &Registry,
    names: &BTreeSet<&str>,
    r: &mut CheckReport,
    items: &mut Vec<(usize, String, CheckItem)>,
) {
    match node {
        Node::Task(t) => {
            r.tasks.insert(t.name.clone());
            if !names.contains(t.name.as_str()) {
                r.unknown.insert(t.name.clone());
                r.problems
                    .push(format!("line {}: unknown task {:?}", t.line, t.name));
                return;
            }
            let params = match crate::exec::split_timeout(t.params.as_deref()) {
                Ok((p, _)) => p,
                Err(e) => {
                    r.problems.push(format!("line {}: {}: {e}", t.line, t.name));
                    return;
                }
            };
            let spec = TaskSpec {
                name: t.name.clone(),
                params,
                prefix: t.prefix.clone(),
                line: t.line,
            };
            match registry.make(&spec) {
                Ok(task) => items.extend(
                    task.check_items()
                        .into_iter()
                        .map(|i| (t.line, t.name.clone(), i)),
                ),
                Err(e) => r.problems.push(e),
            }
        }
        Node::Seq(s) => {
            if s.parallel && matches!(s.repeat, Repeat::Seconds(_)) {
                r.problems.push(format!(
                    "line {}: `: Ns` (fixed time) applies to serial sequences only",
                    s.line
                ));
            }
            for c in &s.children {
                walk(c, registry, names, r, items);
            }
        }
    }
}

/// Reads and checks the algorithm file at `path`.
///
/// # Errors
///
/// The file cannot be read.
pub fn check_file(
    path: &Path,
    overrides: &[(String, String)],
    registry: &Registry,
) -> Result<CheckReport, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    Ok(check_text(&text, overrides, registry, base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_unknown_task_and_bad_parameter() {
        let reg = Registry::builtin();
        let r = check_text(
            "a=1\n{ NoSuchTask Wait(xyz) [ Wait(1s) ] : 2 Other }\n",
            &[],
            &reg,
            Path::new("."),
        );
        assert_eq!(
            r.unknown,
            BTreeSet::from(["NoSuchTask".to_owned(), "Other".to_owned()])
        );
        assert_eq!(r.problems.len(), 3, "{:?}", r.problems);
        assert!(check_text("{ Wait(1s) } : 2\n", &[], &reg, Path::new(".")).ok());
        assert!(!check_text("{ Wait(1s)\n", &[], &reg, Path::new(".")).ok());
    }

    #[test]
    fn key_value_task_parameters_stay_in_the_algorithm() {
        let c = Config::parse(
            "# header\nlog.step = 5\n{ \"S\"\n  SetProp(a, b=c)\n  # n=1 in a comment\n}\n",
            &[],
        )
        .unwrap();
        assert_eq!(c.algorithm_line(), 3);
        assert!(c.algorithm().contains("SetProp(a, b=c)"));
        assert_eq!(c.get_str("log.step"), Some("5"));
        let reg = Registry::builtin();
        assert!(check_text("a=1\n{ SetProp(x, y=z) }\n", &[], &reg, Path::new(".")).ok());
    }

    /// A call may name what only the data holds; a wrong key of its
    /// configuration is still a problem (rmp #480).
    #[test]
    fn names_of_the_data_pass_and_a_wrong_key_does_not() {
        let reg = Registry::builtin();
        let check = |p: &str| {
            let alg = format!("a=1\nAlgorithm(042, nodeLabels=A, relationshipTypes=T{p})\n");
            check_text(&alg, &[], &reg, Path::new("."))
        };
        let r = check(", relationshipWeightProperty=w");
        assert!(r.ok(), "{:?}", r.problems);
        assert_eq!(r.checked, 1);
        assert_eq!(check(", noSuchKey=1").problems.len(), 1);
    }
}
