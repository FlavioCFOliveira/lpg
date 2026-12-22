//! Batch K (rmp #317, #318): the profile section of `compare --profile`
//! and its missing-tool refusal, and the measured exit tails of framework
//! threads joined in a section of the joining thread's clock.

use std::process::Command;

use lpg_bench::Benchmark;
use lpg_bench::competition::{ProfileReport, SideProfile};
use serde_json::{Value, json};

use crate::support::{self, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

fn fw_of(b: &Benchmark, name: &str) -> Vec<lpg_bench::probes::FrameworkWork> {
    stats_of(b, name)
        .iter()
        .map(|s| *s.resources.framework.as_ref().unwrap())
        .collect()
}

/// rmp #318: a framework thread joined in a section of the joining
/// thread's clock (a background task's thread, a clone of a block started
/// by a clone) has its CPU after its last section, until its last reading,
/// measured and in `fwkCPU` (`exit_tail_ns`, part of `cpu_ns`); a block of
/// the main thread, whose joining section reads the process's clock from
/// the last clone's end and so holds the clones' tails, adds none (no
/// double count).
#[test]
fn exit_tails_are_in_fwk_cpu_where_no_section_holds_them() {
    let text = format!(
        "{P}{{ \"K\" {{ \"C\" Count }} : * : 20000/sec & Wait(0.0005s) }} : 5\n\
         [ \"O\" [ \"I\" Count ] : 2 ] : 2\n[ \"T\" Count ] : 2\nRepSumByName\n"
    );
    let (b, _, _) = support::run(&text, 1);
    let checked = |name: &str, exits: u64| {
        let fs = fw_of(&b, name);
        let names: std::collections::BTreeSet<String> = b
            .run_data()
            .points()
            .task_stats()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(!fs.is_empty(), "{name} not in {names:?}");
        for f in fs {
            assert_eq!(f.thread_exits, exits, "{name}: {f:?}");
            assert!(f.exit_tail_ns > 0, "{name}: no tail measured: {f:?}");
            assert!(
                f.exit_tail_ns <= f.cpu_ns,
                "{name}: tail outside fwkCPU: {f:?}"
            );
        }
    };
    // The sequence of five background tasks.
    checked("K_5", 5);
    checked("I_2_Par", 2);
    // The outer row holds its two inner blocks' tails.
    checked("O_2_Par", 4);
    for f in fw_of(&b, "T_2_Par") {
        assert_eq!(f.exit_tail_ns, 0, "process-clock joining section: {f:?}");
    }
    // The results file carries the field.
    let work = Scratch::ram("k1-tail");
    let r = support::bin(
        "k1tail",
        &format!("{P}synthetic.nodes=10\n[ \"O\" [ \"I\" Wait(0s) ] : 2 ] : 2\n"),
        work.path(),
        &[],
        &[],
    );
    assert!(r.ok, "{}", r.all());
    let o = r.stats("O_2_Par");
    assert!(!o.is_empty(), "{}", r.all());
    for s in o {
        let t = s["resources"]["framework"]["exit_tail_ns"].as_u64();
        assert!(t.is_some_and(|t| t > 0), "{s}");
    }
}

/// rmp #317: `compare --profile` names a missing profiler before anything
/// runs, and uses no weaker tool; `--profile` takes `cpu` or `heap` only.
#[test]
fn compare_profile_names_a_missing_tool() {
    let empty = Scratch::results("k1-nopath");
    let results = Scratch::results("k1-noprof");
    let alg = results.path().join("p.alg");
    std::fs::write(&alg, format!("{P}Wait(0s)\n")).unwrap();
    for (p, tool) in [("cpu", "perf"), ("heap", "heaptrack")] {
        let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
            .args(["compare", "--baseline", "HEAD"])
            .arg(&alg)
            .args(["--profile", p])
            .env("PATH", empty.path())
            .env("LPG_BENCH_WORK_DIR", results.path().join("work"))
            .env("LPG_BENCH_RESULTS_DIR", results.path())
            .env("LPG_BENCH_SEED", "1")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(
            err.contains(&format!("the tool `{tool}` is not installed"))
                && err.contains("no weaker tool"),
            "{err}"
        );
    }
    let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
        .args(["compare", "--baseline", "HEAD"])
        .arg(&alg)
        .args(["--profile", "io"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

fn side(name: &str, hotspots: Result<Value, String>) -> SideProfile {
    SideProfile {
        name: name.to_owned(),
        dir: format!("/r/{name}-profile"),
        log: format!("/r/{name}-profile.log"),
        hotspots,
        warnings: Vec::new(),
    }
}

/// rmp #317: the profile section puts each named task's top functions of
/// both competitors side by side, rank by rank, in text, Markdown and
/// JSON, with the inline-frame note on every competitor's task entry; a
/// task one side has no sample of, and a side whose profile failed, are
/// stated as such.
#[test]
fn profile_report_puts_competitors_side_by_side() {
    let note = lpg_bench::profile::INLINE_NOTE;
    let b = json!({ "profiler": "cpu", "inline_frames": note, "tasks": [
        { "task": "A", "samples": 200, "self": [["base_f1", 100], ["base_f2", 50]],
          "inclusive": [["main", 200]] },
        { "task": "B", "samples": 10, "self": [["base_g", 10]], "inclusive": [["main", 10]] },
    ]});
    let c = json!({ "profiler": "cpu", "inline_frames": note, "tasks": [
        { "task": "A", "samples": 400, "self": [["cand_f1", 100]], "inclusive": [["main", 400]] },
    ]});
    let p = ProfileReport {
        profiler: "cpu".to_owned(),
        seed: "0x5".to_owned(),
        inline_note: note.to_owned(),
        sides: [side("baseline", Ok(b)), side("candidate", Ok(c))],
    };
    let t = p.text();
    assert!(t.contains(note), "{t}");
    assert!(
        t.contains("Task A: baseline 200 samples; candidate 400 samples"),
        "{t}"
    );
    let rank1 = t
        .lines()
        .find(|l| l.contains("base_f1"))
        .unwrap_or_else(|| panic!("{t}"));
    assert!(
        rank1.contains("50.0 %") && rank1.contains("| ") && rank1.contains("25.0 %  cand_f1"),
        "{rank1}"
    );
    assert!(
        t.contains("Task B: baseline 10 samples; candidate no sample in this task's runs"),
        "{t}"
    );
    let md = p.markdown();
    assert!(
        md.contains("### Task `A`")
            && md.contains("| 1 | 50.0 % | `base_f1` | 25.0 % | `cand_f1` |"),
        "{md}"
    );
    let j = p.json();
    let tasks = j["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        for s in ["baseline", "candidate"] {
            assert_eq!(task[s]["inline_frames"], note, "{task}");
        }
    }
    assert_eq!(tasks[0]["candidate"]["samples"], 400);
    assert!(tasks[1]["candidate"]["unavailable"].is_string());

    // A heap profile with one side unavailable.
    let h = json!({ "profiler": "heap", "tasks": [
        { "task": "A", "allocations": 3, "bytes": 300, "framework_allocations": 1,
          "framework_bytes": 8, "by_bytes": [["site_a", 200]], "by_count": [["site_a", 2]] },
    ]});
    let p = ProfileReport {
        profiler: "heap".to_owned(),
        seed: "0x5".to_owned(),
        inline_note: lpg_bench::profile::HEAP_INLINE_NOTE.to_owned(),
        sides: [
            side("baseline", Ok(h)),
            side("candidate", Err("the profiled process failed".to_owned())),
        ],
    };
    let t = p.text();
    assert!(
        t.contains("candidate: profile unavailable: the profiled process failed (log /r/candidate-profile.log)")
            && t.contains("Task A: baseline 3 allocations, 300 B")
            && t.contains("candidate unavailable: the profiled process failed")
            && t.contains("200 B  site_a"),
        "{t}"
    );
    let j = p.json();
    assert_eq!(
        j["tasks"][0]["candidate"]["inline_frames"],
        lpg_bench::profile::HEAP_INLINE_NOTE
    );
    assert_eq!(
        j["competitors"][1]["unavailable"],
        "the profiled process failed"
    );
}

/// rmp #317: lpg-bench's own warnings of a profiled process are listed;
/// the profiler's messages stay in its log.
#[test]
fn profiled_process_warnings_are_the_harness_ones() {
    let log = "run id: x\nWARNING: Kernel address maps are restricted,\ncheck kptr_restrict.\n\
               WARNING: lpg-bench was built without `-C force-frame-pointers=yes`\nprofile: p\n";
    assert_eq!(
        lpg_bench::compare::harness_warnings(log),
        ["WARNING: lpg-bench was built without `-C force-frame-pointers=yes`"]
    );
}
