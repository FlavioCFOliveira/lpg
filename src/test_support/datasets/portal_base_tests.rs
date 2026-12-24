//! The Portal BASE dataset suite (rmp #109; TS-30 Datasets): lpg loads
//! IMPIC's public procurement graph and gives the answers of an
//! independent computation.
//!
//! One test per prepared set (group `datasets`): `quick` (contracts of
//! 2012, `LPG_TEST_DATASETS=1`, database under `temp_dir()`), `dev` (the
//! 2025 contracts, announcements and modifications, and the entities: the
//! development subset of rmp #211; files of the `full` tier,
//! `LPG_TEST_DATASETS=full`, database under `persistent_dir()`) and `full`
//! (contracts 2012 to 2026, announcements, modifications and entities,
//! `LPG_TEST_DATASETS=full`, database under `persistent_dir()`). Each:
//!
//! 1. prepares the files with [`BaseConverter`] and, at the same time,
//!    computes the oracle's figures ([`portal_base_oracle::compute`]),
//!    which shares no code with the converter;
//! 2. loads the graph by the bulk path and by the parallel path with *K*
//!    sessions (`RandomEnv::ingest_sessions`), a Range index on each node
//!    key online before the edge batches (sprint 9 DECISION 138), and
//!    checks both equal ([`check_equivalence`]);
//! 3. checks every oracle figure against a GQL query on the bulk graph:
//!    counts exactly, money sums as exact decimal text (below);
//! 4. builds the awardee co-award projection in the graph (edges
//!    `CO_AWARDED` between `Entity` nodes; lpg has no label changes, GD02,
//!    so the other entities are isolated nodes of the projection whose
//!    results are checked to be trivial), checks it against the oracle, and
//!    runs WCC, degree and PageRank on it through the determinism harness
//!    ([`crate::test_support::algo::determinism_async`]: bit-equal rows
//!    at `concurrency` 1 to 16, twice each), comparing them with the
//!    oracle (WCC as partitions, degree exactly, PageRank within 10⁻⁶);
//! 5. writes the report to `LPG_DATASETS_DIR/reports/` (never to the
//!    repository) and prints the digests (`NOTE: portal-base`);
//! 6. ends with the framework's check on close.
//!
//! **Money sums.** lpg's `sum` adds floats in its scan order, which is not
//! the oracle's, so float sums cannot be compared by bits, and GQL in lpg
//! has no `FLOOR`, `ROUND` nor `CAST` (GF01, GA05) to round them. Every
//! price has two decimals (measured over the 2 309 350 contracts of 2012
//! to 2026, rmp #109 FINDING 1206), so the converter also stores the price
//! as integer cents (`precoContratualCents`); GQL sums those exactly, and
//! the result is compared with the oracle's exact decimal sum as decimal
//! text. A separate check proves that each contract's `FLOAT` price is the
//! correctly rounded value of its decimal text and that its cents equal
//! that text.
//!
//! lpg has no `NEXT` (GQ20) nor `LET` (GQ09), so the degree distribution
//! is formed from the per-awardee GQL counts.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rand::RngExt;

use super::catalogue::{DatasetFile, Tier, cache_dir};
use super::ingest::{ParallelOptions, run, space_used};
use super::portal_base::{BaseConverter, t, time_order};
use super::portal_base_oracle::{self as oracle, DAMPING, Dec, Figures, MAX_ITERATIONS, TOLERANCE};
use super::prepare::{Prepared, Source, publish_bench_manifest};
use super::{check_equivalence, prepare};
use crate::test_support::algo::{Rule, compare, determinism_async, param, record, rows, with};
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::random::{fmix64, format_seed, murmur3};
use crate::test_support::{OWNER, TestContext};
use crate::types::Value;
use crate::{Parameters, Session};

/// The most node rows of one transactional import of the parallel path:
/// its write set must fit the smallest usual memory cap, 4 MiB, with *K*
/// = 8 sessions at once (rmp #109 FINDING).
const NODE_BATCH: usize = 1000;

/// The files of the `dev` set (rmp #211, user decision 2026-12-14).
const DEV_FILES: [&str; 4] = [
    "anuncios2025.json",
    "contratos2025.zip",
    "modcontrats2025.json",
    "entidades.json",
];

/// A prepared set of Portal BASE: its catalogue tier, the files it keeps
/// and its name, which names its benchmark manifest and its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Set {
    Quick,
    Dev,
    Full,
}

impl Set {
    /// The catalogue tier its files come from; it also places the database
    /// (`temp_dir()` for `quick`, `persistent_dir()` otherwise).
    fn tier(self) -> Tier {
        match self {
            Set::Quick => Tier::Quick,
            Set::Dev | Set::Full => Tier::Full,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Set::Quick => "quick",
            Set::Dev => "dev",
            Set::Full => "full",
        }
    }

    fn keeps(self, file: &str) -> bool {
        self != Set::Dev || DEV_FILES.contains(&file)
    }
}

/// The bulk graph, where the figures and the algorithms are checked.
const GRAPH: &str = "/public/lpg";

/// The smallest memory cap the `full` tier draws (rmp #109 DECISION 1262):
/// its algorithm stage reserves at most 27 261 673 bytes outside the buffer
/// pool (the accountant's guarded peak over `check_algorithms`, the same at
/// caps of 32 MiB and 256 MiB), passes at 32 MiB and fails at 16 MiB
/// (PageRank, 51N72); measured 2026-12-12 on the full-tier graph, seed
/// `72BFE2DE245ACE1F:4868798CB13E1C8`. The quick tier keeps every cap.
const FULL_CAP_FLOOR: u64 = 32 << 20;

/// The exact integer of an integer-valued float sum: the GQL money sums
/// in cents (module documentation).
fn exact_int(v: &Value, what: &str) -> i128 {
    match v {
        Value::Int(i) => i128::from(*i),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => {
            // Exact: an integer below 2^53.
            *f as i128
        }
        Value::Null => 0,
        other => panic!("{what}: not an exact integer sum: {other:?}"),
    }
}

fn int(v: &Value, what: &str) -> u64 {
    match v {
        Value::Int(i) => u64::try_from(*i).unwrap_or_else(|_| panic!("{what}: {i} < 0")),
        other => panic!("{what}: not an integer: {other:?}"),
    }
}

fn text(v: &Value, what: &str) -> String {
    match v {
        Value::String(s) => s.to_string(),
        other => panic!("{what}: not a string: {other:?}"),
    }
}

/// The decimal text of a sum in cents.
fn cents_text(cents: i128) -> String {
    Dec {
        units: cents,
        scale: 2,
    }
    .text()
}

/// Fails with the first key where `got` differs from `want`.
fn same<K: Ord + std::fmt::Debug, V: PartialEq + std::fmt::Debug>(
    what: &str,
    want: &BTreeMap<K, V>,
    got: &BTreeMap<K, V>,
) {
    if want == got {
        return;
    }
    let first = want
        .iter()
        .find(|(k, v)| got.get(*k) != Some(*v))
        .map(|(k, v)| format!("key {k:?}: oracle {v:?}, lpg {:?}", got.get(k)))
        .or_else(|| {
            got.iter()
                .find(|(k, _)| !want.contains_key(*k))
                .map(|(k, v)| format!("key {k:?}: only lpg has it, {v:?}"))
        })
        .expect("the maps differ");
    panic!(
        "{what}: lpg differs from the oracle ({} keys in the oracle, {} in lpg); first: {first}",
        want.len(),
        got.len()
    );
}

async fn query(s: &Session, gql: &str) -> Vec<Vec<Value>> {
    rows(s, gql, Parameters::new())
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"))
}

async fn count(s: &Session, gql: &str) -> u64 {
    let r = query(s, gql).await;
    int(&r[0][0], gql)
}

/// A money figure: contracts and the sum as decimal text, by key.
type Money = BTreeMap<String, (u64, String)>;

fn money(t: &BTreeMap<String, oracle::Tally>) -> Money {
    t.iter()
        .map(|(k, v)| (k.clone(), (v.contracts, v.sum.text())))
        .collect()
}

/// The GQL figure of a `RETURN key, count(*), sum(cents)` query.
async fn money_query(s: &Session, gql: &str) -> Money {
    query(s, gql)
        .await
        .into_iter()
        .map(|r| {
            (
                text(&r[0], gql),
                (int(&r[1], gql), cents_text(exact_int(&r[2], gql))),
            )
        })
        .collect()
}

const CENTS: &str = "sum(c.`precoContratualCents`)";

/// Checks every oracle figure against a GQL query on `GRAPH`.
async fn check_figures(s: &Session, f: &Figures) {
    let mut labels = BTreeMap::new();
    for l in f.labels.keys() {
        labels.insert(
            l.clone(),
            count(
                s,
                &format!("USE {GRAPH} MATCH (n:`{l}`) RETURN count(*) AS c"),
            )
            .await,
        );
    }
    same("nodes per label", &f.labels, &labels);
    let nodes: u64 = f.labels.values().sum();
    assert_eq!(
        count(s, &format!("USE {GRAPH} MATCH (n) RETURN count(*) AS c")).await,
        nodes,
        "every node has one of the oracle's labels"
    );
    let mut types = BTreeMap::new();
    for ty in f.types.keys() {
        types.insert(
            ty.clone(),
            count(
                s,
                &format!("USE {GRAPH} MATCH ()-[e:`{ty}`]->() RETURN count(*) AS c"),
            )
            .await,
        );
    }
    same("edges per type", &f.types, &types);
    let edges: u64 = f.types.values().sum();
    assert_eq!(
        count(
            s,
            &format!("USE {GRAPH} MATCH ()-[e]->() RETURN count(*) AS c")
        )
        .await,
        edges,
        "every edge has one of the oracle's types"
    );

    let got = money_query(
        s,
        &format!(
            "USE {GRAPH} MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) \
             RETURN e.`key` AS k, count(*) AS n, {CENTS} AS cents"
        ),
    )
    .await;
    same(
        "contracts and price per contracting entity",
        &money(&f.contracting),
        &got,
    );
    let awardees = money_query(
        s,
        &format!(
            "USE {GRAPH} MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) \
             RETURN e.`key` AS k, count(*) AS n, {CENTS} AS cents"
        ),
    )
    .await;
    same(
        "contracts and price per awardee",
        &money(&f.awardees),
        &awardees,
    );
    let mut degrees: BTreeMap<u64, u64> = BTreeMap::new();
    for (n, _) in awardees.values() {
        *degrees.entry(*n).or_default() += 1;
    }
    same("awardee degree distribution", &f.awardee_degrees, &degrees);

    let gql = format!(
        "USE {GRAPH} MATCH (c:`Contract`)-[:`HAS_CPV`]->(v:`CPV`) RETURN LEFT(v.`code`, 2) AS d, \
         count(*) AS n, count(DISTINCT c.`idcontrato`) AS m, {CENTS} AS cents"
    );
    let got: BTreeMap<String, (u64, u64, String)> = query(s, &gql)
        .await
        .into_iter()
        .map(|r| {
            (
                text(&r[0], &gql),
                (
                    int(&r[1], &gql),
                    int(&r[2], &gql),
                    cents_text(exact_int(&r[3], &gql)),
                ),
            )
        })
        .collect();
    let want: BTreeMap<String, (u64, u64, String)> = f
        .divisions
        .iter()
        .map(|(k, d)| (k.clone(), (d.edges, d.contracts, d.sum.text())))
        .collect();
    same("edges, contracts and price per CPV division", &want, &got);

    let got = money_query(
        s,
        &format!(
            "USE {GRAPH} MATCH (c:`Contract`)-[:`IN_NUTS`]->(u:`NUTS`) \
             RETURN u.`code` AS k, count(*) AS n, {CENTS} AS cents"
        ),
    )
    .await;
    same("contracts and price per NUTS", &money(&f.nuts), &got);

    let gql = format!(
        "USE {GRAPH} MATCH (c:`Contract`)-[:`OF_PROCEDURE`]->(p:`Procedure`) \
         RETURN p.`tipoprocedimento` AS t, c.`ano` AS y, count(*) AS n"
    );
    let got: BTreeMap<(Option<String>, i64), u64> = query(s, &gql)
        .await
        .into_iter()
        .map(|r| {
            let ty = match &r[0] {
                Value::Null => None,
                v => Some(text(v, &gql)),
            };
            let Value::Int(y) = r[1] else {
                panic!("{gql}: a year {:?}", r[1])
            };
            ((ty, y), int(&r[2], &gql))
        })
        .collect();
    same(
        "contracts per procedure type and year",
        &f.procedure_years,
        &got,
    );

    let gql = format!(
        "USE {GRAPH} MATCH (c:`Contract`) RETURN c.`precoContratual` AS f, \
         c.`precoContratualDecimal` AS d, c.`precoContratualCents` AS n"
    );
    let mut checked = 0u64;
    for r in query(s, &gql).await {
        let (Value::Float(x), Value::String(d), Value::Int(n)) = (&r[0], &r[1], &r[2]) else {
            panic!("a contract's price {r:?}")
        };
        let parsed: f64 = d.parse().unwrap_or_else(|e| panic!("{d}: {e}"));
        assert_eq!(x.to_bits(), parsed.to_bits(), "the FLOAT price of {d}");
        assert_eq!(
            Dec::parse(d).unwrap_or_else(|e| panic!("{e}")).text(),
            cents_text(i128::from(*n)),
            "the cents of {d}"
        );
        checked += 1;
    }
    assert_eq!(
        checked, f.contracts.contracts,
        "every contract has its price"
    );
}

/// What the algorithm phase found, for the report.
struct Algorithms {
    components: usize,
    largest_component: usize,
    max_degree: u64,
}

/// Builds the co-award projection in `GRAPH`, checks it against the
/// oracle, and checks WCC, degree and PageRank on it (module
/// documentation, step 4).
async fn check_algorithms(s: &Session, f: &Figures) -> Algorithms {
    let co = &f.coaward;
    // lpg has no label changes (GD02), so the projection reads every
    // `Entity` with the `CO_AWARDED` edges; an entity that is no awardee
    // has no such edge, so it is an isolated node that changes no
    // awardee's result, and its own result is checked to be trivial.
    run(
        s,
        &format!(
            "USE {GRAPH} MATCH (c:`Contract`)-[:`AWARDED_TO`]->(a:`Entity`), \
             (c)-[:`AWARDED_TO`]->(b:`Entity`) WHERE a.`key` < b.`key` INSERT (a)-[:`CO_AWARDED`]->(b)"
        ),
    )
    .await;
    let index: BTreeMap<&str, i64> = co
        .nodes
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i as i64))
        .collect();
    // The awardee index of each entity node; `None` for another entity.
    let mut of_node: BTreeMap<u64, Option<i64>> = BTreeMap::new();
    for r in query(
        s,
        &format!("USE {GRAPH} MATCH (e:`Entity`) RETURN e, e.`key`"),
    )
    .await
    {
        let (Value::Node(id), Value::String(k)) = (&r[0], &r[1]) else {
            panic!("an entity row {r:?}")
        };
        of_node.insert(*id, index.get(&**k).copied());
    }
    assert_eq!(
        of_node.values().filter(|i| i.is_some()).count(),
        co.nodes.len(),
        "the awardees"
    );
    assert_eq!(
        count(
            s,
            &format!("USE {GRAPH} MATCH ()-[e:`CO_AWARDED`]->() RETURN count(*) AS c")
        )
        .await,
        co.edges,
        "the co-award edges"
    );

    let base = record(&[
        (
            "nodeLabels",
            Value::List(vec![Value::string("Entity")].into()),
        ),
        (
            "relationshipTypes",
            Value::List(vec![Value::string("CO_AWARDED")].into()),
        ),
        ("orientation", Value::string("UNDIRECTED")),
    ]);
    let pagerank = with(
        &with(
            &with(&base, "dampingFactor", Value::Float(DAMPING)),
            "maxIterations",
            Value::Int(MAX_ITERATIONS as i64),
        ),
        "tolerance",
        Value::Float(TOLERANCE),
    );
    // The awardees' rows by awardee index; the other entities' values.
    let split = |rows: &[Vec<Value>]| -> (BTreeMap<i64, Value>, Vec<Value>) {
        let (mut mine, mut others) = (BTreeMap::new(), Vec::new());
        for r in rows {
            let Value::Int(id) = r[0] else {
                panic!("a node identifier {r:?}")
            };
            match of_node[&id.cast_unsigned()] {
                Some(i) => {
                    mine.insert(i, r[1].clone());
                }
                None => others.push(r[1].clone()),
            }
        }
        (mine, others)
    };
    let n = co.nodes.len();
    for (proc, config, rule, want) in [
        (
            "gds.wcc.stream",
            base.clone(),
            Rule::Partition,
            (0..n)
                .map(|i| (i as i64, Value::Int(co.wcc[i] as i64)))
                .collect::<BTreeMap<_, _>>(),
        ),
        (
            "gds.degree.stream",
            base.clone(),
            Rule::Float(0.0),
            (0..n)
                .map(|i| (i as i64, Value::Float(co.degree[i] as f64)))
                .collect(),
        ),
        (
            "gds.pageRank.stream",
            pagerank,
            Rule::Float(1e-6),
            (0..n)
                .map(|i| (i as i64, Value::Float(co.pagerank[i])))
                .collect(),
        ),
    ] {
        // A standalone `CALL` runs on the session's home graph, `GRAPH`
        // (`USE` before `CALL` would need a `YIELD` clause).
        let gql = format!("CALL {proc}($c)");
        let got = determinism_async(|c| {
            let (gql, config) = (
                gql.clone(),
                with(&config, "concurrency", Value::Int(c as i64)),
            );
            async move {
                rows(s, &gql, param("c", config))
                    .await
                    .unwrap_or_else(|e| panic!("{gql}: {e}"))
            }
        })
        .await
        .unwrap_or_else(|m| panic!("{proc} on the co-award projection: {m}"));
        assert_eq!(got.len(), of_node.len(), "{proc}: one row per entity");
        let (mine, others) = split(&got);
        compare(rule, &mine, &want)
            .unwrap_or_else(|e| panic!("{proc} differs from the oracle: {e}"));
        match proc {
            "gds.wcc.stream" => {
                // Each other entity is a component of its own.
                let mut seen: BTreeMap<String, usize> = BTreeMap::new();
                for v in got.iter().map(|r| format!("{:?}", r[1])) {
                    *seen.entry(v).or_default() += 1;
                }
                for v in &others {
                    assert_eq!(
                        seen[&format!("{v:?}")],
                        1,
                        "{proc}: an isolated entity shares {v:?}"
                    );
                }
            }
            "gds.degree.stream" => {
                assert!(
                    others.iter().all(|v| *v == Value::Float(0.0)),
                    "{proc}: an isolated entity"
                );
            }
            _ => {
                assert!(
                    others.iter().all(|v| *v == Value::Float(1.0 - DAMPING)),
                    "{proc}: an isolated entity"
                );
            }
        }
    }
    let mut sizes: BTreeMap<usize, usize> = BTreeMap::new();
    for c in &co.wcc {
        *sizes.entry(*c).or_default() += 1;
    }
    Algorithms {
        components: sizes.len(),
        largest_component: sizes.values().copied().max().unwrap_or(0),
        max_degree: co.degree.iter().copied().max().unwrap_or(0),
    }
}

/// The cents of a decimal of at most two decimals (every price has two).
fn cents_of(d: Dec) -> i128 {
    assert!(d.scale <= 2, "a sum of more than two decimals: {d:?}");
    d.units * 10i128.pow(2 - d.scale)
}

/// The `k` keys with the largest `score`, ties by key.
fn top<T>(map: &BTreeMap<String, T>, k: usize, score: impl Fn(&T) -> i128) -> Vec<(String, i128)> {
    let mut v: Vec<(String, i128)> = map.iter().map(|(key, t)| (key.clone(), score(t))).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(k);
    v
}

/// Writes the report of `set` to `LPG_DATASETS_DIR/reports/` (TS-30
/// Datasets, Runs): counts, data quality, components and the top-k
/// structure; no timings.
#[allow(clippy::too_many_arguments)]
fn write_report(
    set: Set,
    p: &Prepared,
    f: &Figures,
    algos: &Algorithms,
    graph_digest: u64,
    figures_digest: u64,
    k: usize,
    peak: u64,
) -> PathBuf {
    let tables = BaseConverter.tables_for_report();
    let dropped: BTreeMap<&str, u64> = tables
        .iter()
        .zip(&p.dropped)
        .filter(|(_, d)| **d > 0)
        .map(|(n, d)| (n.as_str(), *d))
        .collect();
    let co = &f.coaward;
    let top_pr = {
        let mut v: Vec<(usize, f64)> = co.pagerank.iter().copied().enumerate().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(10);
        v.into_iter()
            .map(|(i, r)| serde_json::json!([co.nodes[i], r]))
            .collect::<Vec<_>>()
    };
    let report = serde_json::json!({
        "dataset": "portal-base",
        "tier": set.name(),
        "contracts": f.contracts.contracts,
        "contract_price_sum": f.contracts.sum.text(),
        "nodes_per_label": f.labels,
        "edges_per_type": f.types,
        "dropped_edge_rows": dropped,
        "data_quality": f.quality,
        "contracting_entities": f.contracting.len(),
        "awardees": f.awardees.len(),
        "cpv_divisions": f.divisions.len(),
        "nuts_codes": f.nuts.len(),
        "awardee_degree_distribution": f.awardee_degrees.iter().map(|(d, n)| [d, n]).collect::<Vec<_>>(),
        "top10_awardees_by_contracts": top(&f.awardees, 10, |t| i128::from(t.contracts)),
        "top10_awardees_by_cents": top(&f.awardees, 10, |t| cents_of(t.sum)),
        "top10_contracting_by_contracts": top(&f.contracting, 10, |t| i128::from(t.contracts)),
        "coaward": {
            "nodes": co.nodes.len(),
            "edges": co.edges,
            "components": algos.components,
            "largest_component": algos.largest_component,
            "isolated": co.degree.iter().filter(|d| **d == 0).count(),
            "max_degree": algos.max_degree,
            "top10_pagerank": top_pr,
        },
        "parallel_sessions": k,
        "peak_database_bytes": peak,
        "graph_digest": format_seed(graph_digest),
        "figures_digest": format_seed(figures_digest),
    });
    let dir = cache_dir().join("reports");
    std::fs::create_dir_all(&dir).expect("create the report directory");
    let path = dir.join(format!("portal-base-{}.json", set.name()));
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&report).expect("a JSON report") + "\n",
    )
    .expect("write the report");
    path
}

impl BaseConverter {
    fn tables_for_report(&self) -> Vec<String> {
        use super::prepare::Converter as _;
        self.tables().into_iter().map(|t| t.name).collect()
    }
}

/// The suite on `set` (module documentation).
fn portal_base(ctx: &mut TestContext, set: Set) {
    let tier = set.tier();
    // The cranky accountant and the extreme caps refuse statements at
    // random, and the spill override (quota 0) spills at every chance:
    // this suite checks answers on a real dataset, and #108's generated
    // datasets cover those environments. The database's storage has no
    // `FaultStorage` (`TestContext::new_dataset_database`), so the handle
    // tracker sees only the handles the crate holds open.
    // The dev and full sets' algorithm stage needs a cap of at least
    // `FULL_CAP_FLOOR`.
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap)
        .suppress(Suppress::SpillQuota);
    if tier != Tier::Quick {
        ctx.env().suppress(Suppress::CapBelow(FULL_CAP_FLOOR));
    }
    let mut files: Vec<DatasetFile> = ctx.dataset_files("portal-base", tier);
    files.retain(|f| set.keeps(&f.entry.name));
    assert!(
        set != Set::Dev || files.len() == DEV_FILES.len(),
        "the dev set's files in the catalogue: {:?}",
        files.iter().map(|f| &f.entry.name).collect::<Vec<_>>()
    );
    files.sort_by_key(|f| time_order(&f.entry.name));
    let sources: Vec<Source> = files.iter().map(Source::from).collect();
    let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    let cache = cache_dir();

    let (prepared, figures) = std::thread::scope(|s| {
        let o = s.spawn(|| oracle::compute(&paths));
        let p = prepare(&cache, &BaseConverter, &sources);
        (p, o.join().expect("the oracle does not panic"))
    });
    let p = prepared.unwrap_or_else(|e| panic!("prepare: {e}"));
    publish_bench_manifest(&cache, "portal-base", set.name(), &p, None)
        .unwrap_or_else(|e| panic!("the benchmark manifest: {e}"));
    let f = figures.unwrap_or_else(|e| panic!("the oracle: {e}"));
    assert_eq!(
        p.dropped[t::ANNOUNCES],
        f.quality["cited announcements in no file (dropped)"],
        "the ANNOUNCES rows the merge dropped"
    );
    let figures_digest = fmix64(murmur3(format!("{f:?}").as_bytes()));
    let total = f.procedure_years.values().sum::<u64>();
    eprintln!(
        "NOTE: portal-base {}: oracle: {:?} nodes per label, {:?} edges per type, {total} contracts \
         with a procedure, price sum {}, {} contracting entities, {} awardees, {} CPV divisions",
        set.name(),
        f.labels,
        f.types,
        f.contracts.sum.text(),
        f.contracting.len(),
        f.awardees.len(),
        f.divisions.len()
    );

    let k = ctx.env().ingest_sessions;
    let batch = ctx.stream("batch").random_range(64..=256);
    let retry_seed: u64 = ctx.stream("retry").random();
    // The import reports, under the run's directory, removed with it.
    let work = tempfile::Builder::new()
        .prefix("reports-")
        .tempdir_in(ctx.dataset_dir(tier))
        .expect("a work directory");
    let rt = ctx.runtime();
    let (digest, algos, peak) = rt.block_on(async {
        let db = ctx.new_dataset_database(tier).await;
        let opts = ParallelOptions {
            batch,
            node_batch: Some(NODE_BATCH),
            key_index: true,
            interference: None,
            retry_seed,
        };
        let what = format!("portal-base {} (K {k}, batch {batch})", set.name());
        let eq = check_equivalence(&db, &p, &[k], &opts, work.path(), &what).await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        check_figures(&s, &f).await;
        let algos = check_algorithms(&s, &f).await;
        let location = db.engine_handle().core().location.clone();
        let peak = eq.peak_bytes.max(space_used(&location));
        let sum = &eq.parallel[0].1;
        eprintln!(
            "NOTE: portal-base {}: parallel K {k} batch {batch}: {} key indexes, node retries {}, \
             edge retries {}",
            set.name(),
            sum.key_indexes,
            sum.node_retries,
            sum.edge_retries
        );
        drop(s);
        db.close().await.expect("close");
        (eq.digest, algos, peak)
    });
    let report = write_report(set, &p, &f, &algos, digest.digest, figures_digest, k, peak);
    eprintln!(
        "NOTE: portal-base {}: graph digest {} ({} nodes, {} edges), figures digest {}, peak \
         database space {peak} bytes, report {}",
        set.name(),
        format_seed(digest.digest),
        digest.nodes,
        digest.edges,
        format_seed(figures_digest),
        report.display()
    );
}

lpg_test! {
    /// rmp #109: the `quick` tier of Portal BASE (contracts of 2012).
    group Datasets;
    fn portal_base_quick_tier_matches_the_oracle(ctx) {
        portal_base(ctx, Set::Quick);
    }
}

lpg_test! {
    /// rmp #211: the `dev` set of Portal BASE (the 2025 contracts,
    /// announcements and modifications, and the entities), the development
    /// subset of the benchmark suites, on persistent storage.
    group Datasets;
    fn portal_base_dev_set_matches_the_oracle(ctx) {
        portal_base(ctx, Set::Dev);
    }
}

lpg_test! {
    /// rmp #109: the `full` tier of Portal BASE (contracts 2012 to 2026,
    /// announcements, modifications, entities), on persistent storage.
    group Datasets;
    fn portal_base_full_tier_matches_the_oracle(ctx) {
        portal_base(ctx, Set::Full);
    }
}

/// Writes every figure of the oracle for the files of `LPG_PORTAL_FILES`
/// (paths separated by `:`) as JSON to `LPG_PORTAL_FIGURES`, for
/// `tools/expected-values/portal_base.py`, which recomputes them from the
/// same files (rmp #470). The files need not be those of the catalogue:
/// the publisher replaces them.
#[test]
#[ignore = "run by hand: see tools/expected-values/portal_base.py"]
fn write_the_figures_of_the_oracle() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let files: Vec<PathBuf> = var("LPG_PORTAL_FILES")
        .split(':')
        .map(PathBuf::from)
        .collect();
    let f = oracle::compute(&files).unwrap_or_else(|e| panic!("the oracle: {e}"));
    let co = &f.coaward;
    let nodes: BTreeMap<&str, serde_json::Value> = co
        .nodes
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let row = serde_json::json!([co.nodes[co.wcc[i]], co.degree[i], co.pagerank[i]]);
            (k.as_str(), row)
        })
        .collect();
    let divisions: BTreeMap<&str, serde_json::Value> = f
        .divisions
        .iter()
        .map(|(k, d)| {
            let row = serde_json::json!([d.edges, d.contracts, d.sum.text()]);
            (k.as_str(), row)
        })
        .collect();
    let json = serde_json::json!({
        "contracts": [f.contracts.contracts, f.contracts.sum.text()],
        "labels": f.labels,
        "types": f.types,
        "contracting": money(&f.contracting),
        "awardees": money(&f.awardees),
        "divisions": divisions,
        "nuts": money(&f.nuts),
        "procedure_years": f
            .procedure_years
            .iter()
            .map(|((kind, year), n)| serde_json::json!([kind, year, n]))
            .collect::<Vec<_>>(),
        "awardee_degrees": f.awardee_degrees,
        "coaward": { "edges": co.edges, "nodes": nodes },
    });
    std::fs::write(var("LPG_PORTAL_FIGURES"), json.to_string()).expect("write the figures");
}
