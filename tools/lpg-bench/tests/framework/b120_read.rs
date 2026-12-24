//! rmp #120: session sharing, `QueryAll` on 8 threads, result checksums
//! (a planted nondeterministic query fails with both results), WCC at
//! concurrency 1 and 4, and the `Profile` counters in the report.

use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::task::Registry;

use crate::support::{self, Scratch};

fn bench(text: &str, work: &Scratch, tasks: &str) -> Benchmark {
    std::fs::write(work.path().join("q.tasks"), tasks).unwrap();
    let mut o = support::opts_in(1, work.path());
    o.base_dir = work.path().to_path_buf();
    Benchmark::from_text(text, &[], &Registry::builtin(), o).unwrap()
}

fn header(nodes: u64) -> String {
    support::synthetic(nodes, nodes * 2) + "tasks.file=q.tasks\n"
}

#[test]
fn query_all_on_8_threads_with_and_without_session() {
    let work = Scratch::ram("b120-qall");
    let text = header(2_000)
        + "CreateDatabase\nBulkImport\nOpenSession\n{ \"Shared\" [ QueryAll ] : 8 }\nCloseSession\n\
           { \"Own\" [ QueryAll ] : 8 }\n";
    let mut b = bench(
        &text,
        &work,
        "A: MATCH (n:N) WHERE n.id < 100 RETURN n.id AS id\n",
    );
    let n = b.execute().unwrap();
    let st: Vec<_> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name == "QueryAll")
        .collect();
    assert_eq!(st.len(), 16);
    assert!(
        st.iter()
            .all(|s| s.records == 100 && s.outcome == lpg_bench::stats::Outcome::Ok)
    );
    let mut threads: Vec<&str> = st.iter().map(|s| s.thread.as_str()).collect();
    threads.sort_unstable();
    threads.dedup();
    assert_eq!(threads.len(), 16, "8 threads per sequence: {threads:?}");
    assert!(n >= 1600);
    // One check key for the 16 executions, all equal.
    let checks = b.run_data().checks();
    let q: Vec<_> = checks
        .keys()
        .filter(|k| k.starts_with("QueryAll"))
        .collect();
    assert_eq!(q.len(), 1, "{checks:?}");
    // CloseSession emptied the pool; the second batch opened its own.
    assert!(b.run_data().sessions().is_empty());
}

#[test]
fn shared_session_pool_grows_to_the_readers() {
    let work = Scratch::ram("b120-pool");
    let text = header(500) + "CreateDatabase\nBulkImport\nOpenSession\n[ QueryAll ] : 8\n";
    let mut b = bench(&text, &work, "A: MATCH (n:N) RETURN count(n) AS c\n");
    b.execute().unwrap();
    let n = b.run_data().sessions().len();
    assert!((1..=8).contains(&n), "pooled sessions {n}");
}

#[test]
fn planted_nondeterministic_query_fails_with_both_results() {
    let work = Scratch::ram("b120-nondet");
    let text = header(10) + "CreateDatabase\nBulkImport\n{ QueryAll Wait(0.002) } : 2\n";
    let mut b = bench(&text, &work, "T: RETURN CURRENT_TIMESTAMP AS t\n");
    let e = b.execute().unwrap_err().to_string();
    assert!(e.contains("changed within the run"), "{e}");
    let (_, rest) = e.split_once("changed within the run: ").unwrap();
    let (a, c) = rest.split_once(" then ").unwrap();
    assert_ne!(a.trim(), c.trim(), "{e}");
    assert!(a.contains("rows=1") || a.len() > 8, "{e}");
}

#[test]
fn deterministic_queries_pass_on_8_threads_over_rounds() {
    let work = Scratch::ram("b120-det");
    let text = header(1_000)
        + "tasks.per.category=3\ntask.repeat.count=4\nCreateDatabase\nBulkImport\n\
           { [ QueryAll ] : 8 NewRound } : 2\n";
    let tasks = "A: MATCH (n:N)-[e]->(m) RETURN n.id AS a, m.id AS b ORDER BY a, b LIMIT 50\n\
                 B: MATCH (n:N) WHERE n.id - n.id / 7 * 7 = 0 RETURN n.id AS x\n\
                 C: MATCH ()-[e]->() RETURN count(e) AS c # expected: rows=1\n";
    let mut b = bench(&text, &work, tasks);
    b.execute().unwrap();
    let st: Vec<_> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name == "QueryAll")
        .collect();
    assert_eq!(st.len(), 16);
    assert!(
        st.iter()
            .all(|s| s.outcome == lpg_bench::stats::Outcome::Ok),
        "{:?}",
        st.iter().map(|s| &s.outcome).collect::<Vec<_>>()
    );
    let keys: Vec<String> = b
        .run_data()
        .checks()
        .into_keys()
        .filter(|k| k.starts_with("QueryAll"))
        .collect();
    assert_eq!(
        keys.len(),
        3,
        "one key per selected query, equal over 8 threads and 2 rounds: {keys:?}"
    );
}

#[test]
fn expected_count_mismatch_fails() {
    let work = Scratch::ram("b120-expected");
    let text = header(10) + "CreateDatabase\nBulkImport\nQueryAll\n";
    let mut b = bench(
        &text,
        &work,
        "C: MATCH (n:N) RETURN n.id # expected: rows=11\n",
    );
    let e = b.execute().unwrap_err().to_string();
    assert!(
        e.contains("expected rows=11") && e.contains("rows=10"),
        "{e}"
    );
}

#[test]
fn wcc_at_concurrency_1_and_4_gives_equal_checksums() {
    let work = Scratch::ram("b120-wcc");
    let text = header(5_000)
        + "concurrency=conc:1:4\nCreateDatabase\nBulkImport\n{ Algorithm(083) NewRound } : 2\n";
    let mut b = bench(&text, &work, "X: RETURN 1\n");
    b.execute().unwrap();
    let st: Vec<_> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name == "Algorithm(083)")
        .collect();
    assert_eq!(st.len(), 2);
    assert_eq!(
        st.iter().map(|s| s.round).collect::<Vec<_>>(),
        vec![Some(0), Some(1)]
    );
    assert!(
        st.iter().all(|s| s.records == 5_000),
        "{:?}",
        st.iter().map(|s| s.records).collect::<Vec<_>>()
    );
    let checks = b.run_data().checks();
    let k: Vec<_> = checks.keys().filter(|k| k.contains("wcc")).collect();
    assert_eq!(k.len(), 1, "one key for both concurrencies: {checks:?}");
    assert!(!k[0].contains("concurrency"), "{}", k[0]);
}

#[test]
fn every_profile_counter_appears_in_the_report() {
    let work = Scratch::ram("b120-profile");
    let text = header(1_000) + "CreateDatabase\nBulkImport\n{ Profile } : 2\n";
    let mut b = bench(
        &text,
        &work,
        "A: MATCH (n:N)-[e]->(m) WHERE n.id < 50 RETURN n.id, count(m) AS c\n",
    );
    b.execute().unwrap();
    let (text, json, _) = lpg_bench::attrib::section(b.run_data());
    let panel = text.split("Profile").nth(1).unwrap_or("");
    for c in [
        "rows",
        "batches",
        "calls",
        "entries_read",
        "tx_entries",
        "hits",
        "misses",
        "time_ns",
        "peak_memory",
    ] {
        assert!(
            panel.contains(&format!("profile.{c}")),
            "profile.{c} missing from:\n{text}"
        );
    }
    assert!(json.to_string().contains("profile.entries_read"));
    let _ = Arc::new(());
}

/// The graph primitives, `ShortestPath` in both forms: the routine
/// (`gds.shortestPath.dijkstra.stream`) and GQL `ANY SHORTEST`
/// (coordinator request on the stale header of `tasks/read.rs`).
#[test]
fn graph_primitives_and_both_shortest_path_forms() {
    let work = Scratch::ram("b120-prims");
    let text = header(500)
        + "CreateDatabase\nBulkImport\nCreateIndex(range, node, N, id)\nOpenSession\n\
           { Expand(2, T0, out) } : 3\n{ LookupByIndex(label=N, key=id) } : 3\n{ ScanLabel(label=N) } : 1\n\
           { ShortestPath } : 3\n{ ShortestPath(form=gql, type=T0) } : 3\n{ ShortestPath(form=gql) } : 3\n";
    let mut b = bench(&text, &work, "X: RETURN 1\n");
    b.execute().unwrap();
    let st = b.run_data().points().task_stats();
    for name in [
        "Expand(2, T0, out)",
        "LookupByIndex(label=N, key=id)",
        "ScanLabel(label=N)",
        "ShortestPath",
        "ShortestPath(form=gql, type=T0)",
        "ShortestPath(form=gql)",
    ] {
        let runs: Vec<_> = st.iter().filter(|s| s.name == name).collect();
        assert!(!runs.is_empty(), "{name}");
        for r in &runs {
            assert_eq!(
                r.outcome,
                lpg_bench::stats::Outcome::Ok,
                "{name}: {:?}",
                r.outcome
            );
        }
    }
    let scan = st.iter().find(|s| s.name == "ScanLabel(label=N)").unwrap();
    assert_eq!(scan.records, 500);
    let lookups: Vec<u64> = st
        .iter()
        .filter(|s| s.name == "LookupByIndex(label=N, key=id)")
        .map(|s| s.records)
        .collect();
    assert_eq!(lookups, vec![1, 1, 1]);
    // ANY SHORTEST returns at most one row per pair.
    assert!(
        st.iter()
            .filter(|s| s.name.starts_with("ShortestPath(form=gql"))
            .all(|s| s.records <= 1)
    );
    let checks = b.run_data().checks();
    assert!(
        checks.keys().any(|k| k.contains("ANY SHORTEST")),
        "{checks:?}"
    );
    let bad = Benchmark::from_text(
        "print.props=false\nShortestPath(form=sql)\n",
        &[],
        &Registry::builtin(),
        support::opts(1),
    );
    assert!(
        bad.err()
            .unwrap()
            .to_string()
            .contains("form \"sql\" is not routine or gql")
    );
}

/// Readers beside writers at a rate (`engine/mixed.alg`'s shape): each
/// write transaction changes the data version before it starts and after
/// it ends, so a read is checked only while no write ran or was in flight.
/// Before the fix a write task bumped the version once, after all the
/// transactions of its batch: a read between two of those commits keyed
/// changed data by the old version, and the run failed "changed within
/// the run" (long-run step 2). 200 one-node transactions per batch make
/// that window wide.
///
/// rmp #213: the assertions hold whatever the scheduling. How many of the
/// mixed reads a write overlapped depends on the load (under 14 busy loops
/// almost all), so the test asserts what the run did instead: every read
/// is either checked or counted as skipped, the reads before the writer
/// starts and after it stops are always checked, and they are keyed by two
/// data versions. The end-of-run section prints the counts.
#[test]
fn readers_beside_writers_check_only_unchanged_data() {
    let work = Scratch::ram("b120-mixed");
    let text = header(2_000)
        + "batch.size=200\ntx.size=1\nsource.forever=true\nCreateDatabase\nBulkImport\nOpenSession\n\
           { \"Before\" QueryAll } : 3\n\
           { \"Mixed\"\n  { \"W\" AddNodes } : * : 5/sec &\n  [ \"R\" { QueryAll } : 2s ] : 2\n}\n\
           { \"After\" QueryAll } : 3\nCloseSession\n";
    let mut b = bench(&text, &work, "C: MATCH (n:N) RETURN count(n) AS c\n");
    b.execute().unwrap_or_else(|e| panic!("{e}"));
    let st = b.run_data().points().task_stats();
    let writes = st
        .iter()
        .filter(|s| s.name == "AddNodes" && s.outcome == lpg_bench::stats::Outcome::Ok)
        .count();
    let reads = st.iter().filter(|s| s.name == "QueryAll").count() as u64;
    assert!(writes >= 1, "writes {writes}");
    assert!(reads >= 10, "reads {reads}");
    // Every read is checked or counted as skipped; none is lost.
    let counts = b.run_data().ext().read_checks();
    let q = counts.get("QueryAll").copied().unwrap_or_default();
    assert_eq!(
        q.checked + q.skipped_write + q.partial,
        reads,
        "checked + skipped = reads: {q:?}"
    );
    assert_eq!(q.partial, 0, "QueryAll reads whole results: {q:?}");
    // The 3 reads before the writer and the 3 after it ran alone.
    assert!(q.checked >= 6, "checked {q:?}");
    // The count grew: checks were keyed by more than one data version.
    let versions = b
        .run_data()
        .checks()
        .into_keys()
        .filter(|k| k.starts_with("QueryAll"))
        .count();
    assert!(versions >= 2, "check keys {versions}");
    // The report states both counts.
    let (text, json) = lpg_bench::ext::read_checks_section(b.run_data()).expect("reads counted");
    assert!(
        text.contains(&format!(
            "QueryAll: {reads} reads: {} checked, {} not checked (a write overlapped them)",
            q.checked, q.skipped_write
        )),
        "{text}"
    );
    assert_eq!(json["tasks"]["QueryAll"]["reads"], reads, "{json}");
}

/// Report audit (rmp #193): a query task run without PROFILE states that
/// its parse/bind/plan versus execute split is unavailable, and the plan
/// cache hits and misses of its runs.
#[test]
fn query_panel_states_its_phase_split_unavailable_and_the_plan_cache() {
    let work = Scratch::ram("b120-qphase");
    let text = header(200) + "CreateDatabase\nBulkImport\nOpenSession\n{ \"Q\" QueryAll } : 3\n";
    let mut b = bench(
        &text,
        &work,
        "A: MATCH (n:N) WHERE n.id < 10 RETURN n.id AS id\n",
    );
    b.execute().unwrap();
    let (t, _, _) = lpg_bench::attrib::section(b.run_data());
    let panel: String = t
        .lines()
        .skip_while(|l| *l != "  QueryAll:")
        .take_while(|l| *l == "  QueryAll:" || l.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        panel.contains("phase: query parse, bind and plan against execute: unavailable")
            && panel.contains("plan cache 2 hits, 1 misses"),
        "{panel}\n{t}"
    );
}
