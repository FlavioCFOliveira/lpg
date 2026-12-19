//! rmp #207: task time limits, the seeded subgraph source across
//! processes, map literals and value types, entries 107 and 112–117 as
//! `Algorithm` tasks. Named-sequence growth: `b193_attrib`; the A/A
//! load-digest check: `b121_compare`.

use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::stats::Outcome;
use lpg_bench::task::Registry;

use crate::support::{self, Log, Scratch, bin};

/// A task past its limit is reported timed out with its elapsed time and
/// the limit: one stopped through `stop_requested` (`Wait`), one that
/// does not check its deadline (`Sleep`), one lpg stops (25N14).
#[test]
fn timed_out_tasks_report_elapsed_and_limit() {
    let work = Scratch::ram("b207-timeout");
    let text = support::synthetic(30_000, 120_000)
        + "task.timeout=40ms\nCreateDatabase\nBulkImport(timeout=none)\nWait(5)\nSleep\n\
           Algorithm(083, timeout=1ms)\nCount\nRepSumByName\n";
    let log = Arc::new(Log::default());
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &support::registry(&log),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let all = b.run_data().points().task_stats();
    let of = |n: &str| {
        all.iter()
            .find(|s| s.name == n)
            .unwrap_or_else(|| panic!("{n}"))
            .clone()
    };
    let w = of("Wait(5)");
    let msg = match &w.outcome {
        Outcome::TimedOut(m) => m.clone(),
        o => panic!("Wait: {o:?}"),
    };
    assert!(
        msg.contains("reached the limit 0.040 s") && msg.contains("elapsed 0.0"),
        "{msg}"
    );
    assert!(
        w.elapsed_ns < 1_000_000_000,
        "stopped near the limit, not after 5 s"
    );
    match &of("Sleep").outcome {
        Outcome::TimedOut(m) => assert!(m.contains("completed past the limit"), "{m}"),
        o => panic!("Sleep: {o:?}"),
    }
    match &of("Algorithm(083, timeout=1ms)").outcome {
        Outcome::TimedOut(m) => assert!(m.contains("reached the limit 0.001 s"), "{m}"),
        o => panic!("Algorithm: {o:?}"),
    }
    assert_eq!(of("BulkImport(timeout=none)").outcome, Outcome::Ok);
    assert_eq!(of("Count").outcome, Outcome::Ok, "the run continues");
    // In the report and in the opportunity list, with elapsed and limit.
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let text = lpg_bench::report::render(&r, b.run_data());
    assert!(
        text.contains("Wait(5) run") && text.contains("(timed out)")
            || text.contains("timed out (elapsed"),
        "{text}"
    );
    let (_, j, _) = lpg_bench::attrib::section(b.run_data());
    let opp = j["opportunities"].to_string();
    assert!(
        opp.contains("Wait(5)") && opp.contains("reached the limit 0.040 s"),
        "{opp}"
    );
}

#[test]
fn malformed_timeout_is_refused_at_build() {
    let log = Arc::new(Log::default());
    let r = Benchmark::from_text(
        "print.props=false\nWait(1, timeout=soon)\n",
        &[],
        &support::registry(&log),
        support::opts(1),
    );
    let e = r.err().unwrap().to_string();
    assert!(e.contains("line 2") && e.contains("timeout"), "{e}");
}

/// A seeded random-walk subgraph gives the same digest in two processes
/// with the same static seed and different root seeds; another static
/// seed gives another sample.
#[test]
fn subgraph_digest_equal_across_processes() {
    let datasets = Scratch::results("b207-datasets");
    crate::b118_feeds::write_dataset(datasets.path(), "tiny", 400);
    let text = |static_seed: &str| {
        format!(
            "graph.source=graphalytics:tiny:subgraph(n=60, seed=7)\nbatch.size=1000\nmemory.cap=64M\n\
             tasks.static.seed={static_seed}\nlog.step=0\nCreateDatabase\nBulkImport\nCloseDatabase\n"
        )
    };
    let run = |name: &str, seed: &str, st: &str| {
        let work = Scratch::ram(name);
        let r = bin(
            name,
            &text(st),
            work.path(),
            &[],
            &[
                ("LPG_DATASETS_DIR", datasets.path().to_str().unwrap()),
                ("LPG_BENCH_SEED", seed),
            ],
        );
        assert!(r.ok, "{}", r.all());
        let d = r.log_lines("graph digest after loading");
        assert_eq!(d.len(), 1, "{}", r.all());
        d[0].split_once("unmeasured): ").unwrap().1.to_owned()
    };
    let a = run("sg-a", "0x11", "0xabc");
    let b = run("sg-b", "0x22", "0xabc");
    assert_eq!(a, b);
    assert!(a.contains("nodes=60"), "{a}");
    let c = run("sg-c", "0x11", "0xabd");
    assert_ne!(a, c, "another static seed samples another subgraph");
}

/// Entries 107 and 112–117 run as `Algorithm` tasks (no configuration
/// record for function routines); a map literal is a task parameter.
#[test]
fn function_entries_run_as_algorithm_tasks() {
    let work = Scratch::ram("b207-functions");
    // The forms gen_algs.py writes (first_src, first_dst): the least
    // source of a T0 edge and its least neighbour, the sort keys projected
    // inside a quoted `gql:` value.
    let src = |r: &str| {
        format!("\"gql:MATCH (a:N)-[:T0]->(:N) RETURN {r}, a.id AS k ORDER BY k LIMIT 1\"")
    };
    let dst = |r: &str| {
        format!(
            "\"gql:MATCH (a:N)-[:T0]->(b:N) RETURN {r}, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1\""
        )
    };
    let n1 = format!("node1={}", src("a"));
    let n2 = format!("node2={}", dst("b"));
    let v1 = format!("vector1={}", src("a.v"));
    let v2 = format!("vector2={}", dst("b.v"));
    let mut text = support::synthetic(300, 1_200)
        + "CreateDatabase\nBulkImport\n\
           { \"set-v\" GqlWrite(gql=MATCH (n:N) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1003 * 1003) / 1003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1003 * 1003) / 1003.0e0], n.community = n.id - n.id / 3 * 3) }\n";
    for r in [
        "cosine",
        "pearson",
        "euclidean",
        "euclideanDistance",
        "jaccard",
        "overlap",
    ] {
        text.push_str(&format!(
            "{{ \"f107-{r}\" Algorithm(107, routine=gds.similarity.{r}, {v1}, {v2}) }}\n"
        ));
    }
    for e in [112, 113, 114, 115, 117] {
        text.push_str(&format!(
            "{{ \"f{e}\" Algorithm({e}, {n1}, {n2}, config={{relationshipQuery: 'T0'}}) }}\n"
        ));
    }
    text.push_str(&format!(
        "{{ \"f116\" Algorithm(116, {n1}, {n2}, communityProperty=community) }}\n"
    ));
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let all = b.run_data().points().task_stats();
    let set = all.iter().find(|s| s.name == "set-v").unwrap();
    assert_eq!(set.outcome, Outcome::Ok);
    assert!(
        set.records >= 600,
        "GqlWrite records the properties set: {}",
        set.records
    );
    let names: Vec<String> = [
        "cosine",
        "pearson",
        "euclidean",
        "euclideanDistance",
        "jaccard",
        "overlap",
    ]
    .iter()
    .map(|r| format!("f107-{r}"))
    .chain(
        [112, 113, 114, 115, 116, 117]
            .iter()
            .map(|e| format!("f{e}")),
    )
    .collect();
    for n in &names {
        let s = all
            .iter()
            .find(|s| &s.name == n)
            .unwrap_or_else(|| panic!("{n}"));
        assert_eq!(s.outcome, Outcome::Ok, "{n}: {:?}", s.outcome);
        assert_eq!(s.records, 1, "{n}: a function returns one row");
    }
}

/// `UpdateProps` writes every property type lpg stores.
#[test]
fn update_props_writes_every_type() {
    let work = Scratch::ram("b207-update");
    let mut text = support::synthetic(200, 0)
        + "tx.size=50\nsource.forever=true\nCreateDatabase\nBulkImport\n";
    let types = [
        "bool",
        "int",
        "float",
        "string",
        "bytes",
        "date",
        "local_time",
        "local_datetime",
        "zoned_time",
        "zoned_datetime",
        "year_to_month",
        "day_to_second",
        "point",
        "list_int",
        "list_string",
    ];
    for t in types {
        text.push_str(&format!("UpdateProps(prop=p_{t}, type={t}, len=3)\n"));
    }
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let all = b.run_data().points().task_stats();
    for t in types {
        let s = all
            .iter()
            .find(|s| s.name.starts_with(&format!("UpdateProps(prop=p_{t},")))
            .unwrap_or_else(|| panic!("{t}"));
        assert_eq!(s.outcome, Outcome::Ok, "{t}: {:?}", s.outcome);
        assert!(s.records > 0, "{t}");
    }
}

/// Regression (rmp #207 FINDING): every `GqlWrite(gql=…)` statement of
/// the shipped algorithm files binds and runs; the `set-*` statements
/// used `MOD(a, b)`, which lpg refuses (42001, feature GF01 not
/// supported; `%` is not GQL syntax either), and decimal literals such as
/// `1000.0` (42001, GL04 not supported). They now compute the remainder as
/// `a - a / b * b` (integer division truncates) and write approximate
/// literals in scientific notation (`1000.0e0`).
#[test]
fn every_shipped_gql_write_statement_runs() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("algs");
    let mut stmts = std::collections::BTreeSet::new();
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.extension().is_none_or(|x| x != "alg") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            let mut rest = text.as_str();
            while let Some(i) = rest.find("GqlWrite(gql=") {
                let body = &rest[i + "GqlWrite(gql=".len()..];
                let mut depth = 1usize;
                let mut end = 0;
                for (j, c) in body.char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = j;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                stmts.insert(body[..end].to_owned());
                rest = &body[end..];
            }
        }
    }
    assert!(stmts.len() >= 5, "{stmts:?}");
    let work = Scratch::ram("b207-gqlwrite");
    let mut text = support::synthetic(10, 0) + "CreateDatabase\n";
    for s in &stmts {
        text.push_str(&format!("GqlWrite(gql={s})\n"));
    }
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let failed: Vec<String> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.outcome != Outcome::Ok)
        .map(|s| format!("{}: {:?}", s.name, s.outcome))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Regression (rmp #207 FINDING): every `gql:` task parameter and
/// `tasks.sample.*` query of the shipped algorithm files binds and runs;
/// they sorted by a column they did not project (`RETURN a ORDER BY
/// a.id`), which lpg refuses (42001, GQ14); they now project the key in
/// a quoted `"gql:…"` value.
#[test]
fn every_shipped_gql_parameter_runs() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("algs/algorithms");
    let mut stmts = std::collections::BTreeSet::new();
    for e in std::fs::read_dir(&root).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "alg") {
            continue;
        }
        for line in std::fs::read_to_string(&p).unwrap().lines() {
            if let Some((_, q)) = line
                .split_once('=')
                .filter(|(k, _)| k.starts_with("tasks.sample."))
            {
                stmts.insert(q.trim().to_owned());
            }
            let mut rest = line;
            while let Some(i) = rest.find("gql:") {
                let quoted = rest[..i].ends_with('"');
                let body = &rest[i + 4..];
                let end = if quoted {
                    body.find('"').unwrap_or(body.len())
                } else {
                    // Up to the next top-level `,` or the closing `)`.
                    let (mut depth, mut end) = (0i32, body.len());
                    for (j, c) in body.char_indices() {
                        match c {
                            '(' | '{' | '[' => depth += 1,
                            ')' | '}' | ']' if depth == 0 => {
                                end = j;
                                break;
                            }
                            ')' | '}' | ']' => depth -= 1,
                            ',' if depth == 0 => {
                                end = j;
                                break;
                            }
                            _ => {}
                        }
                    }
                    end
                };
                stmts.insert(body[..end].trim().to_owned());
                rest = &body[end..];
            }
        }
    }
    assert!(stmts.len() >= 10, "{stmts:#?}");
    let work = Scratch::ram("b207-gqlparams");
    let mut text = support::synthetic(50, 100) + "CreateDatabase\nBulkImport\n";
    for s in &stmts {
        text.push_str(&format!("GqlWrite(gql={s})\n"));
    }
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let failed: Vec<String> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.outcome != Outcome::Ok)
        .map(|s| format!("{}: {:?}", s.name, s.outcome))
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// rmp #129 FINDING: `GraphalyticsKernel` on a prefix sample whose size is
/// a by-round property prepares each round's sample anew, so that its
/// result is checked against that round's vertices and its result check
/// has one key per size. Before the fix the kernel kept the first round's
/// vertex map and failed in the second round with "no vertex has element".
/// Reads the prepared quick-tier graph `example-directed` (10 vertices).
#[test]
fn graphalytics_kernel_follows_a_by_round_prefix_size() {
    let work = Scratch::ram("b207-prefix-rounds");
    let text = "print.props=false\nlog.step=0\n\
        graph.source=graphalytics:example-directed:prefix(n=gsize)\ngsize=n:4:8\n\
        batch.size=1000\nmemory.cap=64M\n\
        { \"Size\"\n ResetSystemErase\n CreateDatabase\n BulkImport\n\
          { \"BFS\" GraphalyticsKernel(bfs) } : 2\n\
          { \"WCC\" GraphalyticsKernel(wcc) } : 2\n\
          CloseDatabase\n NewRound\n} : 2\n";
    let r = bin("b207-prefix-rounds", text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let keys: std::collections::BTreeSet<String> = r
        .lines
        .iter()
        .filter(|l| l["type"] == "check")
        .filter_map(|l| l["key"].as_str())
        .filter(|k| k.starts_with("graphalytics:"))
        .map(str::to_owned)
        .collect();
    let want: std::collections::BTreeSet<String> = ["4", "8"]
        .iter()
        .flat_map(|n| {
            ["bfs", "wcc"]
                .map(|k| format!("graphalytics:graphalytics:example-directed:prefix(n={n}):{k}"))
        })
        .collect();
    assert_eq!(keys, want, "{}", r.all());
}
