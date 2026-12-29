//! The in-process side of the three-database comparison (TS-30 Benchmark
//! framework, Comparison with other databases; rmp #516): runs a job file
//! against a database directory through lpg's Rust API, with the protocol
//! and the output of `compare3/driver` (`main.go` documents both), so that
//! the harness treats it as one more client.
//!
//! ```text
//! compare3_inprocess run DIRECTORY MEMORY_BYTES JOB SAMPLES
//! compare3_inprocess load DIRECTORY MEMORY_BYTES LOAD REPORTS
//! ```
//!
//! `load` creates the database that `run` and the Bolt host open: the CSV
//! files and the indexes that the file LOAD names, by lpg's fast initial
//! load; the import's report goes to the directory REPORTS.
//!
//! It is an example and not a command of `lpg-bench`, because the library of
//! `lpg-bench` installs a counting global allocator, which this program must
//! not link: it would add its cost to lpg only.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lpg::auth::{Action, Authenticated, Authoriser, BoxFuture, Object};
use lpg::storage::FsStorage;
use lpg::{
    Database, Entity, IdType, ImportMode, ImportRequest, IndexKind, InputFile, Limits, Options,
    Parameters, Session, TransactionOptions, Value,
};
use serde_json::{Value as J, json};

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// The start of the canonical text kept to show a difference, in bytes; the
/// same as the driver's.
const TEXT_LIMIT: usize = 2000;

/// Lets everybody do everything.
struct AllowAll;

impl Authoriser for AllowAll {
    fn authenticate<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Option<Authenticated>> {
        Box::pin(async { None })
    }

    fn impersonate<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn authorise<'a>(
        &'a self,
        _: &'a str,
        _: Action,
        _: &'a Object,
        _: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

struct Query {
    columns: Vec<String>,
    ordered: bool,
    first: usize,
    sets: Vec<String>,
}

/// How an operation commits.
#[derive(PartialEq, Eq)]
enum Mode {
    /// One statement, by itself.
    Read,
    /// Every step in one transaction.
    Transaction,
    /// Every step in its own transaction.
    Batch,
}

struct Operation {
    query: usize,
    mode: Mode,
    steps: Vec<(usize, Parameters)>,
    creates: (i64, i64),
}

struct Phase {
    name: String,
    digest: bool,
    lanes: Vec<Vec<usize>>,
}

struct Job {
    timeout: Option<Duration>,
    queries: Vec<Query>,
    statements: Vec<String>,
    ops: Vec<Operation>,
    phases: Vec<Phase>,
}

fn get<'a>(v: &'a J, key: &str) -> Result<&'a J, String> {
    v.get(key)
        .ok_or_else(|| format!("the job has no field {key:?}"))
}

fn list<'a>(v: &'a J, key: &str) -> Result<&'a [J], String> {
    // The harness writes an absent list as null.
    match get(v, key)? {
        J::Null => Ok(&[]),
        J::Array(a) => Ok(a),
        _ => Err(format!("the job's {key:?} is not a list")),
    }
}

fn string(v: &J, key: &str) -> Result<String, String> {
    get(v, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("the job's {key:?} is not a string"))
}

fn index(v: &J) -> Result<usize, String> {
    v.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| format!("{v} is not an index"))
}

fn strings(v: &J, key: &str) -> Result<Vec<String>, String> {
    list(v, key)?
        .iter()
        .map(|s| {
            s.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key:?} holds {s}, not a string"))
        })
        .collect()
}

impl Job {
    /// Parses the job. `datetimes` maps the text of each zoned date-time
    /// parameter to its value ([`datetimes`]).
    fn parse(j: &J, datetimes: &BTreeMap<String, Value>) -> Result<Job, String> {
        let count = |v: &J, key: &str| get(v, key).map(|n| n.as_u64().unwrap_or(0));
        let statements = strings(j, "statements")?;
        let queries: Vec<Query> = list(j, "queries")?
            .iter()
            .map(|q| {
                Ok(Query {
                    columns: strings(q, "columns")?,
                    ordered: get(q, "ordered")? == &J::Bool(true),
                    first: index(get(q, "first")?)?,
                    sets: strings(q, "sets")?,
                })
            })
            .collect::<Result<_, String>>()?;
        let ops: Vec<Operation> = list(j, "ops")?
            .iter()
            .map(|o| {
                let steps = list(o, "steps")?
                    .iter()
                    .map(|s| {
                        let at = index(get(s, "s")?)?;
                        if at >= statements.len() {
                            return Err(format!("no statement {at}"));
                        }
                        let p = get(s, "p")?
                            .as_object()
                            .ok_or("the parameters are not an object")?
                            .iter()
                            .map(|(k, v)| Ok((k.clone(), parameter(v, datetimes)?)))
                            .collect::<Result<Parameters, String>>()?;
                        Ok((at, p))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let query = index(get(o, "q")?)?;
                if query >= queries.len() {
                    return Err(format!("no query {query}"));
                }
                Ok(Operation {
                    query,
                    mode: match string(o, "mode")?.as_str() {
                        "tx" => Mode::Transaction,
                        "batch" => Mode::Batch,
                        _ => Mode::Read,
                    },
                    steps,
                    creates: (
                        count(o, "nodes")?.cast_signed(),
                        count(o, "edges")?.cast_signed(),
                    ),
                })
            })
            .collect::<Result<_, String>>()?;
        let phases = list(j, "phases")?
            .iter()
            .map(|p| {
                let lanes = list(p, "lanes")?
                    .iter()
                    .map(|l| {
                        l.as_array()
                            .ok_or("a lane is not a list")?
                            .iter()
                            .map(|i| {
                                index(i).and_then(|i| {
                                    (i < ops.len() && !ops[i].steps.is_empty())
                                        .then_some(i)
                                        .ok_or_else(|| {
                                            format!("no operation {i}, or no step in it")
                                        })
                                })
                            })
                            .collect()
                    })
                    .collect::<Result<_, String>>()?;
                Ok(Phase {
                    name: string(p, "name")?,
                    digest: get(p, "digest")? == &J::Bool(true),
                    lanes,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Job {
            timeout: Some(count(j, "timeout_ms")?)
                .filter(|t| *t > 0)
                .map(Duration::from_millis),
            queries,
            statements,
            ops,
            phases,
        })
    }
}

/// The single member `key` of a tagged value, as its text.
fn tagged<'a>(v: &'a J, key: &str) -> Option<&'a J> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// The texts of the zoned date-times in `v`.
fn datetime_texts(v: &J, out: &mut BTreeMap<String, Value>) {
    if let Some(t) = tagged(v, "$datetime").and_then(J::as_str) {
        out.insert(t.to_owned(), Value::Null);
        return;
    }
    match v {
        J::Array(a) => a.iter().for_each(|e| datetime_texts(e, out)),
        J::Object(o) => o.values().for_each(|e| datetime_texts(e, out)),
        _ => {}
    }
}

/// The values of the zoned date-time parameters of the job. The crate has no
/// public constructor for them, so the database makes each from its text,
/// before anything is timed.
async fn datetimes(job: &J, session: &Session) -> Result<BTreeMap<String, Value>, Failure> {
    let mut texts = BTreeMap::new();
    datetime_texts(job, &mut texts);
    for (text, value) in &mut texts {
        // GQL takes a literal here, not a parameter.
        if text.contains(['\'', '\\']) {
            return Err(format!("the parameter {text:?} is not a zoned date-time").into());
        }
        let gql = format!("RETURN ZONED_DATETIME('{text}') AS v");
        let mut rows = session.execute(&gql, Parameters::new()).await?;
        while let Some(row) = rows.next().await? {
            *value = row.into_iter().next().unwrap_or(Value::Null);
        }
        if !matches!(value, Value::ZonedDateTime(_)) {
            return Err(format!("the parameter {text:?} is not a zoned date-time").into());
        }
    }
    Ok(texts)
}

fn parameter(v: &J, datetimes: &BTreeMap<String, Value>) -> Result<Value, String> {
    let not = |what: &str| format!("the parameter {v} is not {what}");
    if let Some(f) = tagged(v, "$float") {
        return f.as_f64().map(Value::Float).ok_or_else(|| not("a float"));
    }
    if let Some(d) = tagged(v, "$date") {
        return d
            .as_str()
            .and_then(|d| d.parse().ok())
            .map(Value::Date)
            .ok_or_else(|| not("a date"));
    }
    if let Some(d) = tagged(v, "$datetime") {
        return d
            .as_str()
            .and_then(|d| datetimes.get(d))
            .cloned()
            .ok_or_else(|| not("a zoned date-time"));
    }
    Ok(match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => Value::Int(n.as_i64().ok_or_else(|| not("a 64-bit integer"))?),
        J::String(s) => Value::string(s),
        J::Array(a) => Value::List(
            a.iter()
                .map(|e| parameter(e, datetimes))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        ),
        J::Object(o) => Value::Record(
            o.iter()
                .map(|(k, e)| Ok((Arc::from(k.as_str()), parameter(e, datetimes)?)))
                .collect::<Result<Vec<_>, String>>()?
                .into(),
        ),
    })
}

/// The canonical text of a value (`compare3/driver/canon.go` states the
/// form; the test vectors are the same in both programs).
fn canon(b: &mut String, v: &Value) -> Result<(), String> {
    match v {
        Value::Null => b.push('n'),
        Value::Bool(x) => b.push(if *x { 'T' } else { 'F' }),
        Value::Int(i) => {
            let _ = write!(b, "i{i}");
        }
        Value::Float(f) => b.push_str(&canon_float(*f)),
        Value::String(s) => canon_string(b, s),
        Value::Date(d) => {
            let _ = write!(b, "d{d}");
        }
        Value::ZonedDateTime(z) => {
            let _ = write!(b, "t{}", z.zoned().timestamp().as_nanosecond());
        }
        Value::LocalDateTime(t) => {
            let utc = jiff::tz::TimeZone::UTC
                .to_timestamp(*t)
                .map_err(|e| format!("the local date-time {t}: {e}"))?;
            let _ = write!(b, "l{}", utc.as_nanosecond());
        }
        Value::List(items) => {
            b.push('[');
            for (i, e) in items.iter().enumerate() {
                if i > 0 {
                    b.push(',');
                }
                canon(b, e)?;
            }
            b.push(']');
        }
        Value::Record(fields) => {
            let mut sorted: Vec<_> = fields.iter().collect();
            sorted.sort_by(|x, y| x.0.cmp(&y.0));
            b.push('{');
            for (i, (k, e)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    b.push(',');
                }
                canon_string(b, k);
                b.push('=');
                canon(b, e)?;
            }
            b.push('}');
        }
        other => {
            return Err(format!(
                "a result holds {other:?}, which has no canonical text"
            ));
        }
    }
    Ok(())
}

fn canon_string(b: &mut String, s: &str) {
    let _ = write!(b, "s{}:{s}", s.len());
}

fn canon_float(f: f64) -> String {
    if f.is_nan() {
        return "fNaN".to_owned();
    }
    if f.is_infinite() {
        return if f > 0.0 { "f+Inf" } else { "f-Inf" }.to_owned();
    }
    let text = format!("{f:.8e}");
    let rounded: f64 = text.parse().unwrap_or(f);
    if rounded == rounded.trunc() && rounded.abs() < 1e15 {
        // `+ 0.0` turns -0 into 0.
        format!("i{:.0}", rounded + 0.0)
    } else {
        format!("f{text}")
    }
}

fn only_nulls(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::List(l) => l.iter().all(|e| matches!(e, Value::Null)),
        _ => false,
    }
}

/// The canonical text of a result, one line per row (`canon.go`,
/// `canonRows`).
fn canon_rows(q: &Query, columns: &[String], rows: &[Vec<Value>]) -> Result<String, String> {
    let at = |name: &String| {
        columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| format!("the result has no column {name:?} but {columns:?}"))
    };
    if q.first > columns.len() {
        return Err(format!(
            "the result has {} columns, {} are compared",
            columns.len(),
            q.first
        ));
    }
    let pick: Vec<usize> = if q.columns.is_empty() {
        let n = if q.first == 0 { columns.len() } else { q.first };
        (0..n).collect()
    } else {
        q.columns.iter().map(at).collect::<Result<_, _>>()?
    };
    let sets: Vec<usize> = q.sets.iter().map(at).collect::<Result<_, _>>()?;
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let mut b = String::new();
        for (n, i) in pick.iter().enumerate() {
            if n > 0 {
                b.push('|');
            }
            match &row[*i] {
                Value::List(l) if sets.contains(i) => {
                    let mut items = Vec::with_capacity(l.len());
                    for e in l.iter().filter(|e| !only_nulls(e)) {
                        let mut t = String::new();
                        canon(&mut t, e)?;
                        items.push(t);
                    }
                    items.sort_unstable();
                    let _ = write!(b, "[{}]", items.join(","));
                }
                v => canon(&mut b, v)?,
            }
        }
        lines.push(b);
    }
    if !q.ordered {
        lines.sort_unstable();
    }
    Ok(lines.join("\n"))
}

/// The 128-bit FNV-1a hash of `text`, in hexadecimal
/// (<http://www.isthe.com/chongo/tech/comp/fnv/>, public domain).
fn digest(text: &str) -> String {
    let h = text
        .bytes()
        .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128, |h, b| {
            (h ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
        });
    format!("{h:032x}")
}

/// The start of `text`, at a character boundary.
fn start_of(text: &str) -> &str {
    let mut end = text.len().min(TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Reads the result of one statement to its end.
async fn read(
    session: &Session,
    gql: &str,
    p: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), lpg::Error> {
    let mut stream = session.execute(gql, p).await?;
    let columns = stream.columns().to_vec();
    let mut rows = Vec::new();
    while let Some(r) = stream.next().await? {
        rows.push(r);
    }
    Ok((columns, rows))
}

/// The nodes and edges created less those deleted.
fn changed(c: &lpg::Counters) -> (i64, i64) {
    (
        c.nodes_created.cast_signed() - c.nodes_deleted.cast_signed(),
        c.edges_created.cast_signed() - c.edges_deleted.cast_signed(),
    )
}

/// Runs the statements of `op` in one transaction each; the nodes and edges
/// that they created less those they deleted, and the error that ended it.
async fn batch(session: &Session, job: &Job, op: &Operation) -> ((i64, i64), Option<String>) {
    let mut total = (0, 0);
    for (i, (at, p)) in op.steps.iter().enumerate() {
        let step = async {
            let mut stream = session.execute(&job.statements[*at], p.clone()).await?;
            while stream.next().await?.is_some() {}
            Ok::<_, lpg::Error>(stream.summary().map(|s| changed(&s.counters)))
        };
        match step.await {
            Ok(c) => {
                let (nodes, edges) = c.unwrap_or_default();
                total = (total.0 + nodes, total.1 + edges);
            }
            Err(e) => return (total, Some(format!("step {i}: {e}"))),
        }
    }
    (total, None)
}

/// Runs the statements of `op` in one transaction; the nodes and edges that
/// they created less those they deleted.
async fn transaction(
    session: &Session,
    job: &Job,
    op: &Operation,
) -> Result<(i64, i64), lpg::Error> {
    let tx = session.begin(TransactionOptions::default()).await?;
    let mut created = (0, 0);
    for (at, p) in &op.steps {
        let mut stream = tx.execute(&job.statements[*at], p.clone()).await?;
        while stream.next().await?.is_some() {}
        if let Some(s) = stream.summary() {
            let (nodes, edges) = changed(&s.counters);
            created = (created.0 + nodes, created.1 + edges);
        }
    }
    tx.commit().await?;
    Ok(created)
}

/// `sample` with the nodes and edges that its operation created less those
/// it deleted.
fn with_changes(mut sample: J, (nodes, edges): (i64, i64)) -> J {
    sample["nodes"] = nodes.into();
    sample["edges"] = edges.into();
    sample
}

/// Runs the operation `index` once; `expected` is the row count of its
/// compared result, `None` before that, and `bad` skips it.
async fn operation(
    session: &Session,
    job: &Job,
    phase: &Phase,
    index: usize,
    expected: Option<usize>,
    bad: bool,
) -> J {
    let op = &job.ops[index];
    let sample = |outcome: &str, ns: u128, rows: usize| {
        json!({
            "phase": phase.name, "op": index, "outcome": outcome,
            "ns": u64::try_from(ns).unwrap_or(u64::MAX), "rows": rows,
        })
    };
    let failed = |outcome: &str, ns: u128, rows: usize, error: String| {
        let mut s = sample(outcome, ns, rows);
        s["error"] = error.into();
        s
    };
    if bad {
        return sample("skipped", 0, 0);
    }
    let start = Instant::now();
    if op.mode == Mode::Batch {
        let (created, error) = batch(session, job, op).await;
        let ns = start.elapsed().as_nanos();
        let s = match error {
            None => sample("ok", ns, 0),
            Some(e) => failed("failed", ns, 0, e),
        };
        return with_changes(s, created);
    }
    if op.mode == Mode::Transaction {
        let r = transaction(session, job, op).await;
        let ns = start.elapsed().as_nanos();
        let created = r.as_ref().copied().unwrap_or_default();
        let s = match r {
            Ok(created) if created == op.creates => sample("ok", ns, 0),
            Ok((nodes, edges)) => failed(
                "wrong",
                ns,
                0,
                format!(
                    "created {nodes} nodes and {edges} edges, expected {} and {}",
                    op.creates.0, op.creates.1
                ),
            ),
            Err(e) => failed("failed", ns, 0, e.to_string()),
        };
        return with_changes(s, created);
    }
    let (at, p) = &op.steps[0];
    let r = read(session, &job.statements[*at], p.clone()).await;
    let ns = start.elapsed().as_nanos();
    let (columns, rows) = match r {
        Ok(r) => r,
        Err(e) => return failed("failed", ns, 0, e.to_string()),
    };
    if phase.digest {
        match canon_rows(&job.queries[op.query], &columns, &rows) {
            Ok(text) => {
                let mut s = sample("ok", ns, rows.len());
                s["digest"] = digest(&text).into();
                s["text"] = start_of(&text).into();
                s
            }
            Err(e) => failed("failed", ns, rows.len(), e),
        }
    } else if let Some(want) = expected.filter(|w| *w != rows.len()) {
        failed(
            "wrong",
            ns,
            rows.len(),
            format!("{} rows, {want} when its result was compared", rows.len()),
        )
    } else {
        sample("ok", ns, rows.len())
    }
}

fn emit(v: &J) {
    println!("{v}");
}

const GRAPH: &str = "/public/lpg";

/// The longest wait for one index build.
const INDEX_LIMIT: Duration = Duration::from_secs(600);

/// Whether every index is online.
async fn online(session: &Session) -> Result<bool, Failure> {
    let (columns, rows) = read(session, "CALL show_indexes()", Parameters::new()).await?;
    let state = columns
        .iter()
        .position(|c| c == "state")
        .ok_or_else(|| format!("show_indexes has no column state but {columns:?}"))?;
    Ok(rows.iter().all(|r| r[state] == Value::string("ONLINE")))
}

/// Loads `{"dir", "integer_ids", "nodes": [[file, [label]]], "edges": [[file,
/// type]], "indexes": [[label, property]]}` into a new database, and prints
/// the time of each part.
async fn load(args: &[String]) -> Result<(), Failure> {
    let [directory, memory, load, reports] = args else {
        return Err(USAGE.into());
    };
    let load: J = serde_json::from_slice(&std::fs::read(load)?)?;
    let pair = |v: &J| -> Result<(String, J), String> {
        match v.as_array().map(Vec::as_slice) {
            Some([J::String(a), b]) => Ok((a.clone(), b.clone())),
            _ => Err(format!("{v} is not a pair")),
        }
    };
    let mut nodes = Vec::new();
    for v in list(&load, "nodes")? {
        let (file, labels) = pair(v)?;
        let mut f = InputFile::new(&file);
        f.labels = strings(&json!({ "labels": labels }), "labels")?;
        nodes.push(f);
    }
    let mut edges = Vec::new();
    for v in list(&load, "edges")? {
        let (file, ty) = pair(v)?;
        let mut f = InputFile::new(&file);
        f.edge_type = ty.as_str().map(str::to_owned);
        edges.push(f);
    }
    let dir = string(&load, "dir")?;
    let mut request = ImportRequest::csv(GRAPH, dir, nodes, edges, "import-report.jsonl");
    request.mode = ImportMode::FastLoad;
    request.id_type = if get(&load, "integer_ids")? == &J::Bool(true) {
        IdType::Integer
    } else {
        IdType::String
    };
    request.report_location = reports.into();
    let db = Database::create(
        Path::new(directory),
        Arc::new(FsStorage),
        memory.parse()?,
        "bench",
        Options::new(Arc::new(AllowAll)),
    )
    .await?;
    let session = db.session("bench", None, None).await?;
    let start = Instant::now();
    session.import(request).await?;
    let imported = start.elapsed();
    // Indexes are built online, here one after the other: with a small cache
    // the memory of 16 builds at once passes the cap, and a build that fails
    // leaves its index POPULATING until the next open (rmp #537).
    for v in list(&load, "indexes")? {
        let (label, property) = pair(v)?;
        let property = property.as_str().ok_or("a property is not a string")?;
        session
            .create_index(GRAPH, IndexKind::Range, Entity::Node, &label, &[property])
            .await?;
        let created = Instant::now();
        while !online(&session).await? {
            if created.elapsed() > INDEX_LIMIT {
                return Err(format!("the index on {label}.{property} is not online").into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let indexed = start.elapsed();
    drop(session);
    db.close().await?;
    emit(&json!({
        "import_s": imported.as_secs_f64(),
        "indexes_s": (indexed - imported).as_secs_f64(),
        "close_s": (start.elapsed() - indexed).as_secs_f64(),
    }));
    Ok(())
}

async fn run(args: &[String]) -> Result<(), Failure> {
    let [directory, memory, job_path, samples] = args else {
        return Err(USAGE.into());
    };
    let db = Database::open(
        Path::new(directory),
        Arc::new(FsStorage),
        memory.parse()?,
        Options::new(Arc::new(AllowAll)),
    )
    .await?;
    let text: J = serde_json::from_slice(&std::fs::read(job_path)?)?;
    let setup = db.session("bench", None, None).await?;
    let values = datetimes(&text, &setup).await?;
    drop(setup);
    let job = Arc::new(Job::parse(&text, &values)?);
    drop(text);
    let mut out = std::io::BufWriter::new(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(samples)?,
    );
    emit(&json!({"event": "connected", "agent": "lpg in process", "protocol": "none"}));
    let mut rows: Arc<Vec<Option<usize>>> = Arc::new(vec![None; job.ops.len()]);
    let mut bad: Arc<Vec<bool>> = Arc::new(vec![false; job.ops.len()]);
    let mut lines = std::io::stdin().lock().lines();
    for (n, phase) in job.phases.iter().enumerate() {
        let mut sessions = Vec::with_capacity(phase.lanes.len());
        for _ in &phase.lanes {
            let s = db.session("bench", None, None).await?;
            s.set_limits(Limits {
                time: job.timeout,
                ..Limits::default()
            });
            sessions.push(s);
        }
        emit(&json!({"event": "ready", "phase": phase.name}));
        lines
            .next()
            .ok_or_else(|| format!("the harness did not start phase {}", phase.name))??;
        let start = Instant::now();
        let mut lanes = tokio::task::JoinSet::new();
        for (lane, session) in sessions.into_iter().enumerate() {
            let (job, rows, bad) = (job.clone(), rows.clone(), bad.clone());
            lanes.spawn(async move {
                let phase = &job.phases[n];
                let mut samples = Vec::with_capacity(phase.lanes[lane].len());
                for &i in &phase.lanes[lane] {
                    let mut s = operation(&session, &job, phase, i, rows[i], bad[i]).await;
                    s["lane"] = lane.into();
                    samples.push(s);
                }
                samples
            });
        }
        let mut done = Vec::with_capacity(phase.lanes.len());
        while let Some(samples) = lanes.join_next().await {
            done.push(samples?);
        }
        let elapsed = start.elapsed();
        for s in done.iter().flatten() {
            writeln!(out, "{s}")?;
        }
        if phase.digest {
            let (rows, bad) = (Arc::make_mut(&mut rows), Arc::make_mut(&mut bad));
            for s in done.iter().flatten() {
                let i = index(&s["op"])?;
                if s["outcome"] == "ok" {
                    rows[i] = Some(index(&s["rows"])?);
                } else {
                    bad[i] = true;
                }
            }
        }
        out.flush()?;
        // The client is lpg itself: its CPU time is the server's.
        emit(&json!({
            "event": "done", "phase": phase.name,
            "elapsed_ns": u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
            "client_user_us": null, "client_system_us": null, "client_max_rss_kib": null,
        }));
    }
    db.close().await?;
    Ok(())
}

const USAGE: &str = "usage: compare3_inprocess run DIRECTORY MEMORY_BYTES JOB SAMPLES
       compare3_inprocess load DIRECTORY MEMORY_BYTES LOAD REPORTS";

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            match args.split_first().map(|(c, rest)| (c.as_str(), rest)) {
                Some(("run", rest)) => run(rest).await,
                Some(("load", rest)) => load(rest).await,
                _ => Err(USAGE.into()),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(v: &Value) -> String {
        let mut b = String::new();
        canon(&mut b, v).expect("the value has a canonical text");
        b
    }

    /// The vectors of `compare3/driver/driver_test.go`.
    #[test]
    fn vectors() {
        let list = |v: Vec<Value>| Value::List(v.into());
        for (v, want) in [
            (Value::Null, "n"),
            (Value::Bool(true), "T"),
            (Value::Int(-7), "i-7"),
            (Value::Float(5.0), "i5"),
            (Value::Float(4.999_999_999_99), "i5"),
            (Value::Float(0.1 + 0.2), "f3.00000000e-1"),
            (Value::Float(-1_234_567.891), "f-1.23456789e6"),
            (Value::Float(-0.0), "i0"),
            (Value::Float(f64::NAN), "fNaN"),
            (Value::string("é|\n"), "s4:é|\n"),
            (Value::Date(jiff::civil::date(2012, 1, 2)), "d2012-01-02"),
            (
                Value::LocalDateTime(jiff::civil::date(2012, 1, 2).at(1, 0, 0, 5)),
                "l1325466000000000005",
            ),
            (
                list(vec![
                    Value::Int(1),
                    Value::Null,
                    list(vec![Value::string("a")]),
                ]),
                "[i1,n,[s1:a]]",
            ),
            (
                Value::Record(
                    vec![
                        (Arc::from("b"), Value::Int(2)),
                        (Arc::from("a"), Value::Bool(false)),
                    ]
                    .into(),
                ),
                "{s1:a=F,s1:b=i2}",
            ),
        ] {
            assert_eq!(text(&v), want);
        }
        assert_eq!(digest("i1"), "088095319aab1be95aa0733055ab2d8f");
        assert!(canon(&mut String::new(), &Value::Node(1)).is_err());
    }

    #[test]
    fn rows_are_selected_and_sorted() {
        let mut q = Query {
            columns: vec!["b".into(), "a".into()],
            ordered: false,
            first: 0,
            sets: vec!["a".into()],
        };
        let columns = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let nulls = Value::List(vec![Value::Null, Value::Null].into());
        let set = vec![Value::string("y"), Value::Null, Value::string("x"), nulls];
        let rows = [
            vec![Value::List(set.into()), Value::Int(2), Value::Null],
            vec![Value::List(vec![].into()), Value::Int(1), Value::Null],
        ];
        assert_eq!(
            canon_rows(&q, &columns, &rows).as_deref(),
            Ok("i1|[]\ni2|[s1:x,s1:y]")
        );
        q.ordered = true;
        assert_eq!(
            canon_rows(&q, &columns, &rows).as_deref(),
            Ok("i2|[s1:x,s1:y]\ni1|[]")
        );
        assert!(canon_rows(&q, &columns[..1], &rows).is_err());
        // The first columns by position.
        (q.columns, q.sets, q.first) = (Vec::new(), Vec::new(), 2);
        assert_eq!(canon_rows(&q, &columns, &rows[1..]).as_deref(), Ok("[]|i1"));
        q.first = 4;
        assert!(canon_rows(&q, &columns, &rows).is_err());
    }
}
