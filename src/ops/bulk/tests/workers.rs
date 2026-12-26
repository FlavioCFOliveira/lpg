//! The fast initial load on several workers (rmp #216, TS-26 Workers): the
//! graph it installs does not depend on the number of workers.

use std::num::NonZeroUsize;

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::index::{Entity, SchemaKind};
use crate::test_support::datasets::ingest::GraphDigest;
use crate::test_support::r#gen::graph::{Degree, GraphSpec, graph};
use crate::test_support::r#gen::import::import_files;

/// The entries of one tree, keys and values in key order.
type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// What a load left: its summary, its report lines, every entry of the
/// graph's node, edge, adjacency and degree trees and of each index tree
/// (keys and values, in key order), the statistics, and the graph digest
/// of sprint 9 (TS-30 Equivalence oracle).
#[derive(Debug, PartialEq)]
struct Loaded {
    summary: (u64, u64, u64),
    report: Vec<serde_json::Value>,
    trees: Vec<(u64, Entries)>,
    stats: String,
    digest: GraphDigest,
}

/// The entries of `tree`.
fn entries(e: &Engine, tree: u64) -> Entries {
    let store = e.store();
    let t = store.tree(tree).unwrap().expect("the tree exists");
    let mut out = Vec::new();
    store
        .scan_prefix(t, b"", |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            true
        })
        .unwrap();
    out
}

/// Loads `files` into the default graph of a new database with a
/// uniqueness constraint and range indexes on nodes and edges, on
/// `workers` workers, skipping invalid records.
fn load(files: &crate::test_support::r#gen::import::ImportFiles, workers: usize) -> Loaded {
    // A cap whose sixteenth (the memory of each sort) is far below the
    // input, so every large sort spills runs of several sorted parts.
    let (d, e) = crate::tx::tests::db_with_cap(8 << 20);
    let dir = files_dir(&d, "x");
    files.write_to(&dir);
    let t = |k, n: &str| e.token(k, n).unwrap();
    let (a, r) = (t(TokenKind::Label, "A"), t(TokenKind::EdgeType, "R"));
    let (uid, p1, eid) = (
        t(TokenKind::PropertyKey, "uid"),
        t(TokenKind::PropertyKey, "p1"),
        t(TokenKind::PropertyKey, "eid"),
    );
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        a,
        &[uid],
    )
    .unwrap();
    for (ent, tok, prop) in [(Entity::Node, a, p1), (Entity::Edge, r, eid)] {
        let ix = e
            .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, ent, tok, &[prop])
            .unwrap();
        e.wait_index(ix).unwrap();
    }
    let mut req = files.request("/public/lpg", &dir, "r");
    req.mode = ImportMode::FastLoad;
    req.on_invalid = OnInvalid::Skip;
    req.workers = NonZeroUsize::new(workers).unwrap();
    let s = import(&e, &req).unwrap();
    assert_intact(&e, &format!("fast load on {workers} workers"));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut ids = vec![g.nodes.id(), g.edges.id(), g.adj.id(), g.degree];
    let mut defs = tx.schema_defs(DEFAULT_GRAPH_ID).unwrap();
    defs.sort_by_key(|d| d.id);
    ids.extend(defs.iter().filter(|d| d.kind.is_index()).map(|d| d.tree));
    tx.abort();
    let trees = ids.into_iter().map(|id| (id, entries(&e, id))).collect();
    Loaded {
        summary: (s.nodes, s.edges, s.invalid),
        report: report_lines(&dir, "r"),
        trees,
        stats: format!("{:?}", e.core().catalog.stats().counts()),
        digest: GraphDigest::of_graph(&e, "/public/lpg"),
    }
}

/// rmp #216 acceptance: a fast load of a seeded CSV graph with invalid
/// records, a uniqueness constraint, range indexes on nodes and edges and
/// the default lookup indexes gives, on 1, 2, 4 and 16 workers, the same
/// summary, report, entries of every tree (the same element identifiers
/// with the same contents, adjacency, degrees and index entries), the
/// same statistics and the same sprint 9 graph digest.
#[test]
fn a_fast_load_is_the_same_on_every_number_of_workers() {
    let mut rng = ChaCha8Rng::seed_from_u64(0x216);
    let spec = GraphSpec {
        nodes: 3000,
        edges: 8000,
        degree: Degree::Zipf,
        mixed: true,
        names: 1,
        undirected: true,
    };
    let g = graph(&mut rng, &spec);
    let files = import_files(&mut rng, Format::Csv, &g, "in", 25);
    let one = load(&files, 1);
    assert!(one.summary.0 > 0 && one.summary.1 > 0 && one.summary.2 > 0);
    for workers in [2, 4, 16] {
        let other = load(&files, workers);
        assert_eq!(one.summary, other.summary, "summary on {workers} workers");
        assert_eq!(one.report, other.report, "report on {workers} workers");
        assert_eq!(one.stats, other.stats, "statistics on {workers} workers");
        assert_eq!(one.digest, other.digest, "digest on {workers} workers");
        for (a, b) in one.trees.iter().zip(&other.trees) {
            assert_eq!(a.0, b.0, "tree identifiers on {workers} workers");
            assert!(a.1 == b.1, "tree {} differs on {workers} workers", a.0);
        }
        assert_eq!(one.trees.len(), other.trees.len());
    }
}

/// The default worker count is the smaller of `DEFAULT_WORKERS` (8, set
/// from the rmp #216 measurements) and the available parallelism.
#[test]
fn the_default_worker_count_is_capped_at_eight() {
    let req = ImportRequest::csv(
        "/public/lpg",
        "/tmp/lpgram/none",
        Vec::new(),
        Vec::new(),
        "r",
    );
    let avail = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    assert_eq!(super::super::DEFAULT_WORKERS.get(), 8);
    assert_eq!(req.workers.get(), avail.min(8));
}
