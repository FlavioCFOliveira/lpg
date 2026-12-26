//! Session, query and graph-primitive tasks (TS-30 Tasks: Sessions,
//! Queries, Graph primitives; rmp #120), after Lucene's `OpenReaderTask`,
//! `ReadTask` and `SearchTravTask` (`lucene/benchmark/.../byTask/tasks/` @
//! `3d903e3`, Apache-2.0) and luceneutil's result checks
//! (`src/main/perf/SearchPerfTest.java:743-778`, `src/python/benchUtil.py:210`
//! `verifySame` @ `0617f58`, Apache-2.0).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `OpenSession`, `CloseSession` | hold sessions open for the later reads, or close them | 1 |
//! | `Query` | the next `QueryMaker` query, its first 1 024 rows (one API batch) | 1 |
//! | `QueryAll` | the next query, every row | rows |
//! | `Profile` | the next query under PROFILE, every row; the operators' counters are recorded | 1 |
//! | `Explain` | parse, bind and plan of the next query | 1 |
//! | `TxRead(isolation)` | the next query, every row, in an explicit `snapshot` or `serializable` transaction, committed | 1 |
//! | `Expand(k, type, direction[, label=N][, key=id])` | `MATCH (s:L {key: $s})-[:T]->…(x)` over *k* hops from a sampled start | rows |
//! | `ShortestPath([label=N][, key=id][, routine=…])` | `gds.shortestPath.dijkstra.stream` (or `routine`) between two sampled nodes | rows |
//! | `ShortestPath(form=gql[, type=T][, label=N][, key=id])` | GQL path search, `MATCH p = ANY SHORTEST (s:L {key: $s})-[:T]->{1,}(t:L {key: $t}) RETURN PATH_LENGTH(p)`, between two sampled nodes (GQL path search, rmp #200) | rows |
//! | `LookupByIndex(label=N, key=id)` | `MATCH (n:L {key: $v}) RETURN n` for a sampled key | rows |
//! | `ScanLabel(label=N)` | `MATCH (n:L) RETURN n` | rows |
//!
//! **Sessions** (Lucene `OpenReader` semantics). After `OpenSession`, the
//! reads share the run's pooled sessions: a read takes one and gives it
//! back; a session runs one request at a time (FR-SES-004), so the pool
//! grows to the number of threads reading at once. Without `OpenSession`,
//! each read opens and closes its own session inside its measured
//! interval.
//!
//! **Result checks.** Each execution's checksum ([`crate::digest`]: rows in
//! order when the query has `ORDER BY`, else their multiset; floats by
//! bits) is recorded as the result check `<task> | <category> | <query and
//! parameters> | data v<n>`, `n` the run's data version (writes so far):
//! executions of one query with the same parameters must agree across
//! threads and rounds while no write ran, and across competitors (TS-30
//! Correctness). A read during which a write committed is not checked;
//! the end-of-run section "result checks of reads" gives, per task, its
//! reads, how many were checked and how many were not because a write
//! overlapped them (rmp #213), and the results file holds the same counts
//! (`read_checks`). `Query` checks only a complete result, or an
//! ordered one: the first rows of an unordered result are any subset. An
//! `expected` row count or checksum (task-file comment, or the task
//! parameter `expected=`) fails the run on a mismatch, printing both.
//!
//! **Start nodes** of the primitives: sampled once per task clone in the
//! unmeasured `setup` by `MATCH (n:L) RETURN n.key LIMIT 1000` (or the
//! task parameter `sample=<GQL>` whose first column holds keys), then
//! drawn per run from the thread's stream.

use std::collections::BTreeMap;

use lpg::{Parameters, Value};
use rand::RngExt;

use super::ingest::quote;
use super::{GRAPH, drain, fatal, lease, lpg_err, split_params};
use crate::digest::{RowDigest, matches_expected, orders_rows};
use crate::feeds::query_maker::Query;
use crate::task::{CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// Rows of the first batch of a result (lpg's API pulls at most 1 024 rows
/// per batch, `src/api/mod.rs`).
pub const FIRST_BATCH: u64 = 1024;

/// Checks `digest` (a [`RowDigest::finish`] text) against `expected` and
/// records it under `key` at data version `v0` (module documentation).
///
/// # Errors
///
/// Fatal on a mismatch with `expected`, or with an earlier execution.
pub fn check_result(
    ctx: &mut TaskCtx<'_>,
    key: &str,
    digest: &str,
    v0: u64,
    expected: Option<&str>,
) -> Result<(), TaskError> {
    crate::ext::record_text(ctx, "checksum", digest);
    // The planted wrong result (`planted.wrong`) is wrong for the expected
    // result too, not only for the other processes of a comparison.
    if let Some(e) = expected
        && (crate::task::planted_wrong() || !matches_expected(digest, e))
    {
        return Err(TaskError::Fatal(format!(
            "result {key}: expected {e}, got {digest}"
        )));
    }
    let task = key.split(" | ").next().unwrap_or(key);
    if !ctx.run.ext().stable_since(v0) {
        crate::ext::record(ctx, "unchecked", 1.0);
        ctx.run
            .ext()
            .count_read(task, crate::ext::ReadCheck::SkippedWrite);
        return Ok(());
    }
    ctx.check(&format!("{key} | data v{v0}"), digest)?;
    ctx.run
        .ext()
        .count_read(task, crate::ext::ReadCheck::Checked);
    Ok(())
}

fn next_query(ctx: &TaskCtx<'_>) -> Result<Query, TaskError> {
    let mut s = ctx.run.sources();
    s.queries(ctx.run)?.next_query()
}

fn identity(q: &Query) -> String {
    format!("{} {:?}", q.gql, q.params)
}

/// The query tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Query,
    QueryAll,
    Profile,
    Explain,
    TxRead(lpg::Isolation),
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Query => "Query",
            Kind::QueryAll => "QueryAll",
            Kind::Profile => "Profile",
            Kind::Explain => "Explain",
            Kind::TxRead(_) => "TxRead",
        }
    }
}

#[derive(Clone)]
struct QueryTask {
    kind: Kind,
    q: Option<Query>,
}

/// The sums of the operators' PROFILE counters (`ProfileStats`) of a
/// plan: rows of the root, then batches, entries read, hits, misses,
/// operator time and the algorithm phase fields summed, and the largest
/// peak memory.
fn profile_figures(d: &lpg::PlanDescription, out: &mut BTreeMap<&'static str, f64>, root: bool) {
    if let Some(p) = &d.profile {
        #[allow(clippy::cast_precision_loss)]
        {
            if root {
                *out.entry("profile.rows").or_default() += p.rows as f64;
            }
            *out.entry("profile.batches").or_default() += p.batches as f64;
            *out.entry("profile.calls").or_default() += p.calls as f64;
            *out.entry("profile.entries_read").or_default() += p.entries_read as f64;
            *out.entry("profile.tx_entries").or_default() += p.tx_entries as f64;
            *out.entry("profile.hits").or_default() += p.hits as f64;
            *out.entry("profile.misses").or_default() += p.misses as f64;
            *out.entry("profile.time_ns").or_default() += p.time_ns as f64;
            *out.entry("profile.algo_projection_ns").or_default() += p.algo_projection_ns as f64;
            *out.entry("profile.algo_compute_ns").or_default() += p.algo_compute_ns as f64;
            let peak = out.entry("profile.peak_memory").or_default();
            *peak = peak.max(p.peak_memory as f64);
            let pp = out
                .entry("profile.algo_projection_peak_memory")
                .or_default();
            *pp = pp.max(p.algo_projection_peak_memory as f64);
            let cp = out.entry("profile.algo_compute_peak_memory").or_default();
            *cp = cp.max(p.algo_compute_peak_memory as f64);
        }
    }
    for c in &d.children {
        profile_figures(c, out, false);
    }
}

impl PerfTask for QueryTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.q = Some(next_query(ctx)?);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let q = self.q.take().ok_or_else(|| fatal("setup did not run"))?;
        ctx.set_label(&q.category, &identity(&q));
        let v0 = ctx.run.ext().data_version();
        let l = lease(ctx.run)?;
        let run = ctx.run;
        let ordered = orders_rows(&q.gql);
        let kind = self.kind;
        let r: Result<(Option<RowDigest>, Option<lpg::Summary>, u64), lpg::Error> =
            run.block_on(async {
                let s = l.session();
                match kind {
                    Kind::Explain => {
                        let _plan = s.explain(&q.gql, q.params.clone()).await?;
                        Ok((None, None, 1))
                    }
                    Kind::Query => {
                        let mut st = s.execute(&q.gql, q.params.clone()).await?;
                        let mut d = RowDigest::new(ordered);
                        // A result of exactly 1 024 rows counts as partial:
                        // pulling one more row would fetch the next batch
                        // inside the measured interval.
                        let mut complete = true;
                        while let Some(row) = st.next().await? {
                            d.add(&row);
                            if d.rows() == FIRST_BATCH {
                                complete = false;
                                break;
                            }
                        }
                        let checked = (complete || ordered).then_some(d);
                        Ok((checked, None, 1))
                    }
                    Kind::QueryAll | Kind::Profile => {
                        let st = if kind == Kind::Profile {
                            s.profile(&q.gql, q.params.clone()).await?
                        } else {
                            s.execute(&q.gql, q.params.clone()).await?
                        };
                        let (d, st) = drain(st, ordered).await?;
                        let n = d.rows();
                        Ok((
                            Some(d),
                            st.summary().cloned(),
                            if kind == Kind::Profile { 1 } else { n },
                        ))
                    }
                    Kind::TxRead(iso) => {
                        let tx = s
                            .begin(lpg::TransactionOptions {
                                isolation: iso,
                                ..lpg::TransactionOptions::default()
                            })
                            .await?;
                        let r = async {
                            let st = tx.execute(&q.gql, q.params.clone()).await?;
                            drain(st, ordered).await
                        }
                        .await;
                        match r {
                            Ok((d, _)) => {
                                tx.commit().await?;
                                Ok((Some(d), None, 1))
                            }
                            Err(e) => {
                                let _ = tx.rollback().await;
                                Err(e)
                            }
                        }
                    }
                }
            });
        l.release(run);
        let (digest, summary, records) = r.map_err(|e| lpg_err(kind.name(), &e))?;
        if let Some(sum) = &summary {
            if sum.counters.contains_updates() {
                run.ext().bump_data();
            }
            if let Some(plan) = &sum.profile {
                let mut f = BTreeMap::new();
                profile_figures(plan, &mut f, true);
                for (k, v) in f {
                    crate::ext::record(ctx, k, v);
                }
            }
        }
        match digest {
            Some(d) => {
                let key = format!("{} | {} | {}", kind.name(), q.category, identity(&q));
                check_result(ctx, &key, &d.finish(), v0, q.expected.as_deref())?;
            }
            None if kind == Kind::Query => {
                crate::ext::record(ctx, "unchecked", 1.0);
                ctx.run
                    .ext()
                    .count_read(kind.name(), crate::ext::ReadCheck::Partial);
            }
            None => {}
        }
        Ok(records)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(QueryTask {
            kind: self.kind,
            q: None,
        })
    }

    fn check_items(&self) -> Vec<CheckItem> {
        vec![CheckItem::TaskFile {
            property: "tasks.file",
            default: None,
            file: None,
            category: None,
            params: crate::task::TaskParams::QueryMaker,
        }]
    }
}

#[derive(Clone)]
struct OpenSession;

impl PerfTask for OpenSession {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let db = super::database(ctx.run)?;
        let s = ctx
            .run
            .block_on(db.session(super::OWNER, None, None))
            .map_err(|e| lpg_err("OpenSession", &e))?;
        ctx.run.sessions().push(s);
        ctx.run.ext().set_sessions_open(true);
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct CloseSession;

impl PerfTask for CloseSession {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        ctx.run.ext().set_sessions_open(false);
        ctx.run.sessions().clear();
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// A graph primitive.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Primitive {
    Expand {
        k: usize,
        ty: Option<String>,
        dir: String,
    },
    ShortestPath {
        routine: String,
    },
    /// GQL `ANY SHORTEST` over edges of `ty` (any type when `None`).
    AnyShortest {
        ty: Option<String>,
    },
    Lookup,
    Scan,
}

#[derive(Clone)]
struct PrimitiveTask {
    what: Primitive,
    label: String,
    key: String,
    sample: Option<String>,
    expected: Option<String>,
    starts: Vec<Value>,
    params: Parameters,
    id: String,
}

impl PrimitiveTask {
    fn gql(&self) -> String {
        let l = quote(&self.label);
        let k = quote(&self.key);
        match &self.what {
            Primitive::Expand { k: hops, ty, dir } => {
                let rel = match ty {
                    Some(t) => format!("[:{}]", quote(t)),
                    None => "[]".to_owned(),
                };
                let step = match dir.as_str() {
                    "in" => format!("<-{rel}-"),
                    "both" => format!("-{rel}-"),
                    _ => format!("-{rel}->"),
                };
                let mut p = format!("(s:{l} {{{k}: $s}})");
                for i in 1..=*hops {
                    p.push_str(&format!("{step}(x{i})"));
                }
                format!("USE {GRAPH} MATCH {p} RETURN x{hops}")
            }
            Primitive::AnyShortest { ty } => {
                let rel = match ty {
                    Some(t) => format!("[:{}]", quote(t)),
                    None => "[]".to_owned(),
                };
                format!(
                    "USE {GRAPH} MATCH p = ANY SHORTEST (s:{l} {{{k}: $s}})-{rel}->{{1,}}(t:{l} \
                     {{{k}: $t}}) RETURN PATH_LENGTH(p) AS length"
                )
            }
            Primitive::Lookup => format!("USE {GRAPH} MATCH (n:{l} {{{k}: $s}}) RETURN n"),
            Primitive::Scan => format!("USE {GRAPH} MATCH (n:{l}) RETURN n"),
            Primitive::ShortestPath { .. } => String::new(),
        }
    }

    /// The query that samples the start keys (module documentation).
    fn sample_gql(&self) -> String {
        self.sample.clone().unwrap_or_else(|| {
            format!(
                "USE {GRAPH} MATCH (n:{}) RETURN n.{} LIMIT 1000",
                quote(&self.label),
                quote(&self.key)
            )
        })
    }

    fn sample_starts(&mut self, ctx: &TaskCtx<'_>) -> Result<(), TaskError> {
        if !self.starts.is_empty() || matches!(self.what, Primitive::Scan) {
            return Ok(());
        }
        let gql = self.sample_gql();
        let l = lease(ctx.run)?;
        let r = ctx.run.block_on(async {
            let mut st = l.session().execute(&gql, Parameters::new()).await?;
            let mut out = Vec::new();
            while let Some(row) = st.next().await? {
                if let Some(v) = row.into_iter().next()
                    && v != Value::Null
                {
                    out.push(v);
                }
            }
            Ok::<_, lpg::Error>(out)
        });
        l.release(ctx.run);
        self.starts = r.map_err(|e| lpg_err("sample start nodes", &e))?;
        if self.starts.is_empty() {
            return Err(fatal(format!("the start sample {gql} returned no key")));
        }
        Ok(())
    }

    /// The node whose key is `key`, as a node value (`ShortestPath`).
    fn node_of(&self, ctx: &TaskCtx<'_>, key: &Value) -> Result<Value, TaskError> {
        let gql = format!(
            "USE {GRAPH} MATCH (n:{} {{{}: $k}}) RETURN n LIMIT 1",
            quote(&self.label),
            quote(&self.key)
        );
        let l = lease(ctx.run)?;
        let r = ctx.run.block_on(async {
            let mut st = l
                .session()
                .execute(&gql, Parameters::from([("k".to_owned(), key.clone())]))
                .await?;
            let mut v = None;
            while let Some(row) = st.next().await? {
                v = row.into_iter().next();
            }
            Ok::<_, lpg::Error>(v)
        });
        l.release(ctx.run);
        r.map_err(|e| lpg_err("find a start node", &e))?
            .ok_or_else(|| fatal(format!("no node has {} = {key:?}", self.key)))
    }
}

impl PerfTask for PrimitiveTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.sample_starts(ctx)?;
        self.params = Parameters::new();
        let pick = |ctx: &mut TaskCtx<'_>, starts: &[Value]| {
            starts[ctx.rng.random_range(0..starts.len())].clone()
        };
        match &self.what {
            Primitive::Scan => self.id = String::new(),
            Primitive::AnyShortest { .. } => {
                let (a, b) = (pick(ctx, &self.starts), pick(ctx, &self.starts));
                self.id = format!("{a:?} -> {b:?}");
                self.params.insert("s".into(), a);
                self.params.insert("t".into(), b);
            }
            Primitive::ShortestPath { .. } => {
                let (a, b) = (pick(ctx, &self.starts), pick(ctx, &self.starts));
                let (na, nb) = (self.node_of(ctx, &a)?, self.node_of(ctx, &b)?);
                let cfg = Value::Record(
                    vec![
                        (std::sync::Arc::from("sourceNode"), na),
                        (std::sync::Arc::from("targetNode"), nb),
                    ]
                    .into(),
                );
                self.params.insert("configuration".into(), cfg);
                self.id = format!("{a:?} -> {b:?}");
            }
            _ => {
                let s = pick(ctx, &self.starts);
                self.id = format!("{s:?}");
                self.params.insert("s".into(), s);
            }
        }
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let v0 = ctx.run.ext().data_version();
        let l = lease(ctx.run)?;
        let gql = self.gql();
        let params = std::mem::take(&mut self.params);
        let r = ctx.run.block_on(async {
            let st = match &self.what {
                Primitive::ShortestPath { routine } => {
                    l.session().run_algorithm(routine, params).await?
                }
                _ => l.session().execute(&gql, params).await?,
            };
            drain(st, false).await
        });
        l.release(ctx.run);
        let (d, _) = r.map_err(|e| lpg_err("graph primitive", &e))?;
        let rows = d.rows();
        let what = match &self.what {
            Primitive::ShortestPath { routine } => routine.clone(),
            _ => gql,
        };
        ctx.set_label("primitive", &format!("{what} {}", self.id));
        let key = format!("primitive | {what} | {}", self.id);
        check_result(ctx, &key, &d.finish(), v0, self.expected.as_deref())?;
        Ok(rows)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        let mut c = self.clone();
        c.starts.clear();
        Box::new(c)
    }

    fn check_items(&self) -> Vec<CheckItem> {
        let mut out = Vec::new();
        if !matches!(self.what, Primitive::Scan) {
            out.push(CheckItem::Gql {
                what: "start sample".to_owned(),
                text: self.sample_gql(),
                bind: false,
            });
        }
        match &self.what {
            Primitive::ShortestPath { routine } => out.push(CheckItem::NotCheckable {
                what: routine.clone(),
                reason: "its sourceNode and targetNode are nodes sampled from the loaded graph"
                    .to_owned(),
            }),
            _ => out.push(CheckItem::Gql {
                what: "statement".to_owned(),
                text: self.gql(),
                bind: true,
            }),
        }
        out
    }
}

fn primitive(spec: &TaskSpec, what: &str) -> Result<Box<dyn PerfTask>, String> {
    let (pos, named) = split_params(spec.params.as_deref());
    let label = named.get("label").cloned().unwrap_or_else(|| "N".into());
    let key = named.get("key").cloned().unwrap_or_else(|| "id".into());
    let p = match what {
        "Expand" => {
            let k: usize = pos
                .first()
                .or(named.get("k"))
                .ok_or("needs k, the hops: Expand(2, T0, out)")?
                .parse()
                .map_err(|e| format!("k: {e}"))?;
            if k == 0 {
                return Err("k must be at least 1".into());
            }
            let ty = pos
                .get(1)
                .or(named.get("type"))
                .filter(|t| t.as_str() != "*")
                .cloned();
            let dir = pos
                .get(2)
                .or(named.get("direction"))
                .cloned()
                .unwrap_or_else(|| "out".into())
                .to_ascii_lowercase();
            if !matches!(dir.as_str(), "out" | "in" | "both") {
                return Err(format!("direction {dir:?} is not out, in or both"));
            }
            Primitive::Expand { k, ty, dir }
        }
        "ShortestPath" => match named.get("form").map(String::as_str) {
            Some("gql") => {
                if named.contains_key("routine") {
                    return Err("form=gql takes no routine".into());
                }
                Primitive::AnyShortest {
                    ty: named.get("type").filter(|t| t.as_str() != "*").cloned(),
                }
            }
            None | Some("routine") => Primitive::ShortestPath {
                routine: named
                    .get("routine")
                    .cloned()
                    .unwrap_or_else(|| "gds.shortestPath.dijkstra.stream".into()),
            },
            Some(f) => return Err(format!("form {f:?} is not routine or gql")),
        },
        "LookupByIndex" => Primitive::Lookup,
        _ => Primitive::Scan,
    };
    Ok(Box::new(PrimitiveTask {
        what: p,
        label,
        key,
        sample: named.get("sample").cloned(),
        expected: named.get("expected").cloned(),
        starts: Vec::new(),
        params: Parameters::new(),
        id: String::new(),
    }))
}

/// Registers the session, query and primitive tasks.
pub fn register(r: &mut Registry) {
    r.register("OpenSession", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(OpenSession) as Box<dyn PerfTask>)
    });
    r.register("CloseSession", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(CloseSession) as Box<dyn PerfTask>)
    });
    for (name, kind) in [
        ("Query", Kind::Query),
        ("QueryAll", Kind::QueryAll),
        ("Profile", Kind::Profile),
        ("Explain", Kind::Explain),
    ] {
        r.register(name, move |s: &TaskSpec| {
            no_params(s)?;
            Ok(Box::new(QueryTask { kind, q: None }) as Box<dyn PerfTask>)
        });
    }
    r.register("TxRead", |s: &TaskSpec| {
        let (pos, named) = split_params(s.params.as_deref());
        let iso = match pos
            .first()
            .or(named.get("isolation"))
            .map_or("serializable", String::as_str)
            .to_ascii_lowercase()
            .as_str()
        {
            "serializable" => lpg::Isolation::Serializable,
            "snapshot" => lpg::Isolation::Snapshot,
            o => return Err(format!("isolation {o:?} is not serializable or snapshot")),
        };
        Ok(Box::new(QueryTask {
            kind: Kind::TxRead(iso),
            q: None,
        }) as Box<dyn PerfTask>)
    });
    for name in ["Expand", "ShortestPath", "LookupByIndex", "ScanLabel"] {
        r.register(name, move |s: &TaskSpec| primitive(s, name));
    }
}
