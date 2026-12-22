//! CPU affinity, samplers and profilers (TS-30 Benchmark framework,
//! Environment and storage; rmp #117).
//!
//! * `cpu.affinity` (a CPU list such as `0-3,8`) pins the calling thread
//!   before any other thread exists; Linux threads inherit their creator's
//!   mask (`sched_setaffinity(2)`), so every benchmark thread, tokio's and
//!   lpg's included, runs on those CPUs.
//! * Samplers (property `samplers=vmstat,pidstat`): `vmstat -n 1` and
//!   `pidstat -h -r -u -d -w -p <pid> 1` logs per process iteration, as
//!   luceneutil logs `vmstat` per run (`src/python/benchUtil.py` @
//!   `0617f58`, `run`, `:912-951`; Apache-2.0).
//! * Profilers (`--profile cpu|heap`): the process runs again under `perf
//!   record --call-graph fp -k CLOCK_MONOTONIC` or `heaptrack` (the re-execution is in
//!   `main.rs`); `perf script` output, streamed once into folded stacks
//!   (`inferno-collapse-perf`) and the hot spots per task (rmp #245), and
//!   an `inferno-flamegraph` SVG follow. The
//!   perf clock is `CLOCK_MONOTONIC`, the clock of the task marks
//!   (`mono_start_ns`, `mono_end_ns`, `tid` of every task stat in the
//!   results file), so that each sample can be attributed to the task
//!   running (rmp #193). Stacks are unwound by frame pointers: lpg-bench
//!   builds carry them (`tools/lpg-bench/.cargo/config.toml`, `-C
//!   force-frame-pointers=yes`; rustc's shipped std has them too), while
//!   DWARF unwinding of perf's copied stack failed through tokio's stacks
//!   and left lpg's callers unresolved (long-run step 2, rmp #127).
//!
//! A missing tool is reported by name; there is no fallback to a weaker
//! tool (`CLAUDE.md`, Profiling tooling).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Parses a CPU list: comma-separated CPUs or ranges `a-b`.
///
/// # Errors
///
/// An empty or malformed list.
pub fn parse_cpu_list(text: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let bad = || format!("cpu.affinity: not a CPU or range: {part:?}");
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (usize, usize) = (
                    a.trim().parse().map_err(|_| bad())?,
                    b.trim().parse().map_err(|_| bad())?,
                );
                if a > b {
                    return Err(bad());
                }
                out.extend(a..=b);
            }
            None => out.push(part.parse().map_err(|_| bad())?),
        }
    }
    if out.is_empty() {
        return Err(format!("cpu.affinity: an empty CPU list: {text:?}"));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Pins the calling thread to `cpus`.
///
/// # Errors
///
/// A CPU beyond the set's capacity, or the system call's error.
pub fn set_affinity(cpus: &[usize]) -> Result<(), String> {
    let mut set = rustix::thread::CpuSet::new();
    for &c in cpus {
        if c >= rustix::thread::CpuSet::MAX_CPU {
            return Err(format!("cpu.affinity: CPU {c} is beyond the CPU set"));
        }
        set.set(c);
    }
    rustix::thread::sched_setaffinity(None, &set)
        .map_err(|e| format!("cpu.affinity: sched_setaffinity({cpus:?}): {e}"))
}

/// Fails, naming the tool, when `program` is not on `PATH`.
///
/// # Errors
///
/// The tool is missing.
pub fn require(program: &str) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            format!("the tool `{program}` is not installed or not on PATH; no weaker tool is used in its place")
        })
}

/// The running samplers of a process.
pub struct Samplers {
    children: Vec<(String, Child)>,
}

impl Samplers {
    /// Starts the samplers named in `list` (`vmstat`, `pidstat`), writing
    /// `<name>.log` into `dir`.
    ///
    /// # Errors
    ///
    /// An unknown sampler, a missing tool, or a log that cannot be created.
    pub fn start(list: &str, dir: &Path) -> Result<Samplers, String> {
        let pid = std::process::id().to_string();
        let mut children = Vec::new();
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let args: Vec<String> = match name {
                "vmstat" => vec!["-n".into(), "1".into()],
                "pidstat" => ["-h", "-r", "-u", "-d", "-w", "-p", &pid, "1"]
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
                other => {
                    return Err(format!(
                        "samplers: unknown sampler {other:?} (vmstat, pidstat)"
                    ));
                }
            };
            let program = require(name)?;
            std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
            let log = dir.join(format!("{name}.log"));
            let f = std::fs::File::create(&log)
                .map_err(|e| format!("create {}: {e}", log.display()))?;
            let child = Command::new(program)
                .args(&args)
                .stdout(Stdio::from(f))
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("start {name}: {e}"))?;
            children.push((name.to_owned(), child));
        }
        Ok(Samplers { children })
    }

    /// Stops every sampler (SIGTERM) and waits for it.
    pub fn stop(self) {
        for (_, mut c) in self.children {
            if let Some(pid) = i32::try_from(c.id())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            let _ = c.wait();
        }
    }
}

/// A profiler of `--profile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profiler {
    /// `perf record --call-graph fp`, folded stacks and a flame graph.
    Cpu,
    /// A `heaptrack` recording.
    Heap,
    /// `--trace io` (rmp #192): `strace -f -c` of the file and I/O system
    /// calls, a syscall table next to the results.
    Io,
}

impl Profiler {
    /// Parses `cpu` or `heap`.
    ///
    /// # Errors
    ///
    /// Any other text.
    pub fn parse(text: &str) -> Result<Profiler, String> {
        match text {
            "cpu" => Ok(Profiler::Cpu),
            "heap" => Ok(Profiler::Heap),
            o => Err(format!("--profile takes `cpu` or `heap`, not {o:?}")),
        }
    }

    /// The tools it needs, each checked before the run.
    #[must_use]
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Profiler::Cpu => &["perf", "inferno-collapse-perf", "inferno-flamegraph"],
            Profiler::Heap => &["heaptrack"],
            Profiler::Io => &["strace"],
        }
    }

    /// The command that runs `exe args` under the profiler, writing into
    /// `dir`.
    #[must_use]
    pub fn command(self, dir: &Path, exe: &Path, args: &[String]) -> Command {
        let mut c;
        match self {
            Profiler::Cpu => {
                c = Command::new("perf");
                c.args([
                    "record",
                    "--call-graph",
                    "fp",
                    "-k",
                    "CLOCK_MONOTONIC",
                    "-o",
                ])
                .arg(dir.join("perf.data"))
                .arg("--");
            }
            Profiler::Heap => {
                c = Command::new("heaptrack");
                c.arg("-o").arg(dir.join("heaptrack.lpg-bench"));
            }
            Profiler::Io => {
                c = Command::new("strace");
                c.args([
                    "-f",
                    "-c",
                    "-e",
                    "trace=%file,read,pread64,write,pwrite64,fsync,fdatasync",
                    "-o",
                ])
                .arg(dir.join("strace.txt"))
                .arg("--");
            }
        }
        c.arg(exe).args(args);
        c
    }

    /// After the profiled run: for `cpu`, folded stacks into `folded.txt`
    /// and the per-task attribution in one streamed pass of `perf script`
    /// ([`crate::attrib::hot::stream_cpu_profile`]; no `perf.script` file,
    /// rmp #245), then the flame graph `flamegraph.svg`. Returns the files
    /// written.
    ///
    /// # Errors
    ///
    /// A step that fails, naming its tool.
    pub fn post_process(self, dir: &Path) -> Result<Vec<PathBuf>, String> {
        match self {
            Profiler::Io => {
                let table = dir.join("strace.txt");
                if !table.is_file() {
                    return Err(format!("strace wrote no table in {}", dir.display()));
                }
                // rmp #314: the table's header states that it is the
                // whole process's, the framework's own I/O included.
                let text = std::fs::read_to_string(&table)
                    .map_err(|e| format!("read {}: {e}", table.display()))?;
                std::fs::write(&table, format!("{}\n{text}", trace_header()))
                    .map_err(|e| format!("write {}: {e}", table.display()))?;
                Ok(vec![table])
            }
            Profiler::Heap => {
                let files: Vec<PathBuf> = std::fs::read_dir(dir)
                    .map_err(|e| format!("list {}: {e}", dir.display()))?
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with("heaptrack."))
                    })
                    .collect();
                if files.is_empty() {
                    return Err(format!("heaptrack wrote no recording in {}", dir.display()));
                }
                Ok(files)
            }
            Profiler::Cpu => {
                let data = dir.join("perf.data");
                let folded = dir.join("folded.txt");
                let svg = dir.join("flamegraph.svg");
                crate::attrib::hot::stream_cpu_profile(dir)?;
                let f = std::fs::File::create(&svg)
                    .map_err(|e| format!("create {}: {e}", svg.display()))?;
                let st = Command::new("inferno-flamegraph")
                    .arg(&folded)
                    .stdout(Stdio::from(f))
                    .status()
                    .map_err(|e| format!("run inferno-flamegraph: {e}"))?;
                if !st.success() {
                    return Err(format!("inferno-flamegraph failed with {st}"));
                }
                Ok(vec![data, folded, svg])
            }
        }
    }
}

/// The header of the `--trace io` table (rmp #314).
#[must_use]
pub fn trace_header() -> String {
    format!(
        "# strace -f -c of the whole lpg-bench process, lpg and the framework together: {}",
        crate::report::PROCESS_IO_NOTE
    )
}

/// How `perf script` treats inlined functions, stated next to every CPU
/// hot spot table and in `hotspots.json` (rmp #245).
pub const INLINE_NOTE: &str = "inlined functions are charged to the function they were inlined \
     into (perf script --no-inline: perf 7.0's inline resolution runs GNU addr2line per frame, \
     about 55x the profiled run, rmp #258 F2)";

/// How the heap profile names an allocation site with respect to inlined
/// functions (rmp #317): `attrib::hot` names a site by the function of
/// its instruction pointer in heaptrack's recording, and reads the inlined
/// frames only to tell the framework's allocations apart.
pub const HEAP_INLINE_NOTE: &str = "an allocation site is named by the function of its      instruction pointer, which holds the functions inlined into it; the inlined frames heaptrack      resolves are read only to tell the framework's allocations apart (rmp #309)";

/// The `perf script` command of a CPU profile `data`: one header line per
/// sample with its pid, tid and `CLOCK_MONOTONIC` time, then its stack,
/// without inline frames ([`INLINE_NOTE`]).
#[must_use]
pub fn perf_script_command(data: &Path) -> Command {
    let mut c = Command::new("perf");
    c.args(["script", "--no-inline", "-F", "+pid,+tid,+time", "-i"])
        .arg(data);
    c
}

/// Whether the binary was built with frame pointers, which `perf record
/// --call-graph fp` needs to unwind through lpg (it reads `-C
/// force-frame-pointers` in the build flags).
#[must_use]
pub fn frame_pointers() -> bool {
    env!("LPG_BENCH_RUSTFLAGS").contains("force-frame-pointers=yes")
        || env!("LPG_BENCH_RUSTFLAGS").contains("force-frame-pointers=on")
}
