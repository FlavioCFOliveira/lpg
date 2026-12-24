//! Shared helpers: counting test tasks, quiet run options, scratch
//! directories that are deleted when dropped.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lpg_bench::Benchmark;
use lpg_bench::run::RunOptions;
use lpg_bench::stats::TaskStats;
use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// Run options for a test: quiet, the given seed, no work directory.
pub fn opts(seed: u64) -> RunOptions {
    let mut o = RunOptions::new(seed);
    o.quiet = true;
    o
}

/// A directory deleted (with its content) when dropped, also after a
/// failed assertion.
pub struct Scratch(pub PathBuf);

impl Scratch {
    /// `<base>/<name>-<pid>`, created empty.
    pub fn new(base: &str, name: &str) -> Scratch {
        let p = Path::new(base).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create the scratch directory");
        Scratch(p)
    }

    /// Graph data of a CPU or memory test (`/tmp/lpgram/<run>`).
    pub fn ram(name: &str) -> Scratch {
        Scratch::new("/tmp/lpgram", name)
    }

    /// Graph data of an I/O test, on persistent storage.
    pub fn disk(name: &str) -> Scratch {
        Scratch::new("/data/tmp/lpg-lab", name)
    }

    /// Files that are not graph data (results, logs) in the session
    /// scratch area.
    pub fn results(name: &str) -> Scratch {
        Scratch::new(&results_base(), name)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        // The run's inputs live next to the work directory
        // (`<LPG_BENCH_WORK_DIR>.inputs`, rmp #119 DECISION 1608).
        let mut inputs = self.0.clone().into_os_string();
        inputs.push(".inputs");
        let _ = std::fs::remove_dir_all(inputs);
    }
}

/// `LPG_BENCH_RESULTS_DIR` of the test run (set by the test script),
/// else the system temporary directory; never `~/.cache/lpg/bench`.
pub fn results_base() -> String {
    std::env::var("LPG_BENCH_RESULTS_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("lpg-bench-tests")
                .display()
                .to_string()
        })
}

/// What the counting tasks saw.
#[derive(Default)]
pub struct Log {
    /// `do_logic` calls per task name.
    pub calls: Mutex<std::collections::BTreeMap<String, u64>>,
    /// `(name, CLOCK_MONOTONIC at do_logic start, thread path)` of every call.
    pub starts: Mutex<Vec<(String, u64, String)>>,
    /// Values a task recorded (draws, property values).
    pub values: Mutex<Vec<(String, String)>>,
    pub total: AtomicU64,
}

impl Log {
    pub fn calls(&self, name: &str) -> u64 {
        self.calls.lock().unwrap().get(name).copied().unwrap_or(0)
    }
    pub fn values(&self) -> Vec<(String, String)> {
        self.values.lock().unwrap().clone()
    }
}

type Logic = Arc<dyn Fn(&mut TaskCtx<'_>, &Log) -> Result<u64, TaskError> + Send + Sync>;

#[derive(Clone)]
struct FnTask {
    name: String,
    log: Arc<Log>,
    logic: Logic,
}

impl PerfTask for FnTask {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let t = lpg_bench::probes::mono_ns();
        self.log
            .starts
            .lock()
            .unwrap()
            .push((self.name.clone(), t, ctx.thread.to_owned()));
        *self
            .log
            .calls
            .lock()
            .unwrap()
            .entry(self.name.clone())
            .or_default() += 1;
        self.log.total.fetch_add(1, Ordering::Relaxed);
        (self.logic)(ctx, &self.log)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// Registers `name` as a task running `logic` (no parameters accepted).
pub fn add(
    r: &mut Registry,
    log: &Arc<Log>,
    name: &str,
    logic: impl Fn(&mut TaskCtx<'_>, &Log) -> Result<u64, TaskError> + Send + Sync + 'static,
) {
    let logic: Logic = Arc::new(logic);
    let log = Arc::clone(log);
    let n = name.to_owned();
    r.register(name, move |s: &TaskSpec| {
        lpg_bench::task::no_params(s)?;
        Ok(Box::new(FnTask {
            name: n.clone(),
            log: Arc::clone(&log),
            logic: Arc::clone(&logic),
        }) as Box<dyn PerfTask>)
    });
}

/// The built-in registry plus the counting tasks:
/// * `Count`, `CountA`: 1 record; `CountB`: 2 records;
/// * `Pull`: the next element batch of the run's element maker, records =
///   its length (ends `: *` at the end of the source);
/// * `Draw`: records one draw of the thread's generator;
/// * `Prop`: records the value of the property `x`;
/// * `Busy`: spins 50 ms; `Sleep`: sleeps 50 ms.
pub fn registry(log: &Arc<Log>) -> Registry {
    let mut r = Registry::builtin();
    add(&mut r, log, "Count", |_, _| Ok(1));
    add(&mut r, log, "CountA", |_, _| Ok(1));
    add(&mut r, log, "CountB", |_, _| Ok(2));
    add(&mut r, log, "Pull", |ctx, _| {
        let run = ctx.run;
        let b = run.sources().elements(run)?.next_batch()?;
        Ok(b.len() as u64)
    });
    add(&mut r, log, "Draw", |ctx, log| {
        let v = rand::Rng::next_u64(ctx.rng);
        log.values
            .lock()
            .unwrap()
            .push((ctx.thread.to_owned(), v.to_string()));
        Ok(1)
    });
    add(&mut r, log, "Prop", |ctx, log| {
        let v = ctx.run.config().get_str("x").unwrap_or("-").to_owned();
        log.values.lock().unwrap().push(("x".into(), v));
        Ok(1)
    });
    add(&mut r, log, "Busy", |_, _| {
        let end = lpg_bench::probes::mono_ns() + 50_000_000;
        let mut x = 0u64;
        while lpg_bench::probes::mono_ns() < end {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        Ok(1)
    });
    add(&mut r, log, "Sleep", |_, _| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        Ok(1)
    });
    r
}

/// Parses and runs `text` with the counting registry; returns the
/// benchmark (for its statistics) and its record count.
pub fn run(text: &str, seed: u64) -> (Benchmark, Arc<Log>, u64) {
    let log = Arc::new(Log::default());
    let reg = registry(&log);
    let mut b = Benchmark::from_text(text, &[], &reg, opts(seed)).expect("build the benchmark");
    let n = b.execute().expect("run the benchmark");
    (b, log, n)
}

/// The statistics of the runs named `name`.
pub fn stats_of(b: &Benchmark, name: &str) -> Vec<TaskStats> {
    b.run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name == name)
        .collect()
}

/// The properties of a 10-element synthetic source read one element per
/// batch, not forever.
pub const TEN_ITEMS: &str = "print.props=false\ngraph.source=synthetic\nsynthetic.nodes=10\n\
synthetic.edges=0\nsynthetic.types=1\nsynthetic.skew=0\nbatch.size=1\nsource.forever=false\n\
log.step=0\n";

/// A run of the `lpg-bench` binary.
pub struct BinRun {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    /// The results file's lines, when the run wrote one.
    pub lines: Vec<serde_json::Value>,
    /// The results directory (deleted on drop).
    pub results: Scratch,
}

impl BinRun {
    /// The values of the log lines starting with `prefix`.
    pub fn log_lines(&self, prefix: &str) -> Vec<String> {
        self.stdout
            .lines()
            .filter(|l| l.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    }

    /// The task_stat lines named `name`.
    pub fn stats(&self, name: &str) -> Vec<serde_json::Value> {
        self.lines
            .iter()
            .filter(|l| l["type"] == "task_stat" && l["name"] == name)
            .cloned()
            .collect()
    }

    pub fn all(&self) -> String {
        format!("{}\n--- stderr ---\n{}", self.stdout, self.stderr)
    }
}

/// Runs `lpg-bench run <alg>` with `text` as the algorithm (written next
/// to the results), work directory `work`, seed 1, and `args`/`envs`.
pub fn bin(name: &str, text: &str, work: &Path, args: &[&str], envs: &[(&str, &str)]) -> BinRun {
    let results = Scratch::results(&format!("bin-{name}"));
    let alg = results.path().join(format!("{name}.alg"));
    std::fs::write(&alg, text).unwrap();
    bin_file(&alg, results, work, args, envs)
}

/// As [`bin`] for an existing algorithm file.
pub fn bin_file(
    alg: &Path,
    results: Scratch,
    work: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> BinRun {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lpg-bench"));
    cmd.arg("run").arg(alg).args(args);
    cmd.env("LPG_BENCH_WORK_DIR", work)
        .env("LPG_BENCH_RESULTS_DIR", results.path())
        .env("LPG_BENCH_SEED", "1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run lpg-bench");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let lines = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("results: "))
        .map(|p| lpg_bench::results::read(Path::new(p.trim())).unwrap_or_default())
        .unwrap_or_default();
    BinRun {
        ok: out.status.success(),
        stdout,
        stderr,
        lines,
        results,
    }
}

/// Run options with a work directory.
pub fn opts_in(seed: u64, work: &Path) -> RunOptions {
    let mut o = opts(seed);
    o.work_dir = Some(work.to_path_buf());
    o
}

/// The properties of a synthetic graph of `nodes` nodes and `edges`
/// edges over 2 types, skew 1, and a 64 MiB cap.
pub fn synthetic(nodes: u64, edges: u64) -> String {
    format!(
        "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.nodes={nodes}\n\
         synthetic.edges={edges}\nsynthetic.types=2\nsynthetic.skew=1.0\nbatch.size=5000\nmemory.cap=64M\n"
    )
}
