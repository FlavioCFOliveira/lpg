//! The environment fingerprint and the noise warnings (TS-30 Benchmark
//! framework, Environment and storage; rmp #117).
//!
//! As luceneutil records the machine of each run (`src/python/
//! nightlyBench.py` @ `0617f58`, `get_cpu_info` `:130`, `get_disk_info`
//! `:153`; Apache-2.0): CPU model, cores, threads, governor, boost, clock
//! source, kernel, RAM, swap, load average before the run, `rustc -V`,
//! cargo profile and flags, the `lpg` commit with `-dirty`, the file-system
//! type and source of `LPG_BENCH_WORK_DIR` (`findmnt`), the device model,
//! and the database options of the run. Every field a source cannot give
//! is stored as unavailable with its reason. The host is read through
//! [`Host`], so that tests stub every source and check each warning rule.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

use crate::config::Config;
use crate::probes::Measure;

/// The sources of the fingerprint.
pub trait Host {
    /// The text of a file.
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    fn read(&self, path: &str) -> Result<String, String>;

    /// The names in a directory.
    ///
    /// # Errors
    ///
    /// The directory cannot be listed.
    fn list(&self, dir: &str) -> Result<Vec<String>, String>;

    /// The standard output of a command that must succeed.
    ///
    /// # Errors
    ///
    /// The command cannot run or fails; the error names it.
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String>;

    /// The CPUs the calling thread may run on (`sched_getaffinity(2)`),
    /// ascending (rmp #324).
    ///
    /// # Errors
    ///
    /// The system call fails.
    fn affinity(&self) -> Result<Vec<usize>, String>;
}

/// The machine the run is on.
pub struct RealHost;

impl Host for RealHost {
    fn affinity(&self) -> Result<Vec<usize>, String> {
        let set = rustix::thread::sched_getaffinity(None)
            .map_err(|e| format!("sched_getaffinity: {e}"))?;
        Ok((0..rustix::thread::CpuSet::MAX_CPU)
            .filter(|&c| set.is_set(c))
            .collect())
    }

    fn read(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))
    }

    fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map_err(|e| format!("list {dir}: {e}"))?
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        Ok(v)
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("run {program}: {e} (is {program} installed?)"))?;
        if !out.status.success() {
            return Err(format!(
                "{program} {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The fingerprint of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Fingerprint {
    /// `/proc/cpuinfo` `model name`.
    pub cpu_model: Measure<String>,
    /// Distinct (physical id, core id) pairs.
    pub cores: Measure<u64>,
    /// Logical processors.
    pub threads: Measure<u64>,
    /// The distinct `scaling_governor` values of the CPUs.
    pub governors: Measure<BTreeSet<String>>,
    /// Whether boost is on.
    pub boost: Measure<bool>,
    /// The current clock source.
    pub clock_source: Measure<String>,
    /// `osrelease` and `version`.
    pub kernel: Measure<String>,
    /// `MemTotal`, KiB.
    pub ram_kib: Measure<u64>,
    /// `SwapTotal` and `SwapFree`, KiB.
    pub swap_kib: Measure<(u64, u64)>,
    /// `/proc/loadavg` before the run.
    pub load_avg: Measure<[f64; 3]>,
    /// The compiler that built the binary.
    pub rustc: String,
    /// The cargo profile and flags of the binary.
    pub profile: BTreeMap<String, String>,
    /// The `lpg` commit, `-dirty` when the tree differed from it.
    pub commit: String,
    /// `LPG_BENCH_WORK_DIR`.
    pub work_dir: Option<String>,
    /// Its file-system type and source (`findmnt`).
    pub fs: Measure<(String, String)>,
    /// The model of the device under the work directory.
    pub device_model: Measure<String>,
    /// The CPUs the process may run on (`sched_getaffinity`, rmp #324):
    /// a run under `taskset` or a CPU set is another environment.
    pub cpus_allowed: Measure<Vec<usize>>,
    /// The database options of the run: `memory.cap`, `tuning.*` and the
    /// metrics sink.
    pub database_options: BTreeMap<String, String>,
}

/// The fingerprint and its warnings.
#[derive(Debug, Clone, PartialEq)]
pub struct Environment {
    /// The fingerprint.
    pub fingerprint: Fingerprint,
    warnings: Vec<String>,
}

fn meminfo(text: &str, key: &str) -> Result<u64, String> {
    let v = text
        .lines()
        .find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix(':')))
        .ok_or_else(|| format!("/proc/meminfo has no {key}"))?;
    v.trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .map_err(|e| format!("/proc/meminfo {key}: {e}"))
}

/// Parses `/proc/cpuinfo`: model, cores, logical processors.
fn cpuinfo(text: &str) -> (Measure<String>, Measure<u64>, Measure<u64>) {
    let mut model = None;
    let mut threads = 0u64;
    let mut cores = BTreeSet::new();
    let mut phys = String::new();
    for block in text.split("\n\n") {
        let mut core = None;
        for l in block.lines() {
            let Some((k, v)) = l.split_once(':') else {
                continue;
            };
            match k.trim() {
                "processor" => threads += 1,
                "model name" if model.is_none() => model = Some(v.trim().to_owned()),
                "physical id" => phys = v.trim().to_owned(),
                "core id" => core = Some(v.trim().to_owned()),
                _ => {}
            }
        }
        if let Some(c) = core {
            cores.insert((phys.clone(), c));
        }
    }
    (
        model.ok_or_else(|| "/proc/cpuinfo has no `model name`".to_owned()),
        if cores.is_empty() {
            Err("/proc/cpuinfo has no `core id`".to_owned())
        } else {
            Ok(cores.len() as u64)
        },
        if threads == 0 {
            Err("/proc/cpuinfo lists no processor".to_owned())
        } else {
            Ok(threads)
        },
    )
}

fn boost(h: &dyn Host) -> Measure<bool> {
    let flag = |s: String| s.trim() == "1";
    if let Ok(s) = h.read("/sys/devices/system/cpu/cpufreq/boost") {
        return Ok(flag(s));
    }
    if let Ok(s) = h.read("/sys/devices/system/cpu/intel_pstate/no_turbo") {
        return Ok(!flag(s));
    }
    let policies = h.list("/sys/devices/system/cpu/cpufreq")?;
    let mut any = None;
    for p in policies.iter().filter(|p| p.starts_with("policy")) {
        if let Ok(s) = h.read(&format!("/sys/devices/system/cpu/cpufreq/{p}/boost")) {
            any = Some(any.unwrap_or(false) | flag(s));
        }
    }
    any.ok_or_else(|| {
        "no boost control found (cpufreq/boost, intel_pstate/no_turbo, policy*/boost)".to_owned()
    })
}

fn governors(h: &dyn Host) -> Measure<BTreeSet<String>> {
    let cpus = h.list("/sys/devices/system/cpu")?;
    let mut set = BTreeSet::new();
    for c in cpus.iter().filter(|c| {
        c.strip_prefix("cpu")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }) {
        if let Ok(g) = h.read(&format!(
            "/sys/devices/system/cpu/{c}/cpufreq/scaling_governor"
        )) {
            set.insert(g.trim().to_owned());
        }
    }
    if set.is_empty() {
        Err("no CPU exposes cpufreq/scaling_governor".to_owned())
    } else {
        Ok(set)
    }
}

fn filesystem(h: &dyn Host, dir: &Path) -> Measure<(String, String)> {
    let d = dir.to_string_lossy();
    let out = h.run("findmnt", &["-J", "-o", "FSTYPE,SOURCE", "-T", &d])?;
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("findmnt output: {e}"))?;
    let fs = v
        .get("filesystems")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or("findmnt listed no file system")?;
    let s = |k: &str| fs.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    Ok((s("fstype"), s("source")))
}

fn device_model(h: &dyn Host, source: &str) -> Measure<String> {
    if !source.starts_with("/dev/") {
        return Err(format!("the source {source:?} is not a block device"));
    }
    let parent = h.run("lsblk", &["-ndo", "PKNAME", source])?;
    let parent = parent.trim();
    let dev = if parent.is_empty() {
        source.trim_start_matches("/dev/")
    } else {
        parent
    };
    h.read(&format!("/sys/block/{dev}/device/model"))
        .map(|m| m.trim().to_owned())
}

impl Environment {
    /// Collects the fingerprint from `h`, for a run of `config` with work
    /// directory `work_dir`.
    #[must_use]
    pub fn collect(h: &dyn Host, config: &Config, work_dir: Option<&Path>) -> Environment {
        let (cpu_model, cores, threads) = match h.read("/proc/cpuinfo") {
            Ok(t) => cpuinfo(&t),
            Err(e) => (Err(e.clone()), Err(e.clone()), Err(e)),
        };
        let mem = h.read("/proc/meminfo");
        let fs = work_dir.map_or_else(
            || Err("no work directory (LPG_BENCH_WORK_DIR)".to_owned()),
            |d| filesystem(h, d),
        );
        let device_model = match &fs {
            Ok((_, src)) => device_model(h, src),
            Err(e) => Err(e.clone()),
        };
        let mut profile = BTreeMap::new();
        profile.insert(
            "profile_dir".into(),
            env!("LPG_BENCH_PROFILE_DIR").to_owned(),
        );
        profile.insert("PROFILE".into(), env!("LPG_BENCH_PROFILE").to_owned());
        profile.insert("opt_level".into(), env!("LPG_BENCH_OPT_LEVEL").to_owned());
        profile.insert("debug".into(), env!("LPG_BENCH_DEBUG").to_owned());
        profile.insert("rustflags".into(), env!("LPG_BENCH_RUSTFLAGS").to_owned());
        let mut database_options: BTreeMap<String, String> = config
            .resolved()
            .into_iter()
            .filter(|(k, _)| k == "memory.cap" || k.starts_with("tuning."))
            .collect();
        database_options.insert(
            "metrics".into(),
            "lpg-bench MetricsAggregator (Options::with_metrics)".into(),
        );
        database_options.insert(
            "storage".into(),
            "FsStorage behind the counting Storage wrapper".into(),
        );
        let fingerprint = Fingerprint {
            cpu_model,
            cores,
            threads,
            governors: governors(h),
            boost: boost(h),
            clock_source: h
                .read("/sys/devices/system/clocksource/clocksource0/current_clocksource")
                .map(|s| s.trim().to_owned()),
            kernel: h.read("/proc/sys/kernel/osrelease").and_then(|r| {
                let v = h.read("/proc/sys/kernel/version")?;
                Ok(format!("{} {}", r.trim(), v.trim()))
            }),
            ram_kib: mem.clone().and_then(|t| meminfo(&t, "MemTotal")),
            swap_kib: mem.and_then(|t| Ok((meminfo(&t, "SwapTotal")?, meminfo(&t, "SwapFree")?))),
            load_avg: h.read("/proc/loadavg").and_then(|t| {
                let v: Vec<f64> = t
                    .split_whitespace()
                    .take(3)
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("/proc/loadavg: {e}"))?;
                <[f64; 3]>::try_from(v)
                    .map_err(|_| "/proc/loadavg has fewer than 3 fields".to_owned())
            }),
            rustc: env!("LPG_BENCH_RUSTC").to_owned(),
            profile,
            commit: env!("LPG_BENCH_COMMIT").to_owned(),
            work_dir: work_dir.map(|d| d.display().to_string()),
            fs,
            device_model,
            database_options,
            cpus_allowed: h.affinity(),
        };
        let warnings = warnings(&fingerprint);
        Environment {
            fingerprint,
            warnings,
        }
    }

    /// The noise warnings.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Whether the work directory is on `tmpfs` (or `ramfs`): its I/O and
    /// durability figures are "tmpfs: not representative".
    #[must_use]
    pub fn tmpfs(&self) -> bool {
        self.fingerprint
            .fs
            .as_ref()
            .is_ok_and(|(t, _)| t == "tmpfs" || t == "ramfs")
    }

    /// The environment record of the results file.
    #[must_use]
    pub fn json(&self) -> Value {
        let f = &self.fingerprint;
        let m = |r: Result<Value, String>| r.unwrap_or_else(|e| json!({ "unavailable": e }));
        json!({
            "cpu_model": m(f.cpu_model.clone().map(Value::from)),
            "cores": m(f.cores.clone().map(Value::from)),
            "threads": m(f.threads.clone().map(Value::from)),
            "governors": m(f.governors.clone().map(|g| json!(g))),
            "boost": m(f.boost.clone().map(Value::from)),
            "clock_source": m(f.clock_source.clone().map(Value::from)),
            "kernel": m(f.kernel.clone().map(Value::from)),
            "ram_kib": m(f.ram_kib.clone().map(Value::from)),
            "swap_kib": m(f.swap_kib.clone().map(|(t, fr)| json!({ "total": t, "free": fr }))),
            "load_avg": m(f.load_avg.clone().map(|l| json!(l))),
            "rustc": f.rustc,
            "cargo_profile": f.profile,
            "lpg_commit": f.commit,
            "work_dir": f.work_dir,
            "work_dir_fs": m(f.fs.clone().map(|(t, s)| json!({ "type": t, "source": s }))),
            "device_model": m(f.device_model.clone().map(Value::from)),
            "cpus_allowed": m(f.cpus_allowed.clone().map(|c| {
                json!({ "count": c.len(), "list": cpu_list_text(&c) })
            })),
            "database_options": f.database_options,
            "tmpfs_not_representative": self.tmpfs(),
            "warnings": self.warnings,
        })
    }

    /// The fingerprint as printed at the start of a run.
    #[must_use]
    pub fn text(&self) -> String {
        let mut s = String::from("------------> environment\n");
        if let Value::Object(m) = self.json() {
            for (k, v) in m {
                if k != "warnings" {
                    s.push_str(&format!("{k} = {v}\n"));
                }
            }
        }
        for w in &self.warnings {
            s.push_str(&format!("NOISE: {w}\n"));
        }
        s
    }
}

/// A CPU list in the kernel's list format (`0-3,8`), ascending CPUs
/// given. Pure.
#[must_use]
pub fn cpu_list_text(cpus: &[usize]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < cpus.len() {
        let mut j = i;
        while j + 1 < cpus.len() && cpus[j + 1] == cpus[j] + 1 {
            j += 1;
        }
        parts.push(if j > i {
            format!("{}-{}", cpus[i], cpus[j])
        } else {
            cpus[i].to_string()
        });
        i = j + 1;
    }
    parts.join(",")
}

/// The noise warnings of a fingerprint (TS-30: governor not
/// `performance`, boost on, load average above 0.5, swap in use, work
/// directory on `tmpfs`; rmp #324: fewer allowed CPUs than logical
/// processors). A check whose source is unavailable is itself a warning,
/// never a silent pass.
#[must_use]
pub fn warnings(f: &Fingerprint) -> Vec<String> {
    let mut w = Vec::new();
    match &f.governors {
        Ok(g) if g.iter().all(|x| x == "performance") => {}
        Ok(g) => w.push(format!(
            "CPU frequency governor is not `performance`: {}",
            g.iter().cloned().collect::<Vec<_>>().join(", ")
        )),
        Err(e) => w.push(format!("governor not checked: {e}")),
    }
    match &f.boost {
        Ok(true) => w.push("CPU boost is on".to_owned()),
        Ok(false) => {}
        Err(e) => w.push(format!("boost not checked: {e}")),
    }
    match &f.load_avg {
        Ok(l) if l[0] > 0.5 => w.push(format!("load average {:.2} is above 0.5", l[0])),
        Ok(_) => {}
        Err(e) => w.push(format!("load average not checked: {e}")),
    }
    match &f.swap_kib {
        Ok((t, fr)) if t > fr => w.push(format!("swap in use: {} KiB", t - fr)),
        Ok(_) => {}
        Err(e) => w.push(format!("swap not checked: {e}")),
    }
    match &f.fs {
        Ok((t, _)) if t == "tmpfs" || t == "ramfs" => w.push(format!(
            "work directory on {t}: I/O and durability figures are not representative"
        )),
        Ok(_) => {}
        Err(e) => w.push(format!("work directory file system not checked: {e}")),
    }
    match (&f.cpus_allowed, &f.threads) {
        (Ok(c), Ok(t)) if (c.len() as u64) < *t => w.push(format!(
            "the process may run on {} of the {t} logical processors (CPU affinity {}): \
             concurrent threads share fewer CPUs than the machine has",
            c.len(),
            cpu_list_text(c)
        )),
        (Ok(_), _) => {}
        (Err(e), _) => w.push(format!("CPU affinity not checked: {e}")),
    }
    w
}
