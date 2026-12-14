//! The Portal BASE oracle checks and the co-award projection (TS-30
//! Benchmark framework, Suites, `portal-base/`; rmp #125).
//!
//! **Expected values.** The sprint 9 suite (rmp #109) computes its figures
//! with an independent oracle over the raw files and writes them, with the
//! graph digest, to `LPG_DATASETS_DIR/reports/portal-base-<tier>.json`
//! (lpg `src/test_support/datasets/portal_base_tests.rs` `write_report`),
//! in the same run that publishes the benchmark manifest. These tasks read
//! that report: the oracle's figures are the expected values, and nothing
//! of the dataset enters the repository. The GQL is the suite's own
//! (`check_figures`, `check_algorithms`; lpg's own code, MIT).
//!
//! | Task | Measured work | Check | Records |
//! |---|---|---|---|
//! | `PortalBaseOracle(digest)` | none | the graph digest the last load recorded (`graph digest after loading <graph.source>`, rmp #119) equals the report's `graph_digest` | 1 |
//! | `PortalBaseOracle(figures)` | the figure queries | nodes per label, edges per type, the exact price sum in cents, contracting entities, awardees, CPV divisions, NUTS codes, the awardee degree distribution and the three top-10 lists equal the report | queries |
//! | `PortalBaseCoAward` | `INSERT` of one `CO_AWARDED` edge per contract and pair of its awardees, then `SET e:Awardee` on every awardee (GD02) | edges created = the report's co-award edges; labels added = its awardees | edges + labels |
//! | `PortalBaseOracle(coaward)` | WCC, degree and PageRank on the projection | node and edge counts, components, the largest component, isolated awardees, the largest degree, and the scores of the report's PageRank top 10 (relative 10⁻⁶, sprint 9's rule) | 3 |
//! | `PortalBaseOracle(bipartite)` | ALG-194 on the entity–contract graph | every `Entity` and `Contract` node gets a side: the graph is bipartite by its mapping (entities connect only to contracts) | rows |
//!
//! `figures` must run on the graph as loaded (before any write);
//! `coaward` after `PortalBaseCoAward`. PageRank runs with the oracle's
//! parameters (damping 0.85, 20 iterations, tolerance 10⁻⁷).

use std::collections::BTreeMap;

use lpg::{Parameters, Session, Value};
use serde_json::Value as J;

use super::{fatal, int_of, record, rows, source_part, text};
use crate::run::PerfRunData;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// PageRank's parameters of the oracle (`portal_base_oracle.rs`
/// `DAMPING`, `MAX_ITERATIONS`, `TOLERANCE`).
const DAMPING: f64 = 0.85;
const MAX_ITERATIONS: i64 = 20;
const TOLERANCE: f64 = 1e-7;

/// The oracle report of the run's tier.
fn report(run: &PerfRunData) -> Result<(String, J), TaskError> {
    let tier = source_part(run, "portal-base")?;
    let path = run
        .datasets_dir()
        .join("reports")
        .join(format!("portal-base-{tier}.json"));
    let text = std::fs::read_to_string(&path).map_err(|e| {
        fatal(format!(
            "the rmp #109 oracle report {} ({e}); run `{}`",
            path.display(),
            crate::feeds::graph_source::prepare_command("portal-base", &tier)
        ))
    })?;
    let j: J =
        serde_json::from_str(&text).map_err(|e| fatal(format!("{}: {e}", path.display())))?;
    Ok((tier, j))
}

fn get<'a>(j: &'a J, path: &[&str]) -> Result<&'a J, TaskError> {
    let mut v = j;
    for k in path {
        v = v
            .get(*k)
            .ok_or_else(|| fatal(format!("the oracle report has no {}", path.join("."))))?;
    }
    Ok(v)
}

fn get_u64(j: &J, path: &[&str]) -> Result<u64, TaskError> {
    get(j, path)?.as_u64().ok_or_else(|| {
        fatal(format!(
            "the oracle report's {} is not a count",
            path.join(".")
        ))
    })
}

/// The canonical decimal text of `cents` / 100: no trailing zero after the
/// point, no point for an integer (`portal_base_oracle.rs` `Dec::text`).
fn cents_text(cents: i128) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let a = cents.unsigned_abs();
    let (i, f) = (a / 100, a % 100);
    match f {
        0 => format!("{sign}{i}"),
        f if f % 10 == 0 => format!("{sign}{i}.{}", f / 10),
        f => format!("{sign}{i}.{f:02}"),
    }
}

/// The exact integer of a money sum in cents: an `INT64`, an integral
/// `FLOAT64` below 2^53, or NULL (no price) as 0.
fn exact_int(v: &Value, what: &str) -> Result<i128, TaskError> {
    match v {
        Value::Null => Ok(0),
        v => int_of(v).map(i128::from).ok_or_else(|| {
            fatal(format!(
                "WRONG RESULT: {what}: not an exact integer sum: {v:?}"
            ))
        }),
    }
}

fn text_of(v: &Value, what: &str) -> Result<String, TaskError> {
    match v {
        Value::String(s) => Ok(s.to_string()),
        other => Err(fatal(format!(
            "WRONG RESULT: {what}: not a string: {other:?}"
        ))),
    }
}

fn count_of(run: &PerfRunData, s: &Session, gql: &str) -> Result<u64, TaskError> {
    let (_, r) = rows(run, s, gql, Parameters::new())?;
    r.first()
        .and_then(|r| int_of(&r[0]))
        .and_then(|i| u64::try_from(i).ok())
        .ok_or_else(|| fatal(format!("WRONG RESULT: {gql}: no count")))
}

/// Fails unless `got` equals `want`, naming `what`.
fn same<T: PartialEq + std::fmt::Debug>(what: &str, want: &T, got: &T) -> Result<(), TaskError> {
    if want == got {
        Ok(())
    } else {
        Err(fatal(format!(
            "WRONG RESULT: Portal BASE {what}: the rmp #109 oracle has {want:?}, lpg gives {got:?}"
        )))
    }
}

/// The report's top-10 list at `key` as (entity key, score).
fn top_of(j: &J, key: &str) -> Result<Vec<(String, i128)>, TaskError> {
    get(j, &[key])?
        .as_array()
        .ok_or_else(|| fatal(format!("the oracle report's {key} is not a list")))?
        .iter()
        .map(|e| {
            let k = e.get(0).and_then(J::as_str);
            let v = e.get(1).and_then(J::as_i64);
            match (k, v) {
                (Some(k), Some(v)) => Ok((k.to_owned(), i128::from(v))),
                _ => Err(fatal(format!("the oracle report's {key} holds {e}"))),
            }
        })
        .collect()
}

/// The `k` largest scores, ties by key (`portal_base_tests.rs` `top`).
fn top(map: &BTreeMap<String, i128>, k: usize) -> Vec<(String, i128)> {
    let mut v: Vec<(String, i128)> = map.iter().map(|(a, b)| (a.clone(), *b)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(k);
    v
}

/// `(key, contracts, cents)` rows of a per-entity money query.
fn per_entity(
    run: &PerfRunData,
    s: &Session,
    gql: &str,
) -> Result<BTreeMap<String, (u64, i128)>, TaskError> {
    let (_, r) = rows(run, s, gql, Parameters::new())?;
    let mut out = BTreeMap::new();
    for row in &r {
        let k = text_of(&row[0], gql)?;
        let n = int_of(&row[1])
            .and_then(|i| u64::try_from(i).ok())
            .ok_or_else(|| fatal(format!("WRONG RESULT: {gql}: count {:?}", row[1])))?;
        out.insert(k, (n, exact_int(&row[2], gql)?));
    }
    Ok(out)
}

fn figures(run: &PerfRunData, s: &Session, j: &J) -> Result<u64, TaskError> {
    let mut queries = 0u64;
    for (label, n) in get(j, &["nodes_per_label"])?
        .as_object()
        .ok_or_else(|| fatal("the oracle report's nodes_per_label is not an object"))?
    {
        let got = count_of(run, s, &format!("MATCH (n:`{label}`) RETURN count(*) AS c"))?;
        same(&format!("nodes labelled {label}"), &n.as_u64(), &Some(got))?;
        queries += 1;
    }
    for (ty, n) in get(j, &["edges_per_type"])?
        .as_object()
        .ok_or_else(|| fatal("the oracle report's edges_per_type is not an object"))?
    {
        let got = count_of(
            run,
            s,
            &format!("MATCH ()-[e:`{ty}`]->() RETURN count(*) AS c"),
        )?;
        same(&format!("edges of type {ty}"), &n.as_u64(), &Some(got))?;
        queries += 1;
    }
    let gql = "MATCH (c:`Contract`) RETURN count(*) AS n, sum(c.`precoContratualCents`) AS cents";
    let (_, r) = rows(run, s, gql, Parameters::new())?;
    let row = r
        .first()
        .ok_or_else(|| fatal(format!("WRONG RESULT: {gql}: no row")))?;
    same(
        "contracts",
        &get_u64(j, &["contracts"])?,
        &int_of(&row[0])
            .and_then(|i| u64::try_from(i).ok())
            .unwrap_or(u64::MAX),
    )?;
    let want = get(j, &["contract_price_sum"])?
        .as_str()
        .ok_or_else(|| fatal("the oracle report's contract_price_sum is not text"))?
        .to_owned();
    same(
        "contract price sum",
        &want,
        &cents_text(exact_int(&row[1], gql)?),
    )?;
    queries += 1;

    let contracting = per_entity(
        run,
        s,
        "MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN e.`key` AS k, count(*) AS n, \
         sum(c.`precoContratualCents`) AS cents",
    )?;
    let awardees = per_entity(
        run,
        s,
        "MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) RETURN e.`key` AS k, count(*) AS n, \
         sum(c.`precoContratualCents`) AS cents",
    )?;
    queries += 2;
    same(
        "contracting entities",
        &get_u64(j, &["contracting_entities"])?,
        &(contracting.len() as u64),
    )?;
    same(
        "awardees",
        &get_u64(j, &["awardees"])?,
        &(awardees.len() as u64),
    )?;
    let mut degrees: BTreeMap<u64, u64> = BTreeMap::new();
    for (n, _) in awardees.values() {
        *degrees.entry(*n).or_default() += 1;
    }
    let want: BTreeMap<u64, u64> = get(j, &["awardee_degree_distribution"])?
        .as_array()
        .ok_or_else(|| fatal("the oracle report's awardee_degree_distribution is not a list"))?
        .iter()
        .filter_map(|e| Some((e.get(0)?.as_u64()?, e.get(1)?.as_u64()?)))
        .collect();
    same("awardee degree distribution", &want, &degrees)?;
    let by = |m: &BTreeMap<String, (u64, i128)>, cents: bool| -> BTreeMap<String, i128> {
        m.iter()
            .map(|(k, (n, c))| (k.clone(), if cents { *c } else { i128::from(*n) }))
            .collect()
    };
    same(
        "top 10 awardees by contracts",
        &top_of(j, "top10_awardees_by_contracts")?,
        &top(&by(&awardees, false), 10),
    )?;
    same(
        "top 10 awardees by price in cents",
        &top_of(j, "top10_awardees_by_cents")?,
        &top(&by(&awardees, true), 10),
    )?;
    same(
        "top 10 contracting entities by contracts",
        &top_of(j, "top10_contracting_by_contracts")?,
        &top(&by(&contracting, false), 10),
    )?;

    let gql = "MATCH (c:`Contract`)-[:`HAS_CPV`]->(v:`CPV`) RETURN LEFT(v.`code`, 2) AS d, \
               count(*) AS n";
    let (_, r) = rows(run, s, gql, Parameters::new())?;
    same(
        "CPV divisions",
        &get_u64(j, &["cpv_divisions"])?,
        &(r.len() as u64),
    )?;
    let gql = "MATCH (c:`Contract`)-[:`IN_NUTS`]->(u:`NUTS`) RETURN u.`code` AS k, count(*) AS n";
    let (_, r) = rows(run, s, gql, Parameters::new())?;
    same(
        "NUTS codes",
        &get_u64(j, &["nuts_codes"])?,
        &(r.len() as u64),
    )?;
    queries += 2;
    Ok(queries)
}

/// The rows of a routine's stream on the co-award projection.
fn call(
    run: &PerfRunData,
    s: &Session,
    routine: &str,
    yields: &str,
    extra: Vec<(&str, Value)>,
) -> Result<Vec<Vec<Value>>, TaskError> {
    let concurrency: i64 = run
        .config()
        .get("concurrency", 1i64)
        .map_err(|e| fatal(e.to_string()))?;
    let mut cfg = vec![
        ("nodeLabels", Value::List(vec![text("Awardee")].into())),
        (
            "relationshipTypes",
            Value::List(vec![text("CO_AWARDED")].into()),
        ),
        ("orientation", text("UNDIRECTED")),
        ("concurrency", Value::Int(concurrency)),
    ];
    cfg.extend(extra);
    let p = Parameters::from([("c".to_owned(), record(cfg))]);
    let gql = format!("CALL {routine}($c) YIELD {yields} RETURN {yields}");
    Ok(rows(run, s, &gql, p)?.1)
}

fn coaward(run: &PerfRunData, s: &Session, j: &J) -> Result<u64, TaskError> {
    let co = get(j, &["coaward"])?;
    same(
        "co-award edges",
        &get_u64(co, &["edges"])?,
        &count_of(run, s, "MATCH ()-[e:`CO_AWARDED`]->() RETURN count(*) AS c")?,
    )?;
    let (_, keys) = rows(
        run,
        s,
        "MATCH (e:`Awardee`) RETURN e, e.`key`",
        Parameters::new(),
    )?;
    let mut key_of: BTreeMap<u64, String> = BTreeMap::new();
    for r in &keys {
        match (&r[0], &r[1]) {
            (Value::Node(id), Value::String(k)) => {
                key_of.insert(*id, k.to_string());
            }
            other => return Err(fatal(format!("WRONG RESULT: an awardee row {other:?}"))),
        }
    }
    same(
        "co-award nodes (awardees)",
        &get_u64(co, &["nodes"])?,
        &(key_of.len() as u64),
    )?;
    let node = |v: &Value| -> Result<u64, TaskError> {
        match v {
            Value::Int(i) => Ok(i.cast_unsigned()),
            Value::Node(n) => Ok(*n),
            other => Err(fatal(format!("WRONG RESULT: a node column {other:?}"))),
        }
    };
    let wcc = call(run, s, "gds.wcc.stream", "nodeId, componentId", Vec::new())?;
    same("WCC rows", &(key_of.len() as u64), &(wcc.len() as u64))?;
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    for r in &wcc {
        *sizes.entry(format!("{:?}", r[1])).or_default() += 1;
    }
    same(
        "components",
        &get_u64(co, &["components"])?,
        &(sizes.len() as u64),
    )?;
    same(
        "largest component",
        &get_u64(co, &["largest_component"])?,
        &sizes.values().copied().max().unwrap_or(0),
    )?;
    let degree = call(run, s, "gds.degree.stream", "nodeId, score", Vec::new())?;
    let scores: Vec<f64> = degree
        .iter()
        .map(|r| match r[1] {
            Value::Float(x) => Ok(x),
            ref o => Err(fatal(format!("WRONG RESULT: a degree {o:?}"))),
        })
        .collect::<Result<_, _>>()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max = scores.iter().copied().fold(0.0f64, f64::max) as u64;
    same("largest degree", &get_u64(co, &["max_degree"])?, &max)?;
    same(
        "isolated awardees",
        &get_u64(co, &["isolated"])?,
        &(scores.iter().filter(|x| **x == 0.0).count() as u64),
    )?;
    let pr = call(
        run,
        s,
        "gds.pageRank.stream",
        "nodeId, score",
        vec![
            ("dampingFactor", Value::Float(DAMPING)),
            ("maxIterations", Value::Int(MAX_ITERATIONS)),
            ("tolerance", Value::Float(TOLERANCE)),
        ],
    )?;
    let mut by_key: BTreeMap<String, f64> = BTreeMap::new();
    for r in &pr {
        let k = key_of.get(&node(&r[0])?).ok_or_else(|| {
            fatal(format!(
                "WRONG RESULT: PageRank row of a non-awardee {:?}",
                r[0]
            ))
        })?;
        let Value::Float(x) = r[1] else {
            return Err(fatal(format!("WRONG RESULT: a PageRank score {:?}", r[1])));
        };
        by_key.insert(k.clone(), x);
    }
    for e in get(co, &["top10_pagerank"])?
        .as_array()
        .ok_or_else(|| fatal("the oracle report's coaward.top10_pagerank is not a list"))?
    {
        let (Some(k), Some(want)) = (e.get(0).and_then(J::as_str), e.get(1).and_then(J::as_f64))
        else {
            return Err(fatal(format!(
                "the oracle report's top10_pagerank holds {e}"
            )));
        };
        let got = *by_key
            .get(k)
            .ok_or_else(|| fatal(format!("WRONG RESULT: PageRank has no row for awardee {k}")))?;
        let rel = (got - want).abs() / want.abs().max(1.0);
        if rel.is_nan() || rel > 1e-6 {
            return Err(fatal(format!(
                "WRONG RESULT: PageRank of awardee {k}: the rmp #109 oracle has {want}, lpg gives \
                 {got} (relative {rel} > 1e-6)"
            )));
        }
    }
    Ok(3)
}

fn bipartite(run: &PerfRunData, s: &Session, j: &J) -> Result<u64, TaskError> {
    let labels = get(j, &["nodes_per_label"])?;
    let want = get_u64(labels, &["Entity"])? + get_u64(labels, &["Contract"])?;
    let p = Parameters::from([(
        "c".to_owned(),
        record(vec![
            (
                "nodeLabels",
                Value::List(vec![text("Entity"), text("Contract")].into()),
            ),
            (
                "relationshipTypes",
                Value::List(vec![text("CONTRACTS"), text("AWARDED_TO"), text("INVITED_TO")].into()),
            ),
        ]),
    )]);
    let gql = "CALL gds.isBipartiteUndirected.stream($c) YIELD nodeId, side RETURN nodeId, side";
    let (_, r) = rows(run, s, gql, p)?;
    same(
        "ALG-194 sides on the entity-contract graph (Entity + Contract nodes)",
        &want,
        &(r.len() as u64),
    )?;
    Ok(r.len() as u64)
}

/// What `PortalBaseOracle` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Digest,
    Figures,
    CoAward,
    Bipartite,
}

/// `PortalBaseOracle(mode)` (module documentation).
#[derive(Clone)]
struct PortalBaseOracle {
    mode: Mode,
}

impl PerfTask for PortalBaseOracle {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        let (tier, j) = report(run)?;
        if self.mode == Mode::Digest {
            let source = format!("portal-base:{tier}");
            let key = format!("graph digest after loading {source}");
            // The run's checks keep an earlier load's digest: after a
            // load that did not complete, comparing it would pass on a
            // partial graph (long-run step 3, `load-parallel.alg` K = 8).
            if run.ext().load_completed(&source) == Some(false) {
                return Err(TaskError::Failed(format!(
                    "PortalBaseOracle(digest): the latest load of {source} did not complete \
                     (failed, refused or timed out): its partial graph is not checked"
                )));
            }
            let checks = run.checks();
            let got = checks.get(&key).ok_or_else(|| {
                fatal(format!(
                    "PortalBaseOracle(digest): no check {key:?}: run BulkImport or TxImport of \
                     graph.source={source} first"
                ))
            })?;
            let got = got
                .rsplit("digest=")
                .next()
                .and_then(|h| u64::from_str_radix(h.trim(), 16).ok());
            let want = get(&j, &["graph_digest"])?
                .as_str()
                .and_then(|h| u64::from_str_radix(h.trim(), 16).ok());
            same("graph digest after loading (rmp #109)", &want, &got)?;
            return Ok(1);
        }
        let s = super::session(run)?;
        let n = match self.mode {
            Mode::Figures => figures(run, &s, &j)?,
            Mode::CoAward => coaward(run, &s, &j)?,
            Mode::Bipartite => bipartite(run, &s, &j)?,
            Mode::Digest => unreachable!("handled above"),
        };
        ctx.check(
            &format!("portal-base:{tier}:oracle:{:?}", self.mode),
            "equal",
        )?;
        Ok(n)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// `PortalBaseCoAward` (module documentation).
#[derive(Clone)]
struct PortalBaseCoAward;

impl PerfTask for PortalBaseCoAward {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        let (_, j) = report(run)?;
        let s = super::session(run)?;
        let counters = |gql: &'static str| -> Result<lpg::Counters, TaskError> {
            run.block_on(async {
                let mut st = s.execute(gql, Parameters::new()).await?;
                while st.next().await?.is_some() {}
                Ok::<_, lpg::Error>(st.summary().map(|x| x.counters).unwrap_or_default())
            })
            .map_err(|e| crate::tasks::lpg_err(gql, &e))
        };
        let edges = counters(
            "MATCH (c:`Contract`)-[:`AWARDED_TO`]->(a:`Entity`), (c)-[:`AWARDED_TO`]->(b:`Entity`) \
             WHERE a.`key` < b.`key` INSERT (a)-[:`CO_AWARDED`]->(b)",
        )?;
        same(
            "co-award edges created",
            &get_u64(&j, &["coaward", "edges"])?,
            &edges.edges_created,
        )?;
        run.ext().bump_data();
        let labels = counters("MATCH (:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) SET e:`Awardee`")?;
        run.ext().bump_data();
        same(
            "Awardee labels added",
            &get_u64(&j, &["awardees"])?,
            &labels.labels_added,
        )?;
        Ok(edges.edges_created + labels.labels_added)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// Registers `PortalBaseOracle` and `PortalBaseCoAward`.
pub fn register(r: &mut Registry) {
    r.register("PortalBaseOracle", |s: &TaskSpec| {
        let mode = match s.params.as_deref().map(str::trim) {
            Some("digest") => Mode::Digest,
            Some("figures") => Mode::Figures,
            Some("coaward") => Mode::CoAward,
            Some("bipartite") => Mode::Bipartite,
            other => {
                return Err(format!(
                    "PortalBaseOracle needs (digest|figures|coaward|bipartite), got {other:?}"
                ));
            }
        };
        Ok(Box::new(PortalBaseOracle { mode }) as Box<dyn PerfTask>)
    });
    r.register("PortalBaseCoAward", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(PortalBaseCoAward) as Box<dyn PerfTask>)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cents_text_is_the_oracle_decimal_text() {
        assert_eq!(cents_text(373_698_899_770), "3736988997.7");
        assert_eq!(cents_text(1200), "12");
        assert_eq!(cents_text(-5), "-0.05");
        assert_eq!(cents_text(123), "1.23");
    }
}
