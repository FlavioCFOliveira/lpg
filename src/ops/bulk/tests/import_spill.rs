//! Tests of the transactional import's maps on spill maps (rmp #92,
//! design Q4 of M-S8Q row 12): a spilled import gives the report and the
//! element identifiers of an unspilled one, and an identifier map larger
//! than the memory cap no longer fails the import.

use super::*;
use crate::index::{Entity, SchemaKind};
use crate::ops::bulk::import::SPILLED;
use crate::ops::bulk::model::{DUPLICATE_ID, SKIPPED_ENDPOINT, UNKNOWN_ENDPOINT};

/// The operator quota that makes all three maps spill on the inputs
/// below: a freeze keeps about 79 KiB free (a run writer and reader), so
/// a few hundred entries fit beside it.
const SMALL_QUOTA: u64 = 160 << 10;

/// Uniqueness constraints on `A.uid` and on `R.eid` of the default graph.
fn unique_uid_and_eid(e: &Engine) {
    let a = e.token(TokenKind::Label, "A").unwrap();
    let uid = e.token(TokenKind::PropertyKey, "uid").unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        a,
        &[uid],
    )
    .unwrap();
    let r = e.token(TokenKind::EdgeType, "R").unwrap();
    let eid = e.token(TokenKind::PropertyKey, "eid").unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Edge,
        r,
        &[eid],
    )
    .unwrap();
}

fn node_line(id: &str, uid: u64) -> String {
    format!(
        "{{\"type\":\"node\",\"id\":\"{id}\",\"labels\":[\"A\"],\"properties\":{{\"uid\":{uid}}}}}\n"
    )
}

fn edge_line(start: &str, end: &str, eid: u64) -> String {
    format!(
        "{{\"type\":\"relationship\",\"label\":\"R\",\"start\":{{\"id\":\"{start}\"}},\
         \"end\":{{\"id\":\"{end}\"}},\"properties\":{{\"eid\":{eid}}}}}\n"
    )
}

/// N nodes and M edges with every kind of invalid record the maps decide,
/// many of them across the spill point: every third node takes the
/// previous node's `uid` (skipped); a tail repeats early identifiers
/// (duplicates, of kept and of skipped nodes) and early `uid`s under new
/// identifiers (collisions with entries already frozen in runs); edges
/// reach kept, skipped and unknown endpoints, and repeat `eid`s, close by
/// and from the start of the input.
fn mixed_input() -> String {
    const N: u64 = 3_000;
    const M: u64 = 2_000;
    let mut t = String::new();
    for i in 0..N {
        let uid = if i % 3 == 2 { i - 1 } else { i };
        t.push_str(&node_line(&format!("n{i}"), uid));
    }
    for j in 0..60 {
        t.push_str(&node_line(&format!("n{}", j * 7), 10_000_000 + j));
        t.push_str(&node_line(&format!("m{j}"), j * 3));
    }
    for j in 0..M {
        let end = if j % 50 == 49 {
            format!("x{j}")
        } else {
            format!("n{}", (j * 29 + 5) % N)
        };
        let eid = if j % 10 == 9 { j - 1 } else { j };
        t.push_str(&edge_line(&format!("n{}", (j * 13) % N), &end, eid));
    }
    for j in 0..40 {
        t.push_str(&edge_line("n0", "n1", j * 11));
    }
    t
}

/// What an import leaves: its result (counts or GQLSTATUS), its report's
/// text, the node identifiers by `uid` and the edges (`eid`, identifier,
/// endpoints), and whether each map spilled.
#[derive(Debug, PartialEq)]
struct Outcome {
    result: Result<(u64, u64, u64), String>,
    report: String,
    nodes: Vec<(i64, u64)>,
    edges: Vec<(i64, u64, u64, u64)>,
}

/// Imports `input` transactionally with `on` into a new database, under
/// the operator quota `quota` (`None`: the cap's), with `setup` run first.
/// Returns the outcome and which maps spilled.
fn run_import(
    input: &str,
    on: OnInvalid,
    quota: Option<u64>,
    setup: fn(&Engine),
) -> (Outcome, [bool; 3]) {
    let (d, e) = crate::tx::tests::db();
    setup(&e);
    *e.core().spill_quota_override.lock().unwrap() = quota;
    let dir = files_dir(&d, "x");
    std::fs::write(dir.join("in.jsonl"), input).unwrap();
    let mut req = request(
        Format::JsonLines,
        "/public/lpg",
        &dir,
        &["in.jsonl".into()],
        "r",
    );
    req.on_invalid = on;
    SPILLED.with(|s| s.set([false; 3]));
    let result = import(&e, &req)
        .map(|s| (s.nodes, s.edges, s.invalid))
        .map_err(|err| err.code().to_owned());
    let spilled = SPILLED.with(std::cell::Cell::get);
    let report = std::fs::read_to_string(dir.join("r")).unwrap();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut nodes = Vec::new();
    each_node(&e, &mut tx, &g, &mut |n| {
        nodes.push((uid(&n.props, "uid"), n.id));
        Ok(())
    })
    .unwrap();
    let mut edges = Vec::new();
    each_edge(&e, &mut tx, &g, &mut |ed| {
        edges.push((uid(&ed.props, "eid"), ed.id, ed.src, ed.dst));
        Ok(())
    })
    .unwrap();
    tx.abort();
    nodes.sort_unstable();
    edges.sort_unstable();
    // The spill files are gone with the import.
    let tmp = d.path().join(crate::storage::spill::TMP);
    assert_eq!(
        std::fs::read_dir(tmp).unwrap().count(),
        0,
        "spill files left"
    );
    (
        Outcome {
            result,
            report,
            nodes,
            edges,
        },
        spilled,
    )
}

/// rmp #92 acceptance 1, skip mode: with all three maps spilled, the
/// import keeps the same records, writes the same report (same records,
/// same order) and draws the same element identifiers as unspilled.
#[test]
fn a_spilled_import_reports_and_numbers_like_an_unspilled_one() {
    let input = mixed_input();
    let (plain, s0) = run_import(&input, OnInvalid::Skip, None, unique_uid_and_eid);
    let (spilled, s1) = run_import(
        &input,
        OnInvalid::Skip,
        Some(SMALL_QUOTA),
        unique_uid_and_eid,
    );
    assert_eq!(s0, [false; 3], "the reference import spilled");
    assert_eq!(s1, [true; 3], "map, skipped, unique spilled");
    // Every kind of invalid record occurs: 1 000 collisions, 60
    // duplicates, 60 early-uid collisions, and edge cases.
    let report = &plain.report;
    for reason in [DUPLICATE_ID, SKIPPED_ENDPOINT, UNKNOWN_ENDPOINT] {
        assert!(report.contains(reason), "no {reason:?} in the report");
    }
    let (n, _, invalid) = plain.result.clone().unwrap();
    assert_eq!(n, 2_000, "kept nodes");
    assert!(invalid > 1_120, "invalid {invalid}");
    assert_eq!(plain, spilled);
}

/// The default graph's `A.uid` uniqueness only.
fn unique_uid(e: &Engine) {
    let a = e.token(TokenKind::Label, "A").unwrap();
    let uid = e.token(TokenKind::PropertyKey, "uid").unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        a,
        &[uid],
    )
    .unwrap();
}

/// rmp #92 acceptance 1, abort mode: the first invalid record comes after
/// the spill point and conflicts with an entry frozen in a run (a
/// duplicate identifier, then a uniqueness collision); both imports stop
/// at it with the same code and report line and add nothing.
#[test]
fn a_spilled_import_aborts_at_the_same_record_as_an_unspilled_one() {
    let mut base = String::new();
    for i in 0..2_500 {
        base.push_str(&node_line(&format!("n{i}"), i));
    }
    for (tail, code) in [
        (node_line("n5", 9_999_999), "22N05"),
        (node_line("fresh", 5), "22N79"),
    ] {
        let input = format!("{base}{tail}{}", node_line("after", 8_888_888));
        let (plain, s0) = run_import(&input, OnInvalid::Abort, None, unique_uid);
        let (spilled, s1) = run_import(&input, OnInvalid::Abort, Some(SMALL_QUOTA), unique_uid);
        assert_eq!(s0, [false; 3]);
        assert!(s1[0] && s1[2], "map and unique spilled: {s1:?}");
        assert_eq!(plain.result, Err(code.to_owned()), "{tail}");
        assert_eq!(plain.report.lines().count(), 1);
        assert!(plain.report.contains("\"record\":2501"), "{}", plain.report);
        assert!(plain.nodes.is_empty());
        assert_eq!(plain, spilled, "{tail}");
    }
}

/// rmp #92 acceptance 2: an import whose identifier map exceeds the cap
/// succeeds. 5 000 nodes with 1 000-byte identifiers under a 4 MiB cap:
/// the pre-#92 in-memory map charged 1 056 bytes per identifier, 5.3 MB in
/// all, and failed with 51N72. Every edge resolves both endpoints through
/// the spilled map, and the accountant's peak stays within the cap.
#[test]
fn an_import_whose_identifier_map_exceeds_the_cap_succeeds() {
    const CAP: u64 = 4 << 20;
    const N: usize = 5_000;
    const E: usize = 500;
    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    let id = |i: usize| format!("{i:0>1000}");
    let mut text = String::with_capacity(N * 1_050 + E * 2_100);
    for i in 0..N {
        text.push_str(&format!("{{\"type\":\"node\",\"id\":\"{}\"}}\n", id(i)));
    }
    for j in 0..E {
        text.push_str(&format!(
            "{{\"type\":\"relationship\",\"label\":\"R\",\"start\":{{\"id\":\"{}\"}},\"end\":{{\"id\":\"{}\"}}}}\n",
            id(j * 7 % N),
            id(N - 1 - j)
        ));
    }
    std::fs::write(dir.join("ids.jsonl"), text).unwrap();
    let old_charge = (N * (1_000 + 8 + 48)) as u64;
    assert!(old_charge > CAP, "the pre-#92 map fits the cap");
    let req = request(
        Format::JsonLines,
        "/public/lpg",
        &dir,
        &["ids.jsonl".into()],
        "r",
    );
    SPILLED.with(|s| s.set([false; 3]));
    let s = import(&e, &req).unwrap();
    assert_eq!((s.nodes, s.edges, s.invalid), (N as u64, E as u64, 0));
    assert!(SPILLED.with(std::cell::Cell::get)[0], "the map spilled");
    let peak = e.accountant().peak();
    assert!(peak <= CAP, "peak {peak} > cap {CAP}");
    println!("MEMORY import id map: peak={peak} cap={CAP} old map charge={old_charge}");
    // Each edge joins the nodes its endpoints name.
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut ids = Vec::new();
    each_node(&e, &mut tx, &g, &mut |n| {
        ids.push(n.id);
        Ok(())
    })
    .unwrap();
    ids.sort_unstable();
    let mut ends = Vec::new();
    each_edge(&e, &mut tx, &g, &mut |ed| {
        ends.push((ed.src, ed.dst));
        Ok(())
    })
    .unwrap();
    tx.abort();
    ends.sort_unstable();
    // Node identifiers are drawn in input order.
    let mut want: Vec<(u64, u64)> = (0..E).map(|j| (ids[j * 7 % N], ids[N - 1 - j])).collect();
    want.sort_unstable();
    assert_eq!(ends, want);
}

/// Keys longer than a run key stay in memory: a 2 000-byte identifier is
/// found as a duplicate and as an endpoint, and a skipped one as a
/// skipped endpoint, while the other entries spill.
#[test]
fn identifiers_longer_than_a_run_key_still_work() {
    let long = |c: char| c.to_string().repeat(2_000);
    let mut input = String::new();
    for i in 0..2_500 {
        input.push_str(&node_line(&format!("n{i}"), i));
    }
    input.push_str(&node_line(&long('a'), 7_000_000));
    input.push_str(&node_line(&long('a'), 7_000_001));
    input.push_str(&node_line(&long('b'), 3));
    input.push_str(&edge_line(&long('a'), "n0", 1));
    input.push_str(&edge_line("n1", &long('b'), 2));
    let (plain, _) = run_import(&input, OnInvalid::Skip, None, unique_uid);
    let (spilled, s1) = run_import(&input, OnInvalid::Skip, Some(SMALL_QUOTA), unique_uid);
    assert!(s1[0], "the map spilled");
    assert_eq!(plain.result, Ok((2_501, 1, 3)));
    let lines: Vec<&str> = plain.report.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains(DUPLICATE_ID), "{}", lines[0]);
    assert!(lines[1].contains("22N79"), "{}", lines[1]);
    assert!(lines[2].contains(SKIPPED_ENDPOINT), "{}", lines[2]);
    assert_eq!(plain, spilled);
}
