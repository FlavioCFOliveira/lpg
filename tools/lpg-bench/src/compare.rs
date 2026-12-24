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
//!   its own target directory under the cargo target directory in use
//!   ([`target_root`]), as luceneutil compiles its own `perf` sources
//!   against each Lucene checkout; the binary's SHA-256 is recorded
//!   (`sha256sum`). Built binaries are kept in a cache keyed by a hash of
//!   every build input and reused while the key matches ([`build_inputs`],
//!   rmp #260);
//! * `iterations` process iterations (`jvmCount`, 20,
//!   `src/python/competition.py:457`), each one fresh `lpg-bench run`
//!   process per competitor; the order rotates every iteration
//!   (`:166-169`), over an even number of iterations
//!   ([`balanced_iterations`], rmp #278); one static seed for the run selects the tasks
//!   (`tasks.static.seed`) and a new seed per iteration orders them
//!   (`LPG_BENCH_SEED`), the same for both competitors of an iteration
//!   (`:153, 164`); both are printed;
//! * a report after every iteration (text, Markdown, JSON);
//! * the results of every process are verified equal across competitors
//!   (`:75`, `benchUtil.py:210` `verifySame`), or the comparison fails;
//! * option `cold`: the OS cache of the competitor's database files is
//!   dropped before each of its processes (`benchUtil.py:1226`
//!   `runSimpleSearchBench`, which drops it with `sudo`; here
//!   `posix_fadvise(POSIX_FADV_DONTNEED)`, no root);
//! * option `--profile cpu|heap` (rmp #317): a CPU or heap profile per
//!   competitor, its top functions or allocation sites per named task side
//!   by side in the reports (luceneutil prints a merged CPU and heap
//!   profile per competitor, `searchBench.py:189-193`). luceneutil
//!   profiles every measured process (`benchUtil.py:1022`); here one extra
//!   process per competitor runs under the profiler after the measured
//!   iterations ([`profile_competitor`]), through the competitor's own
//!   `run --profile` (`profile.rs`, `attrib::hot`), and is kept out of the
//!   statistics and the history: the profilers slow a run 3.6-11.7x (rmp
//!   #307 DECISION 2760), which would be compared as the competitors'
//!   figures.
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
//! one file system (checked), named [`WORK_NAMES`] (equal lengths). A competitor's work directory is kept across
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
    CheckSet, Competitor, InProcess, ProcessResults, ProfileReport, Report, SideProfile,
    Verification, summarize, verify,
};
use crate::config::Config;
use crate::seeds;

/// The cache directory of competitor binaries, under [`target_root`].
pub const CACHE_DIR: &str = "compare-cache";

/// Cached binaries kept: the most recently used, beyond the ones the
/// running comparison uses. A `lab` binary of lpg-bench is about 257 MB
/// (rmp #258 F1), on a target directory that is often RAM-backed.
pub const CACHE_KEEP: usize = 4;

/// The cargo target directory in use for the harness at `harness`: the
/// `target_directory` of `cargo metadata`, run there, as `.config/bench.sh`
/// finds it (it honours `CARGO_TARGET_DIR` and `build.target-dir`).
///
/// # Errors
///
/// `cargo metadata` fails or prints no target directory.
pub fn target_root(harness: &Path) -> Result<PathBuf, String> {
    let out = run_cmd(
        Command::new("cargo")
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .current_dir(harness),
        "cargo metadata",
    )?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("cargo metadata output: {e}"))?;
    v["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata printed no target_directory".to_owned())
}

/// The lpg tree of a competitor, as its build key sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeInput {
    /// A commit of the repository: its id fixes every tracked file, and
    /// its worktree holds nothing else.
    Revision(String),
    /// A source tree on disk (canonical path), hashed by content.
    Path(PathBuf),
}

/// Every regular file under `dir`, as paths relative to `base`, sorted.
fn files_under(base: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("list {}: {e}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("list {}: {e}", dir.display()))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let p = e.path();
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            files_under(base, &p, out)?;
        } else {
            let rel = p
                .strip_prefix(base)
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or_else(|| format!("{}: a path that is not UTF-8", p.display()))?
                .to_owned();
            out.push(rel);
        }
    }
    Ok(())
}

/// `sha256sum` of each file of `rels` (relative to `base`): one line
/// `<label> <path> <sha256>` per file, in order.
fn hash_files(label: &str, base: &Path, rels: &[String]) -> Result<Vec<String>, String> {
    let mut lines = Vec::with_capacity(rels.len());
    for chunk in rels.chunks(512) {
        let out = Command::new("sha256sum")
            .arg("-z")
            .arg("--")
            .args(chunk)
            .current_dir(base)
            .output()
            .map_err(|e| format!("sha256sum: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "sha256sum in {} failed ({}): {}",
                base.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let recs: Vec<&[u8]> = out
            .stdout
            .split(|b| *b == 0)
            .filter(|r| !r.is_empty())
            .collect();
        if recs.len() != chunk.len() {
            return Err(format!(
                "sha256sum printed {} sums for {} files",
                recs.len(),
                chunk.len()
            ));
        }
        for (rel, r) in chunk.iter().zip(recs) {
            let sum = r
                .get(..64)
                .and_then(|h| std::str::from_utf8(h).ok())
                .ok_or_else(|| format!("sha256sum: a malformed line for {rel}"))?;
            lines.push(format!("{label} {rel} {sum}"));
        }
    }
    Ok(lines)
}

/// The SHA-256 of `text`, by `sha256sum`.
///
/// # Errors
///
/// `sha256sum` cannot run or fails.
pub fn hash_text(text: &str) -> Result<String, String> {
    use std::io::Write as _;
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("sha256sum: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("sha256sum: no input pipe")?
        .write_all(text.as_bytes())
        .map_err(|e| format!("sha256sum: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(format!("sha256sum failed ({})", out.status));
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| "sha256sum printed no sum".to_owned())
}

/// The harness files a competitor build copies ([`copy_harness`]).
fn harness_files(harness: &Path) -> Result<Vec<String>, String> {
    let mut rels: Vec<String> = ["Cargo.toml", "Cargo.lock", "build.rs"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    for d in ["src", "vendor", "algs"] {
        files_under(harness, &harness.join(d), &mut rels)?;
    }
    Ok(rels)
}

/// The lines of an lpg source tree on disk: its git `HEAD` and every
/// changed, deleted or untracked (not ignored) file of `git status` with
/// its content hash, then every file of `src/`, `Cargo.toml`, `Cargo.lock`
/// and `build.rs` by content, ignored or not (an ignored file under
/// `src/` can still be compiled).
fn tree_lines(tree: &Path) -> Result<Vec<String>, String> {
    let git = |args: &[&str]| -> Result<Vec<u8>, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(tree)
            .arg("--no-optional-locks")
            .args(args)
            .output()
            .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
        if !out.status.success() {
            return Err(format!(
                "git {} in {} failed ({}): {}",
                args.join(" "),
                tree.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    };
    let top = String::from_utf8_lossy(&git(&["rev-parse", "--show-toplevel"])?)
        .trim()
        .to_owned();
    let top = std::fs::canonicalize(&top).map_err(|e| format!("{top}: {e}"))?;
    if top != tree {
        return Err(format!(
            "{} is not the top of its git repository ({})",
            tree.display(),
            top.display()
        ));
    }
    let head = String::from_utf8_lossy(&git(&["rev-parse", "HEAD"])?)
        .trim()
        .to_owned();
    let mut lines = vec![
        format!("lpg path {}", tree.display()),
        format!("lpg head {head}"),
    ];
    let status = git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ])?;
    let mut changed = Vec::new();
    for rec in status.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rec = std::str::from_utf8(rec)
            .map_err(|_| "git status: a path that is not UTF-8".to_owned())?;
        let (xy, path) = (rec.get(..2).unwrap_or(""), rec.get(3..).unwrap_or(""));
        if tree.join(path).is_file() {
            changed.push((xy.to_owned(), path.to_owned()));
        } else {
            lines.push(format!("lpg status {xy} {path} absent"));
        }
    }
    let rels: Vec<String> = changed.iter().map(|c| c.1.clone()).collect();
    for ((xy, _), l) in changed.iter().zip(hash_files("lpg status", tree, &rels)?) {
        lines.push(format!("{l} {xy}"));
    }
    let mut rels: Vec<String> = ["Cargo.toml", "Cargo.lock", "build.rs"]
        .iter()
        .filter(|f| tree.join(f).is_file())
        .map(|s| (*s).to_owned())
        .collect();
    files_under(tree, &tree.join("src"), &mut rels)?;
    lines.extend(hash_files("lpg file", tree, &rels)?);
    Ok(lines)
}

/// The cargo configuration files a build run from `cwd` reads: `.cargo/
/// config.toml` and `.cargo/config` in `cwd` and each ancestor, and in
/// `cargo_home` — present with their hash, or absent.
fn cargo_config_lines(cwd: &Path, cargo_home: &Path) -> Result<Vec<String>, String> {
    let mut dirs: Vec<PathBuf> = cwd.ancestors().map(|a| a.join(".cargo")).collect();
    dirs.push(cargo_home.to_path_buf());
    let mut lines = Vec::new();
    for d in dirs {
        for f in ["config.toml", "config"] {
            let p = d.join(f);
            if p.is_file() {
                let rel = vec![f.to_owned()];
                for l in hash_files("cargo-config", &d, &rel)? {
                    lines.push(format!("{l} in {}", d.display()));
                }
            } else if p.exists() {
                return Err(format!("{} is not a regular file", p.display()));
            }
        }
    }
    Ok(lines)
}

/// Every input of a competitor build, one line each (rmp #260): the
/// profile, the lpg tree ([`TreeInput`]), each harness file by content
/// ([`copy_harness`]'s set, `Cargo.lock` included), every `CARGO*` and
/// `RUST*` environment variable (`RUSTFLAGS`, `RUSTC`, `RUSTUP_TOOLCHAIN`,
/// `CARGO_PROFILE_*`, ...) of `env` (the environment the build runs in),
/// the cargo configuration files the build reads from `cwd`, and `cargo
/// -vV` and `rustc -vV` as run from `cwd` in `env`. The SHA-256
/// of the text is the cache key. A stale binary would be a fidelity
/// defect, so any input that cannot be read makes this fail, and the
/// caller builds.
///
/// # Errors
///
/// An input that cannot be read or hashed.
pub fn build_inputs(
    harness: &Path,
    tree: &TreeInput,
    cwd: &Path,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<String, String> {
    let mut lines = vec![
        "lpg-bench compare build inputs v1".to_owned(),
        "profile lab".to_owned(),
    ];
    match tree {
        TreeInput::Revision(c) => lines.push(format!("lpg revision {c}")),
        TreeInput::Path(t) => lines.extend(tree_lines(t)?),
    }
    lines.extend(hash_files("harness", harness, &harness_files(harness)?)?);
    let mut vars: Vec<String> = Vec::new();
    for (k, v) in env {
        if !(k.as_encoded_bytes().starts_with(b"CARGO")
            || k.as_encoded_bytes().starts_with(b"RUST"))
        {
            continue;
        }
        let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else {
            return Err(format!("the environment variable {k:?} is not UTF-8"));
        };
        vars.push(format!("env {k}={v:?}"));
    }
    vars.sort();
    lines.extend(vars);
    let home = env
        .iter()
        .find(|(k, v)| k == "CARGO_HOME" && !v.is_empty())
        .or_else(|| env.iter().find(|(k, _)| k == "HOME"))
        .map(|(k, v)| {
            if k == "HOME" {
                PathBuf::from(v).join(".cargo")
            } else {
                PathBuf::from(v)
            }
        })
        .ok_or("neither CARGO_HOME nor HOME is set")?;
    lines.extend(cargo_config_lines(cwd, &home)?);
    for tool in ["cargo", "rustc"] {
        let v = run_cmd(
            Command::new(tool)
                .arg("-vV")
                .current_dir(cwd)
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v))),
            &format!("{tool} -vV"),
        )?;
        for l in v.lines() {
            lines.push(format!("{tool} {l}"));
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Ok(text)
}

/// A cached binary of `key` under `root`, if its recorded SHA-256 still
/// matches the file; the entry is marked as used.
pub fn cache_lookup(root: &Path, key: &str) -> Option<(PathBuf, String)> {
    let entry = root.join(CACHE_DIR).join(key);
    let binary = entry.join("lpg-bench");
    let recorded = std::fs::read_to_string(entry.join("sha256")).ok()?;
    let sum = run_cmd(Command::new("sha256sum").arg(&binary), "sha256sum").ok()?;
    let sum = sum.split_whitespace().next()?.to_owned();
    if sum != recorded.trim() {
        return None;
    }
    let _ = std::fs::File::options()
        .append(true)
        .open(entry.join("inputs.txt"))
        .and_then(|f| f.set_modified(std::time::SystemTime::now()));
    Some((binary, sum))
}

/// Moves a built binary into the cache entry `key`, with its inputs and
/// SHA-256, then deletes the least recently used entries beyond
/// [`CACHE_KEEP`], never one of `keep`. Returns the cached binary and what
/// was evicted.
///
/// # Errors
///
/// The entry cannot be written or the cache directory listed.
pub fn cache_store(
    root: &Path,
    key: &str,
    inputs: &str,
    binary: &Path,
    sha256: &str,
    tag: &str,
    keep: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    let cache = root.join(CACHE_DIR);
    let tmp = cache.join(format!(".tmp-{tag}"));
    let entry = cache.join(key);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    std::fs::rename(binary, tmp.join("lpg-bench"))
        .map_err(|e| format!("move {} into the cache: {e}", binary.display()))?;
    std::fs::write(tmp.join("inputs.txt"), inputs).map_err(|e| e.to_string())?;
    std::fs::write(tmp.join("sha256"), format!("{sha256}\n")).map_err(|e| e.to_string())?;
    if entry.exists() {
        std::fs::remove_dir_all(&entry).map_err(|e| format!("replace {}: {e}", entry.display()))?;
    }
    std::fs::rename(&tmp, &entry).map_err(|e| format!("store {}: {e}", entry.display()))?;
    let mut entries: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(&cache)
        .map_err(|e| format!("list {}: {e}", cache.display()))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            if name.starts_with('.') || name == key || keep.contains(&name) {
                return None;
            }
            let used = std::fs::metadata(e.path().join("inputs.txt"))
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((used, name))
        })
        .collect();
    entries.sort_by(|a, b| b.cmp(a));
    let room = CACHE_KEEP.saturating_sub(1 + keep.iter().filter(|k| *k != key).count());
    let mut evicted = Vec::new();
    for (_, name) in entries.into_iter().skip(room) {
        let p = cache.join(&name);
        match std::fs::remove_dir_all(&p) {
            Ok(()) => evicted.push(format!("evicted cache entry {name}")),
            Err(e) => evicted.push(format!("WARNING: evict {}: {e}", p.display())),
        }
    }
    Ok((entry.join("lpg-bench"), evicted))
}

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
    /// `--profile cpu|heap` (rmp #317): one extra profiled process per
    /// competitor after the measured iterations ([`profile_competitor`]).
    pub profile: Option<crate::profile::Profiler>,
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

/// The process iterations run for `requested`: rounded up to an even
/// count (rmp #278). With the rotation of [`rotation`], an even count runs
/// each competitor first in half the iterations and second in the other
/// half (orders AB, BA, AB, BA, ..., which also balances a linear drift
/// over the run), so a constant effect of running second cancels in the
/// means; an odd count gives one competitor one more second place, and a
/// 3-iteration A/A reported 7 significant regressions of the competitor
/// that ran second twice (rmp #276 TEST 2447).
#[must_use]
pub fn balanced_iterations(requested: usize) -> usize {
    requested + requested % 2
}

/// The order balance of a report after `done` iterations, as one line.
#[must_use]
pub fn order_line(done: usize) -> String {
    let (b, c) = (done.div_ceil(2), done / 2);
    if b == c {
        format!(
            "order: baseline ran first in {b} and candidate in {c} of {done} iterations: \
             balanced, so a constant effect of running second cancels in the means"
        )
    } else {
        format!(
            "order: baseline ran first in {b} and candidate in {c} of {done} iterations: \
             not balanced (an intermediate report after an odd number of iterations): an \
             effect of running second is not cancelled in these figures"
        )
    }
}

/// The names of the competitors' work directories under the comparison's
/// work directory: of equal length, so that the paths lpg builds and
/// stores are of equal length in both competitors. With `baseline` and
/// `candidate`, an A/A run allocated 28 and 22 bytes more in every
/// candidate `CreateDatabase` and `OpenDatabase` and read more bytes in
/// `OpenDatabase`, which the test reported as significant (rmp #278).
pub const WORK_NAMES: [&str; 2] = ["base", "cand"];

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
    let mut manifest = manifest.replace(old, &format!("lpg = {{ path = \"{tree_s}\""));
    if !feature_args(tree).is_empty() {
        // cargo refuses a manifest that names a feature its dependency
        // does not have, also when no selected feature needs it.
        let bolt = "\"lpg/bolt\", ";
        if !manifest.contains(bolt) {
            return Err(format!("the harness Cargo.toml has no `{bolt}`"));
        }
        manifest = manifest.replace(bolt, "");
    }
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

/// The cargo arguments for the features of the harness: an lpg whose
/// benchmark interface has no Bolt (before rmp #518) is built without the
/// Bolt tasks. The choice follows from the tree, which [`build_inputs`]
/// already holds.
#[must_use]
pub fn feature_args(tree: &Path) -> &'static [&'static str] {
    if tree.join("src/bench/bolt.rs").is_file() {
        &[]
    } else {
        &["--no-default-features"]
    }
}

/// Builds the competitor `name` from `spec` (an lpg source tree, or a
/// revision of the repository), or reuses the cached binary of the same
/// build inputs ([`build_inputs`]).
#[allow(clippy::too_many_arguments)]
fn build(
    name: &str,
    spec: &str,
    id: &str,
    scratch_dir: &Path,
    results: &Path,
    root: &Path,
    keep: &[String],
    scratch: &mut Scratch,
) -> Result<(Build, Option<String>), String> {
    let harness = Path::new(env!("CARGO_MANIFEST_DIR"));
    let side_dir = scratch_dir.join(name);
    let input = if Path::new(spec).is_dir() {
        let t = std::fs::canonicalize(spec).map_err(|e| format!("{spec}: {e}"))?;
        if !t.join("Cargo.toml").is_file() || !t.join("src/lib.rs").is_file() {
            return Err(format!(
                "{} is not an lpg source tree (no Cargo.toml and src/lib.rs)",
                t.display()
            ));
        }
        TreeInput::Path(t)
    } else {
        TreeInput::Revision(run_cmd(
            Command::new("git")
                .arg("-C")
                .arg(&scratch.repo)
                .args(["rev-parse", "--verify", "--end-of-options"])
                .arg(format!("{spec}^{{commit}}")),
            &format!("resolve revision {spec:?}"),
        )?)
    };
    crate::profile::require("sha256sum")?;
    let cwd = std::env::current_dir().map_err(|e| format!("the current directory: {e}"))?;
    let env: Vec<_> = std::env::vars_os().collect();
    let keyed = build_inputs(harness, &input, &cwd, &env)
        .and_then(|text| hash_text(&text).map(|k| (k, text)));
    let (kind, commit) = match &input {
        TreeInput::Path(_) => ("path", None),
        TreeInput::Revision(c) => ("revision", Some(c.clone())),
    };
    let describe = |binary: &Path, tree: &str, sha256: &str, cache: &str, key: Option<&str>| {
        let size = std::fs::metadata(binary).map(|m| m.len()).ok();
        Build {
            json: json!({
                "kind": kind, "spec": spec, "commit": commit, "lpg_tree": tree,
                "binary": binary.display().to_string(), "binary_sha256": sha256, "binary_bytes": size,
                "profile": "lab", "harness_commit": env!("LPG_BENCH_COMMIT"),
                "cache": cache, "build_inputs_sha256": key,
            }),
            binary: binary.to_path_buf(),
        }
    };
    if let Ok((key, _)) = &keyed
        && let Some((binary, sha256)) = cache_lookup(root, key)
    {
        let tree = match &input {
            TreeInput::Path(t) => t.display().to_string(),
            TreeInput::Revision(c) => format!("revision {c} (cached build)"),
        };
        println!(
            "{name} ({kind} {spec}): cached binary {} of build inputs {key}",
            binary.display()
        );
        return Ok((
            describe(&binary, &tree, &sha256, "hit", Some(key)),
            Some(key.clone()),
        ));
    }
    let tree = match &input {
        TreeInput::Path(t) => t.clone(),
        TreeInput::Revision(commit) => {
            let wt = side_dir.join("lpg");
            std::fs::create_dir_all(&side_dir)
                .map_err(|e| format!("create {}: {e}", side_dir.display()))?;
            run_cmd(
                Command::new("git")
                    .arg("-C")
                    .arg(&scratch.repo)
                    .args(["worktree", "add", "--detach"])
                    .arg(&wt)
                    .arg(commit),
                "git worktree add",
            )?;
            scratch.worktrees.push(wt.clone());
            wt
        }
    };
    let copy = side_dir.join("lpg-bench");
    copy_harness(harness, &copy, &tree)?;
    let target = root.join(format!("compare-{id}-{name}"));
    scratch.dirs.push(target.clone());
    let log_path = results.join(format!("build-{name}.log"));
    let log = std::fs::File::create(&log_path)
        .map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    match &keyed {
        Ok((key, _)) => println!(
            "building {name} ({kind} {spec}) into {}; log {}; build inputs {key} not cached",
            target.display(),
            log_path.display()
        ),
        Err(e) => println!(
            "building {name} ({kind} {spec}) into {}; log {}; no cache: {e}",
            target.display(),
            log_path.display()
        ),
    }
    let status = Command::new("cargo")
        .args(["build", "--profile", "lab", "--manifest-path"])
        .arg(copy.join("Cargo.toml"))
        .args(feature_args(&tree))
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
    let mut binary = target.join("lab/lpg-bench");
    let sum = run_cmd(Command::new("sha256sum").arg(&binary), "sha256sum")?;
    let sha256 = sum.split_whitespace().next().unwrap_or_default().to_owned();
    // The inputs are hashed again after the build: a file changed while
    // it ran makes the binary's inputs unknown, so it is not cached.
    let (cache, key) = match keyed {
        Ok((key, text)) => match build_inputs(harness, &input, &cwd, &env) {
            Ok(again) if again == text => {
                match cache_store(
                    root,
                    &key,
                    &text,
                    &binary,
                    &sha256,
                    &format!("{id}-{name}"),
                    keep,
                ) {
                    Ok((cached, evicted)) => {
                        binary = cached;
                        for l in evicted {
                            println!("{l}");
                        }
                        ("miss: built and stored".to_owned(), Some(key))
                    }
                    Err(e) => (format!("miss: built, not stored: {e}"), None),
                }
            }
            Ok(_) => (
                "miss: built, not stored: a build input changed during the build".to_owned(),
                None,
            ),
            Err(e) => (format!("miss: built, not stored: {e}"), None),
        },
        Err(e) => (format!("unused: {e}"), None),
    };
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
    Ok((
        describe(
            &binary,
            &tree.display().to_string(),
            &sha256,
            &cache,
            key.as_deref(),
        ),
        key,
    ))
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

/// The extra profiled process of one competitor (rmp #317): the
/// competitor's binary runs `run <alg> --profile cpu|heap` with its
/// properties, in its work directory, on `seed`, as a competitor process
/// (no history record of its own). Its results are not summarized; its
/// result checks are verified against the measured processes' (`checks`),
/// and a mismatch voids the profile, not the comparison. Returns the
/// profile, or why it is unavailable.
#[allow(clippy::too_many_arguments)]
fn profile_competitor(
    profiler: crate::profile::Profiler,
    binary: &Path,
    alg: &Path,
    sets: &[(String, String)],
    work: &Path,
    results_root: &Path,
    seed: u64,
    side: &str,
    checks: &[CheckSet],
) -> SideProfile {
    let run_id = format!("{side}-profile");
    let dir = results_root.join(&run_id);
    let log_path = results_root.join(format!("{run_id}.log"));
    let outcome = (|| -> Result<Value, String> {
        let log = std::fs::File::create(&log_path)
            .map_err(|e| format!("create {}: {e}", log_path.display()))?;
        let log2 = log.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(binary);
        cmd.arg("run").arg(alg);
        for (k, v) in sets {
            cmd.arg("--set").arg(format!("{k}={v}"));
        }
        cmd.arg("--profile").arg(match profiler {
            crate::profile::Profiler::Heap => "heap",
            _ => "cpu",
        });
        let status = cmd
            .env("LPG_BENCH_WORK_DIR", work)
            .env("LPG_BENCH_RESULTS_DIR", results_root)
            .env("LPG_BENCH_RUN_ID", &run_id)
            .env("LPG_BENCH_SEED", seeds::format_seed(seed))
            .env(COMPETITOR_ENV, side)
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log2))
            .status()
            .map_err(|e| format!("start {}: {e}", binary.display()))?;
        if !status.success() {
            return Err(format!(
                "the profiled process failed: {}",
                process_error(&dir, &log_path, status)
            ));
        }
        let lines = crate::results::read(&dir.join("results.jsonl"))?;
        let pr = ProcessResults::from_lines(&lines)?;
        let mut all = checks.to_vec();
        all.push(CheckSet {
            side: format!("{side} (profiled process)"),
            iteration: 0,
            checks: pr.checks,
        });
        verify(&all).map_err(|e| format!("{e}; the profile is void"))?;
        let path = dir.join("hotspots.json");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    })();
    let warnings = std::fs::read_to_string(&log_path)
        .map(|t| harness_warnings(&t))
        .unwrap_or_default();
    SideProfile {
        name: side.to_owned(),
        dir: dir.display().to_string(),
        log: log_path.display().to_string(),
        hotspots: outcome,
        warnings,
    }
}

/// lpg-bench's own warnings in a profiled process's log (a build without
/// frame pointers, `main.rs` `profiled`), one line each. The profiler's
/// messages stay in the log, which the profile section names.
#[must_use]
pub fn harness_warnings(log: &str) -> Vec<String> {
    log.lines()
        .filter(|l| l.starts_with("WARNING: lpg-bench"))
        .map(str::to_owned)
        .collect()
}

/// Writes `compare.txt`, `compare.md` and `compare.json` into `dir`.
fn write_reports(dir: &Path, text: &str, md: &str, json: &Value) -> Result<(), String> {
    for (f, body) in [
        ("compare.txt", text.to_owned()),
        ("compare.md", md.to_owned()),
        (
            "compare.json",
            serde_json::to_string_pretty(json).unwrap_or_default(),
        ),
    ] {
        let p = dir.join(f);
        std::fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    Ok(())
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
    // rmp #317: a missing profiler is named before anything runs; no
    // weaker tool replaces it.
    if let Some(p) = args.profile {
        for t in p.tools() {
            crate::profile::require(t)?;
        }
    }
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
    let requested = iterations;
    let iterations = balanced_iterations(requested);
    let root_seed = seeds::root_seed()?;
    let static_seed = static_seed(root_seed);
    let stem = alg
        .file_stem()
        .map_or_else(|| "alg".to_owned(), |s| s.to_string_lossy().into_owned());
    let base = format!(
        "{}-compare-{stem}-{}",
        crate::results::utc_stamp(crate::results::now_secs()),
        seeds::format_seed(root_seed)
    );
    let work_base = std::env::var_os("LPG_BENCH_WORK_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or(
            "LPG_BENCH_WORK_DIR is not set: it names the directory of the run's database files",
        )?;
    let scratch_base = std::env::var_os("LPG_BENCH_SCRATCH_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| std::env::temp_dir().join("lpg-bench"), PathBuf::from);
    // rmp #324: the comparison id is claimed exclusively in the results,
    // work and scratch roots alike, as `run` claims its own (rmp #310): two
    // comparisons started in the same second never share a directory.
    let id = crate::results::claim_dirs(&[results_root, &work_base, &scratch_base], &base)?;
    let dir = results_root.join(&id);
    println!("LPG_BENCH_SEED={}", seeds::format_seed(root_seed));
    println!("comparison id: {id}; results: {}", dir.display());
    println!(
        "static seed (task selection): {}",
        seeds::format_seed(static_seed)
    );
    if iterations != requested {
        println!(
            "iterations: {requested} requested, {iterations} run: an even count runs each \
             competitor first and second equally often (rmp #278)"
        );
    }
    for (i, c) in configs.iter().enumerate() {
        // A static seed the user set wins (TS-30 Properties).
        if c.get_str("tasks.static.seed").is_none() {
            sets[i].push((
                "tasks.static.seed".to_owned(),
                seeds::format_seed(static_seed),
            ));
        }
    }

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
    let root = target_root(Path::new(env!("CARGO_MANIFEST_DIR")))?;
    std::fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
    std::fs::create_dir_all(&scratch_dir)
        .map_err(|e| format!("create {}: {e}", scratch_dir.display()))?;
    scratch.dirs.push(scratch_dir.clone());
    std::fs::create_dir_all(&work_base)
        .map_err(|e| format!("create {}: {e}", work_base.display()))?;
    scratch.dirs.push(work_root.clone());
    let work = [work_root.join(WORK_NAMES[0]), work_root.join(WORK_NAMES[1])];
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
        ("build".to_owned(), root.clone()),
        ("scratch".to_owned(), scratch_base.clone()),
        ("work".to_owned(), work_base.clone()),
    ];
    for (label, p) in &scratch.space_paths {
        println!("{}", space_line(&format!("before ({label})"), p));
    }

    let result = (|| -> Result<Outcome, String> {
        let (b, b_key) = build(
            names[0],
            &args.baseline,
            &id,
            &scratch_dir,
            &dir,
            &root,
            &[],
            &mut scratch,
        )?;
        let c = match &args.candidate {
            Some(spec) => Some(
                build(
                    names[1],
                    spec,
                    &id,
                    &scratch_dir,
                    &dir,
                    &root,
                    &b_key.into_iter().collect::<Vec<_>>(),
                    &mut scratch,
                )?
                .0,
            ),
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
        // The last iteration's report files, which a profile section
        // extends (rmp #317).
        let mut last_files: Option<(String, String, Value)> = None;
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
            let order = order_line(i);
            let text = format!("{}\n{order}\n", r.text().trim_end());
            let mut json = r.json();
            if let Some(o) = json.as_object_mut() {
                o.insert("order".to_owned(), json!(order));
                o.insert("iterations_requested".to_owned(), json!(requested));
            }
            let md = format!("{}\n\n{order}\n", r.markdown().trim_end());
            write_reports(&dir, &text, &md, &json)?;
            println!("{text}");
            report = Some(r);
            last_files = Some((text, md, json));
        }
        let report = report.ok_or("no iteration ran")?;
        if let (Some(profiler), Some((text, md, mut json))) = (args.profile, last_files) {
            // rmp #317: one profiled process per competitor, the same seed
            // for both, after every measured process.
            let seed = seeds::stream_seed(root_seed, "compare/profile");
            let name = match profiler {
                crate::profile::Profiler::Heap => "heap",
                _ => "cpu",
            };
            println!(
                "profiling each competitor (--profile {name}): seed {}",
                seeds::format_seed(seed)
            );
            let sides: [SideProfile; 2] = std::array::from_fn(|k| {
                if args.cold
                    && let Ok((f, by)) = evict_os_cache(&work[k])
                {
                    println!(
                        "  cold: OS cache dropped for {f} files, {by} bytes of {}",
                        names[k]
                    );
                }
                profile_competitor(
                    profiler,
                    builds[k].0,
                    &alg,
                    &sets[k],
                    &work[k],
                    &dir,
                    seed,
                    names[k],
                    &check_sets,
                )
            });
            let inline_note = if profiler == crate::profile::Profiler::Heap {
                crate::profile::HEAP_INLINE_NOTE.to_owned()
            } else {
                // The note of the binaries that profiled, else this one's.
                sides
                    .iter()
                    .find_map(|s| {
                        s.hotspots.as_ref().ok()?["inline_frames"]
                            .as_str()
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| crate::profile::INLINE_NOTE.to_owned())
            };
            let p = ProfileReport {
                profiler: name.to_owned(),
                seed: seeds::format_seed(seed),
                inline_note,
                sides,
            };
            let section = p.text();
            if let Some(o) = json.as_object_mut() {
                o.insert("profile".to_owned(), p.json());
            }
            write_reports(
                &dir,
                &format!("{text}{section}"),
                &format!("{md}{}", p.markdown()),
                &json,
            )?;
            println!("{section}");
        }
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
