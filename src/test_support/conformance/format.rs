//! `format_conformance!`: the round trip and the invalid-record handling
//! of a bulk [`Format`], one suite for the four formats (TS-30
//! Conformance suites; rmp #104).
//!
//! As Lucene's `Base*FormatTestCase` classes hold the tests every codec
//! format must pass and a format's test class only names the format
//! (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/index/BaseIndexFileFormatTestCase.java`,
//! `getCodec`), `format_conformance!(name, format)` makes, in module
//! `name`, one test per behaviour:
//!
//! * a generated graph ([`crate::test_support::r#gen::graph`]) written
//!   into a database, exported and imported transactionally, and by fast
//!   load, equals the source: labels, types, properties, value types,
//!   floats by bits, no identifier reused (FR-IMP-005, FR-IMP-006);
//! * a generated import file ([`crate::test_support::r#gen::import`])
//!   without invalid records imports into a graph equal to the generated
//!   one, by both modes;
//! * with [`OnInvalid::Skip`] each seeded invalid record is left out and
//!   reported once with its file, position and GQLSTATUS, and every valid
//!   record is imported, by both modes;
//! * with [`OnInvalid::Abort`] the first invalid record in input order
//!   fails the import with its GQLSTATUS, the report names it alone, and
//!   nothing is added, by both modes.
//!
//! Each test runs [`SEEDS`] generated graphs from the test's seed chain.

use std::path::Path;

use crate::ops::bulk::tests::{
    Content, assert_same_in, content, ends, export_graph, import, load_generated, new_graph,
    report_lines, request,
};
use crate::ops::bulk::{Format, ImportMode, OnInvalid};
use crate::storage::engine::Engine;
use crate::test_support::TestContext;
use crate::test_support::r#gen::graph::{Graph, GraphSpec, graph};
use crate::test_support::r#gen::import::{ImportFiles, import_files};
use crate::test_support::generator::{GenEdge, GenNode};
use crate::types::Value;

/// Graphs per test (rmp #104 acceptance: 100 seeds per format).
pub(crate) const SEEDS: usize = 100;

/// Both import modes.
const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];

/// Graphs per engine. Each test closes its engine, drops its storage and
/// opens a new one after this many graphs: a `FaultStorage` keeps the
/// wrapped handle of every file it opened until it is dropped (rmp #101
/// FINDING 1092), all storages of a test count against one limit, and
/// 100 graphs of exports, reports and spill files exceed
/// `HandleTrackingStorage`'s 2 048 handles (EMFILE at graph 95 of seed
/// `37CF35FAA4C8E7D0:B4F29CD240284BFC`, Dump, transactional, spill quota
/// 0; measured 2026-12-11).
const PER_ENGINE: usize = 25;

/// Runs `f` for graphs `0..SEEDS`, on a new engine every [`PER_ENGINE`]
/// graphs; each engine passes the integrity check and closes. Refused
/// memory reservations would fail imports the tests expect to succeed,
/// so the cranky accountant is off; a test creates up to 50 graphs in
/// one database, more than the smallest cap holds (`MemoryLimit`
/// creating a graph at 475 136 bytes, measured 2026-12-11), so the
/// extreme cap is off too.
fn each_graph(ctx: &mut TestContext, mut f: impl FnMut(&mut TestContext, &Engine, usize)) {
    ctx.env()
        .suppress(crate::test_support::env::Suppress::Cranky)
        .suppress(crate::test_support::env::Suppress::ExtremeCap);
    for chunk in 0..SEEDS.div_ceil(PER_ENGINE) {
        let e = ctx.new_engine();
        for i in chunk * PER_ENGINE..((chunk + 1) * PER_ENGINE).min(SEEDS) {
            f(ctx, &e, i);
        }
        let p = e.check_integrity().unwrap();
        assert!(p.is_empty(), "{p:?}");
        let loc = e.core().location.clone();
        e.close().unwrap();
        // Dropping the storage releases its handles; the spill check of
        // the end of the test is made here, before the database goes.
        let storage = ctx.life.storages.remove(&loc).expect("a framework storage");
        let tmp = loc.join(crate::storage::spill::TMP);
        let left = crate::storage::Storage::list(&*storage, &tmp).unwrap_or_default();
        assert!(
            left.is_empty(),
            "spill files left in {}: {left:?}",
            tmp.display()
        );
        drop(storage);
        std::fs::remove_dir_all(&loc)
            .unwrap_or_else(|err| panic!("remove {}: {err}", loc.display()));
    }
}

/// A directory for files under the test's directory.
fn files_dir(ctx: &mut TestContext) -> std::path::PathBuf {
    let d = ctx.temp_dir().join("files");
    std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("create {}: {e}", d.display()));
    d
}

/// A generated graph of up to 15 nodes and 25 edges, with generated names.
fn generated(ctx: &mut TestContext) -> Graph {
    let spec = GraphSpec {
        undirected: true,
        ..GraphSpec::random(ctx.rng(), 15, 25)
    };
    graph(ctx.rng(), &spec)
}

/// The content of generated graph `g` as [`content`] reads a database
/// graph: nodes by `uid`, edges by `eid`, labels and properties sorted.
pub(crate) fn generated_content(g: &Graph) -> Content {
    let sorted = |p: &[(String, Value)]| {
        let mut p = p.to_vec();
        p.sort_by(|a, b| a.0.cmp(&b.0));
        p
    };
    let nodes =
        g.0.iter()
            .enumerate()
            .map(|(i, n): (usize, &GenNode)| {
                let mut labels = n.labels.clone();
                labels.sort();
                (i as i64, labels, sorted(&n.props))
            })
            .collect();
    let edges =
        g.1.iter()
            .enumerate()
            .map(|(i, e): (usize, &GenEdge)| {
                let (src, dst) = ends(e.src as i64, e.dst as i64, e.directed);
                let ty = e.ty.clone();
                (i as i64, src, dst, ty, sorted(&e.props), e.directed)
            })
            .collect();
    Content {
        nodes,
        edges,
        ids: Vec::new(),
    }
}

/// Creates graph `name` and returns its identifier and path.
fn target(e: &Engine, name: &str) -> (u64, String) {
    (new_graph(e, name), format!("/public/{name}"))
}

/// The round trip of `format` through `mode`: [`SEEDS`] generated graphs,
/// each loaded, exported and imported into a new graph, which must equal
/// it.
pub(crate) fn round_trip(ctx: &mut TestContext, format: Format, mode: ImportMode) {
    let dir = files_dir(ctx);
    each_graph(ctx, |ctx, e, i| {
        let g = generated(ctx);
        let (src, _) = target(e, &format!("s{i}"));
        load_generated(e, src, &g.0, &g.1);
        let want = content(e, src);
        let names = export_graph(e, src, format, &dir, &format!("x{i}"));
        let (dst, path) = target(e, &format!("t{i}"));
        let mut req = request(format, &path, &dir, &names, &format!("r{i}"));
        req.mode = mode;
        let what = format!("graph {i} of seed {} {format:?} {mode:?}", ctx.seed_text());
        let s = import(e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
        assert_eq!(
            (s.nodes, s.edges, s.invalid),
            (g.0.len() as u64, g.1.len() as u64, 0),
            "{what}"
        );
        assert_same_in(&want, &content(e, dst), &what, true);
    });
}

/// Writes `files` to `dir` and imports them into a new graph `name` by
/// `mode` with `on`.
fn import_generated(
    e: &Engine,
    dir: &Path,
    files: &ImportFiles,
    name: &str,
    mode: ImportMode,
    on: OnInvalid,
) -> (
    u64,
    Result<crate::ops::bulk::ImportSummary, crate::error::Error>,
) {
    files.write_to(dir);
    let (g, path) = target(e, name);
    let mut req = files.request(&path, dir, &format!("{name}.report"));
    req.mode = mode;
    req.on_invalid = on;
    (g, import(e, &req))
}

/// Generated files of `format` without invalid records import, by both
/// modes, into graphs equal to the generated ones.
pub(crate) fn valid_files_import(ctx: &mut TestContext, format: Format) {
    let dir = files_dir(ctx);
    each_graph(ctx, |ctx, e, i| {
        let g = generated(ctx);
        let files = import_files(ctx.rng(), format, &g, &format!("v{i}"), 0);
        let want = generated_content(&g);
        for (j, mode) in MODES.into_iter().enumerate() {
            let what = format!("graph {i} of seed {} {format:?} {mode:?}", ctx.seed_text());
            let (dst, r) = import_generated(
                e,
                &dir,
                &files,
                &format!("v{i}m{j}"),
                mode,
                OnInvalid::Abort,
            );
            let s = r.unwrap_or_else(|err| panic!("{what}: {err}"));
            assert_eq!(
                (s.nodes, s.edges, s.invalid),
                (files.nodes, files.edges, 0),
                "{what}"
            );
            assert_same_in(&want, &content(e, dst), &what, false);
        }
    });
}

/// The report lines of an import as `(file, record, gqlstatus)`, sorted.
fn report(dir: &Path, name: &str) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = report_lines(dir, name)
        .iter()
        .map(|l| {
            (
                l["file"].as_str().unwrap_or_default().to_owned(),
                l["record"].to_string(),
                l["gqlstatus"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    out.sort();
    out
}

/// The report lines `files` must produce, sorted.
fn expected(files: &ImportFiles) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = files
        .invalid
        .iter()
        .map(|i| (i.file.clone(), i.record.to_string(), i.gqlstatus.to_owned()))
        .collect();
    out.sort();
    out
}

/// With [`OnInvalid::Skip`], generated files of `format` with one to four
/// seeded invalid records import every valid record, by both modes, and
/// report each invalid record once with its file, position and GQLSTATUS.
pub(crate) fn invalid_records_are_skipped_and_reported(ctx: &mut TestContext, format: Format) {
    let dir = files_dir(ctx);
    each_graph(ctx, |ctx, e, i| {
        let g = generated(ctx);
        let n = ctx.next_in(1..=4usize);
        let files = import_files(ctx.rng(), format, &g, &format!("k{i}"), n);
        let want = generated_content(&g);
        for (j, mode) in MODES.into_iter().enumerate() {
            let what = format!("graph {i} of seed {} {format:?} {mode:?}", ctx.seed_text());
            let name = format!("k{i}m{j}");
            let (dst, r) = import_generated(e, &dir, &files, &name, mode, OnInvalid::Skip);
            let s = r.unwrap_or_else(|err| panic!("{what}: {err}"));
            assert_eq!(
                (s.nodes, s.edges, s.invalid),
                (files.nodes, files.edges, n as u64),
                "{what}"
            );
            assert_eq!(
                report(&dir, &format!("{name}.report")),
                expected(&files),
                "{what}"
            );
            assert_same_in(&want, &content(e, dst), &what, false);
        }
    });
}

/// With [`OnInvalid::Abort`], the first invalid record in input order of a
/// generated file of `format` fails the import with its GQLSTATUS, by
/// both modes; the report names it alone and the graph stays empty.
pub(crate) fn the_first_invalid_record_aborts(ctx: &mut TestContext, format: Format) {
    let dir = files_dir(ctx);
    each_graph(ctx, |ctx, e, i| {
        let g = generated(ctx);
        let n = ctx.next_in(1..=4usize);
        let files = import_files(ctx.rng(), format, &g, &format!("a{i}"), n);
        let first = &files.invalid[0];
        for (j, mode) in MODES.into_iter().enumerate() {
            let what = format!("graph {i} of seed {} {format:?} {mode:?}", ctx.seed_text());
            let name = format!("a{i}m{j}");
            let (dst, r) = import_generated(e, &dir, &files, &name, mode, OnInvalid::Abort);
            let err = r.expect_err(&what);
            assert_eq!(err.code(), first.gqlstatus, "{what}: {err}");
            assert_eq!(
                report(&dir, &format!("{name}.report")),
                vec![(
                    first.file.clone(),
                    first.record.to_string(),
                    first.gqlstatus.to_owned()
                )],
                "{what}"
            );
            let c = content(e, dst);
            assert!(c.nodes.is_empty() && c.edges.is_empty(), "{what}");
        }
    });
}

/// `format_conformance!(name, format)`: the tests of the module
/// documentation for `format`, in module `name`.
macro_rules! format_conformance {
    ($name:ident, $format:expr) => {
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            use $crate::ops::bulk::ImportMode;
            use $crate::test_support::conformance::format as f;

            $crate::test_support::runner::lpg_test! {
                fn round_trips_by_transactional_import(ctx) {
                    f::round_trip(ctx, $format, ImportMode::Transactional);
                }
            }
            $crate::test_support::runner::lpg_test! {
                fn round_trips_by_fast_load(ctx) {
                    f::round_trip(ctx, $format, ImportMode::FastLoad);
                }
            }
            $crate::test_support::runner::lpg_test! {
                fn valid_generated_files_import(ctx) {
                    f::valid_files_import(ctx, $format);
                }
            }
            $crate::test_support::runner::lpg_test! {
                fn invalid_records_are_skipped_and_reported(ctx) {
                    f::invalid_records_are_skipped_and_reported(ctx, $format);
                }
            }
            $crate::test_support::runner::lpg_test! {
                fn the_first_invalid_record_aborts(ctx) {
                    f::the_first_invalid_record_aborts(ctx, $format);
                }
            }
        }
    };
}
pub(crate) use format_conformance;
