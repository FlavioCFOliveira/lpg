//! `QueryMaker`: the queries of a task file (TS-30 Benchmark framework,
//! Feeds; rmp #118).
//!
//! Task files are `<name>.tasks` in luceneutil's form, one entry per line,
//! `Category: <GQL> # comment` (luceneutil `tasks/*.tasks`,
//! `src/main/perf/TaskParser.java` @ `0617f58`, Apache-2.0); blank lines
//! and lines starting with `#` are skipped; a `#` inside a GQL string
//! literal is kept. The GQL is a template whose `$name` placeholders are
//! GQL parameters, bound per execution. Task files hold templates only;
//! parameter values stay in the dataset cache. A comment of the form
//! `# expected: rows=<n>` or `# expected: <checksum>` gives the entry's
//! expected result, checked for every parameter row of the entry (TS-30
//! Correctness; rmp #120). Two forms take the expected result from the
//! loaded data, so that one entry serves every size of a generated graph
//! (rmp #598; [`Expectations`]):
//!
//! * `# same as: <GQL>`: the rows of a second statement of the same
//!   meaning, run once, unmeasured, with the entry's parameters; a
//!   statement that returns no row checks nothing and is refused;
//! * `# expected: computed`: the rows that [`crate::workloads::gql`]
//!   computes from the generated graph, without lpg.
//!
//! Selection and order follow luceneutil's `LocalTaskSource` (`:53,
//! 97-115`): the entries, each template expanded with every parameter row
//! of its category, are shuffled with a **static seed** and pruned to
//! `tasks.per.category` per category (luceneutil `taskCountPerCat`,
//! default 1, `src/python/competition.py:455`); the kept tasks are then
//! repeated `task.repeat.count` times (`taskRepeatCount`, default 20,
//! `:456`), shuffled with the **run seed** before each repetition.
//!
//! Properties:
//!
//! * `tasks.file`: the task file, relative to the algorithm file's
//!   directory.
//! * `tasks.params.<Category>`: a JSON Lines file in the dataset cache
//!   (`LPG_DATASETS_DIR`-relative), one object of parameter values per line.
//! * `tasks.sample.<Category>`: a GQL query run on the open database in
//!   `setup`; each result row is a parameter row, its columns the parameter
//!   names (parameters sampled from the loaded graph).
//! * `tasks.sample`: the same for every category with placeholders that
//!   has neither property above.
//! * `tasks.static.seed`: the static seed, hexadecimal; default the stream
//!   `tasks/static` of the root seed. The run seed is the stream
//!   `tasks/run`.
//! * `source.forever` (default `true`): restart the sequence at its end,
//!   else the exhaustion signal.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use lpg::{Parameters, Value};
use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::{prop, required};
use crate::digest::{RowDigest, orders_rows};
use crate::run::PerfRunData;
use crate::task::TaskError;

/// One entry of a task file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The category.
    pub category: String,
    /// The GQL template.
    pub gql: String,
    /// The file line.
    pub line: usize,
    /// The expected result (`# expected: …`), if any.
    pub expected: Option<String>,
    /// The statement whose rows are the expected result (`# same as: …`),
    /// if any.
    pub same_as: Option<String>,
}

/// A query to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The category.
    pub category: String,
    /// The GQL text.
    pub gql: String,
    /// Its parameters.
    pub params: Parameters,
    /// The task-file line of its template.
    pub line: usize,
    /// The expected result of its entry, if any.
    pub expected: Option<String>,
}

/// The text of `line` up to its first `#` outside a quoted GQL literal
/// (`'…'`, `"…"` or `` `…` ``).
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '#') => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Parses a task file.
///
/// # Errors
///
/// A line without `Category:` or without GQL, naming the line.
pub fn parse_tasks(text: &str) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let body = strip_comment(line).trim();
        let comment = |key: &str| {
            line[body.len()..]
                .trim()
                .strip_prefix('#')
                .and_then(|c| c.trim().strip_prefix(key))
                .map(|e| e.trim().to_owned())
                .filter(|e| !e.is_empty())
        };
        let (expected, same_as) = (comment("expected:"), comment("same as:"));
        let (cat, gql) = body
            .split_once(':')
            .ok_or_else(|| format!("line {}: expected `Category: <GQL>`", i + 1))?;
        let (cat, gql) = (cat.trim(), gql.trim());
        if cat.is_empty() || cat.contains(char::is_whitespace) {
            return Err(format!(
                "line {}: the category must be one word, got {cat:?}",
                i + 1
            ));
        }
        if gql.is_empty() {
            return Err(format!("line {}: category {cat} has no GQL", i + 1));
        }
        out.push(Entry {
            category: cat.to_owned(),
            gql: gql.to_owned(),
            line: i + 1,
            expected,
            same_as,
        });
    }
    Ok(out)
}

/// The `$name` placeholders of a GQL template, outside quoted literals.
#[must_use]
pub fn placeholders(gql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut it = gql.char_indices().peekable();
    while let Some((_, c)) = it.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '$') => {
                let mut name = String::new();
                while let Some(&(_, d)) = it.peek() {
                    if d.is_alphanumeric() || d == '_' {
                        name.push(d);
                        it.next();
                    } else {
                        break;
                    }
                }
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
            _ => {}
        }
    }
    out
}

/// A JSON value as an lpg value: numbers that fit INT64 as INT64, other
/// numbers as FLOAT64, text, booleans, null and lists.
///
/// # Errors
///
/// An object (no parameter takes one here).
pub fn json_value(v: &serde_json::Value) -> Result<Value, String> {
    Ok(match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(
                n.as_f64()
                    .ok_or_else(|| format!("number {n} is not a float"))?,
            ),
        },
        serde_json::Value::String(s) => Value::String(Arc::from(s.as_str())),
        serde_json::Value::Array(a) => Value::List(Arc::from(
            a.iter().map(json_value).collect::<Result<Vec<_>, _>>()?,
        )),
        serde_json::Value::Object(_) => return Err("an object is not a parameter value".to_owned()),
    })
}

/// Reads a JSON Lines parameter file.
fn read_params(path: &Path) -> Result<Vec<Parameters>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (i, l) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let v: serde_json::Value = serde_json::from_str(l)
            .map_err(|e| format!("{} line {}: {e}", path.display(), i + 1))?;
        let obj = v
            .as_object()
            .ok_or_else(|| format!("{} line {}: not an object", path.display(), i + 1))?;
        let mut p = Parameters::new();
        for (k, v) in obj {
            p.insert(
                k.clone(),
                json_value(v).map_err(|e| format!("{} line {} {k}: {e}", path.display(), i + 1))?,
            );
        }
        out.push(p);
    }
    Ok(out)
}

/// Runs `gql` on a session of the open database and returns each row as
/// parameters named by its columns.
pub(crate) fn sample(run: &PerfRunData, gql: &str) -> Result<Vec<Parameters>, String> {
    let (cols, rows) = rows(run, gql, Parameters::new())?;
    Ok(rows
        .into_iter()
        .map(|row| cols.iter().cloned().zip(row).collect())
        .collect())
}

/// The columns and rows of `gql`, run with `params` on a session of its
/// own.
fn rows(
    run: &PerfRunData,
    gql: &str,
    params: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
    let db = run
        .database()
        .clone()
        .ok_or("tasks.sample.* needs an open database (a lifecycle task, rmp #119)")?;
    run.block_on(async move {
        let s = db
            .session("lpg-bench", None, None)
            .await
            .map_err(|e| format!("open a session: {e}"))?;
        let mut rs = s
            .execute(gql, params)
            .await
            .map_err(|e| format!("{gql}: {e}"))?;
        let cols: Vec<String> = rs.columns().to_vec();
        let mut out = Vec::new();
        while let Some(row) = rs.next().await.map_err(|e| format!("{gql}: {e}"))? {
            out.push(row);
        }
        Ok((cols, out))
    })
}

/// Resolves the expected results of task-file entries (module
/// documentation), generating the graph of `computed` ones at most once.
pub(crate) struct Expectations<'a> {
    run: &'a PerfRunData,
    graph: Option<crate::workloads::gql::Graph>,
}

impl<'a> Expectations<'a> {
    pub(crate) fn new(run: &'a PerfRunData) -> Expectations<'a> {
        Expectations { run, graph: None }
    }

    /// The expected result of `entry` run with `params`: a row count, a
    /// checksum, or none.
    ///
    /// # Errors
    ///
    /// Fatal: a reference statement that fails or returns no row, or a
    /// category that [`crate::workloads::gql`] does not compute.
    pub(crate) fn of(
        &mut self,
        entry: &Entry,
        params: &Parameters,
    ) -> Result<Option<String>, TaskError> {
        let fatal = |e: String| {
            TaskError::Fatal(format!(
                "the expected result of {} (line {}): {e}",
                entry.category, entry.line
            ))
        };
        let mut digest = RowDigest::new(orders_rows(&entry.gql));
        if let Some(gql) = &entry.same_as {
            for row in rows(self.run, gql, params.clone()).map_err(fatal)?.1 {
                digest.add(&row);
            }
            if digest.rows() == 0 {
                return Err(fatal(format!(
                    "{gql} returned no row, so it checks nothing"
                )));
            }
        } else if entry.expected.as_deref() == Some(COMPUTED) {
            if self.graph.is_none() {
                self.graph = Some(crate::workloads::gql::Graph::generate(self.run)?);
            }
            let graph = self.graph.as_ref().expect("just made");
            for row in graph.rows(&entry.category, params).map_err(fatal)? {
                digest.add(&row);
            }
        } else {
            return Ok(entry.expected.clone());
        }
        Ok(Some(digest.finish()))
    }
}

/// The `expected:` text of a result computed from the generated graph.
pub const COMPUTED: &str = "computed";

/// The query maker of a run.
pub struct QueryMaker {
    selected: Vec<Query>,
    repeat: u64,
    run_seed: u64,
    order: Vec<usize>,
    pos: usize,
    forever: bool,
    /// Times the sequence restarted at its end (`source.forever`).
    pub iterations: u64,
}

/// Selects tasks from `expanded` as luceneutil does (module
/// documentation). Pure, for the tests.
#[must_use]
pub fn select(mut expanded: Vec<Query>, per_category: usize, static_seed: u64) -> Vec<Query> {
    let mut rng = ChaCha8Rng::seed_from_u64(static_seed);
    expanded.shuffle(&mut rng);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    expanded
        .into_iter()
        .filter(|q| {
            let c = counts.entry(q.category.clone()).or_default();
            *c += 1;
            *c <= per_category
        })
        .collect()
}

/// The execution order of `n` selected tasks repeated `repeat` times,
/// shuffled with the run seed before each repetition. Pure, for the
/// tests.
#[must_use]
pub fn order(n: usize, repeat: u64, run_seed: u64) -> Vec<usize> {
    let mut rng = ChaCha8Rng::seed_from_u64(run_seed);
    let mut base: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n * usize::try_from(repeat).unwrap_or(0));
    for _ in 0..repeat {
        base.shuffle(&mut rng);
        out.extend_from_slice(&base);
    }
    out
}

impl QueryMaker {
    /// Makes the query maker from the properties (module documentation).
    ///
    /// # Errors
    ///
    /// A missing task file or parameter source, a malformed entry, or a
    /// placeholder a parameter row does not bind (fatal).
    pub fn from_config(run: &PerfRunData) -> Result<QueryMaker, TaskError> {
        let fatal = TaskError::Fatal;
        let file = required(run, "tasks.file")?;
        let path = run.base_dir().join(&file);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| fatal(format!("tasks.file {}: {e}", path.display())))?;
        let entries = parse_tasks(&text).map_err(|e| fatal(format!("{}: {e}", path.display())))?;
        let per_category: usize = prop(run, "tasks.per.category", 1)?;
        let repeat: u64 = prop(run, "task.repeat.count", 20)?;
        let static_seed = run.static_seed()?;
        let run_seed = crate::seeds::stream_seed(run.seed(), "tasks/run");
        let forever = prop(run, "source.forever", true)?;
        let mut rows: BTreeMap<String, Vec<Parameters>> = BTreeMap::new();
        let mut expanded = Vec::new();
        for e in &entries {
            if !rows.contains_key(&e.category) {
                let params_key = format!("tasks.params.{}", e.category);
                let sample_key = format!("tasks.sample.{}", e.category);
                let p = run.config().get_str(&params_key).map(str::to_owned);
                let mut s = run.config().get_str(&sample_key).map(str::to_owned);
                if p.is_none() && s.is_none() && !placeholders(&e.gql).is_empty() {
                    s = run.config().get_str("tasks.sample").map(str::to_owned);
                }
                let r = match (p, s) {
                    (Some(_), Some(_)) => {
                        return Err(fatal(format!(
                            "set only one of {params_key} and {sample_key}"
                        )));
                    }
                    (Some(f), None) => read_params(&run.datasets_dir().join(f)).map_err(fatal)?,
                    (None, Some(g)) => sample(run, &g).map_err(fatal)?,
                    (None, None) => vec![Parameters::new()],
                };
                rows.insert(e.category.clone(), r);
            }
            let names = placeholders(&e.gql);
            for p in &rows[&e.category] {
                if let Some(missing) = names.iter().find(|n| !p.contains_key(*n)) {
                    return Err(fatal(format!(
                        "{} line {}: ${missing} is bound by no parameter of category {}",
                        path.display(),
                        e.line,
                        e.category
                    )));
                }
                expanded.push(Query {
                    category: e.category.clone(),
                    gql: e.gql.clone(),
                    params: p.clone(),
                    line: e.line,
                    expected: None,
                });
            }
        }
        let mut selected = select(expanded, per_category, static_seed);
        // Of the selected tasks only: a reference statement costs a run.
        let mut expectations = Expectations::new(run);
        for q in &mut selected {
            if let Some(e) = entries.iter().find(|e| e.line == q.line) {
                q.expected = expectations.of(e, &q.params)?;
            }
        }
        if selected.is_empty() {
            return Err(fatal(format!("{}: no task selected", path.display())));
        }
        let order = order(selected.len(), repeat, run_seed);
        Ok(QueryMaker {
            selected,
            repeat,
            run_seed,
            order,
            pos: 0,
            forever,
            iterations: 0,
        })
    }

    /// The selected tasks.
    #[must_use]
    pub fn selected(&self) -> &[Query] {
        &self.selected
    }

    /// `ResetInputs`: the same order starts again.
    pub fn reset(&mut self) {
        self.pos = 0;
        self.iterations = 0;
        self.order = order(self.selected.len(), self.repeat, self.run_seed);
    }

    /// The next query.
    ///
    /// # Errors
    ///
    /// [`TaskError::NoMoreData`] at the end without `source.forever`.
    pub fn next_query(&mut self) -> Result<Query, TaskError> {
        if self.pos >= self.order.len() {
            if !self.forever || self.order.is_empty() {
                return Err(TaskError::NoMoreData);
            }
            self.pos = 0;
            self.iterations += 1;
        }
        let q = self.selected[self.order[self.pos]].clone();
        self.pos += 1;
        Ok(q)
    }
}
