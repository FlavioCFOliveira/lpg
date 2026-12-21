//! rmp #281: `history <alg>` names an algorithm the way `run` names its
//! record (the path below `algs/`), whatever path form it is given; a
//! bare file name of several suites is refused with the candidates; a
//! record written before the path naming (bare `alg`, full `alg_path`) is
//! named by its path.

use std::process::Command;

use lpg_bench::history::{self, AlgQuery};
use serde_json::{Value, json};

use crate::support::Scratch;

fn rec(run: &str, alg: &str, alg_path: &str, outcome: &str) -> Value {
    json!({
        "type": "history", "format": 1, "kind": "run", "stat": history::STAT_RUNS,
        "run_id": run, "date": "2026-12-21T00:00:00Z", "commit": "c5",
        "alg": alg, "alg_path": alg_path,
        "alg_hash": history::alg_hash("x"), "properties": {}, "seed": "1",
        "env_key": {"cpu_model": "x"}, "warnings": [], "outcome": outcome,
        "error": "boom",
        "tasks": {"Q": {"failed": 0, "shared": false, "metrics": {
            "time_ns": {"mean": 1.0, "sd": 0.0, "n": 3, "cv_pct": null}}}},
    })
}

/// A history with `engine/commit.alg` records (one written before the
/// path naming), a scratch `commit.alg`, and `load.alg` in two suites.
fn history_dir() -> Scratch {
    let dir = Scratch::results("c5-hist");
    let recs = [
        rec(
            "legacy",
            "commit.alg",
            "algs/engine/commit.alg",
            "completed",
        ),
        rec(
            "e1",
            "engine/commit.alg",
            "algs/engine/commit.alg",
            "completed",
        ),
        rec("scratch", "commit.alg", "/tmp/s/commit.alg", "completed"),
        rec(
            "e2",
            "engine/commit.alg",
            "algs/engine/commit.alg",
            "failed",
        ),
        rec(
            "g",
            "graphalytics/load.alg",
            "algs/graphalytics/load.alg",
            "completed",
        ),
        rec(
            "l",
            "ldbc-snb/load.alg",
            "/x/tools/lpg-bench/algs/ldbc-snb/load.alg",
            "completed",
        ),
        rec(
            "e3",
            "engine/commit.alg",
            "./algs/engine/commit.alg",
            "completed",
        ),
        rec("old", "x157.alg", "", "completed"),
    ];
    history::append(dir.path(), &recs).unwrap();
    dir
}

fn ids(dir: &Scratch, arg: &str) -> Result<(String, Vec<String>), String> {
    history::load_alg(dir.path(), arg)
        .map(|(name, recs)| (name, recs.into_iter().map(|r| r.run_id).collect()))
}

/// Every path form of `algs/engine/commit.alg` selects the same records:
/// every `engine/commit.alg` record, the failed one and the one written
/// before the path naming included, and no other.
#[test]
fn every_path_form_selects_the_suite_records() {
    let dir = history_dir();
    let want = (
        "engine/commit.alg".to_owned(),
        ["legacy", "e1", "e2", "e3"].map(str::to_owned).to_vec(),
    );
    for arg in [
        "algs/engine/commit.alg",
        "./algs/engine/commit.alg",
        "tools/lpg-bench/algs/engine/commit.alg",
        "/data/dev/lpg/tools/lpg-bench/algs/engine/commit.alg",
        "engine/commit.alg",
        "./engine/commit.alg",
    ] {
        assert_eq!(ids(&dir, arg).unwrap(), want, "{arg}");
    }
    // The `history --check` selection: the latest completed record (e3)
    // and the previous comparable one (e1, same text as legacy, later).
    let two = history::load_for_check(dir.path(), Some("algs/engine/commit.alg")).unwrap();
    assert_eq!(
        two.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
        ["e1", "e3"]
    );
    assert_eq!(
        history::load_for_check(dir.path(), Some("engine/commit.alg"))
            .unwrap()
            .iter()
            .map(|r| r.run_id.as_str())
            .collect::<Vec<_>>(),
        ["e1", "e3"]
    );
}

/// A bare file name of records in several directories is refused with
/// the candidates; one with a single candidate selects it; scratch files
/// and names without records keep their own name.
#[test]
fn bare_names_are_resolved_or_refused_with_candidates() {
    let dir = history_dir();
    for (arg, candidates) in [
        ("commit.alg", "commit.alg, engine/commit.alg"),
        ("load.alg", "graphalytics/load.alg, ldbc-snb/load.alg"),
    ] {
        let e = ids(&dir, arg).unwrap_err();
        assert!(e.contains(candidates) && e.contains("algs/"), "{e}");
        let e = history::load_for_check(dir.path(), Some(arg)).unwrap_err();
        assert!(e.contains(candidates), "{e}");
    }
    assert_eq!(
        ids(&dir, "/tmp/s/commit.alg").unwrap(),
        ("commit.alg".to_owned(), vec!["scratch".to_owned()])
    );
    assert_eq!(
        ids(&dir, "graphalytics/load.alg").unwrap().1,
        vec!["g".to_owned()]
    );
    assert_eq!(
        ids(&dir, "algs/ldbc-snb/load.alg").unwrap().1,
        vec!["l".to_owned()]
    );
    assert_eq!(ids(&dir, "x157.alg").unwrap().1, vec!["old".to_owned()]);
    assert_eq!(
        ids(&dir, "algs/engine/none.alg").unwrap(),
        ("engine/none.alg".to_owned(), Vec::new())
    );
    assert_eq!(
        ids(&dir, "none.alg").unwrap(),
        ("none.alg".to_owned(), Vec::new())
    );
    // A name is matched by whole path components only.
    let q = AlgQuery::new("mit.alg");
    assert!(!q.may_be("engine/commit.alg") && !q.may_be("commit.alg"));
    assert!(AlgQuery::new("commit.alg").may_be("engine/commit.alg"));
}

/// The binary: `history algs/engine/commit.alg` and `history
/// engine/commit.alg` print the same trend of the four records; `history
/// commit.alg` fails with the candidates.
#[test]
fn history_command_accepts_paths_and_refuses_ambiguous_names() {
    let dir = history_dir();
    let run = |arg: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
            .args(["history", arg])
            .env("LPG_BENCH_RESULTS_DIR", dir.path())
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, a, err) = run("algs/engine/commit.alg");
    assert_eq!(code, Some(0), "{a}{err}");
    assert!(
        a.contains("history of engine/commit.alg: 3 records") && a.contains("failed"),
        "{a}"
    );
    assert_eq!(run("engine/commit.alg").1, a);
    let (code, out, err) = run("commit.alg");
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(err.contains("commit.alg, engine/commit.alg"), "{err}");
}
