//! The database, ingestion, maintenance, read, query and algorithm tasks
//! (TS-30 Benchmark framework, Tasks; rmp #119, #120), after Apache
//! Lucene's index and read tasks (`lucene/benchmark/src/java/org/apache/
//! lucene/benchmark/byTask/tasks/` @ `3d903e3`, Apache-2.0: `CreateIndexTask`,
//! `OpenIndexTask`, `CloseIndexTask`, `AddDocTask`, `UpdateDocTask`,
//! `CommitIndexTask`, `ResetSystemEraseTask`, `ResetSystemSoftTask`,
//! `OpenReaderTask`, `ReadTask`, `SearchTravTask`). Each module names the
//! tasks it registers:
//!
//! * [`db`]: lifecycle, cold and warm;
//! * [`ingest`]: bulk and transactional imports, GQL writes, the graph
//!   digest;
//! * [`maint`]: commit, checkpoint, indexes, constraints, backup, restore,
//!   migration, integrity check, recovery;
//! * [`read`]: sessions, queries, PROFILE, EXPLAIN, graph primitives;
//! * [`algo`]: algorithm calls and their phases;
//! * [`values`]: property values of every type lpg stores;
//! * `bolt`: the Bolt endpoints (rmp #518; feature `bolt`).
//!
//! Tasks use lpg's public API; only the engine's `Tuning` comes from the
//! `bench` feature (`lpg::bench::tuning`, DECISION 1571 on rmp #113), and
//! the algorithm phases from `lpg::bench::algo` (rmp #196).

pub mod algo;
#[cfg(feature = "bolt")]
pub mod bolt;
pub mod db;
pub mod ingest;
pub mod maint;
pub mod read;
pub mod values;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use lpg::Value;
use lpg::auth::{Action, Authoriser, BoxFuture, Object};

use crate::digest::RowDigest;
use crate::run::PerfRunData;
use crate::task::{Registry, TaskError};

/// The owner of the databases a run creates, and the principal of its
/// sessions.
pub const OWNER: &str = "lpg-bench";

/// The graph the tasks load and read: lpg's default graph.
pub const GRAPH: &str = "/public/lpg";

/// Registers every task of this module.
pub fn register(r: &mut Registry) {
    db::register(r);
    ingest::register(r);
    maint::register(r);
    read::register(r);
    algo::register(r);
    #[cfg(feature = "bolt")]
    bolt::register(r);
}

/// Allows every request: the benchmark measures the engine, not an
/// authorisation policy.
pub struct AllowAll;

/// The answer of [`AllowAll`]: a future that is ready with `true` at its
/// first poll. It is zero-sized, so boxing it allocates no heap block
/// (`Box::new` does not allocate for a zero-sized type, by the `std::boxed`
/// documentation, Memory layout), whereas `async { true }` keeps a 1-byte
/// state and cost one block per authorisation inside lpg's measured
/// windows (rmp #298).
#[derive(Debug, Clone, Copy, Default)]
pub struct Allowed;

impl Future for Allowed {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<bool> {
        Poll::Ready(true)
    }
}

impl Authoriser for AllowAll {
    fn authorise<'a>(
        &'a self,
        _principal: &'a str,
        _action: Action,
        _object: &'a Object,
        _owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(Allowed)
    }
}

/// The options of every database of the run: every request allowed, the
/// run's metrics sink.
#[must_use]
pub fn options(run: &PerfRunData) -> lpg::Options {
    lpg::Options::new(Arc::new(AllowAll)).with_metrics(run.metrics_sink())
}

/// An lpg error as a task outcome: 51N72 and 51N73 (a memory or spill
/// limit) are refusals; 25N14 of a transaction stopped by its time limit
/// (the task time limit of the executor) is a time-out; every other error
/// a failure. All keep the run going and are reported (Reporting honesty,
/// rule 2).
#[must_use]
pub fn lpg_err(what: &str, e: &lpg::Error) -> TaskError {
    let text = format!("{what}: {} {}", e.code(), e.message());
    match e.code() {
        "51N72" | "51N73" => TaskError::Refused(text),
        // lpg's 25N14 names the reason ("the transaction was timed out",
        // `src/api/status.rs` `Reason::error`).
        "25N14" if e.message().contains("timed out") => TaskError::TimedOut(text),
        _ => TaskError::Failed(text),
    }
}

thread_local! {
    /// The deadline (`CLOCK_MONOTONIC`, ns) of the task this thread runs,
    /// set by the executor around a measured run that has a time limit.
    static DEADLINE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Sets this thread's task deadline; returns the previous one.
pub(crate) fn set_deadline(d: Option<u64>) -> Option<u64> {
    DEADLINE.with(|c| c.replace(d))
}

/// The deadline of the task this thread runs, if it has a time limit.
#[must_use]
pub fn deadline() -> Option<u64> {
    DEADLINE.with(std::cell::Cell::get)
}

/// Whether `e` aborted a transaction for its concurrency alone: a
/// serialization failure (25N11) or a deadlock (50N05), the errors after
/// which sprint 9's parallel load runs a batch again (lpg
/// `src/test_support/datasets/ingest.rs` `concurrency_abort`; TS-15).
#[must_use]
pub fn concurrency_abort(e: &lpg::Error) -> bool {
    matches!(e.code(), "25N11" | "50N05")
}

/// A fatal error naming a missing piece of state.
pub(crate) fn fatal(text: impl Into<String>) -> TaskError {
    TaskError::Fatal(text.into())
}

/// The open database of the run.
///
/// # Errors
///
/// Fatal when none is open: the algorithm is malformed.
pub fn database(run: &PerfRunData) -> Result<lpg::Database, TaskError> {
    run.database()
        .clone()
        .ok_or_else(|| fatal("no open database: run CreateDatabase or OpenDatabase first"))
}

/// Splits task parameters on commas outside quotes, parentheses and
/// brackets; `key=value` parts are named, the others positional.
#[must_use]
pub fn split_params(text: Option<&str>) -> (Vec<String>, BTreeMap<String, String>) {
    let mut pos = Vec::new();
    let mut named = BTreeMap::new();
    let Some(text) = text else {
        return (pos, named);
    };
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    for p in parts.into_iter().map(str::trim).filter(|p| !p.is_empty()) {
        match p.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() && !k.contains(char::is_whitespace) => {
                named.insert(k.trim().to_owned(), v.trim().to_owned());
            }
            _ => pos.push(p.to_owned()),
        }
    }
    (pos, named)
}

/// A parameter or property value: an integer, a float, `true`/`false`, a
/// map literal `{key: value, …}` (keys are names or quoted text; values
/// are task values, recursively, and `[v, …]` is a list inside a map), or
/// a string (quotes removed).
///
/// # Errors
///
/// A malformed map literal: unbalanced brackets, an entry without `:`, an
/// empty or repeated key.
pub fn parse_value(text: &str) -> Result<Value, String> {
    let t = text.trim();
    if t.starts_with('{') {
        return parse_map(t);
    }
    Ok(scalar_value(t))
}

fn scalar_value(t: &str) -> Value {
    if let Ok(i) = t.parse::<i64>() {
        return Value::Int(i);
    }
    if t.contains(['.', 'e', 'E'])
        && let Ok(x) = t.parse::<f64>()
        && x.is_finite()
    {
        return Value::Float(x);
    }
    match t {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    Value::string(unquote(t))
}

fn unquote(t: &str) -> &str {
    t.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| t.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(t)
}

/// Splits `text` on `sep` outside quotes and brackets.
///
/// # Errors
///
/// Unbalanced brackets or quotes.
pub(crate) fn split_top(text: &str, sep: char) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => {
                depth -= 1;
                if depth < 0 {
                    return Err(format!("unbalanced `{c}` in {text:?}"));
                }
            }
            (None, c) if c == sep && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    if depth != 0 || quote.is_some() {
        return Err(format!("unbalanced brackets or quotes in {text:?}"));
    }
    parts.push(&text[start..]);
    Ok(parts)
}

/// A value inside a map literal: a map, a list or a scalar.
fn inner_value(t: &str) -> Result<Value, String> {
    let t = t.trim();
    if t.starts_with('{') {
        return parse_map(t);
    }
    if let Some(body) = t.strip_prefix('[') {
        let body = body
            .strip_suffix(']')
            .ok_or_else(|| format!("a list without `]`: {t:?}"))?;
        if body.trim().is_empty() {
            return Ok(Value::List(Vec::new().into()));
        }
        let items = split_top(body, ',')?
            .into_iter()
            .map(inner_value)
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(Value::List(items.into()));
    }
    Ok(scalar_value(t))
}

fn parse_map(t: &str) -> Result<Value, String> {
    let body = t
        .strip_prefix('{')
        .and_then(|b| b.strip_suffix('}'))
        .ok_or_else(|| format!("a map literal must end with `}}`: {t:?}"))?;
    let mut fields: Vec<(Arc<str>, Value)> = Vec::new();
    if !body.trim().is_empty() {
        for entry in split_top(body, ',')? {
            let kv = split_top(entry, ':')?;
            if kv.len() < 2 {
                return Err(format!("map entry {:?} has no `key: value`", entry.trim()));
            }
            let key = unquote(kv[0].trim());
            if key.is_empty() {
                return Err(format!("map entry {:?} has an empty key", entry.trim()));
            }
            if fields.iter().any(|(k, _)| &**k == key) {
                return Err(format!("map key {key:?} appears twice in {t:?}"));
            }
            // The value is the rest after the first `:` (a time value may
            // hold more colons).
            let first = entry.find(':').expect("split found a colon");
            fields.push((Arc::from(key), inner_value(&entry[first + 1..])?));
        }
    }
    Ok(Value::Record(fields.into()))
}

/// A byte size: an integer with an optional `K`, `M`, `G` or `T` suffix
/// (binary multiples, an optional `iB` or `B` after it).
///
/// # Errors
///
/// Any other text.
pub fn parse_bytes(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let t = t
        .strip_suffix("iB")
        .or_else(|| t.strip_suffix('B'))
        .unwrap_or(t);
    let (num, shift) = match t.chars().last() {
        Some('K' | 'k') => (&t[..t.len() - 1], 10),
        Some('M' | 'm') => (&t[..t.len() - 1], 20),
        Some('G' | 'g') => (&t[..t.len() - 1], 30),
        Some('T' | 't') => (&t[..t.len() - 1], 40),
        _ => (t, 0),
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|e| format!("{text:?} is not a byte size: {e}"))?;
    n.checked_mul(1u64 << shift)
        .ok_or_else(|| format!("{text:?} overflows 64 bits"))
}

/// The memory cap of `memory.cap` (absolute bytes, or `<p>%` of
/// `db_bytes`, the size of the database files). Pure.
///
/// # Errors
///
/// A malformed value, or a percentage without database files.
pub fn resolve_cap(spec: &str, db_bytes: u64) -> Result<u64, String> {
    let s = spec.trim();
    if let Some(p) = s.strip_suffix('%') {
        let pct: f64 = p
            .trim()
            .parse()
            .map_err(|e| format!("memory.cap={spec:?}: {e}"))?;
        if !(pct.is_finite() && pct > 0.0) {
            return Err(format!("memory.cap={spec:?}: the percentage must be > 0"));
        }
        if db_bytes == 0 {
            return Err(format!(
                "memory.cap={spec:?} is a percentage of the database size, and the database \
                 location holds no file yet; give an absolute cap to create a database"
            ));
        }
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        return Ok((db_bytes as f64 * pct / 100.0).ceil() as u64);
    }
    parse_bytes(s).map_err(|e| format!("memory.cap: {e}"))
}

/// A duration: a number with `ms`, `s`, `min` or `h` (seconds without a
/// unit).
///
/// # Errors
///
/// Any other text.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let t = text.trim();
    let (num, mul) = if let Some(n) = t.strip_suffix("ms") {
        (n, 1e-3)
    } else if let Some(n) = t.strip_suffix("min") {
        (n, 60.0)
    } else if let Some(n) = t.strip_suffix('h') {
        (n, 3600.0)
    } else if let Some(n) = t.strip_suffix('s') {
        (n, 1.0)
    } else {
        (t, 1.0)
    };
    let x: f64 = num
        .trim()
        .parse()
        .map_err(|e| format!("{text:?} is not a duration: {e}"))?;
    Duration::try_from_secs_f64(x * mul).map_err(|e| format!("{text:?}: {e}"))
}

/// The engine settings from the `tuning.*` properties (TS-30 Properties),
/// the engine's defaults for those not set.
///
/// # Errors
///
/// A malformed property (fatal).
pub fn tuning(run: &PerfRunData) -> Result<lpg::bench::tuning::Tuning, TaskError> {
    let cfg = run.config();
    let mut t = lpg::bench::tuning::Tuning::default();
    let bad = |k: &str, e: String| fatal(format!("{k}: {e}"));
    if let Some(v) = cfg.get_str("tuning.checkpoint_interval") {
        t.checkpoint_interval =
            parse_duration(v).map_err(|e| bad("tuning.checkpoint_interval", e))?;
    }
    if let Some(v) = cfg.get_str("tuning.checkpoint_commits") {
        t.checkpoint_commits = v
            .trim()
            .parse()
            .map_err(|e| bad("tuning.checkpoint_commits", format!("{e}")))?;
    }
    if let Some(v) = cfg.get_str("tuning.checkpoint_wal_bytes") {
        t.checkpoint_wal_bytes =
            parse_bytes(v).map_err(|e| bad("tuning.checkpoint_wal_bytes", e))?;
    }
    if let Some(v) = cfg.get_str("tuning.gc_interval") {
        t.gc_interval = parse_duration(v).map_err(|e| bad("tuning.gc_interval", e))?;
    }
    if let Some(v) = cfg.get_str("tuning.cleaner") {
        t.cleaner = v
            .trim()
            .parse()
            .map_err(|e| bad("tuning.cleaner", format!("{e}")))?;
    }
    Ok(t)
}

/// Reads `stream` to its end into a checksum.
///
/// # Errors
///
/// The stream's error.
pub async fn drain(
    mut stream: lpg::ResultStream,
    ordered: bool,
) -> Result<(RowDigest, lpg::ResultStream), lpg::Error> {
    let mut d = RowDigest::new(ordered);
    while let Some(row) = stream.next().await? {
        d.add(&row);
    }
    Ok((d, stream))
}

/// A session for one read: one of the sessions `OpenSession` holds open,
/// or, without `OpenSession`, one opened for this read and closed after it
/// (Lucene `ReadTask`: the shared reader, or one of its own).
pub struct Lease {
    session: Option<lpg::Session>,
    pooled: bool,
    /// The session's limits before the task deadline was applied.
    restore: Option<lpg::Limits>,
}

impl Lease {
    /// The session.
    #[must_use]
    pub fn session(&self) -> &lpg::Session {
        self.session.as_ref().expect("held until released")
    }

    /// Gives the session back: to the pool when it came from it, else it
    /// is dropped (closed).
    pub fn release(mut self, run: &PerfRunData) {
        if let (Some(s), Some(l)) = (&self.session, self.restore.take()) {
            s.set_limits(l);
        }
        if let Some(s) = self.session.take()
            && self.pooled
            && run.ext().sessions_open()
        {
            run.sessions().push(s);
        }
    }
}

/// A session for one read (see [`Lease`]). A pooled session is taken
/// from the pool, or opened and added to it when every pooled session is
/// in use by another thread (a session runs one request at a time,
/// FR-SES-004).
///
/// # Errors
///
/// No open database (fatal), or the session cannot open.
///
/// Under a task time limit ([`deadline`]) the session's statements get
/// lpg's transaction time limit (`Limits::time`, FR-API-007) of the time
/// left, so that lpg stops a statement past the deadline at its next
/// status check (25N14); the session's own limits come back on
/// [`Lease::release`].
pub fn lease(run: &PerfRunData) -> Result<Lease, TaskError> {
    let pooled = run.ext().sessions_open();
    let pooled_session = if pooled { run.sessions().pop() } else { None };
    let session = match pooled_session {
        Some(s) => s,
        None => {
            let db = database(run)?;
            run.block_on(db.session(OWNER, None, None))
                .map_err(|e| lpg_err("open a session", &e))?
        }
    };
    let mut restore = None;
    if let Some(d) = deadline() {
        let left = Duration::from_nanos(d.saturating_sub(crate::probes::mono_ns()).max(1_000_000));
        let old = session.limits();
        let time = old.time.map_or(left, |t| t.min(left));
        session.set_limits(lpg::Limits {
            time: Some(time),
            ..old
        });
        restore = Some(old);
    }
    Ok(Lease {
        session: Some(session),
        pooled,
        restore,
    })
}

/// Runs `gql` on `session` to its end; returns its checksum and summary.
///
/// # Errors
///
/// The statement's error.
pub fn run_gql(
    run: &PerfRunData,
    session: &lpg::Session,
    gql: &str,
    params: lpg::Parameters,
) -> Result<(RowDigest, Option<lpg::Summary>), lpg::Error> {
    let ordered = crate::digest::orders_rows(gql);
    run.block_on(async {
        let st = session.execute(gql, params).await?;
        let (d, st) = drain(st, ordered).await?;
        Ok((d, st.summary().cloned()))
    })
}

/// A required count property, at least 1.
///
/// # Errors
///
/// A missing or malformed property (fatal).
pub fn prop_usize(run: &PerfRunData, name: &str) -> Result<usize, TaskError> {
    let v = run
        .config()
        .get_str(name)
        .map(str::to_owned)
        .ok_or_else(|| fatal(format!("the property {name} is required and not set")))?;
    let n: usize = v
        .trim()
        .parse()
        .map_err(|e| fatal(format!("{name}={v:?}: {e}")))?;
    if n == 0 {
        return Err(fatal(format!("{name} must be at least 1")));
    }
    Ok(n)
}
