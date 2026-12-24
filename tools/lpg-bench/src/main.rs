//! `lpg-bench run <file.alg> [--set key=value]… [--profile cpu|heap]`
//! (TS-30 Benchmark framework, Commands; rmp #114, #117);
//! `lpg-bench compare --baseline <rev|path> [--candidate <rev|path>]
//! <file.alg> [--iterations N] [--set k=v]… [--baseline-set k=v]…
//! [--candidate-set k=v]… [--cold] [--profile cpu|heap]` (rmp #121,
//! #317);
//! `lpg-bench history <alg> [--task T] [--metric M]` and
//! `lpg-bench history --check [<alg>]` (rmp #123);
//! `lpg-bench external run|report …`, the comparison with other databases
//! (rmp #516; `external`), which `.config/compare3.sh` prepares and starts.
//!
//! Every completed or failed `run` and `compare` appends its summary to
//! `LPG_BENCH_RESULTS_DIR/history.jsonl`; a competitor process of a
//! comparison does not (the comparison appends one record per competitor).
//!
//! Variables: `LPG_BENCH_WORK_DIR` (required: the run's database files),
//! `LPG_BENCH_RESULTS_DIR` (default `~/.cache/lpg/bench`, never under the
//! repository), `LPG_BENCH_SEED` (default: drawn from the operating
//! system, printed in hexadecimal), `LPG_DATASETS_DIR`, and for `compare`
//! `LPG_BENCH_SCRATCH_DIR` (worktrees and harness copies; default
//! `$TMPDIR/lpg-bench`, deleted after the run).
//!
//! Exit status: 0 when the command completed, 1 when it failed (a wrong
//! result, a missing input, a missing tool, a failed build), 2 on a usage
//! error. No benchmark figure changes the exit status: no result is a
//! gate (TS-30 Principle).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lpg_bench::profile::{Profiler, Samplers};
use lpg_bench::run::RunOptions;
use lpg_bench::task::Registry;
use lpg_bench::{Benchmark, seeds};
use serde_json::json;

const USAGE: &str = "usage:\n  lpg-bench run <file.alg> [--set key=value]... [--profile cpu|heap] [--trace io] [--check]\n  \
     lpg-bench compare --baseline <rev|path> [--candidate <rev|path>] <file.alg> [--iterations N] \
     [--set key=value]... [--baseline-set key=value]... [--candidate-set key=value]... [--cold] \
     [--profile cpu|heap]\n  \
     lpg-bench history <alg> [--task T] [--metric M]\n  lpg-bench history --check [<alg>]\n  \
     lpg-bench external run|report ... (with .config/compare3.sh)";

/// Set in the child process a profiler runs, so that it does not profile
/// itself again; its value is the profiler.
const PROFILED: &str = "LPG_BENCH_PROFILED";

/// The run id the child of a profiled run reuses.
const RUN_ID: &str = "LPG_BENCH_RUN_ID";

struct Args {
    file: PathBuf,
    sets: Vec<(String, String)>,
    profile: Option<Profiler>,
    /// The arguments without `--profile`, for the profiled child.
    child_args: Vec<String>,
    /// `--check`: parse and resolve the file without running it.
    check: bool,
}

/// `key=value` of `--set` and its variants.
fn key_value(opt: &str, kv: Option<&String>) -> Result<(String, String), String> {
    let kv = kv.ok_or_else(|| format!("{opt} needs key=value"))?;
    let (k, v) = kv
        .split_once('=')
        .ok_or_else(|| format!("{opt} needs key=value, got {kv:?}"))?;
    if k.trim().is_empty() {
        return Err(format!("{opt} needs a property name, got {kv:?}"));
    }
    Ok((k.trim().to_owned(), v.trim().to_owned()))
}

fn parse_compare(args: &[String]) -> Result<lpg_bench::compare::CompareArgs, String> {
    let mut a = lpg_bench::compare::CompareArgs::default();
    let mut baseline = None;
    let mut file = None;
    let mut it = args.iter();
    while let Some(o) = it.next() {
        match o.as_str() {
            "--baseline" => {
                baseline = Some(it.next().ok_or("--baseline needs <rev|path>")?.clone())
            }
            "--candidate" => {
                a.candidate = Some(it.next().ok_or("--candidate needs <rev|path>")?.clone());
            }
            "--iterations" => {
                let n = it.next().ok_or("--iterations needs N")?;
                a.iterations = Some(n.parse().map_err(|e| format!("--iterations {n:?}: {e}"))?);
            }
            "--set" => a.sets.push(key_value(o, it.next())?),
            "--baseline-set" => a.baseline_sets.push(key_value(o, it.next())?),
            "--candidate-set" => a.candidate_sets.push(key_value(o, it.next())?),
            "--cold" => a.cold = true,
            "--profile" => {
                let p = it.next().ok_or("--profile needs cpu or heap")?;
                if a.profile.is_some() {
                    return Err("one --profile per comparison".to_owned());
                }
                a.profile = Some(Profiler::parse(p)?);
            }
            x if x.starts_with("--") => return Err(format!("unknown option {x:?}\n{USAGE}")),
            f => {
                if file.is_some() {
                    return Err(format!("one algorithm file only\n{USAGE}"));
                }
                file = Some(PathBuf::from(f));
            }
        }
    }
    a.baseline = baseline.ok_or_else(|| format!("compare needs --baseline\n{USAGE}"))?;
    a.file = file.ok_or_else(|| format!("no algorithm file\n{USAGE}"))?;
    Ok(a)
}

struct HistoryArgs {
    alg: Option<String>,
    task: Option<String>,
    metric: lpg_bench::competition::Metric,
    check: bool,
}

fn parse_history(args: &[String]) -> Result<HistoryArgs, String> {
    let mut h = HistoryArgs {
        alg: None,
        task: None,
        metric: lpg_bench::competition::Metric::Time,
        check: false,
    };
    let mut it = args.iter();
    while let Some(o) = it.next() {
        match o.as_str() {
            "--task" => h.task = Some(it.next().ok_or("--task needs T")?.clone()),
            "--metric" => {
                let m = it.next().ok_or("--metric needs M")?;
                h.metric = lpg_bench::competition::Metric::parse(m).ok_or_else(|| {
                    format!(
                        "unknown metric {m:?}; metrics: {}",
                        lpg_bench::competition::Metric::ALL
                            .iter()
                            .chain(lpg_bench::competition::Metric::DIAGNOSIS.iter())
                            .map(|m| m.name())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            }
            "--check" => h.check = true,
            x if x.starts_with("--") => return Err(format!("unknown option {x:?}\n{USAGE}")),
            a => {
                if h.alg.is_some() {
                    return Err(format!("one algorithm only\n{USAGE}"));
                }
                // Resolved against the records' names (rmp #281).
                h.alg = Some(a.to_owned());
            }
        }
    }
    if !h.check && h.alg.is_none() {
        return Err(format!("history needs <alg> or --check\n{USAGE}"));
    }
    if h.check && (h.task.is_some() || h.metric != lpg_bench::competition::Metric::Time) {
        return Err(format!("--check takes no --task or --metric\n{USAGE}"));
    }
    Ok(h)
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("run") => {}
        Some(c) => return Err(format!("unknown command {c:?}\n{USAGE}")),
        None => return Err(USAGE.to_owned()),
    }
    let mut file = None;
    let mut sets = Vec::new();
    let mut profile = None;
    let mut check = false;
    let mut child_args = vec!["run".to_owned()];
    while let Some(a) = it.next() {
        match a.as_str() {
            "--set" => {
                let kv = it.next();
                sets.push(key_value("--set", kv)?);
                child_args.push("--set".to_owned());
                child_args.push(kv.cloned().unwrap_or_default());
            }
            "--profile" => {
                let p = it.next().ok_or("--profile needs cpu or heap")?;
                if profile.is_some() {
                    return Err("one of --profile and --trace per run".to_owned());
                }
                profile = Some(Profiler::parse(p)?);
            }
            "--trace" => {
                // rmp #192: a strace syscall table per process iteration.
                let t = it.next().ok_or("--trace needs io")?;
                if t != "io" {
                    return Err(format!("--trace takes `io`, not {t:?}"));
                }
                if profile.is_some() {
                    return Err("one of --profile and --trace per run".to_owned());
                }
                profile = Some(Profiler::Io);
            }
            "--check" => check = true,
            o if o.starts_with("--") => return Err(format!("unknown option {o:?}\n{USAGE}")),
            f => {
                if file.is_some() {
                    return Err(format!("one algorithm file only\n{USAGE}"));
                }
                file = Some(PathBuf::from(f));
                child_args.push(f.to_owned());
            }
        }
    }
    Ok(Args {
        file: file.ok_or_else(|| format!("no algorithm file\n{USAGE}"))?,
        sets,
        profile,
        child_args,
        check,
    })
}

/// `run --check`: parses the file, resolves its tasks and sends its GQL
/// through lpg's `EXPLAIN` without running it (`lpg_bench::check`); exit 1
/// when it has a problem.
fn check_main(args: &Args) -> Result<(), (u8, String)> {
    let r = lpg_bench::check::check_file(&args.file, &args.sets, &Registry::builtin())
        .map_err(|e| (1, e))?;
    let tasks: Vec<&str> = r.tasks.iter().map(String::as_str).collect();
    for n in &r.not_checkable {
        println!("{}: not checkable: {n}", args.file.display());
    }
    if r.ok() {
        println!(
            "ok: {}: tasks {}; {} statements checked by lpg, {} not checkable",
            args.file.display(),
            tasks.join(", "),
            r.checked,
            r.not_checkable.len()
        );
        return Ok(());
    }
    for p in &r.problems {
        println!("{}: {p}", args.file.display());
    }
    if !r.unknown.is_empty() {
        let unknown: Vec<&str> = r.unknown.iter().map(String::as_str).collect();
        println!(
            "{}: unknown tasks: {}",
            args.file.display(),
            unknown.join(", ")
        );
    }
    Err((
        1,
        format!("{}: {} problems", args.file.display(), r.problems.len()),
    ))
}

/// `LPG_BENCH_RESULTS_DIR`, else `~/.cache/lpg/bench`; refused under the
/// repository.
fn results_root() -> Result<PathBuf, String> {
    let dir = std::env::var_os("LPG_BENCH_RESULTS_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/lpg/bench")))
        .ok_or("LPG_BENCH_RESULTS_DIR or HOME must be set")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let resolved = std::fs::canonicalize(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if let Ok(repo) = std::fs::canonicalize(repo)
        && resolved.starts_with(&repo)
    {
        return Err(format!(
            "LPG_BENCH_RESULTS_DIR {} is under the repository {}: raw results never go there",
            dir.display(),
            repo.display()
        ));
    }
    Ok(resolved)
}

/// The run id and the results directory of a run (rmp #310): the child
/// of a profiled run reuses its parent's (`LPG_BENCH_RUN_ID`), whose
/// directory exists; any other run creates its directory exclusively, the
/// id of [`run_id`] or, when another run took it (two runs of one file and
/// seed started in the same second), that id with the first free suffix
/// `-2`, `-3`, ..., so that no two runs share a directory.
fn claim_run_dir(root: &Path, file: &Path, seed: u64) -> Result<(String, PathBuf), String> {
    if let Ok(id) = std::env::var(RUN_ID)
        && !id.is_empty()
    {
        let dir = root.join(&id);
        return Ok((id, dir));
    }
    let id = lpg_bench::results::claim_dirs(&[root], &run_id(file, seed))
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let dir = root.join(&id);
    Ok((id, dir))
}

/// `<UTC second>-<file stem>-<seed>`.
fn run_id(file: &Path, seed: u64) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let stem = file
        .file_stem()
        .map_or_else(|| "alg".to_owned(), |s| s.to_string_lossy().into_owned());
    format!(
        "{}-{stem}-{}",
        lpg_bench::results::utc_stamp(secs),
        seeds::format_seed(seed)
    )
}

/// Runs this binary again under `profiler`, then post-processes its
/// output.
fn profiled(
    profiler: Profiler,
    args: &Args,
    dir: &Path,
    id: &str,
    seed: u64,
) -> Result<(), String> {
    for t in profiler.tools() {
        lpg_bench::profile::require(t)?;
    }
    if profiler == Profiler::Cpu && !lpg_bench::profile::frame_pointers() {
        println!(
            "WARNING: lpg-bench was built without `-C force-frame-pointers=yes` (RUSTFLAGS \
             overrode tools/lpg-bench/.cargo/config.toml?); `perf record --call-graph fp` cannot \
             unwind through lpg's frames: callers will be missing"
        );
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("the current executable: {e}"))?;
    let status = profiler
        .command(dir, &exe, &args.child_args)
        .env(PROFILED, format!("{profiler:?}"))
        .env(RUN_ID, id)
        .env("LPG_BENCH_SEED", seeds::format_seed(seed))
        .status()
        .map_err(|e| format!("start the profiler: {e}"))?;
    if !status.success() {
        return Err(format!("the profiled run failed: {status}"));
    }
    for f in profiler.post_process(dir)? {
        println!("profile: {}", f.display());
    }
    // The hot spots per task and the opportunity list with each task's top
    // functions or allocation sites (rmp #193).
    match profiler {
        Profiler::Cpu | Profiler::Heap => {
            print!(
                "{}",
                lpg_bench::attrib::hot::post_process(dir, profiler == Profiler::Heap)?
            );
        }
        Profiler::Io => println!("{}", lpg_bench::profile::trace_header()),
    }
    Ok(())
}

/// Appends `record`, the history record of a run (rmp #123), unless the
/// run is a competitor process of a comparison.
fn append_run_history(
    root: &Path,
    record: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<(), String> {
    if std::env::var_os(lpg_bench::compare::COMPETITOR_ENV).is_some() {
        return Ok(());
    }
    let mut rec = record()?;
    // rmp #324: the binary that measured the record.
    rec["binary_sha256"] = match lpg_bench::history::binary_sha256(root) {
        Ok(s) => serde_json::json!(s),
        Err(e) => serde_json::json!({ "unavailable": e }),
    };
    let h = lpg_bench::history::append(root, &[rec])?;
    println!("history: {}", h.display());
    Ok(())
}

fn compare_main(argv: &[String]) -> Result<(), (u8, String)> {
    let args = parse_compare(argv).map_err(|e| (2, e))?;
    let fail = |e: String| (1u8, e);
    let root = results_root().map_err(fail)?;
    match lpg_bench::compare::compare(&args, &root) {
        Ok(outcome) => {
            let records = lpg_bench::history::compare_records(&outcome);
            let h = lpg_bench::history::append(&root, &records).map_err(fail)?;
            println!("report: {}", outcome.dir.join("compare.txt").display());
            println!("history: {}", h.display());
            Ok(())
        }
        Err(e) => {
            let text = std::fs::read_to_string(&args.file).unwrap_or_default();
            let record = lpg_bench::history::failed_compare_record(
                &args.file.display().to_string(),
                &text,
                &e,
            );
            let h = lpg_bench::history::append(&root, &[record]).map_err(fail)?;
            println!("history: {}", h.display());
            Err(fail(e))
        }
    }
}

/// `tools/lpg-bench/known-changes.tsv` of the harness source tree.
fn known_changes() -> Result<Vec<lpg_bench::history::KnownChange>, String> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("known-changes.tsv");
    match std::fs::read_to_string(&p) {
        Ok(t) => {
            lpg_bench::history::parse_known_changes(&t).map_err(|e| format!("{}: {e}", p.display()))
        }
        Err(e) => {
            println!(
                "known changes: {} unreadable ({e}); no annotations",
                p.display()
            );
            Ok(Vec::new())
        }
    }
}

fn history_main(argv: &[String]) -> Result<(), (u8, String)> {
    let args = parse_history(argv).map_err(|e| (2, e))?;
    let fail = |e: String| (1u8, e);
    let root = results_root().map_err(fail)?;
    // Only the records the command reads (rmp #267): `--check` the two it
    // compares, the trend the algorithm's records.
    if args.check {
        let records =
            lpg_bench::history::load_for_check(&root, args.alg.as_deref()).map_err(fail)?;
        // The records are of the resolved algorithm only (rmp #281).
        let alg = args
            .alg
            .as_ref()
            .and(records.last().map(|r| r.alg.as_str()));
        print!("{}", lpg_bench::history::check(&records, alg));
        return Ok(());
    }
    let (alg, records) =
        lpg_bench::history::load_alg(&root, args.alg.as_deref().unwrap_or_default())
            .map_err(fail)?;
    let known = known_changes().map_err(fail)?;
    let t = lpg_bench::history::trend(&records, &alg, args.task.as_deref(), args.metric);
    print!("{}", lpg_bench::history::trend_text(&t, &alg, &known));
    let page = root.join(format!(
        "history-{}-{}.html",
        alg.trim_end_matches(".alg").replace('/', "-"),
        args.metric.name()
    ));
    std::fs::write(&page, lpg_bench::history::html(&t, &alg, &known))
        .map_err(|e| fail(format!("write {}: {e}", page.display())))?;
    println!("page: {}", page.display());
    Ok(())
}

fn real_main() -> Result<(), (u8, String)> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        Some(lpg_bench::tasks::maint::RECOVER_CHILD) => {
            // The writer `Recover` kills (rmp #119); never returns on success.
            return lpg_bench::tasks::maint::recover_child(&argv[1..]).map_err(|e| (1, e));
        }
        Some("compare") => return compare_main(&argv[1..]),
        Some("history") => return history_main(&argv[1..]),
        Some("external") => {
            let root = results_root().map_err(|e| (1, e))?;
            return lpg_bench::external::main(&argv[1..], &root);
        }
        _ => {}
    }
    let args = parse_args(&argv).map_err(|e| (2, e))?;
    if args.check {
        return check_main(&args);
    }
    let fail = |e: String| (1u8, e);
    let work_dir = std::env::var_os("LPG_BENCH_WORK_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or((
            1,
            "LPG_BENCH_WORK_DIR is not set: it names the directory of the run's database files \
             (persistent storage for I/O and durability figures)"
                .to_owned(),
        ))?;
    std::fs::create_dir_all(&work_dir).map_err(|e| {
        fail(format!(
            "create LPG_BENCH_WORK_DIR {}: {e}",
            work_dir.display()
        ))
    })?;
    let seed = seeds::root_seed().map_err(fail)?;
    let root = results_root().map_err(fail)?;
    let (id, dir) = claim_run_dir(&root, &args.file, seed).map_err(fail)?;
    println!("LPG_BENCH_SEED={}", seeds::format_seed(seed));
    println!("run id: {id}; results: {}", dir.display());
    if let Some(p) = args.profile
        && std::env::var_os(PROFILED).is_none()
    {
        return profiled(p, &args, &dir, &id, seed).map_err(fail);
    }
    let text = std::fs::read_to_string(&args.file)
        .map_err(|e| fail(format!("read {}: {e}", args.file.display())))?;
    let base_dir = args
        .file
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let opts = RunOptions {
        seed,
        work_dir: Some(work_dir),
        base_dir,
        datasets_dir: lpg_bench::feeds::datasets_dir(),
        quiet: false,
        // The run's records stay in its results directory, out of RAM
        // (rmp #124 FINDING), in an unlinked file.
        spool_dir: Some(dir.clone()),
    };
    let mut bench = Benchmark::from_text(&text, &args.sets, &Registry::builtin(), opts)
        .map_err(|e| fail(format!("{}: {e}", args.file.display())))?;
    let run = bench.run_data();
    println!("{}", run.environment().text());
    println!("{}", run.calibration().text());
    let samplers = match run.config().get_str("samplers") {
        Some(list) => Some(Samplers::start(list, &dir).map_err(fail)?),
        None => None,
    };
    let header = {
        let run = bench.run_data();
        // The scale is recorded even when the file leaves it at its
        // default, so that dev and full runs never share a history chart
        // (rmp #211).
        let mut properties = run.config().resolved();
        properties
            .entry(lpg_bench::feeds::scale::PROPERTY.to_owned())
            .or_insert_with(|| {
                lpg_bench::feeds::scale::of(&run.config())
                    .map_or_else(|e| e, |s| s.name().to_owned())
            });
        json!({
            "type": "run",
            "run_id": id,
            "alg_path": args.file.display().to_string(),
            "alg_text": text,
            "properties": properties,
            "seed": seeds::format_seed(seed),
            "environment": run.environment().json(),
            "calibration": run.calibration().json(),
            "hardware_counters": match run.probes().hw_status() {
                Ok(()) => json!("open"),
                Err(e) => json!({ "unavailable": e }),
            },
            "thread_creations": match run.probes().spawns_status() {
                Ok(()) => json!("open"),
                Err(e) => json!({ "unavailable": e }),
            },
            "profiled": std::env::var(PROFILED).ok(),
            // The unavailability reasons stated once for every task run
            // (rmp #264; `lpg_bench::results`, Compact task runs).
            "reasons": lpg_bench::results::reasons_json(run),
        })
    };
    let result = bench.execute();
    if let Some(s) = samplers {
        s.stop();
    }
    let run = bench.run_data();
    match result {
        Ok(records) => {
            let end = json!({ "type": "end", "outcome": "completed", "records": records,
                "framework_between_runs": run.framework_runs().json() });
            // The history record from the results collected while the file
            // was written: the file is not read again (rmp #264).
            let (path, results) =
                lpg_bench::results::write_collecting(&dir, run, &header, &end).map_err(fail)?;
            println!("results: {}", path.display());
            append_run_history(&root, || Ok(lpg_bench::history::run_record_of(&results)))
                .map_err(fail)
        }
        Err(e) => {
            // Wrong results void the figures (Reporting honesty, rule 5):
            // the results file keeps the header and the failure only.
            let end = json!({ "type": "end", "outcome": "failed", "error": e.to_string() });
            std::fs::create_dir_all(&dir)
                .map_err(|x| fail(format!("create {}: {x}", dir.display())))?;
            let path = dir.join("results.jsonl");
            let text = format!("{header}\n{end}\n");
            std::fs::write(&path, text)
                .map_err(|x| fail(format!("write {}: {x}", path.display())))?;
            append_run_history(&root, || lpg_bench::history::run_record(&[header, end]))
                .map_err(fail)?;
            Err(fail(format!("{e} (results: {})", path.display())))
        }
    }
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            eprintln!("lpg-bench: {msg}");
            ExitCode::from(code)
        }
    }
}
