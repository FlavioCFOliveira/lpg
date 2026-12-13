//! `lpg-bench run <file.alg> [--set key=value]… [--profile cpu|heap]`
//! (TS-30 Benchmark framework, Commands; rmp #114, #117).
//!
//! Variables: `LPG_BENCH_WORK_DIR` (required: the run's database files),
//! `LPG_BENCH_RESULTS_DIR` (default `~/.cache/lpg/bench`, never under the
//! repository), `LPG_BENCH_SEED` (default: drawn from the operating
//! system, printed in hexadecimal), `LPG_DATASETS_DIR`.
//!
//! Exit status: 0 when the run completed, 1 when it failed (a wrong result,
//! a missing input, a missing tool), 2 on a usage error.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lpg_bench::profile::{Profiler, Samplers};
use lpg_bench::run::RunOptions;
use lpg_bench::task::Registry;
use lpg_bench::{Benchmark, seeds};
use serde_json::json;

const USAGE: &str = "usage: lpg-bench run <file.alg> [--set key=value]... [--profile cpu|heap]";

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
    let mut child_args = vec!["run".to_owned()];
    while let Some(a) = it.next() {
        match a.as_str() {
            "--set" => {
                let kv = it.next().ok_or("--set needs key=value")?;
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("--set needs key=value, got {kv:?}"))?;
                if k.trim().is_empty() {
                    return Err(format!("--set needs a property name, got {kv:?}"));
                }
                sets.push((k.trim().to_owned(), v.trim().to_owned()));
                child_args.push("--set".to_owned());
                child_args.push(kv.clone());
            }
            "--profile" => {
                let p = it.next().ok_or("--profile needs cpu or heap")?;
                profile = Some(Profiler::parse(p)?);
            }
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
    })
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

/// The UTC date and time of `secs` since the epoch, `YYYYMMDDTHHMMSSZ`
/// (Howard Hinnant's `civil_from_days`).
fn utc_stamp(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn run_id(file: &Path, seed: u64) -> String {
    if let Ok(id) = std::env::var(RUN_ID)
        && !id.is_empty()
    {
        return id;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let stem = file
        .file_stem()
        .map_or_else(|| "alg".to_owned(), |s| s.to_string_lossy().into_owned());
    format!("{}-{stem}-{}", utc_stamp(secs), seeds::format_seed(seed))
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
            "WARNING: lpg-bench was built without `-C force-frame-pointers=yes`; `perf record -g` \
             may not unwind through lpg's frames"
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
    Ok(())
}

fn real_main() -> Result<(), (u8, String)> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv).map_err(|e| (2, e))?;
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
    let id = run_id(&args.file, seed);
    let dir = root.join(&id);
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
        json!({
            "type": "run",
            "run_id": id,
            "alg_path": args.file.display().to_string(),
            "alg_text": text,
            "properties": run.config().resolved(),
            "seed": seeds::format_seed(seed),
            "environment": run.environment().json(),
            "calibration": run.calibration().json(),
            "hardware_counters": match run.probes().hw_status() {
                Ok(()) => json!("open"),
                Err(e) => json!({ "unavailable": e }),
            },
            "profiled": std::env::var(PROFILED).ok(),
        })
    };
    let result = bench.execute();
    if let Some(s) = samplers {
        s.stop();
    }
    let run = bench.run_data();
    match result {
        Ok(records) => {
            let end = json!({ "type": "end", "outcome": "completed", "records": records });
            let path = lpg_bench::results::write(&dir, run, &header, &end).map_err(fail)?;
            println!("results: {}", path.display());
            Ok(())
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
