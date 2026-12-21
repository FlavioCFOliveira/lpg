//! `lpg-bench compare` (TS-30 Benchmark framework, Commands and
//! Statistics; rmp #121): a baseline against a candidate over fresh
//! processes, with luceneutil's statistics ([`crate::competition`]).
//!
//! Orchestration ported from luceneutil @ `0617f58` (Apache-2.0, Copyright
//! the luceneutil authors), `src/python/searchBench.py`:
//!
//! * each competitor is built once (`:60-80` compiles both checkouts);
//!   here a `git worktree` per revision in the scratch area, and a copy of
//!   this harness built against it with `cargo build --profile lab` into
//!   its own target directory under `/dev/shm/lpg-target/`, as luceneutil
//!   compiles its own `perf` sources against each Lucene checkout; the
//!   binary's SHA-256 is recorded (`sha256sum`);
//! * `iterations` process iterations (`jvmCount`, 20,
//!   `src/python/competition.py:457`), each one fresh `lpg-bench run`
//!   process per competitor; the order rotates every iteration
//!   (`:166-169`); one static seed for the run selects the tasks
//!   (`tasks.static.seed`) and a new seed per iteration orders them
//!   (`LPG_BENCH_SEED`), the same for both competitors of an iteration
//!   (`:153, 164`); both are printed;
//! * a report after every iteration (text, Markdown, JSON);
//! * the results of every process are verified equal across competitors
//!   (`:75`, `benchUtil.py:210` `verifySame`), or the comparison fails;
//! * option `cold`: the OS cache of the competitor's database files is
//!   dropped before each of its processes (`benchUtil.py:1226`
//!   `runSimpleSearchBench`, which drops it with `sudo`; here
//!   `posix_fadvise(POSIX_FADV_DONTNEED)`, no root).
//!
//! Without `--candidate`, both competitors use the baseline's single
//! build and differ by their properties (`--baseline-set`,
//! `--candidate-set`): the `--set` comparisons of one build, and the A/A
//! runs of the calibration (#129).
//!
//! **Planted costs and results** (the acceptance tests of #121): the
//! test-only switches `lpg::bench::planted` of lpg's `bench` feature (TS-30
//! Place), set from the properties `planted.task`, `planted.cost` and
//! `planted.wrong` (`run.rs`). A competitor reaches them through its own
//! properties, `--candidate-set key=value`, which only that competitor's
//! processes receive ([`competitor_sets`]); a planted wrong result is caught
//! by the result checks every task records ([`crate::task::TaskCtx::check`]).
//!
//! Both competitors' work directories are under `LPG_BENCH_WORK_DIR`, on
//! one file system (checked). A competitor's work directory is kept across
//! its process iterations, so that `--cold` drops the cache of a database a
//! previous process built; an algorithm compared this way starts from the
//! directory its previous process left. Worktrees, harness copies, target
//! directories and graph data are deleted after the run, failed or not, and
//! the space before and after is printed.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::competition::{
    CheckSet, Competitor, InProcess, ProcessResults, Report, Verification, summarize, verify,
};
use crate::config::Config;
use crate::seeds;

/// The build root of the competitors' target directories (`CLAUDE.md`
/// "Build output in RAM"; TS-30 Statistics, Builds).
pub const BUILD_ROOT: &str = "/dev/shm/lpg-target";

/// Set in a competitor's processes: they write no history record of their
/// own (the comparison writes one per competitor).
pub const COMPETITOR_ENV: &str = "LPG_BENCH_COMPETITOR";

/// The arguments of `lpg-bench compare`.
#[derive(Debug, Clone, Default)]
pub struct CompareArgs {
    /// `--baseline <rev|path>`.
    pub baseline: String,
    /// `--candidate <rev|path>`; `None`: one build for both.
    pub candidate: Option<String>,
    /// The algorithm file.
    pub file: PathBuf,
    /// `--iterations N`; else the property `iterations`, else 20.
    pub iterations: Option<usize>,
    /// `--set`: both competitors.
    pub sets: Vec<(String, String)>,
    /// `--baseline-set`.
    pub baseline_sets: Vec<(String, String)>,
    /// `--candidate-set`.
    pub candidate_sets: Vec<(String, String)>,
    /// `--cold`.
    pub cold: bool,
}

/// The properties a competitor's processes receive: `--set`, then its own
/// sets (which win). The hook of the planted-cost switches (module
/// documentation).
#[must_use]
pub fn competitor_sets(
    both: &[(String, String)],
    own: &[(String, String)],
) -> Vec<(String, String)> {
    both.iter().chain(own).cloned().collect()
}

/// The competitor order of iteration `i` (from 0): rotated by `i`
/// (luceneutil `searchBench.py:166-169`).
#[must_use]
pub fn rotation(i: usize, n: usize) -> Vec<usize> {
    (0..n).map(|k| (k + i) % n).collect()
}

/// The static seed and the seed of iteration `i` under `root`.
#[must_use]
pub fn static_seed(root: u64) -> u64 {
    seeds::stream_seed(root, "compare/static")
}

/// The seed of process iteration `i` (from 1).
#[must_use]
pub fn iteration_seed(root: u64, i: usize) -> u64 {
    seeds::stream_seed(root, &format!("compare/iteration/{i}"))
}

/// Drops the OS cache of every file under `dir`: `fdatasync`, then
/// `posix_fadvise(POSIX_FADV_DONTNEED)` (no root). The Linux manual of
/// `posix_fadvise(2)`: "Any unwritten dirty pages will not be freed. If the
/// application wishes to ensure that dirty pages will be released, it
/// should call fsync(2) or fdatasync(2) first." Returns the files and bytes
/// advised.
///
/// # Errors
///
/// A file or directory that cannot be read, synced or advised.
pub fn evict_os_cache(dir: &Path) -> Result<(u64, u64), String> {
    let mut files = 0;
    let mut bytes = 0;
    let rd = std::fs::read_dir(dir).map_err(|e| format!("list {}: {e}", dir.display()))?;
    for e in rd {
        let e = e.map_err(|e| format!("list {}: {e}", dir.display()))?;
        let path = e.path();
        let m = e
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if m.is_dir() {
            let (f, b) = evict_os_cache(&path)?;
            files += f;
            bytes += b;
        } else if m.is_file() {
            let f =
                std::fs::File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
            f.sync_data()
                .map_err(|e| format!("fdatasync {}: {e}", path.display()))?;
            rustix::fs::fadvise(&f, 0, None, rustix::fs::Advice::DontNeed)
                .map_err(|e| format!("posix_fadvise {}: {e}", path.display()))?;
            files += 1;
            bytes += m.len();
        }
    }
    Ok((files, bytes))
}

/// The free space of the file system holding `path`, as a line.
fn space_line(label: &str, path: &Path) -> String {
    match rustix::fs::statvfs(path) {
        Ok(s) => format!(
            "space {label}: {} available of {} on the file system of {}",
            bytes_text(s.f_bavail.saturating_mul(s.f_frsize)),
            bytes_text(s.f_blocks.saturating_mul(s.f_frsize)),
            path.display()
        ),
        Err(e) => format!(
            "space {label}: unavailable: statvfs {}: {e}",
            path.display()
        ),
    }
}

#[allow(clippy::cast_precision_loss)]
fn bytes_text(b: u64) -> String {
    format!("{b} B ({:.1} MiB)", b as f64 / 1_048_576.0)
}

fn run_cmd(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{what} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// What is deleted after the run, failed or not.
struct Scratch {
    repo: PathBuf,
    worktrees: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    space_paths: Vec<(String, PathBuf)>,
    done: bool,
}

impl Scratch {
    /// Removes everything, in reverse order of creation; returns what it
    /// did and the space after.
    fn cleanup(&mut self) -> Vec<String> {
        let mut log = Vec::new();
        if self.done {
            return log;
        }
        self.done = true;
        for wt in self.worktrees.drain(..).rev() {
            if wt.exists() {
                let r = run_cmd(
                    Command::new("git")
                        .arg("-C")
                        .arg(&self.repo)
                        .args(["worktree", "remove", "--force"])
                        .arg(&wt),
                    "git worktree remove",
                );
                log.push(match r {
                    Ok(_) => format!("removed worktree {}", wt.display()),
                    Err(e) => format!("WARNING: {e}"),
                });
            }
        }
        for d in self.dirs.drain(..).rev() {
            if d.exists() {
                let size = crate::probes::storage::space(&d).ok();
                log.push(match std::fs::remove_dir_all(&d) {
                    Ok(()) => format!(
                        "deleted {} ({})",
                        d.display(),
                        size.map_or_else(|| "size unavailable".to_owned(), bytes_text)
                    ),
                    Err(e) => format!("WARNING: delete {}: {e}", d.display()),
                });
            }
        }
        for (label, p) in &self.space_paths {
            log.push(space_line(&format!("after ({label})"), p));
        }
        log
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for l in self.cleanup() {
            println!("{l}");
        }
    }
}

/// A built competitor.
struct Build {
    binary: PathBuf,
    json: Value,
}

/// Copies the harness sources (`Cargo.toml`, `Cargo.lock`, `build.rs`,
/// `src/`, `algs/`, `vendor/`) to `to`, with the `lpg` path dependency
/// pointing at `tree`.
pub fn copy_harness(from: &Path, to: &Path, tree: &Path) -> Result<(), String> {
    fn copy_dir(a: &Path, b: &Path) -> Result<(), String> {
        std::fs::create_dir_all(b).map_err(|e| format!("create {}: {e}", b.display()))?;
        for e in std::fs::read_dir(a).map_err(|e| format!("list {}: {e}", a.display()))? {
            let e = e.map_err(|e| format!("list {}: {e}", a.display()))?;
            let (src, dst) = (e.path(), b.join(e.file_name()));
            if e.file_type().map_err(|e| e.to_string())?.is_dir() {
                copy_dir(&src, &dst)?;
            } else {
                std::fs::copy(&src, &dst).map_err(|e| format!("copy {}: {e}", src.display()))?;
            }
        }
        Ok(())
    }
    let tree_s = tree.to_str().ok_or("the lpg tree path is not UTF-8")?;
    if tree_s.contains(['"', '\\']) {
        return Err(format!(
            "the lpg tree path {tree_s:?} holds a quote or backslash"
        ));
    }
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    let manifest = std::fs::read_to_string(from.join("Cargo.toml"))
        .map_err(|e| format!("read the harness Cargo.toml: {e}"))?;
    let old = "lpg = { path = \"../..\"";
    if !manifest.contains(old) {
        return Err(format!(
            "the harness Cargo.toml has no `{old}` dependency line"
        ));
    }
    let manifest = manifest.replace(old, &format!("lpg = {{ path = \"{tree_s}\""));
    std::fs::write(to.join("Cargo.toml"), manifest).map_err(|e| e.to_string())?;
    for f in ["Cargo.lock", "build.rs"] {
        std::fs::copy(from.join(f), to.join(f)).map_err(|e| format!("copy {f}: {e}"))?;
    }
    copy_dir(&from.join("src"), &to.join("src"))?;
    // `[patch.crates-io]` names the vendored `mod-alloc` by the relative
    // path `vendor/mod-alloc` (rmp #217): without it the copy does not
    // build (rmp #129 FINDING).
    copy_dir(&from.join("vendor"), &to.join("vendor"))?;
    // `src/tasks/algo.rs` embeds `algs/algorithms/complexity.tsv`
    // (`include_str!`): the suites go with the sources (rmp #121 FINDING).
    copy_dir(&from.join("algs"), &to.join("algs"))
}

/// Builds the competitor `name` from `spec` (an lpg source tree, or a
/// revision of the repository).
fn build(
    name: &str,
    spec: &str,
    id: &str,
    scratch_dir: &Path,
    results: &Path,
    scratch: &mut Scratch,
) -> Result<Build, String> {
    let harness = Path::new(env!("CARGO_MANIFEST_DIR"));
    let side_dir = scratch_dir.join(name);
    let (tree, kind, commit) = if Path::new(spec).is_dir() {
        let t = std::fs::canonicalize(spec).map_err(|e| format!("{spec}: {e}"))?;
        if !t.join("Cargo.toml").is_file() || !t.join("src/lib.rs").is_file() {
            return Err(format!(
                "{} is not an lpg source tree (no Cargo.toml and src/lib.rs)",
                t.display()
            ));
        }
        (t, "path", None)
    } else {
        let commit = run_cmd(
            Command::new("git")
                .arg("-C")
                .arg(&scratch.repo)
                .args(["rev-parse", "--verify", "--end-of-options"])
                .arg(format!("{spec}^{{commit}}")),
            &format!("resolve revision {spec:?}"),
        )?;
        let wt = side_dir.join("lpg");
        std::fs::create_dir_all(&side_dir)
            .map_err(|e| format!("create {}: {e}", side_dir.display()))?;
        run_cmd(
            Command::new("git")
                .arg("-C")
                .arg(&scratch.repo)
                .args(["worktree", "add", "--detach"])
                .arg(&wt)
                .arg(&commit),
            "git worktree add",
        )?;
        scratch.worktrees.push(wt.clone());
        (wt, "revision", Some(commit))
    };
    let copy = side_dir.join("lpg-bench");
    copy_harness(harness, &copy, &tree)?;
    let target = Path::new(BUILD_ROOT).join(format!("compare-{id}-{name}"));
    scratch.dirs.push(target.clone());
    let log_path = results.join(format!("build-{name}.log"));
    let log = std::fs::File::create(&log_path)
        .map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    println!(
        "building {name} ({kind} {spec}) into {}; log {}",
        target.display(),
        log_path.display()
    );
    let status = Command::new("cargo")
        .args(["build", "--profile", "lab", "--manifest-path"])
        .arg(copy.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env("LPG_BENCH_LPG_TREE", &tree)
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .status()
        .map_err(|e| format!("run cargo: {e}"))?;
    if !status.success() {
        return Err(format!(
            "the build of {name} ({spec}) failed ({status}); see {}",
            log_path.display()
        ));
    }
    let binary = target.join("lab/lpg-bench");
    crate::profile::require("sha256sum")?;
    let sum = run_cmd(Command::new("sha256sum").arg(&binary), "sha256sum")?;
    let sha256 = sum.split_whitespace().next().unwrap_or_default().to_owned();
    // The binary is self-contained: the sources are no longer needed.
    if let Some(wt) = scratch.worktrees.pop_if(|w| *w == tree) {
        let _ = run_cmd(
            Command::new("git")
                .arg("-C")
                .arg(&scratch.repo)
                .args(["worktree", "remove", "--force"])
                .arg(&wt),
            "git worktree remove",
        )?;
    }
    std::fs::remove_dir_all(&side_dir)
        .map_err(|e| format!("delete {}: {e}", side_dir.display()))?;
    let size = std::fs::metadata(&binary).map(|m| m.len()).ok();
    Ok(Build {
        json: json!({
            "kind": kind, "spec": spec, "commit": commit, "lpg_tree": tree.display().to_string(),
            "binary": binary.display().to_string(), "binary_sha256": sha256, "binary_bytes": size,
            "profile": "lab", "harness_commit": env!("LPG_BENCH_COMMIT"),
        }),
        binary,
    })
}

/// The error of a failed process, from its results file or its log.
fn process_error(results: &Path, log: &Path, status: std::process::ExitStatus) -> String {
    let from_results = crate::results::read(&results.join("results.jsonl"))
        .ok()
        .and_then(|lines| {
            lines
                .iter()
                .find(|l| l["type"] == "end")
                .and_then(|l| l["error"].as_str().map(str::to_owned))
        });
    match from_results {
        Some(e) => format!("{e} (exit {status}; log {})", log.display()),
        None => format!("exit {status}; see the log {}", log.display()),
    }
}

/// One process iteration of one competitor.
#[allow(clippy::too_many_arguments)]
fn run_process(
    binary: &Path,
    alg: &Path,
    sets: &[(String, String)],
    work: &Path,
    results_root: &Path,
    run_id: &str,
    seed: u64,
    side: &str,
) -> Result<ProcessResults, String> {
    let log_path = results_root.join(format!("{run_id}.log"));
    let log = std::fs::File::create(&log_path)
        .map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(binary);
    cmd.arg("run").arg(alg);
    for (k, v) in sets {
        cmd.arg("--set").arg(format!("{k}={v}"));
    }
    let status = cmd
        .env("LPG_BENCH_WORK_DIR", work)
        .env("LPG_BENCH_RESULTS_DIR", results_root)
        .env("LPG_BENCH_RUN_ID", run_id)
        .env("LPG_BENCH_SEED", seeds::format_seed(seed))
        .env(COMPETITOR_ENV, side)
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .status()
        .map_err(|e| format!("start {}: {e}", binary.display()))?;
    let dir = results_root.join(run_id);
    if !status.success() {
        return Err(format!(
            "{side} process {run_id} failed: {}",
            process_error(&dir, &log_path, status)
        ));
    }
    let lines = crate::results::read(&dir.join("results.jsonl"))?;
    ProcessResults::from_lines(&lines)
}

/// The outcome of a completed comparison, for the history (#123).
pub struct Outcome {
    /// The last report.
    pub report: Report,
    /// The comparison's results directory.
    pub dir: PathBuf,
    /// The algorithm text.
    pub alg_text: String,
    /// The root seed.
    pub seed: u64,
    /// Each competitor's resolved properties and the first process's
    /// environment record.
    pub sides: [(std::collections::BTreeMap<String, String>, Value); 2],
    /// Each competitor's cache diagnosis and attribution, from its last
    /// process iteration ([`crate::history::diagnosis`]).
    pub diagnosis: [Value; 2],
}

/// Runs the comparison; the history records are written by the caller.
///
/// # Errors
///
/// A usage error, a build that fails, a process that fails, or a result
/// mismatch (which names the task and both values).
pub fn compare(args: &CompareArgs, results_root: &Path) -> Result<Outcome, String> {
    let alg =
        std::fs::canonicalize(&args.file).map_err(|e| format!("{}: {e}", args.file.display()))?;
    let alg_text =
        std::fs::read_to_string(&alg).map_err(|e| format!("read {}: {e}", alg.display()))?;
    let names = ["baseline", "candidate"];
    let own = [&args.baseline_sets, &args.candidate_sets];
    let mut sets = [
        competitor_sets(&args.sets, own[0]),
        competitor_sets(&args.sets, own[1]),
    ];
    let configs = [
        Config::parse(&alg_text, &sets[0]).map_err(|e| format!("{}: {e}", alg.display()))?,
        Config::parse(&alg_text, &sets[1]).map_err(|e| format!("{}: {e}", alg.display()))?,
    ];
    let params = [
        InProcess::from_config(&configs[0])?,
        InProcess::from_config(&configs[1])?,
    ];
    let iterations = match args.iterations {
        Some(n) => n,
        None => configs[0]
            .get("iterations", 20usize)
            .map_err(|e| e.to_string())?,
    };
    if iterations == 0 {
        return Err("iterations must be at least 1".to_owned());
    }
    let root_seed = seeds::root_seed()?;
    let static_seed = static_seed(root_seed);
    let stem = alg
        .file_stem()
        .map_or_else(|| "alg".to_owned(), |s| s.to_string_lossy().into_owned());
    let id = format!(
        "{}-compare-{stem}-{}",
        crate::results::utc_stamp(crate::results::now_secs()),
        seeds::format_seed(root_seed)
    );
    let dir = results_root.join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    println!("LPG_BENCH_SEED={}", seeds::format_seed(root_seed));
    println!("comparison id: {id}; results: {}", dir.display());
    println!(
        "static seed (task selection): {}",
        seeds::format_seed(static_seed)
    );
    for (i, c) in configs.iter().enumerate() {
        // A static seed the user set wins (TS-30 Properties).
        if c.get_str("tasks.static.seed").is_none() {
            sets[i].push((
                "tasks.static.seed".to_owned(),
                seeds::format_seed(static_seed),
            ));
        }
    }

    let work_base = std::env::var_os("LPG_BENCH_WORK_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or(
            "LPG_BENCH_WORK_DIR is not set: it names the directory of the run's database files",
        )?;
    let scratch_base = std::env::var_os("LPG_BENCH_SCRATCH_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| std::env::temp_dir().join("lpg-bench"), PathBuf::from);
    let repo = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .map_err(|e| format!("the repository of the harness: {e}"))?;
    let work_root = work_base.join(&id);
    let scratch_dir = scratch_base.join(&id);
    let mut scratch = Scratch {
        repo,
        worktrees: Vec::new(),
        dirs: Vec::new(),
        space_paths: Vec::new(),
        done: false,
    };
    std::fs::create_dir_all(BUILD_ROOT).map_err(|e| format!("create {BUILD_ROOT}: {e}"))?;
    std::fs::create_dir_all(&scratch_dir)
        .map_err(|e| format!("create {}: {e}", scratch_dir.display()))?;
    scratch.dirs.push(scratch_dir.clone());
    std::fs::create_dir_all(&work_base)
        .map_err(|e| format!("create {}: {e}", work_base.display()))?;
    scratch.dirs.push(work_root.clone());
    let work = [work_root.join(names[0]), work_root.join(names[1])];
    for w in &work {
        std::fs::create_dir_all(w).map_err(|e| format!("create {}: {e}", w.display()))?;
    }
    let devs: Vec<u64> = work
        .iter()
        .map(|w| std::fs::metadata(w).map(|m| m.dev()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("stat a work directory: {e}"))?;
    if devs[0] != devs[1] {
        return Err("the two work directories are on different file systems".to_owned());
    }
    scratch.space_paths = vec![
        ("build".to_owned(), PathBuf::from(BUILD_ROOT)),
        ("scratch".to_owned(), scratch_base.clone()),
        ("work".to_owned(), work_base.clone()),
    ];
    for (label, p) in &scratch.space_paths {
        println!("{}", space_line(&format!("before ({label})"), p));
    }

    let result = (|| -> Result<Outcome, String> {
        let b = build(
            names[0],
            &args.baseline,
            &id,
            &scratch_dir,
            &dir,
            &mut scratch,
        )?;
        let c = match &args.candidate {
            Some(spec) => Some(build(
                names[1],
                spec,
                &id,
                &scratch_dir,
                &dir,
                &mut scratch,
            )?),
            None => None,
        };
        let builds: [(&Path, Value, String); 2] = match &c {
            Some(c) => [
                (b.binary.as_path(), b.json.clone(), args.baseline.clone()),
                (
                    c.binary.as_path(),
                    c.json.clone(),
                    args.candidate.clone().unwrap_or_default(),
                ),
            ],
            None => {
                let mut one = b.json.clone();
                one["shared_with"] = json!("candidate: one build for both competitors");
                [
                    (b.binary.as_path(), one.clone(), args.baseline.clone()),
                    (b.binary.as_path(), one, args.baseline.clone()),
                ]
            }
        };
        for (label, p) in &scratch.space_paths {
            println!("{}", space_line(&format!("after the builds ({label})"), p));
        }
        let builds_path = dir.join("builds.json");
        std::fs::write(
            &builds_path,
            serde_json::to_string_pretty(&json!([builds[0].1, builds[1].1])).unwrap_or_default(),
        )
        .map_err(|e| format!("write {}: {e}", builds_path.display()))?;

        let mut competitors: [Competitor; 2] = std::array::from_fn(|i| Competitor {
            name: names[i].to_owned(),
            spec: builds[i].2.clone(),
            build: builds[i].1.clone(),
            sets: own[i].clone(),
            params: params[i],
            summaries: Vec::new(),
            warnings: BTreeSet::new(),
            tmpfs: false,
            commits: BTreeSet::new(),
            probes: Vec::new(),
        });
        let mut check_sets: Vec<CheckSet> = Vec::new();
        let mut seeds_used: Vec<(String, Vec<String>)> = Vec::new();
        let mut first_env: [Option<(std::collections::BTreeMap<String, String>, Value)>; 2] =
            [None, None];
        let mut report = None;
        let mut diagnosis: [Value; 2] = [Value::Null, Value::Null];
        for i in 1..=iterations {
            let seed = iteration_seed(root_seed, i);
            let order = rotation(i - 1, 2);
            println!(
                "iteration {i}/{iterations}: seed {}, order {}",
                seeds::format_seed(seed),
                order
                    .iter()
                    .map(|k| names[*k])
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            seeds_used.push((
                seeds::format_seed(seed),
                order.iter().map(|k| names[*k].to_owned()).collect(),
            ));
            for &k in &order {
                if args.cold {
                    let (f, by) = evict_os_cache(&work[k])?;
                    println!(
                        "  cold: OS cache dropped for {f} files, {by} bytes of {}",
                        names[k]
                    );
                }
                let run_id = format!("{}-{i:02}", names[k]);
                let pr = run_process(
                    builds[k].0,
                    &alg,
                    &sets[k],
                    &work[k],
                    &dir,
                    &run_id,
                    seed,
                    names[k],
                )?;
                diagnosis[k] = pr.diagnosis.clone();
                let comp = &mut competitors[k];
                comp.summaries.push(summarize(&pr.samples, &comp.params));
                comp.warnings.extend(pr.warnings());
                comp.tmpfs |= pr.tmpfs();
                comp.commits.insert(pr.commit());
                comp.probes
                    .push(crate::competition::ProbeFloor::of(&pr.header, &pr.end));
                if first_env[k].is_none() {
                    let props = pr.header["properties"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .map(|(a, b)| {
                                    (a.clone(), b.as_str().unwrap_or_default().to_owned())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    first_env[k] = Some((props, pr.header["environment"].clone()));
                }
                check_sets.push(CheckSet {
                    side: names[k].to_owned(),
                    iteration: i,
                    checks: pr.checks,
                });
            }
            let verification: Verification = verify(&check_sets)?;
            let r = Report {
                id: id.clone(),
                alg: alg.display().to_string(),
                done: i,
                iterations,
                static_seed: seeds::format_seed(static_seed),
                seeds: seeds_used.clone(),
                cold: args.cold,
                sets: args.sets.clone(),
                competitors: competitors.clone(),
                verification,
            };
            let text = r.text();
            for (f, body) in [
                ("compare.txt", text.clone()),
                ("compare.md", r.markdown()),
                (
                    "compare.json",
                    serde_json::to_string_pretty(&r.json()).unwrap_or_default(),
                ),
            ] {
                let p = dir.join(f);
                std::fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
            }
            println!("{text}");
            report = Some(r);
        }
        let report = report.ok_or("no iteration ran")?;
        let take =
            |o: Option<(std::collections::BTreeMap<String, String>, Value)>| o.unwrap_or_default();
        let [e0, e1] = first_env;
        Ok(Outcome {
            report,
            dir: dir.clone(),
            alg_text: alg_text.clone(),
            seed: root_seed,
            sides: [take(e0), take(e1)],
            diagnosis,
        })
    })();
    for l in scratch.cleanup() {
        println!("{l}");
    }
    if let Err(e) = &result {
        // A failed comparison keeps no figures (Reporting honesty, rule
        // 5): the reports of earlier iterations are replaced by the error.
        for f in ["compare.txt", "compare.md", "compare.json"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let p = dir.join("compare-failed.txt");
        let _ = std::fs::write(&p, format!("{e}\n"));
    }
    result
}
