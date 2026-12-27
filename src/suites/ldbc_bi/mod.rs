//! LDBC SNB Business Intelligence (rmp #515; TS-30 Datasets, LDBC SNB BI):
//! the 20 analytical queries, the precomputations of BI19 and BI20 and the
//! daily batches of updates give the results of the reference
//! implementation, before and after a batch.
//!
//! **Reference.** `ldbc/ldbc_snb_bi` @ `47dd38b` (Apache-2.0, Copyright
//! `[2020-]2026` Linked Data Benchmark Council), its Neo4j implementation:
//! `neo4j/queries/bi-<n>.cypher`, `neo4j/dml/*.cypher` and
//! `neo4j/benchmark.py`. The GQL of a query is `bi-<n>.gql`, whose leading
//! comment gives its status and each change. The statements of
//! the precomputations and of the batches are
//! `tools/lpg-bench/algs/ldbc-bi/precompute.tasks` and `updates.tasks`, which
//! the benchmark runs too; `bi.tasks` holds the queries, each on one line.
//!
//! **Tests.**
//!
//! - **Binding** (every run): every query, precomputation and update binds;
//!   `bi.tasks` holds the texts of the `.gql` files.
//! - **Fixture** (every run): a hand-made network of 6 persons in the layout
//!   of the archive (`fixture.txt`), with one batch of inserts and deletes.
//!   Every query runs before and after the batch, and its rows
//!   equal `fixture.expected.jsonl`: the values that the reference's Cypher
//!   gives on Neo4j 2026.09.0
//!   (`tools/lpg-bench/algs/ldbc-bi/expected.py --fixture`).
//! - **Weights of BI15** (every run): on the fixture, the edges that
//!   `bi-15.gql` stores are those of the weights computed pair by pair, as in
//!   the reference (rmp #647).
//! - **SF1** (`LPG_TEST_DATASETS=full` and `LPG_TEST_MONSTER=1`, database
//!   under `persistent_dir()`): the official data set and parameters. The
//!   expected rows come from the reference's Cypher on Neo4j, written into
//!   the dataset cache by `expected.py` ([`EXPECTED`]).
//!
//! **Comparison.** Row by row in order, column by column by position: the
//! names of the reference's columns are its Cypher expressions. Integers,
//! texts and dates are equal; if one side is a `FLOAT64`, the values differ
//! by at most [`TOLERANCE`], relative to the larger.
//!
//! **Empty results.** A query whose results are all empty is not tested,
//! even if the reference's are empty too: the suite counts the empty results
//! of each query and fails if one has no other (rmp #518: most short reads
//! of the Interactive workload return no row with the official parameters).

mod data;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde_json::Value as J;

use crate::test_support::datasets::catalogue::{DatasetFile, Tier, cache_dir};
use crate::test_support::datasets::ingest::{ingest_bulk, space_used};
use crate::test_support::datasets::ldbc_snb::extract_tar_zst;
use crate::test_support::datasets::prepare;
use crate::test_support::datasets::prepare::{Source, publish_bench_manifest};
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::{OWNER, TestContext};
use crate::types::Value;
use crate::{Counters, Database, Entity, IndexKind, Parameters, Session};

use data::{Applied, BiConverter, ParameterRow, apply_batch, list, parameters};

/// The GQL of BI1 to BI20, in order.
const QUERIES: [&str; 20] = [
    include_str!("bi-1.gql"),
    include_str!("bi-2.gql"),
    include_str!("bi-3.gql"),
    include_str!("bi-4.gql"),
    include_str!("bi-5.gql"),
    include_str!("bi-6.gql"),
    include_str!("bi-7.gql"),
    include_str!("bi-8.gql"),
    include_str!("bi-9.gql"),
    include_str!("bi-10.gql"),
    include_str!("bi-11.gql"),
    include_str!("bi-12.gql"),
    include_str!("bi-13.gql"),
    include_str!("bi-14.gql"),
    include_str!("bi-15.gql"),
    include_str!("bi-16.gql"),
    include_str!("bi-17.gql"),
    include_str!("bi-18.gql"),
    include_str!("bi-19.gql"),
    include_str!("bi-20.gql"),
];

/// The graph of the suite.
const GRAPH: &str = "/public/lpg";

/// The batch after which the reference's `validate` mode runs the queries
/// again: the first day after the initial snapshot
/// (`neo4j/benchmark.py`).
const BATCH: &str = "2012-11-29";

/// The relative difference two floating-point results may have.
const TOLERANCE: f64 = 1e-9;

/// The expected rows of SF1 in the dataset cache.
const EXPECTED: &str = "prepared/ldbc-bi-expected/sf1.jsonl";

/// The indexes of the reference (`neo4j/ddl/indices.cypher`): a uniqueness
/// constraint is a Range index here, since the converter keeps one node per
/// identifier. Its index on the property of an edge, KNOWS(creationDate), is
/// created apart.
const INDEXES: &[(&str, &str)] = &[
    ("City", "id"),
    ("Comment", "id"),
    ("Country", "id"),
    ("Forum", "id"),
    ("Message", "id"),
    ("Organisation", "id"),
    ("Person", "id"),
    ("Post", "id"),
    ("Tag", "id"),
    ("Country", "name"),
    ("Tag", "name"),
    ("TagClass", "name"),
    ("Person", "firstName"),
    ("Message", "creationDate"),
    ("Post", "creationDate"),
    ("Forum", "creationDate"),
];

/// Persons per statement of a precomputation, so that the write set of one
/// statement stays small.
const PERSONS: usize = 64;

/// The rows of the fixture's batch, counted in `fixture.txt`: inserted,
/// inserted without an endpoint, deleted.
const FIXTURE_ROWS: (u64, u64, u64) = (41, 0, 8);

/// What the fixture's deletes remove, counted in `fixture.txt`: the nodes
/// (comment 203 and its reply 204, post 104, forum 62 with its four
/// messages, person 6) and every edge with such an end, with the four edges
/// deleted by themselves.
const FIXTURE_DELETED: (u64, u64) = (9, 44);

/// The statements of a task file by category, in the order of the file.
struct Statements {
    file: &'static str,
    list: Vec<(String, String)>,
}

impl Statements {
    /// Reads `tools/lpg-bench/algs/ldbc-bi/<file>`: `Category: <GQL>` lines
    /// and `#` comment lines.
    ///
    /// # Panics
    ///
    /// If the file cannot be read or a line has another form.
    fn read(file: &'static str) -> Statements {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tools/lpg-bench/algs/ldbc-bi")
            .join(file);
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let list = text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let (category, gql) = l
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("{file}: not a task line: {l}"));
                (category.to_owned(), gql.to_owned())
            })
            .collect();
        Statements { file, list }
    }

    /// The statement of `category`.
    ///
    /// # Panics
    ///
    /// If the file has none.
    fn get(&self, category: &str) -> &str {
        self.list.iter().find(|(c, _)| c == category).map_or_else(
            || panic!("{}: no category {category}", self.file),
            |(_, g)| g,
        )
    }
}

/// The number of the query of a variant: `10a` is 10.
///
/// # Panics
///
/// If `variant` does not start with a number of 1 to 20.
fn number(variant: &str) -> usize {
    variant
        .trim_end_matches(['a', 'b'])
        .parse()
        .ok()
        .filter(|n| (1..=QUERIES.len()).contains(n))
        .unwrap_or_else(|| panic!("no query variant {variant}"))
}

/// The statements run on [`GRAPH`].
struct Run;

impl Run {
    /// The columns' number, the rows and the counters of `gql`.
    async fn execute(
        &self,
        s: &Session,
        gql: &str,
        params: Parameters,
    ) -> Result<(Vec<Vec<Value>>, Counters), String> {
        let text = format!("USE {GRAPH}\n{gql}");
        let at = |e: crate::Error| {
            let cause = e.cause().map(|c| format!("; {c}")).unwrap_or_default();
            format!("{}: {e}{cause}", gql.chars().take(120).collect::<String>())
        };
        let mut stream = s.execute(&text, params).await.map_err(at)?;
        let mut rows = Vec::new();
        while let Some(r) = stream.next().await.map_err(at)? {
            rows.push(r);
        }
        let counters = stream.summary().map(|s| s.counters).unwrap_or_default();
        Ok((rows, counters))
    }

    /// The counters of the write `gql`.
    ///
    /// # Errors
    ///
    /// The statement's error, with its text.
    async fn write(&self, s: &Session, gql: &str, params: Parameters) -> Result<Counters, String> {
        self.execute(s, gql, params).await.map(|(_, c)| c)
    }

    /// The rows of `gql`.
    ///
    /// # Errors
    ///
    /// The statement's error, with its text.
    async fn read(
        &self,
        s: &Session,
        gql: &str,
        params: Parameters,
    ) -> Result<Vec<Vec<Value>>, String> {
        self.execute(s, gql, params).await.map(|(r, _)| r)
    }

    /// Runs the categories of `precompute` that start with one of `prefixes`,
    /// in the order of the file, each for all persons.
    async fn for_all_persons(&self, s: &Session, precompute: &Statements, prefixes: &[&str]) {
        let persons: Vec<Value> = self
            .read(s, precompute.get("PRE_PERSONS"), Parameters::new())
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .map(|mut r| r.swap_remove(0))
            .collect();
        for (category, gql) in &precompute.list {
            if !prefixes.iter().any(|p| category.starts_with(p)) {
                continue;
            }
            let started = Instant::now();
            for ids in persons.chunks(PERSONS) {
                self.write(s, gql, list("personIds", ids))
                    .await
                    .unwrap_or_else(|e| panic!("{category}: {e}"));
            }
            // A slow statement is located by this line; nothing checks it.
            if started.elapsed().as_secs() >= 10 {
                eprintln!("NOTE: ldbc-bi: {category}: {:?}", started.elapsed());
            }
        }
    }

    /// Removes the edges of BI19 and BI20: before a batch.
    async fn drop_precomputed(&self, s: &Session, precompute: &Statements) {
        self.for_all_persons(s, precompute, &["PRE19_DROP", "PRE20_DROP"])
            .await;
    }

    /// Stores the edges of BI19 and BI20 in a graph without them.
    async fn precompute(&self, s: &Session, precompute: &Statements) {
        self.for_all_persons(s, precompute, &["PRE19_EDGES", "PRE20_EDGES"])
            .await;
    }
}

/// Creates [`INDEXES`] and the edge index, and waits until each is online.
async fn create_indexes(db: &Database, s: &Session) {
    let nodes = INDEXES.iter().map(|(l, p)| (Entity::Node, *l, *p));
    let edges = [(Entity::Relationship, "KNOWS", "creationDate")];
    for (entity, label, prop) in nodes.chain(edges) {
        let id = s
            .create_index(GRAPH, IndexKind::Range, entity, label, &[prop])
            .await
            .unwrap_or_else(|e| panic!("index {label}({prop}): {e}"));
        let e = db.engine_handle();
        crate::api::blocking(move || e.wait_index(id))
            .await
            .expect("the blocking pool runs the wait")
            .unwrap_or_else(|e| panic!("index {label}({prop}): {e}"));
    }
}

/// One expected result.
struct Expected {
    /// Whether it is the result after the batch.
    after: bool,
    variant: String,
    /// The row of the parameter file, from 0.
    row: usize,
    /// The fields of that row, as the file has them.
    params: Vec<String>,
    rows: Vec<Vec<J>>,
}

/// The expected results in `text`: one JSON object per line, `{"phase":
/// "initial" | "batch", "variant", "row", "params", "rows"}`, as
/// `expected.py` writes them.
///
/// # Panics
///
/// If a line has another form.
fn expected(text: &str) -> Vec<Expected> {
    let parse = |line: &str| -> Option<Expected> {
        let j: J = serde_json::from_str(line).ok()?;
        Some(Expected {
            after: match j["phase"].as_str()? {
                "initial" => false,
                "batch" => true,
                _ => return None,
            },
            variant: j["variant"].as_str()?.to_owned(),
            row: usize::try_from(j["row"].as_u64()?).ok()?,
            params: serde_json::from_value(j["params"].clone()).ok()?,
            rows: serde_json::from_value(j["rows"].clone()).ok()?,
        })
    };
    text.lines()
        .map(|l| parse(l).unwrap_or_else(|| panic!("not an expected result: {l}")))
        .collect()
}

/// Whether `actual` is the reference's value `want`.
fn same(want: &J, actual: &Value) -> bool {
    #[allow(clippy::cast_precision_loss)]
    let close = |a: f64, b: f64| (a - b).abs() <= TOLERANCE * a.abs().max(b.abs());
    match (want, actual) {
        (J::Null, Value::Null) => true,
        (J::Bool(w), Value::Bool(a)) => w == a,
        (J::String(w), Value::String(a)) => w.as_str() == &**a,
        (J::String(w), Value::ZonedDateTime(a)) => w
            .parse::<jiff::Timestamp>()
            .is_ok_and(|w| w == a.zoned().timestamp()),
        (J::Number(w), Value::Int(a)) => match w.as_i64() {
            Some(w) => w == *a,
            #[allow(clippy::cast_precision_loss)]
            None => w.as_f64().is_some_and(|w| close(w, *a as f64)),
        },
        (J::Number(w), Value::Float(a)) => w.as_f64().is_some_and(|w| close(w, *a)),
        _ => false,
    }
}

/// The first difference between the expected and the actual rows, if any.
fn difference(want: &[Vec<J>], actual: &[Vec<Value>]) -> Option<String> {
    for (i, (w, a)) in want.iter().zip(actual).enumerate() {
        if a.len() != w.len() || !w.iter().zip(a).all(|(w, a)| same(w, a)) {
            return Some(format!(
                "row {i}: expected {}, got {a:?}",
                J::from(w.clone())
            ));
        }
    }
    (want.len() != actual.len()).then(|| {
        format!(
            "expected {} rows, got {}; first row without a counterpart: {}",
            want.len(),
            actual.len(),
            match want.get(actual.len()) {
                Some(w) => format!("expected {}", J::from(w.clone())),
                None => format!("got {:?}", actual[want.len()]),
            }
        )
    })
}

/// Whether a result shows nothing: no row, or one row of zeros (the count of
/// BI11 when there is no triangle).
fn is_empty(rows: &[Vec<Value>]) -> bool {
    match rows {
        [] => true,
        [one] => one.iter().all(|v| *v == Value::Int(0)),
        _ => false,
    }
}

/// What the queries of a run gave, by variant.
#[derive(Default)]
struct Tally {
    /// Results compared, and how many of them were empty.
    results: BTreeMap<String, (u64, u64)>,
    differences: Vec<String>,
}

impl Tally {
    /// Runs every expected result of one phase and compares it.
    async fn phase(
        &mut self,
        s: &Session,
        run: &Run,
        want: &[Expected],
        params: &BTreeMap<String, Vec<ParameterRow>>,
        after: bool,
    ) {
        for w in want.iter().filter(|w| w.after == after) {
            let n = number(&w.variant);
            let what = format!(
                "BI{} row {} {:?} {} the batch",
                w.variant,
                w.row,
                w.params,
                if after { "after" } else { "before" }
            );
            let row = params
                .get(&w.variant)
                .and_then(|p| p.get(w.row))
                .unwrap_or_else(|| panic!("{what}: no such row in the parameter file"));
            assert_eq!(row.raw, w.params, "{what}: other parameters");
            let started = Instant::now();
            let (count, empty) = self.results.entry(w.variant.clone()).or_default();
            *count += 1;
            match run.read(s, QUERIES[n - 1], row.params.clone()).await {
                Ok(rows) => {
                    *empty += u64::from(is_empty(&rows));
                    if let Some(d) = difference(&w.rows, &rows) {
                        self.differences.push(format!("{what}: {d}"));
                    }
                }
                Err(e) => self.differences.push(format!("{what}: {e}")),
            }
            // A slow query is located by this line; nothing checks it.
            if started.elapsed().as_secs() >= 10 {
                eprintln!("NOTE: ldbc-bi: {what}: {:?}", started.elapsed());
            }
        }
    }

    /// Prints the counts, then fails on a difference, on a translated query
    /// that did not run and on one whose results were all empty.
    ///
    /// # Panics
    ///
    /// In those cases.
    fn finish(&self) {
        let mut by_query: BTreeMap<usize, (u64, u64)> = BTreeMap::new();
        for (variant, (count, empty)) in &self.results {
            eprintln!("NOTE: ldbc-bi: BI{variant}: {count} results, {empty} empty");
            let q = by_query.entry(number(variant)).or_default();
            q.0 += count;
            q.1 += empty;
        }
        assert!(
            self.differences.is_empty(),
            "{} differences from the reference:\n{}",
            self.differences.len(),
            self.differences.join("\n")
        );
        for n in 1..=QUERIES.len() {
            let (count, empty) = by_query.get(&n).copied().unwrap_or_default();
            assert!(
                count > empty,
                "BI{n} is not tested: {count} results, {empty} empty"
            );
        }
    }
}

/// The parameter rows of every variant in `want`.
fn parameter_rows(dir: &Path, want: &[Expected]) -> BTreeMap<String, Vec<ParameterRow>> {
    let mut out = BTreeMap::new();
    for w in want {
        if !out.contains_key(&w.variant) {
            let rows = parameters(dir, &w.variant).unwrap_or_else(|e| panic!("{e}"));
            out.insert(w.variant.clone(), rows);
        }
    }
    out
}

/// The whole check on the loaded graph: indexes, precomputations, the
/// queries, the batch of [`BATCH`] and the queries again.
async fn check(db: &Database, s: &Session, root: &Path, want: &[Expected], dir: &Path) -> Applied {
    let started = Instant::now();
    let note = |what: &str| eprintln!("NOTE: ldbc-bi: {what}, {:?}", started.elapsed());
    let precompute = Statements::read("precompute.tasks");
    let updates = Statements::read("updates.tasks");
    let params = parameter_rows(dir, want);
    let (run, mut tally) = (Run, Tally::default());
    create_indexes(db, s).await;
    note("indexes online");
    run.precompute(s, &precompute).await;
    note("precomputed");
    tally.phase(s, &run, want, &params, false).await;
    note("queries compared before the batch");
    run.drop_precomputed(s, &precompute).await;
    let left = run
        .read(
            s,
            "MATCH ()-[e:BI15_INTERACTION|BI19_INTERACTION|BI20_INTERACTION]->() RETURN COUNT(e) AS n",
            Parameters::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(left, [[Value::Int(0)]], "edges left after the drop");
    let applied = apply_batch(s, &run, &updates, root, BATCH)
        .await
        .unwrap_or_else(|e| panic!("the batch of {BATCH}: {e}"));
    note(&format!("batch applied: {applied:?}"));
    run.precompute(s, &precompute).await;
    note("precomputed again");
    tally.phase(s, &run, want, &params, true).await;
    note("queries compared after the batch");
    tally.finish();
    applied
}

/// Writes the files of `fixture.txt` under `dir`: after a line `== <path>`
/// come the lines of that file. A path without an extension is a directory
/// with one part file.
fn write_fixture(dir: &Path) {
    let mut files: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut at = None;
    for line in include_str!("fixture.txt").lines() {
        if let Some(p) = line.strip_prefix("== ") {
            let p = PathBuf::from(p);
            at = Some(if p.extension().is_some() {
                p
            } else {
                p.join("part-00000.csv")
            });
        } else if let Some(p) = &at {
            let text = files.entry(p.clone()).or_default();
            text.push_str(line);
            text.push('\n');
        }
    }
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create a directory");
        std::fs::write(&path, text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
}

/// Every CSV file of the initial snapshot under `dir`, sorted.
fn snapshot_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.join("initial_snapshot")];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display())) {
            let p = e.expect("a directory entry").path();
            if p.is_dir() {
                dirs.push(p);
            } else if data::is_snapshot_file(&p) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Loads the initial snapshot of the fixture at `dir` into [`GRAPH`]; the
/// prepared files and the reports go under `base`.
async fn load_fixture(s: &Session, dir: &Path, base: &Path) {
    let files = snapshot_files(dir);
    assert_eq!(files.len(), data::entities(), "a file per entity");
    let sources: Vec<Source> = files
        .iter()
        .map(|p| Source {
            path: p.clone(),
            key: p.strip_prefix(dir).expect("under it").display().to_string(),
            checksum: None,
        })
        .collect();
    let p = prepare(&base.join("cache"), &BiConverter, &sources)
        .unwrap_or_else(|e| panic!("prepare: {e}"));
    ingest_bulk(s, &p, GRAPH, base)
        .await
        .unwrap_or_else(|e| panic!("load: {e}"));
}

/// The weights of BI15 in the form of the reference's projection
/// (`cypher/BI15.cypher`): the interactions of each pair of friends, then
/// their forum. `bi-15.gql` computes the same weights from the forums.
const BI15_WEIGHTS_BY_PAIR: &str = "\
MATCH (pA:Person)-[:KNOWS]-(pB:Person)
OPTIONAL MATCH (pA)<-[:HAS_CREATOR]-(m1:Message)-[:REPLY_OF]-(m2:Message)-[:HAS_CREATOR]->(pB)
OPTIONAL MATCH (m1)-[:REPLY_OF]->{0,}(:Post)<-[:CONTAINER_OF]-(forum:Forum)
  WHERE forum.creationDate >= $startDate AND forum.creationDate <= $endDate
RETURN pA, pB,
       SUM(CASE WHEN forum IS NULL THEN 0.0E0
                WHEN m1 IS LABELED Post OR m2 IS LABELED Post THEN 1.0E0
                ELSE 0.5E0 END) AS w";

lpg_test! {
    /// rmp #515: every translated query, precomputation and update binds with
    /// the parameters of the fixture; `bi.tasks` holds the queries of the `.gql` files.
    async fn every_bi_statement_binds(ctx) {
        // Binding is checked, not the handling of refused reservations.
        ctx.env().suppress(Suppress::Cranky);
        let dir = ctx.temp_dir().join("fixture");
        write_fixture(&dir);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        for (i, gql) in QUERIES.iter().enumerate() {
            let n = i + 1;
            let variant = match n {
                2 | 8 | 10 | 14 | 15 | 16 | 19 | 20 => format!("{n}a"),
                _ => n.to_string(),
            };
            let rows = parameters(&dir.join("parameters"), &variant).unwrap_or_else(|e| panic!("{e}"));
            let r = s
                .explain(&format!("USE {GRAPH}\n{gql}"), rows[0].params.clone())
                .await;
            r.unwrap_or_else(|e| panic!("BI{n} does not bind: {e}; {:?}", e.cause()));
        }
        let precompute = Statements::read("precompute.tasks");
        let updates = Statements::read("updates.tasks");
        for (category, gql) in precompute.list.iter().chain(&updates.list) {
            let params = if gql.contains("$personIds") {
                list("personIds", &[Value::Int(1)])
            } else if gql.contains("$rows") {
                list("rows", &[Value::Record(vec![("id".into(), Value::Int(1))].into())])
            } else {
                Parameters::new()
            };
            s.explain(&format!("USE {GRAPH} {gql}"), params)
                .await
                .unwrap_or_else(|e| panic!("{category} does not bind: {e}; {:?}", e.cause()));
        }
        let one_line = |text: &str| {
            let (_, gql) = text.split_once("*/").expect("a leading comment");
            gql.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let want: Vec<(String, String)> = QUERIES
            .iter()
            .enumerate()
            .map(|(i, q)| (format!("BI{}", i + 1), one_line(q)))
            .collect();
        assert_eq!(Statements::read("bi.tasks").list, want, "bi.tasks and the .gql files");
        drop(s);
        db.close().await.expect("close");
    }
}

/// The constructs that the headers of the `.gql` files give as the reason of
/// a rewrite and that GQL has no form of: the queries, and the construct as
/// Cypher writes it.
const REFUSED: &[(&str, &str)] = &[
    (
        "BI8: pattern comprehension",
        "MATCH (n:Person) RETURN [(n)-[:KNOWS]->(m) | m.id] AS ids",
    ),
    (
        "BI10: parameter as a quantifier bound",
        "MATCH (a:Person)-[:KNOWS]->{1,$personIds}(b:Person) RETURN b.id AS id",
    ),
    (
        "BI14: list subscript",
        "MATCH (n:Person) RETURN COLLECT_LIST(n.id)[0] AS id",
    ),
    (
        "every query: IN on a list",
        "MATCH (n:Person) WHERE n.id IN $personIds RETURN n.id AS id",
    ),
];

lpg_test! {
    /// rmp #515: lpg refuses each construct that is no GQL and that a rewrite
    /// replaces, as a syntax error and not as a missing feature.
    async fn the_constructs_the_rewrites_replace_are_refused(ctx) {
        ctx.env().suppress(Suppress::Cranky);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        let mut wrong = Vec::new();
        for (what, gql) in REFUSED {
            let params = if gql.contains("$personIds") {
                list("personIds", &[Value::Int(1)])
            } else {
                Parameters::new()
            };
            let run = async {
                let mut rows = s.execute(&format!("USE {GRAPH} {gql}"), params).await?;
                while rows.next().await?.is_some() {}
                Ok::<_, crate::Error>(())
            };
            match run.await {
                Ok(()) => wrong.push(format!("{what}: accepted")),
                Err(e) => {
                    let cause = e.cause().map(|c| format!("{} {}", c.code(), c.message()));
                    eprintln!("NOTE: ldbc-bi: {what}: {} {e}; {cause:?}", e.code());
                    if e.code() != "42001" || e.message().contains("is not supported") {
                        wrong.push(format!("{what}: {} {e}", e.code()));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// rmp #515: on the fixture, every translated query gives the rows of
    /// the reference before and after the batch, no query only empty ones,
    /// and the batch changes as many elements as its files say.
    async fn the_bi_queries_match_the_reference_on_the_fixture(ctx) {
        // The answers are checked here; the precomputation needs more than
        // the smallest caps.
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap)
            .suppress(Suppress::CapBelow(16 << 20))
            .suppress(Suppress::SpillQuota);
        let base = ctx.temp_dir().to_path_buf();
        let dir = base.join("fixture");
        write_fixture(&dir);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        load_fixture(&s, &dir, &base).await;
        let want = expected(include_str!("fixture.expected.jsonl"));
        let applied = check(&db, &s, &dir, &want, &dir.join("parameters")).await;
        assert_eq!((applied.inserts, applied.unmatched, applied.deletes), FIXTURE_ROWS);
        assert_eq!((applied.nodes_deleted, applied.edges_deleted), FIXTURE_DELETED);
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// rmp #647: BI15 stores the weights of the reference's projection. The
    /// edges of its text and those of the weights computed pair by pair are
    /// the same, for windows that have a forum at each end, at one end and at
    /// neither. The first window is also compared with weights worked out by
    /// hand.
    async fn bi15_stores_the_weights_of_the_reference(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap)
            .suppress(Suppress::CapBelow(16 << 20))
            .suppress(Suppress::SpillQuota);
        let base = ctx.temp_dir().to_path_buf();
        let dir = base.join("fixture");
        write_fixture(&dir);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        load_fixture(&s, &dir, &base).await;
        // Forums 61, 62 and 63 were created on the first day of February,
        // March and April 2010.
        let windows = base.join("windows");
        std::fs::create_dir_all(&windows).expect("create a directory");
        std::fs::write(
            windows.join("bi-15a.csv"),
            "person1Id:ID|person2Id:ID|startDate:DATE|endDate:DATE\n\
             1|5|2010-02-01|2010-03-01\n\
             1|5|2010-02-01|2010-02-01\n\
             1|5|2010-02-02|2010-03-01\n\
             1|5|2010-02-02|2010-02-28\n\
             1|5|2010-01-01|2012-12-31\n",
        )
        .expect("write the windows");
        let (weights, rest) = QUERIES[14].split_once("\nNEXT\nINSERT").expect("the weights");
        let end = "AS interactions\n";
        let insert = &rest[..rest.find(end).expect("the count of the edges") + end.len()];
        let run = Run;
        let mut hits = Vec::new();
        for (i, row) in parameters(&windows, "15a").expect("the windows").iter().enumerate() {
            let mut stored = Vec::new();
            for form in [weights, BI15_WEIGHTS_BY_PAIR] {
                let text = format!("{form}\nNEXT\nINSERT{insert}");
                run.write(&s, &text, row.params.clone()).await.unwrap_or_else(|e| panic!("{e}"));
                let edges = "MATCH (a:Person)-[e:BI15_INTERACTION]->(b:Person) \
                     RETURN a.id AS a, b.id AS b, e.weight AS w ORDER BY a, b, w";
                let edges = run.read(&s, edges, Parameters::new()).await;
                stored.push(edges.unwrap_or_else(|e| panic!("{e}")));
                let drop = "MATCH ()-[e:BI15_INTERACTION]->() DELETE e";
                run.write(&s, drop, Parameters::new()).await.unwrap_or_else(|e| panic!("{e}"));
            }
            assert_eq!(stored[0], stored[1], "window {:?}", row.raw);
            assert_eq!(stored[0].len(), 12, "6 pairs of friends, both ways");
            if i == 0 {
                // Pairs without an interaction, of a post and a comment, of
                // two comments, and of both.
                let by_hand: Vec<(i64, i64, f64)> = [
                    (1, 2, 0.0),
                    (1, 3, 1.0),
                    (1, 4, 2.0),
                    (2, 3, 1.0),
                    (3, 4, 1.0),
                    (4, 5, 0.5),
                ]
                .into_iter()
                .flat_map(|(a, b, w)| [(a, b, 1.0 / (w + 1.0)), (b, a, 1.0 / (w + 1.0))])
                .collect();
                for (a, b, w) in by_hand {
                    let want = [Value::Int(a), Value::Int(b), Value::Float(w)];
                    assert!(stored[0].iter().any(|r| r[..] == want), "{want:?} in {:?}", stored[0]);
                }
            }
            hits.push(stored[0].iter().filter(|r| r[2] != Value::Float(1.0)).count());
        }
        // The ordered pairs with an interaction in each window.
        assert_eq!(hits, [10, 4, 6, 0, 10]);
        drop(s);
        db.close().await.expect("close");
    }
}

/// The extracted parameter files of SF1: the directory that holds
/// `bi-1.csv`. The archive holds every scale factor; only this one is
/// extracted, once, under `prepared/extract/` with the checksum in its name.
fn extract_parameters(cache: &Path, file: &DatasetFile) -> Result<PathBuf, String> {
    let name: String = file
        .entry
        .checksum
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let parent = cache.join("prepared").join("extract");
    let dir = parent.join(name);
    if !dir.is_dir() {
        file.entry.checksum.verify(&file.path)?;
        let tmp = parent.join(format!(".ldbc-bi-parameters.tmp-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        let status = Command::new("unzip")
            .args(["-q", "-o"])
            .arg(&file.path)
            .arg("*parameters-sf1/*")
            .arg("-d")
            .arg(&tmp)
            .status()
            .map_err(|e| format!("run unzip: {e}"));
        let r = match status {
            Ok(st) if st.success() => std::fs::rename(&tmp, &dir)
                .map_err(|e| format!("rename into {}: {e}", dir.display())),
            Ok(st) => Err(format!("unzip {}: {st}", file.path.display())),
            Err(e) => Err(e),
        };
        if r.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        r?;
    }
    let mut dirs = vec![dir.clone()];
    while let Some(d) = dirs.pop() {
        if d.join("bi-1.csv").is_file() {
            return Ok(d);
        }
        for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))? {
            let p = e.map_err(|e| format!("{}: {e}", d.display()))?.path();
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    Err(format!("{}: no bi-1.csv", dir.display()))
}

/// The file of `files` whose name starts with `prefix`.
fn file<'a>(files: &'a [DatasetFile], prefix: &str) -> &'a DatasetFile {
    files
        .iter()
        .find(|f| f.entry.name.starts_with(prefix))
        .unwrap_or_else(|| panic!("no catalogue file {prefix}*"))
}

/// The suite on SF1 (module documentation).
fn sf1(ctx: &mut TestContext) {
    // As the LDBC SNB Interactive suite: this suite checks answers on a real
    // dataset. Its aggregates hold more state than the reads of that
    // workload, so it starts at 256 MiB.
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap)
        .suppress(Suppress::CapBelow(256 << 20))
        .suppress(Suppress::SpillQuota);
    let files = ctx.dataset_files("snb-bi", Tier::Monster);
    eprintln!("NOTE: ldbc-bi: env {}", ctx.env());
    let cache = cache_dir();
    let archive = file(&files, "bi-sf1-");
    let sources = extract_tar_zst(&cache, archive, data::is_snapshot_file)
        .unwrap_or_else(|e| panic!("extract {}: {e}", archive.entry.name));
    assert_eq!(
        data::entities_of(sources.iter().map(|s| s.path.as_path())),
        data::entities(),
        "every entity of the initial snapshot has a file in {}",
        archive.entry.name
    );
    let root = data::data_root(&sources[0].path).expect("the directory of the data set");
    let params = extract_parameters(&cache, file(&files, "ldbc-snb-bi-parameters-"))
        .unwrap_or_else(|e| panic!("extract the parameters: {e}"));
    let p = prepare(&cache, &BiConverter, &sources).unwrap_or_else(|e| panic!("prepare: {e}"));
    publish_bench_manifest(&cache, "snb-bi", Tier::Monster.name(), &p, Some(&params))
        .unwrap_or_else(|e| panic!("the benchmark manifest: {e}"));
    eprintln!(
        "NOTE: ldbc-bi: prepared {} rows; data {}, parameters {}",
        p.merged.total(),
        root.display(),
        params.display()
    );
    let path = cache.join(EXPECTED);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run `python3 -I tools/lpg-bench/algs/ldbc-bi/expected.py --data {} \
             --params {} --out {}`",
            path.display(),
            root.display(),
            params.display(),
            path.display()
        )
    });
    let want = expected(&text);
    let work = tempfile::Builder::new()
        .prefix("lpg-ldbc-bi-")
        .tempdir_in(ctx.dataset_dir(Tier::Monster))
        .expect("a work directory");
    let rt = ctx.runtime();
    rt.block_on(async {
        let db = ctx.new_dataset_database(Tier::Monster).await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        ingest_bulk(&s, &p, GRAPH, work.path())
            .await
            .unwrap_or_else(|e| panic!("load: {e}"));
        let applied = check(&db, &s, &root, &want, &params).await;
        let location = db.engine_handle().core().location.clone();
        eprintln!(
            "NOTE: ldbc-bi: {applied:?}; database space {} bytes",
            space_used(&location)
        );
        drop(s);
        db.close().await.expect("close");
    });
}

lpg_test! {
    /// rmp #515: on SF1 with the official parameters, every translated query
    /// gives the rows of the reference's Cypher on Neo4j, before and after
    /// the batch of [`BATCH`].
    group Datasets;
    fn ldbc_bi_sf1_matches_the_reference_on_neo4j(ctx) {
        sf1(ctx);
    }
}
