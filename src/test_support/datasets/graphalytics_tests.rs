//! The LDBC Graphalytics suite (rmp #111; TS-30 Datasets): lpg's algorithm
//! routines give Graphalytics' reference outputs, vertex by vertex, where
//! their definitions are equal (rmp #111 DECISION, definition audit).
//!
//! One test per tier (group `datasets`): `quick` (the 14 small official
//! graphs, `LPG_TEST_DATASETS=1`, databases under `temp_dir()`) and `full`
//! (wiki-Talk, kgs and dota-league, `LPG_TEST_DATASETS=full`, databases
//! under `persistent_dir()`). For each graph of the tier:
//!
//! 1. its archive is extracted once and its `.v` and `.e` files converted
//!    ([`GraphalyticsConverter`]), one job per file;
//! 2. the graph is loaded by the bulk path and by the parallel path with
//!    *K* sessions (`RandomEnv::ingest_sessions`) and both digests are
//!    checked equal ([`check_equivalence`]); the vertex and edge counts
//!    are checked against the `.properties` file;
//! 3. every kernel with a reference output runs on the bulk graph at
//!    `concurrency` 1 and at the `RandomEnv` value, and must pass its rule
//!    (exact, equivalence or epsilon) on every vertex; the two runs must be
//!    equal. PR, CDLP and LCC run with `semantics: 'GRAPHALYTICS'` (rmp
//!    #145 to #147); their default (GDS) definitions differ from
//!    Graphalytics' as rmp #111's FINDINGs measured. No rule is loosened
//!    (rmp #111 AC).
//!
//! The digests of the graphs and of every kernel output are folded into
//! one suite digest, printed with the peak database space.

use std::collections::BTreeMap;
use std::path::Path;

use rand::RngExt;

use super::catalogue::{Tier, cache_dir};
use super::graphalytics::{
    GraphalyticsConverter, Kernel, Output, Run, check, is_graph_file, parse_output,
    parse_properties, run_kernel, vertices,
};
use super::ingest::{ParallelOptions, space_used};
use super::ldbc_snb::extract_tar_zst;
use super::prepare::publish_bench_manifest;
use super::{check_equivalence, prepare};
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::random::{fmix64, format_seed, murmur3};
use crate::test_support::{OWNER, TestContext};

/// The bulk graph, where the kernels run.
const GRAPH: &str = "/public/lpg";

/// The most node rows of one transactional import of the parallel path
/// (as `portal_base_tests::NODE_BATCH`).
const NODE_BATCH: usize = 1000;

/// Every kernel, in the order of the reference output files.
const KERNELS: [Kernel; 6] = [
    Kernel::Bfs,
    Kernel::Cdlp,
    Kernel::Lcc,
    Kernel::Pr,
    Kernel::Sssp,
    Kernel::Wcc,
];

/// A digest of an output: every vertex and value in vertex order.
fn output_digest(o: &Output) -> u64 {
    let text = match o {
        Output::Ints(m) => format!("{m:?}"),
        Output::Floats(m) => m
            .iter()
            .map(|(v, x)| format!("{v}:{:016x}", x.to_bits()))
            .collect::<Vec<_>>()
            .join(","),
    };
    fmix64(murmur3(text.as_bytes()))
}

fn read(dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// What one graph gave.
struct GraphResult {
    name: String,
    /// Kernel and `concurrency` of each run checked against the reference.
    checked: Vec<(Kernel, i64)>,
    digest: u64,
    peak: u64,
}

/// The smallest memory cap the `full` tier runs at: the smallest power of
/// two at or above the largest reservation one kernel run holds, the
/// accountant's guarded peak per run (rmp #111, measured 2026-12-13 at a
/// pinned cap of 2 GiB, seed `F10A58BEEC5D59F:5A30BF8814E218BA`, HEAD
/// `e0c5a1e`): SSSP on dota-league 841 807 987 bytes (its queue grows with
/// the 50 870 313 edges), then SSSP on kgs 358 592 896, PageRank on
/// wiki-Talk 230 974 180; every other run is below 190 MB. The usual drawn
/// caps (4 to 64 MiB) are all below the need, so the full tier runs at this
/// cap; the quick tier keeps every cap.
const FULL_CAP_FLOOR: u64 = 1 << 30;

/// The suite on `tier` (module documentation).
fn graphalytics(ctx: &mut TestContext, tier: Tier) {
    // As the Portal BASE suite: this suite checks answers on public
    // datasets; #108's generated datasets cover the cranky accountant, the
    // extreme caps and the spill override.
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap)
        .suppress(Suppress::SpillQuota);
    if tier != Tier::Quick {
        ctx.env().suppress(Suppress::CapBelow(FULL_CAP_FLOOR));
    }
    let files: Vec<_> = ctx
        .dataset_files("graphalytics", tier)
        .into_iter()
        .filter(|f| f.entry.tier == tier)
        .collect();
    let cache = cache_dir();
    let k = ctx.env().ingest_sessions;
    let mut concurrency = vec![1i64, ctx.env().concurrency as i64];
    concurrency.dedup();
    let batch = ctx.stream("batch").random_range(64..=256);
    let retry_seed: u64 = ctx.stream("retry").random();
    let rt = ctx.runtime();
    let mut results = Vec::new();
    for f in &files {
        let name = f
            .entry
            .name
            .strip_suffix(".tar.zst")
            .expect("a .tar.zst archive")
            .to_owned();
        let all = extract_tar_zst(&cache, f, |_| true)
            .unwrap_or_else(|e| panic!("extract {}: {e}", f.entry.name));
        let dir = all
            .iter()
            .find(|s| {
                s.path
                    .file_name()
                    .is_some_and(|n| n == format!("{name}.v").as_str())
            })
            .and_then(|s| s.path.parent())
            .unwrap_or_else(|| panic!("{}: no {name}.v", f.entry.name))
            .to_path_buf();
        let props = parse_properties(&name, &read(&dir, &format!("{name}.properties")))
            .unwrap_or_else(|e| panic!("{e}"));
        let sources: Vec<_> = all.into_iter().filter(|s| is_graph_file(&s.path)).collect();
        assert_eq!(sources.len(), 2, "{name}: one .v and one .e file");
        let conv = GraphalyticsConverter {
            weighted: props.weighted,
        };
        let p = prepare(&cache, &conv, &sources).unwrap_or_else(|e| panic!("{name}: prepare: {e}"));
        publish_bench_manifest(&cache, "graphalytics", &name, &p, None)
            .unwrap_or_else(|e| panic!("{name}: the benchmark manifest: {e}"));
        let work = tempfile::Builder::new()
            .prefix("lpg-graphalytics-")
            .tempdir_in(ctx.dataset_dir(tier))
            .expect("a work directory");
        let r = rt.block_on(async {
            let db = ctx.new_dataset_database(tier).await;
            let opts = ParallelOptions {
                batch,
                node_batch: Some(NODE_BATCH),
                key_index: true,
                interference: None,
                retry_seed,
            };
            let what = format!("graphalytics {name} (K {k}, batch {batch})");
            let eq = check_equivalence(&db, &p, &[k], &opts, work.path(), &what).await;
            assert_eq!(
                (eq.digest.nodes, eq.digest.edges),
                (props.vertices, props.edges),
                "{name}: the vertices and edges of its .properties file"
            );
            let s = db.session(OWNER, None, None).await.expect("a session");
            let ids = vertices(&s, GRAPH)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let mut digest = eq.digest.digest;
            let mut checked = Vec::new();
            for kernel in KERNELS {
                if !props
                    .algorithms
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(kernel.suffix()))
                {
                    continue;
                }
                let file = format!("{name}-{}", kernel.suffix());
                let expected = parse_output(&read(&dir, &file), kernel.floats(), &file)
                    .unwrap_or_else(|e| panic!("{e}"));
                let mut first: Option<Output> = None;
                for &c in &concurrency {
                    let run = Run {
                        props: &props,
                        concurrency: c,
                        ids: &ids,
                    };
                    let actual = run_kernel(&s, GRAPH, kernel, &run)
                        .await
                        .unwrap_or_else(|e| {
                            panic!("{name} {} at concurrency {c}: {e}", kernel.suffix())
                        });
                    check(kernel, &expected, &actual).unwrap_or_else(|e| {
                        panic!(
                            "graphalytics {name} {} at concurrency {c} differs from the \
                             reference: {e}",
                            kernel.suffix()
                        )
                    });
                    checked.push((kernel, c));
                    match &first {
                        None => first = Some(actual),
                        Some(f) => assert_eq!(
                            *f,
                            actual,
                            "{name} {}: concurrency 1 and {c} differ",
                            kernel.suffix()
                        ),
                    }
                }
                let out = first.expect("a run");
                digest = fmix64(digest.rotate_left(29) ^ output_digest(&out));
            }
            let location = db.engine_handle().core().location.clone();
            let peak = eq.peak_bytes.max(space_used(&location));
            drop(s);
            db.close().await.expect("close");
            GraphResult {
                name: name.clone(),
                checked,
                digest,
                peak,
            }
        });
        results.push(r);
    }
    let suite = results
        .iter()
        .fold(0u64, |d, r| fmix64(d.rotate_left(29) ^ r.digest));
    for r in &results {
        let checked: Vec<String> = r
            .checked
            .iter()
            .map(|(kernel, c)| format!("{}@{c}", kernel.suffix()))
            .collect();
        eprintln!(
            "NOTE: graphalytics {}: digest {}, checked {}, peak database space {} bytes",
            r.name,
            format_seed(r.digest),
            checked.join(" "),
            r.peak
        );
    }
    let kernels: BTreeMap<String, usize> = results
        .iter()
        .flat_map(|r| {
            r.checked
                .iter()
                .map(|(kernel, _)| kernel.suffix().to_owned())
        })
        .fold(BTreeMap::new(), |mut m, s| {
            *m.entry(s).or_insert(0) += 1;
            m
        });
    eprintln!(
        "NOTE: graphalytics {}: {} graphs, kernel runs checked against the reference {kernels:?}, \
         suite digest {}",
        tier.name(),
        results.len(),
        format_seed(suite)
    );
}

lpg_test! {
    /// rmp #111: the `quick` tier: the 14 small official graphs.
    group Datasets;
    fn graphalytics_quick_tier_matches_the_reference_outputs(ctx) {
        graphalytics(ctx, Tier::Quick);
    }
}

lpg_test! {
    /// rmp #111: the `full` tier: wiki-Talk, kgs and dota-league, on
    /// persistent storage.
    group Datasets;
    fn graphalytics_full_tier_matches_the_reference_outputs(ctx) {
        graphalytics(ctx, Tier::Full);
    }
}
