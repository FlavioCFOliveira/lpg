//! Hot spots per named task (TS-30 Hot spot attribution; rmp #193): the
//! top functions by self and inclusive samples from `perf record --call-graph fp`
//! (`--profile cpu`), and the top allocation sites by bytes and by count
//! from `heaptrack` (`--profile heap`), each attributed to the task runs
//! whose interval holds it. luceneutil prints the top functions of each
//! profiler recording per mode, count and stack depth (`benchUtil.py:1982`
//! `profilerOutput` @ `0617f58`, Apache-2.0); here they are cut per task.
//!
//! **CPU.** `perf record -k CLOCK_MONOTONIC` stamps each sample with the
//! clock of the task marks (`mono_start_ns`, `mono_end_ns` of every task
//! stat in the results file). A sample belongs to every run whose
//! interval holds its time, on any thread of the process: lpg works on its
//! own and tokio's threads (DECISION 1571 on rmp #113), so a sample of an
//! overlapping run is shared and counted in each. Self = the leaf frame;
//! inclusive = every distinct function of the stack.
//!
//! **Heap.** `heaptrack` timestamps are not on that clock, so the run
//! places a marker allocation of a unique size at the start and at the end
//! of every measured run (`ext::MARKER_BASE`); the recording's allocations
//! between the two markers of a run belong to it. The recording is read
//! in heaptrack's text format (`s` strings, `i` instruction pointers with
//! module and frames, `t` trace nodes, `a` allocation infos, `+` and `-`
//! events; all numbers hexadecimal, strings and instruction pointers and
//! traces from 1), decompressed by `zstd` or `gzip`. A site is the
//! innermost frame outside the allocator. An `i` record names the
//! innermost function first, then the functions it is inlined into, the
//! last being the symbol of the instruction pointer
//! (`heaptrack_interpret.cpp` `resolveAddress` @ `v1.5.0`, LGPL-2.1, read
//! only). An allocation whose stack does not pass through Rust's global
//! allocator (libc's own, such as `opendir`'s and a thread's start-up,
//! and std's direct `System` allocations) is one the counting allocator
//! cannot see: it is totalled apart per task, in no site and in no other
//! total (rmp #328).
//!
//! **Off-CPU stacks** need `perf sched` or `perf trace` tracepoints, which
//! need root unless `kernel.perf_event_paranoid` is -1 and tracefs is
//! readable ([`off_cpu_status`]).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::phases::{self, Place};

/// Functions or sites listed per task.
pub const TOP_N: usize = 10;

/// One measured run of the results file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// Its run number.
    pub run: u64,
    /// Its task name.
    pub name: String,
    /// Start, `CLOCK_MONOTONIC` ns.
    pub start: u64,
    /// End, `CLOCK_MONOTONIC` ns.
    pub end: u64,
}

/// The run of a `task_stat` line; `None` for a line without its fields, or
/// for a run that took no time.
fn window(l: &Value) -> Option<Window> {
    let (start, end) = (
        l.get("mono_start_ns")?.as_u64()?,
        l.get("mono_end_ns")?.as_u64()?,
    );
    (end > start).then_some(Window {
        run: l.get("run")?.as_u64()?,
        name: l.get("name")?.as_str()?.to_owned(),
        start,
        end,
    })
}

/// A CPU sample: its time and its frames, leaf first, as indices into
/// [`Samples::names`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// `CLOCK_MONOTONIC` ns (µs resolution of `perf script`).
    pub time_ns: u64,
    /// Function name indices, the leaf first.
    pub frames: Vec<u32>,
}

/// The samples of a `perf script` output and the function names their
/// frames index, each name stored once: a multi-minute profile's script
/// holds gigabytes of repeated names (long-run step 3: 5.5 GB for 614 207
/// samples, OOM-killed in an 8 GiB scope when read whole and kept as one
/// string per frame).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Samples {
    /// The samples, in file order.
    pub samples: Vec<Sample>,
    /// Function names by index.
    pub names: Vec<String>,
    ids: std::collections::HashMap<String, u32>,
}

impl Samples {
    fn intern(&mut self, name: String) -> u32 {
        if let Some(&i) = self.ids.get(&name) {
            return i;
        }
        let i = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        self.names.push(name.clone());
        self.ids.insert(name, i);
        i
    }
}

/// Parses `SECONDS.FRACTION:` into nanoseconds.
fn parse_time(tok: &str) -> Option<u64> {
    let t = tok.strip_suffix(':')?;
    let (s, f) = t.split_once('.')?;
    let secs: u64 = s.parse().ok()?;
    if f.is_empty() || f.len() > 9 || !f.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac: u64 = format!("{f:0<9}").parse().ok()?;
    Some(secs * 1_000_000_000 + frac)
}

/// The name given to a kernel frame without a symbol.
pub const KERNEL_FRAME: &str =
    "[kernel] (unsymbolised: kernel.kptr_restrict hides kernel symbols from this user)";

/// The function of a `perf script` stack line `addr sym+0xoff (dso)`.
fn frame_name(line: &str) -> String {
    let t = line.trim();
    let rest = t.split_once(char::is_whitespace).map_or("", |x| x.1).trim();
    let sym = match rest.rfind(" (") {
        Some(i) => &rest[..i],
        None => rest,
    };
    let sym = match sym.rfind("+0x") {
        Some(i) => &sym[..i],
        None => sym,
    };
    if sym.is_empty() || sym == "[unknown]" {
        // An address in the kernel half of the x86-64 address space: a
        // kernel frame whose symbol perf could not read (as an unprivileged
        // user, `kernel.kptr_restrict` ≥ 1 hides /proc/kallsyms addresses).
        let addr = t.split_whitespace().next().unwrap_or("");
        if addr.len() == 16 && addr.starts_with("ffff") {
            return KERNEL_FRAME.to_owned();
        }
        let dso = rest.rfind(" (").map_or("", |i| &rest[i + 2..]);
        format!("[unknown] {}", dso.trim_end_matches(')'))
    } else {
        sym.to_owned()
    }
}

/// Parses `perf script -F +pid,+tid,+time` output: a header line per
/// sample (its time is the token `SECONDS.FRACTION:`), then indented stack
/// lines, then a blank line. Pure.
#[must_use]
pub fn parse_perf_script(text: &str) -> Samples {
    read_perf_script(text.as_bytes()).unwrap_or_default()
}

/// [`parse_perf_script`] over a reader, one line in memory at a time.
///
/// # Errors
///
/// A read error.
pub fn read_perf_script(mut r: impl std::io::BufRead) -> std::io::Result<Samples> {
    let mut out = Samples::default();
    let mut cur: Option<Sample> = None;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if r.read_until(b'\n', &mut raw)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            if let Some(s) = cur.take() {
                out.samples.push(s);
            }
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            if cur.is_some() {
                let id = out.intern(frame_name(line));
                if let Some(s) = &mut cur {
                    s.frames.push(id);
                }
            }
            continue;
        }
        if let Some(s) = cur.take() {
            out.samples.push(s);
        }
        if let Some(t) = line.split_whitespace().find_map(parse_time) {
            cur = Some(Sample {
                time_ns: t,
                frames: Vec::new(),
            });
        }
    }
    if let Some(s) = cur.take() {
        out.samples.push(s);
    }
    Ok(out)
}

/// Samples of one task: total, self and inclusive counts by function.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuTally {
    /// Samples in the task's runs.
    pub samples: u64,
    /// Samples whose leaf is the function.
    pub self_counts: BTreeMap<String, u64>,
    /// Samples whose stack holds the function.
    pub inclusive: BTreeMap<String, u64>,
    /// Samples by phase of the Bolt endpoints ([`super::phases`]).
    pub phases: phases::Tally,
}

/// Calls `f(window, item)` for every window holding each timed item,
/// sweeping both in time order. `items` sorted by time; `w` by start.
fn sweep<T>(items: &[(u64, T)], w: &[Window], mut f: impl FnMut(&Window, &T)) {
    let mut next = 0;
    let mut active: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
    let mut live: Vec<usize> = Vec::new();
    for (t, item) in items {
        while next < w.len() && w[next].start <= *t {
            active.push(Reverse((w[next].end, next)));
            live.push(next);
            next += 1;
        }
        while let Some(Reverse((end, i))) = active.peek().copied() {
            if end < *t {
                active.pop();
                live.retain(|x| *x != i);
            } else {
                break;
            }
        }
        for &i in &live {
            f(&w[i], item);
        }
    }
}

/// The samples of every task name (module documentation). Pure.
#[must_use]
pub fn attribute_cpu(samples: &Samples, w: &[Window]) -> BTreeMap<String, CpuTally> {
    let mut items: Vec<(u64, &Sample)> = samples.samples.iter().map(|s| (s.time_ns, s)).collect();
    items.sort_by_key(|x| x.0);
    // Counted by name index, named once at the end.
    let places: Vec<Place> = samples.names.iter().map(|n| Place::of(n)).collect();
    let mut by: BTreeMap<String, IdTally> = BTreeMap::new();
    sweep(&items, w, |win, s| {
        let t = by.entry(win.name.clone()).or_default();
        t.0 += 1;
        if let Some(leaf) = s.frames.first() {
            *t.1.entry(*leaf).or_default() += 1;
        }
        *t.3.entry(place(&places, &s.frames)).or_default() += 1;
        let mut seen = std::collections::BTreeSet::new();
        for f in &s.frames {
            if seen.insert(*f) {
                *t.2.entry(*f).or_default() += 1;
            }
        }
    });
    let name = |i: u32| samples.names.get(i as usize).cloned().unwrap_or_default();
    by.into_iter()
        .map(|(task, (n, selfs, incl, phases))| {
            (
                task,
                CpuTally {
                    samples: n,
                    self_counts: selfs.into_iter().map(|(i, c)| (name(i), c)).collect(),
                    inclusive: incl.into_iter().map(|(i, c)| (name(i), c)).collect(),
                    phases,
                },
            )
        })
        .collect()
}

/// Fills `max` with, at the middle of each range of `w` that [`holding`]
/// visits, the largest end in that range, and returns that of the whole.
fn max_ends(w: &[Window], max: &mut [u64]) -> u64 {
    let m = w.len() / 2;
    let Some(x) = w.get(m) else { return 0 };
    let left = max_ends(&w[..m], &mut max[..m]);
    let right = max_ends(&w[m + 1..], &mut max[m + 1..]);
    max[m] = x.end.max(left).max(right);
    max[m]
}

/// Calls `f` with every window of `w`, sorted by start, that holds the time
/// `t`. A range that ended before `t` is skipped whole, so the cost grows
/// with the windows found, not with those before `t`: a run that encloses
/// 732 268 others made each sample visit half of them (rmp #488).
fn holding<'a>(w: &'a [Window], max: &[u64], t: u64, f: &mut impl FnMut(&'a Window)) {
    let m = w.len() / 2;
    let Some(x) = w.get(m).filter(|_| max[m] >= t) else {
        return;
    };
    holding(&w[..m], &max[..m], t, f);
    if x.start <= t {
        if x.end >= t {
            f(x);
        }
        holding(&w[m + 1..], &max[m + 1..], t, f);
    }
}

/// The CPU attribution of one profile: the samples read and the tallies
/// per task name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuAttribution {
    /// Samples read, inside a task's runs or not.
    pub samples: u64,
    /// Per task name.
    pub tallies: BTreeMap<String, CpuTally>,
}

/// Samples, self and inclusive counts by function name index, and samples
/// by phase.
type IdTally = (u64, BTreeMap<u32, u64>, BTreeMap<u32, u64>, phases::Tally);

/// The place of a stack, its leaf first, from the places of its functions.
fn place(places: &[Place], frames: &[u32]) -> Place {
    frames
        .iter()
        .filter_map(|i| places.get(*i as usize))
        .fold(Place::default(), |p, outer| p.or(*outer))
}

/// [`read_perf_script`] and [`attribute_cpu`] in one pass over a stream of
/// `perf script` lines (rmp #245): each sample is attributed when its last
/// stack line is read, so the memory held grows with the distinct
/// function names and the tallies, not with the sample count (a 10-minute
/// profile's script reached 10.4 GB, #245). The counts are those of
/// [`attribute_cpu`]: a sample belongs to every window `[start, end]`
/// holding its time, once per window.
#[derive(Debug, Clone, Default)]
pub struct CpuStream {
    windows: Vec<Window>,
    /// The largest ends of the ranges of `windows` ([`max_ends`]).
    max_end: Vec<u64>,
    names: Vec<String>,
    /// What each name says of a stack's phase.
    places: Vec<Place>,
    ids: std::collections::HashMap<String, u32>,
    /// Per task: samples, self and inclusive counts by name index.
    by: BTreeMap<String, IdTally>,
    samples: u64,
    cur: Option<Sample>,
    seen: Vec<u32>,
}

impl CpuStream {
    /// A stream attributing samples to `w` (any order).
    #[must_use]
    pub fn new(w: &[Window]) -> CpuStream {
        let mut windows = w.to_vec();
        windows.sort_by_key(|x| x.start);
        let mut max_end = vec![0; windows.len()];
        max_ends(&windows, &mut max_end);
        CpuStream {
            windows,
            max_end,
            ..CpuStream::default()
        }
    }

    fn intern(&mut self, name: String) -> u32 {
        if let Some(&i) = self.ids.get(&name) {
            return i;
        }
        let i = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        self.places.push(Place::of(&name));
        self.names.push(name.clone());
        self.ids.insert(name, i);
        i
    }

    /// Attributes the sample read so far, if any.
    fn close(&mut self) {
        let Some(s) = self.cur.take() else { return };
        self.samples += 1;
        self.seen.clear();
        for f in &s.frames {
            if !self.seen.contains(f) {
                self.seen.push(*f);
            }
        }
        let at = place(&self.places, &s.frames);
        holding(&self.windows, &self.max_end, s.time_ns, &mut |win| {
            let e = self.by.entry(win.name.clone()).or_default();
            e.0 += 1;
            if let Some(leaf) = s.frames.first() {
                *e.1.entry(*leaf).or_default() += 1;
            }
            for f in &self.seen {
                *e.2.entry(*f).or_default() += 1;
            }
            *e.3.entry(at).or_default() += 1;
        });
    }

    /// Reads one line of `perf script -F +pid,+tid,+time` output, without
    /// or with its line end (the format of [`parse_perf_script`]).
    pub fn line(&mut self, line: &str) {
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            self.close();
            return;
        }
        if line.starts_with(char::is_whitespace) {
            if self.cur.is_some() {
                let id = self.intern(frame_name(line));
                if let Some(s) = &mut self.cur {
                    s.frames.push(id);
                }
            }
            return;
        }
        self.close();
        if let Some(t) = line.split_whitespace().find_map(parse_time) {
            self.cur = Some(Sample {
                time_ns: t,
                frames: Vec::new(),
            });
        }
    }

    /// The attribution, once every line is read.
    #[must_use]
    pub fn finish(mut self) -> CpuAttribution {
        self.close();
        let names = &self.names;
        let name = |i: u32| names.get(i as usize).cloned().unwrap_or_default();
        CpuAttribution {
            samples: self.samples,
            tallies: std::mem::take(&mut self.by)
                .into_iter()
                .map(|(task, (n, selfs, incl, phases))| {
                    (
                        task,
                        CpuTally {
                            samples: n,
                            self_counts: selfs.into_iter().map(|(i, c)| (name(i), c)).collect(),
                            inclusive: incl.into_iter().map(|(i, c)| (name(i), c)).collect(),
                            phases,
                        },
                    )
                })
                .collect(),
        }
    }
}

/// What this module reads of `dir/results.jsonl`: the runs, by start, and
/// the `attribution` lines. The file is read one line at a time and a
/// `task_stat` line is dropped once its [`Window`] is read: a parsed line
/// takes several times its text, and a long run writes hundreds of
/// thousands of them, 1.6 GB of text (rmp #488).
fn read_results(dir: &Path) -> Result<(Vec<Window>, Vec<Value>), String> {
    let (mut w, mut attribution) = (Vec::new(), Vec::new());
    crate::results::for_each_line(&dir.join("results.jsonl"), |l| {
        match l.get("type").and_then(Value::as_str) {
            Some("task_stat") => w.extend(window(&l)),
            Some("attribution") => attribution.push(l),
            _ => {}
        }
        Ok(())
    })?;
    w.sort_by_key(|x| x.start);
    Ok((w, attribution))
}

/// The attribution of the last [`stream_cpu_profile`], by directory, for
/// [`post_process`] in the same process: `perf script` runs once per
/// profile.
static LAST_CPU: std::sync::Mutex<Option<(PathBuf, CpuAttribution)>> = std::sync::Mutex::new(None);

/// The CPU profile of `dir` in one pass (rmp #245): `perf script` over
/// `dir/perf.data` ([`crate::profile::perf_script_command`]) is read as a
/// stream, one line at a time; each line goes to `inferno-collapse-perf`,
/// which writes `dir/folded.txt`, and to the per-task attribution
/// ([`CpuStream`]) against the windows of `dir/results.jsonl`. No
/// `perf.script` file is written. Returns the samples read.
///
/// # Errors
///
/// A missing results file, a tool that cannot start or fails, or an I/O
/// error, naming the step.
pub fn stream_cpu_profile(dir: &Path) -> Result<u64, String> {
    use std::io::{BufRead as _, Write as _};
    use std::process::{Command, Stdio};
    let (w, _) = read_results(dir)?;
    let folded = dir.join("folded.txt");
    let out =
        std::fs::File::create(&folded).map_err(|e| format!("create {}: {e}", folded.display()))?;
    let mut collapse = Command::new("inferno-collapse-perf")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out))
        .spawn()
        .map_err(|e| format!("run inferno-collapse-perf: {e}"))?;
    let mut perf = match crate::profile::perf_script_command(&dir.join("perf.data"))
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(p) => p,
        Err(e) => {
            let _ = collapse.kill();
            let _ = collapse.wait();
            return Err(format!("run perf script: {e}"));
        }
    };
    let mut stream = CpuStream::new(&w);
    let pumped = (|| -> Result<(), String> {
        let src = perf.stdout.take().ok_or("perf script: no output pipe")?;
        let sink = collapse
            .stdin
            .take()
            .ok_or("inferno-collapse-perf: no input pipe")?;
        let mut r = std::io::BufReader::with_capacity(1 << 20, src);
        let mut wr = std::io::BufWriter::with_capacity(1 << 20, sink);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            if r.read_until(b'\n', &mut raw)
                .map_err(|e| format!("read perf script output: {e}"))?
                == 0
            {
                break;
            }
            wr.write_all(&raw)
                .map_err(|e| format!("write to inferno-collapse-perf: {e}"))?;
            stream.line(&String::from_utf8_lossy(&raw));
        }
        wr.flush()
            .map_err(|e| format!("write to inferno-collapse-perf: {e}"))
        // Dropping the writer closes the pipe: collapse writes its output.
    })();
    if pumped.is_err() {
        let _ = perf.kill();
    }
    let perf_status = perf
        .wait()
        .map_err(|e| format!("wait for perf script: {e}"))?;
    let collapse_status = collapse
        .wait()
        .map_err(|e| format!("wait for inferno-collapse-perf: {e}"))?;
    pumped?;
    if !perf_status.success() {
        return Err(format!("perf script failed with {perf_status}"));
    }
    if !collapse_status.success() {
        return Err(format!(
            "inferno-collapse-perf failed with {collapse_status}"
        ));
    }
    let a = stream.finish();
    let n = a.samples;
    if let Ok(mut g) = LAST_CPU.lock() {
        *g = Some((dir.to_path_buf(), a));
    }
    Ok(n)
}

/// The attribution [`stream_cpu_profile`] left for `dir`, if any.
fn take_cpu(dir: &Path) -> Option<CpuAttribution> {
    let mut g = LAST_CPU.lock().ok()?;
    if g.as_ref().is_some_and(|(d, _)| d == dir) {
        g.take().map(|(_, a)| a)
    } else {
        None
    }
}

/// Allocations of one task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeapTally {
    /// Allocations.
    pub allocations: u64,
    /// Bytes allocated.
    pub bytes: u64,
    /// Per site: allocations and bytes.
    pub sites: BTreeMap<String, (u64, u64)>,
    /// The framework's allocations in the task's windows, totalled apart
    /// and in no site ([`framework_frame`]; rmp #309): allocations and
    /// bytes.
    pub framework: (u64, u64),
    /// Allocations in the task's windows whose stack does not pass
    /// through Rust's global allocator ([`global_allocator_frame`];
    /// rmp #328): libc's own and std's direct `System` allocations, which
    /// the counting allocator cannot see. Totalled apart, in no site and
    /// in neither `allocations` nor `framework`: allocations and bytes.
    pub outside: (u64, u64),
    /// `allocations` and `bytes` by phase of the Bolt endpoints
    /// ([`super::phases`]).
    pub phases: [phases::Tally; 2],
}

/// The framework's modules (rmp #309): the executor, the probes, the hooks
/// and extras, the statistics, the record spool and the results file. They
/// run in the framework's counting scope (`probes::alloc::framework`), so
/// the counting allocator counts their allocations aside, as `fwkAlloc`.
const FRAMEWORK_MODULES: [&str; 6] = [
    "lpg_bench::exec",
    "lpg_bench::probes",
    "lpg_bench::ext",
    "lpg_bench::stats",
    "lpg_bench::spool",
    "lpg_bench::results",
];

/// The framework's storage wrappers (rmp #328): lpg calls their
/// `Storage` and `StorageFile` methods from its measured code, and they
/// forward each call to the storage they wrap. Such a method's frame is
/// passed over ([`Kind::Forward`]): what the wrapped storage (lpg's
/// `FsStorage`) allocates below it is lpg's, and the wrapper's own
/// allocations are made in an inherent method or a framework module,
/// which the counting allocator counts as the framework's.
const STORAGE_WRAPPERS: [&str; 4] = [
    "lpg_bench::probes::storage::CountingStorage",
    "lpg_bench::probes::storage::CountingFile",
    "lpg_bench::digest::SinkStorage",
    "lpg_bench::digest::SinkFile",
];

/// Functions outside the framework's modules that a task's logic calls and
/// that allocate in the framework's counting scope (rmp #328): the
/// construction of the storage wrappers. Their frames are the framework's.
const FRAMEWORK_FUNCTIONS: [&str; 2] = [
    "lpg_bench::run::PerfRunData::storage",
    "lpg_bench::digest::SinkStorage::wrap",
];

/// What a frame says of the allocation below it (rmp #309, #322).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A leaf task's `do_logic`: the measured logic.
    DoLogic,
    /// The executor's call of a leaf's `do_logic` (`exec::logic`,
    /// `exec::limited_logic`); for a sequence, the call of its children.
    ExecLogic,
    /// A frame of a framework module ([`framework_frame`]).
    Framework,
    /// Another frame of lpg or lpg_bench (`bench`: of lpg_bench).
    Crate { bench: bool },
    /// A frame of neither crate that names lpg_bench (a generic
    /// instantiation over one of its types).
    Bench,
    /// A storage wrapper's forwarding method ([`STORAGE_WRAPPERS`];
    /// rmp #328): it decides nothing and is not lpg_bench code.
    Forward,
}

/// The [`Kind`] of a demangled function, or `None` for a frame of neither
/// crate.
fn kind(f: &str) -> Option<Kind> {
    if f.contains(" as lpg_bench::task::PerfTask>::do_logic") {
        return Some(Kind::DoLogic);
    }
    if forward_frame(f) {
        return Some(Kind::Forward);
    }
    if framework_function(f) {
        return Some(Kind::Framework);
    }
    if f.starts_with("lpg_bench::exec::logic") || f.starts_with("lpg_bench::exec::limited_logic") {
        return Some(Kind::ExecLogic);
    }
    match framework_frame(f) {
        Some(true) => Some(Kind::Framework),
        Some(false) => Some(Kind::Crate {
            bench: f.contains("lpg_bench::"),
        }),
        None => f.contains("lpg_bench::").then_some(Kind::Bench),
    }
}

/// The walk of a stack from its innermost frame outward: the innermost
/// relevant frame decides whose an allocation is (rmp #322).
///
/// * A leaf task's `do_logic`: measured.
/// * A frame of a framework module (the executor's set-up, tear-down and
///   sections, the probes, ...): the framework's.
/// * The executor's `exec::logic`: measured when lpg or lpg_bench code
///   runs below it (the leaf's `do_logic`, inlined away, or lpg), the
///   framework's when it allocates itself.
/// * No such frame: the framework's when the stack runs lpg_bench code
///   (a thread the framework started), else measured (lpg's own threads,
///   a thread's start-up).
/// * A storage wrapper's forwarding method is passed over (rmp #328): lpg
///   calls it from its measured code, so lpg's storage below it is lpg's,
///   and the wrapper's own allocations are in a framework frame
///   ([`STORAGE_WRAPPERS`], [`FRAMEWORK_FUNCTIONS`]). Before, its frame
///   made lpg's `FsStorage` allocations below it the framework's (rmp #328
///   FINDING: 348 of `CreateDatabase`'s over 12 runs).
///
/// Before #322 a logic frame anywhere on the stack marked an allocation
/// measured, and a parent sequence's `exec::logic` sits on the stack of
/// its children's set-up and tear-down, so a clone running a sequence had
/// its children's set-up counted as the task's on one build and not on
/// another (rmp #321 FINDING 2839).
#[derive(Debug, Clone, Copy, Default)]
struct Walk {
    /// Whether the allocation is the framework's, once a frame decided.
    decided: Option<bool>,
    /// Whether a frame of lpg or lpg_bench was walked.
    seen: bool,
    /// Whether a frame naming lpg_bench was walked.
    bench: bool,
}

impl Walk {
    /// Walks one frame, outer to those walked before.
    fn frame(&mut self, k: Kind) {
        if self.decided.is_some() {
            return;
        }
        match k {
            Kind::DoLogic => self.decided = Some(false),
            Kind::ExecLogic => self.decided = Some(!self.seen),
            Kind::Framework => self.decided = Some(true),
            Kind::Crate { bench } => {
                self.seen = true;
                self.bench |= bench;
            }
            Kind::Bench => self.bench = true,
            Kind::Forward => {}
        }
    }

    /// Whether the allocation is the framework's ([`Walk`]).
    fn framework(&self) -> bool {
        self.decided.unwrap_or(self.bench)
    }
}

/// Whether a stack, its demangled functions innermost first (inlined
/// frames included), makes an allocation the framework's ([`Walk`];
/// rmp #322).
#[must_use]
pub fn framework_stack<'a>(frames: impl IntoIterator<Item = &'a str>) -> bool {
    let mut w = Walk::default();
    for f in frames {
        if let Some(k) = kind(f) {
            w.frame(k);
        }
    }
    w.framework()
}

/// Whether a demangled function is the entry of a task's measured logic:
/// the executor's call of `do_logic`, or a `do_logic` (rmp #309).
#[must_use]
pub fn logic_frame(f: &str) -> bool {
    f.starts_with("lpg_bench::exec::logic")
        || f.starts_with("lpg_bench::exec::limited_logic")
        || (f.contains(" as lpg_bench::task::PerfTask>::do_logic"))
}

/// Whether a demangled function is of `lpg_bench`'s framework modules
/// (`Some(true)`), of another `lpg_bench` module or of `lpg`
/// (`Some(false)`), or of neither crate (`None`), by its path or, for a
/// method, its type's or trait's path (rmp #309).
#[must_use]
pub fn framework_frame(f: &str) -> Option<bool> {
    // `<T as Trait>::m` and `<T>::m`: the type's path, then the trait's.
    let paths: Vec<&str> = match f.strip_prefix('<') {
        Some(rest) => {
            let (ty, tr) = rest.split_once(" as ").map_or((rest, ""), |(a, b)| (a, b));
            vec![ty, tr]
        }
        None => vec![f],
    };
    for p in paths {
        if p.starts_with("lpg_bench::") {
            return Some(FRAMEWORK_MODULES.iter().any(|m| {
                p.strip_prefix(m)
                    .is_some_and(|r| r.is_empty() || r.starts_with("::") || r.starts_with('>'))
            }));
        }
        if p.starts_with("lpg::") {
            return Some(false);
        }
    }
    None
}

/// Whether a demangled function is a storage wrapper's implementation of
/// lpg's `Storage` or `StorageFile` ([`STORAGE_WRAPPERS`]; rmp #328).
fn forward_frame(f: &str) -> bool {
    let Some((ty, tr)) = f.strip_prefix('<').and_then(|r| r.split_once(" as ")) else {
        return false;
    };
    STORAGE_WRAPPERS.contains(&ty)
        && (tr.starts_with("lpg::storage::Storage>::")
            || tr.starts_with("lpg::storage::StorageFile>::"))
}

/// Whether a demangled function is one of [`FRAMEWORK_FUNCTIONS`], as a
/// path (`a::T::f`) or an inherent method (`<a::T>::f`), generic
/// arguments and closures included (rmp #328).
fn framework_function(f: &str) -> bool {
    let plain;
    let f = match f.strip_prefix('<') {
        Some(r) if !r.contains(" as ") => {
            plain = r.replacen(">::", "::", 1);
            plain.as_str()
        }
        _ => f,
    };
    FRAMEWORK_FUNCTIONS.iter().any(|p| {
        f.strip_prefix(p)
            .is_some_and(|r| r.is_empty() || r.starts_with("::"))
    })
}

/// Whether a demangled function is Rust's global allocator path: the
/// allocator shims (`__rust_alloc`, `__rust_alloc_zeroed`,
/// `__rust_realloc`, legacy or v0-mangled under `__rustc::`) or the
/// installed allocator's `GlobalAlloc` methods (`mod_alloc::ModAlloc`).
/// An allocation without such a frame is not counted by the counting
/// allocator (rmp #328).
#[must_use]
pub fn global_allocator_frame(f: &str) -> bool {
    let shim = f.strip_prefix("__rustc::").unwrap_or(f);
    shim.starts_with("__rust_alloc")
        || shim.starts_with("__rust_realloc")
        || f.starts_with("<mod_alloc::ModAlloc as core::alloc::global::GlobalAlloc>::")
}

/// Whether a function is part of the allocator path, not a site.
fn allocator_frame(f: &str) -> bool {
    const P: [&str; 19] = [
        // v0-demangled shims: `__rustc::__rust_alloc`, `__rust_realloc`.
        "__rustc::",
        "std::sys::alloc",
        "alloc_zeroed",
        "<std::alloc",
        "<core::alloc",
        "malloc",
        "calloc",
        "realloc",
        "posix_memalign",
        "aligned_alloc",
        "alloc::",
        "<alloc::",
        "__rust_",
        "__rdl_",
        "mod_alloc",
        "<mod_alloc",
        "std::alloc",
        "core::alloc",
        "heaptrack",
    ];
    P.iter().any(|p| f.starts_with(p)) || f.contains("operator new")
}

fn hex(t: &str) -> Option<u64> {
    u64::from_str_radix(t, 16).ok()
}

/// Parses a heaptrack text recording and attributes each allocation to the
/// runs whose markers enclose it (module documentation). An allocation
/// between the markers of a section that counts every thread aside (sizes
/// `marker_base - 2` and `marker_base - 1`, [`crate::ext::MARKER_ASIDE_START`];
/// rmp #309) is the framework's, whatever its stack. Pure.
///
/// # Errors
///
/// A malformed line.
pub fn attribute_heap(
    text: &str,
    names: &BTreeMap<u64, String>,
    marker_base: usize,
) -> Result<BTreeMap<String, HeapTally>, String> {
    attribute_heap_read(text.as_bytes(), names, marker_base)
}

/// A task's allocations, bytes, per site id (allocations, bytes), the
/// framework's (allocations, bytes), those outside Rust's global allocator
/// (allocations, bytes), and allocations and bytes by phase.
type SiteTally = (
    u64,
    u64,
    std::collections::HashMap<u32, (u64, u64)>,
    (u64, u64),
    (u64, u64),
    [phases::Tally; 2],
);

/// [`attribute_heap`] over a reader, one line at a time (rmp #193 defect
/// (c), #217): the memory it holds grows with the recording's strings,
/// instruction pointers, traces and allocation infos, which heaptrack
/// writes once each, not with its allocation events, the bulk of a
/// recording. Function and site names are interned, so each is held once.
/// Reading the whole decompressed text into memory was killed at 4 GiB and
/// 8 GiB on a 139 MB recording (rmp #221 FINDING 1888).
///
/// # Errors
///
/// A malformed line, or a read error.
pub fn attribute_heap_read(
    mut r: impl std::io::BufRead,
    names: &BTreeMap<u64, String>,
    marker_base: usize,
) -> Result<BTreeMap<String, HeapTally>, String> {
    let mut strings: Vec<String> = vec![String::new()];
    // Interned function and site names.
    let mut name_ids: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut name_of: Vec<String> = Vec::new();
    let mut intern = |s: String, name_of: &mut Vec<String>| -> u32 {
        if let Some(&i) = name_ids.get(&s) {
            return i;
        }
        let i = u32::try_from(name_of.len()).unwrap_or(u32::MAX);
        name_of.push(s.clone());
        name_ids.insert(s, i);
        i
    };
    let empty = intern(String::new(), &mut name_of);
    let only = intern("[allocator only]".to_owned(), &mut name_of);
    // ip index → function name.
    let mut ips: Vec<u32> = vec![empty];
    // ip index → its frames' kinds, innermost first, inlined frames
    // included, up to the first that decides ([`Walk`]).
    let mut ip_fw: Vec<Vec<Kind>> = vec![Vec::new()];
    // ip index → whether one of its frames is Rust's global allocator's
    // (rmp #328).
    let mut ip_global: Vec<bool> = vec![false];
    // ip index → what its frames say of the phase, inlined ones included.
    let mut ip_place: Vec<Place> = vec![Place::default()];
    // trace index → (ip index, parent).
    let mut traces: Vec<(usize, usize)> = vec![(0, 0)];
    // info index → (size, trace).
    let mut infos: Vec<(u64, usize)> = Vec::new();
    let mut open: BTreeMap<u64, ()> = BTreeMap::new();
    let mut site_of: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    // trace index → whether the allocation is the framework's: its
    // innermost frame of lpg or lpg_bench is in a framework module.
    let mut fw_of: std::collections::HashMap<usize, bool> = std::collections::HashMap::new();
    // trace index → whether the allocation passed through Rust's global
    // allocator (rmp #328).
    let mut global_of: std::collections::HashMap<usize, bool> = std::collections::HashMap::new();
    let mut place_of: std::collections::HashMap<usize, Place> = std::collections::HashMap::new();
    let mut tallies: BTreeMap<&str, SiteTally> = BTreeMap::new();
    let base = marker_base as u64;
    let max_run = names.keys().max().copied().unwrap_or(0);
    // rmp #309: open sections in which every thread's allocations are the
    // framework's (markers `base - 2` and `base - 1`).
    let mut aside = 0u32;
    let mut line = String::new();
    let mut n = 0usize;
    loop {
        line.clear();
        let read = r
            .read_line(&mut line)
            .map_err(|e| format!("heaptrack line {}: {e}", n + 1))?;
        if read == 0 {
            break;
        }
        n += 1;
        // As `str::lines`: without its `\n` or `\r\n`.
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bad = || format!("heaptrack line {n}: {line:?}");
        let mut it = line.splitn(3, ' ');
        let tag = it.next().unwrap_or("");
        match tag {
            "s" => {
                let _len = it.next();
                strings.push(it.next().unwrap_or("").to_owned());
            }
            "i" => {
                // Every frame of the instruction pointer, innermost first:
                // the function of the address, then each function it is
                // inlined into (heaptrack `resolveAddress`; rmp #328: read
                // last-innermost before).
                let mut kinds = Vec::new();
                let mut decided = false;
                let mut global = false;
                let mut place = Place::default();
                let frames: Vec<u64> = line.split(' ').skip(3).step_by(3).filter_map(hex).collect();
                for &fi in &frames {
                    let Some(f) = strings
                        .get(usize::try_from(fi).unwrap_or(0))
                        .map(|s| format!("{:#}", rustc_demangle::demangle(s)))
                    else {
                        continue;
                    };
                    global |= global_allocator_frame(&f);
                    place = place.or(Place::of(&f));
                    if decided {
                        continue;
                    }
                    if let Some(k) = kind(&f) {
                        kinds.push(k);
                        decided = matches!(k, Kind::DoLogic | Kind::ExecLogic | Kind::Framework);
                    }
                }
                ip_fw.push(kinds);
                ip_global.push(global);
                ip_place.push(place);
                let mut toks = line.split(' ');
                let (_, ip, module, function) =
                    (toks.next(), toks.next(), toks.next(), toks.next());
                // i ip module [function file line]...
                let name = match function.and_then(hex) {
                    // heaptrack stores Rust symbols mangled (v0 or legacy):
                    // demangled, without the hash, so that allocator frames
                    // are recognised and sites are readable.
                    Some(fi) => strings
                        .get(usize::try_from(fi).unwrap_or(0))
                        .map(|s| format!("{:#}", rustc_demangle::demangle(s)))
                        .unwrap_or_default(),
                    None => {
                        let m = module
                            .and_then(hex)
                            .and_then(|m| strings.get(usize::try_from(m).unwrap_or(0)))
                            .cloned()
                            .unwrap_or_default();
                        format!("0x{} ({m})", ip.unwrap_or(""))
                    }
                };
                let id = intern(name, &mut name_of);
                ips.push(id);
            }
            "t" => {
                let ip = it.next().and_then(hex).ok_or_else(bad)?;
                let parent = it.next().and_then(hex).ok_or_else(bad)?;
                traces.push((
                    usize::try_from(ip).unwrap_or(0),
                    usize::try_from(parent).unwrap_or(0),
                ));
            }
            "a" => {
                let size = it.next().and_then(hex).ok_or_else(bad)?;
                let trace = it.next().and_then(hex).ok_or_else(bad)?;
                infos.push((size, usize::try_from(trace).unwrap_or(0)));
            }
            "+" => {
                let i =
                    usize::try_from(it.next().and_then(hex).ok_or_else(bad)?).unwrap_or(usize::MAX);
                let (size, trace) = *infos.get(i).ok_or_else(bad)?;
                if base >= 2 && size == base - 2 {
                    aside += 1;
                    continue;
                }
                if base >= 2 && size == base - 1 {
                    aside = aside.saturating_sub(1);
                    continue;
                }
                if size >= base && size < base + 2 * (max_run + 1) {
                    let k = size - base;
                    let run = k / 2;
                    if names.contains_key(&run) {
                        if k.is_multiple_of(2) {
                            open.insert(run, ());
                        } else {
                            open.remove(&run);
                        }
                        continue;
                    }
                }
                if open.is_empty() {
                    continue;
                }
                let global = *global_of.entry(trace).or_insert_with(|| {
                    let mut t = trace;
                    let mut guard = 0;
                    while t != 0 && guard < 4096 {
                        let (ip, parent) = traces.get(t).copied().unwrap_or((0, 0));
                        if ip_global.get(ip).copied().unwrap_or(false) {
                            return true;
                        }
                        t = parent;
                        guard += 1;
                    }
                    false
                });
                let framework = aside > 0
                    || *fw_of.entry(trace).or_insert_with(|| {
                        let mut walk = Walk::default();
                        let mut t = trace;
                        let mut guard = 0;
                        while t != 0 && guard < 4096 && walk.decided.is_none() {
                            let (ip, parent) = traces.get(t).copied().unwrap_or((0, 0));
                            for &k in ip_fw.get(ip).map_or(&[][..], Vec::as_slice) {
                                walk.frame(k);
                            }
                            t = parent;
                            guard += 1;
                        }
                        walk.framework()
                    });
                let site = *site_of.entry(trace).or_insert_with(|| {
                    let mut t = trace;
                    let mut guard = 0;
                    while t != 0 && guard < 256 {
                        let (ip, parent) = traces.get(t).copied().unwrap_or((0, 0));
                        let f = ips.get(ip).copied().unwrap_or(empty);
                        let fname = &name_of[f as usize];
                        if !fname.is_empty() && !allocator_frame(fname) {
                            return f;
                        }
                        t = parent;
                        guard += 1;
                    }
                    only
                });
                let place = *place_of.entry(trace).or_insert_with(|| {
                    let mut p = Place::default();
                    let mut t = trace;
                    let mut guard = 0;
                    while t != 0 && guard < 4096 {
                        let (ip, parent) = traces.get(t).copied().unwrap_or((0, 0));
                        p = p.or(ip_place.get(ip).copied().unwrap_or_default());
                        t = parent;
                        guard += 1;
                    }
                    p
                });
                let mut seen: Vec<&str> = Vec::new();
                for run in open.keys() {
                    let Some(name) = names.get(run) else { continue };
                    if seen.contains(&name.as_str()) {
                        continue;
                    }
                    seen.push(name);
                    let h = tallies.entry(name).or_default();
                    if !global {
                        h.4.0 += 1;
                        h.4.1 += size;
                        continue;
                    }
                    if framework {
                        h.3.0 += 1;
                        h.3.1 += size;
                        continue;
                    }
                    h.0 += 1;
                    h.1 += size;
                    let e = h.2.entry(site).or_default();
                    e.0 += 1;
                    e.1 += size;
                    *h.5[0].entry(place).or_default() += 1;
                    *h.5[1].entry(place).or_default() += size;
                }
            }
            _ => {}
        }
    }
    Ok(tallies
        .into_iter()
        .map(
            |(task, (allocations, bytes, sites, framework, outside, phases))| {
                (
                    task.to_owned(),
                    HeapTally {
                        allocations,
                        bytes,
                        sites: sites
                            .into_iter()
                            .map(|(s, v)| (name_of[s as usize].clone(), v))
                            .collect(),
                        framework,
                        outside,
                        phases,
                    },
                )
            },
        )
        .collect())
}

fn top(m: &BTreeMap<String, u64>, n: usize) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = m.iter().map(|(k, v)| (k.clone(), *v)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

/// Whether off-CPU stacks can be recorded without root, or why not.
///
/// # Errors
///
/// The reason they cannot.
pub fn off_cpu_status() -> Result<(), String> {
    let p = std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .map_err(|e| format!("read /proc/sys/kernel/perf_event_paranoid: {e}"))?;
    let v: i32 = p
        .trim()
        .parse()
        .map_err(|e| format!("perf_event_paranoid {p:?}: {e}"))?;
    if v > -1 {
        return Err(format!(
            "perf sched and perf trace record the sched tracepoints, which \
             kernel.perf_event_paranoid = {v} allows only to root (it needs -1)"
        ));
    }
    if std::fs::read_dir("/sys/kernel/tracing").is_err() {
        return Err("tracefs (/sys/kernel/tracing) is not readable without root".to_owned());
    }
    Ok(())
}

/// Attributes the heaptrack recording `path`, read as a stream: from
/// `zstd -dc` or `gzip -dc` for a compressed one, else from the file
/// ([`attribute_heap_read`]).
fn attribute_recording(
    path: &Path,
    names: &BTreeMap<u64, String>,
) -> Result<BTreeMap<String, HeapTally>, String> {
    let name = path.to_string_lossy();
    let (tool, args): (&str, &[&str]) = if name.ends_with(".zst") {
        ("zstd", &["-dc"])
    } else if name.ends_with(".gz") {
        ("gzip", &["-dc"])
    } else {
        let f = std::fs::File::open(path).map_err(|e| format!("read {name}: {e}"))?;
        return attribute_heap_read(
            std::io::BufReader::with_capacity(1 << 20, f),
            names,
            crate::ext::MARKER_BASE,
        );
    };
    let program = crate::profile::require(tool)?;
    let mut child = std::process::Command::new(program)
        .args(args)
        .arg(path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("run {tool}: {e}"))?;
    let out = child
        .stdout
        .take()
        .ok_or_else(|| format!("{tool}: no output pipe"))?;
    let r = attribute_heap_read(
        std::io::BufReader::with_capacity(1 << 20, out),
        names,
        crate::ext::MARKER_BASE,
    );
    let status = child.wait().map_err(|e| format!("wait for {tool}: {e}"))?;
    let tallies = r?;
    if !status.success() {
        return Err(format!("{tool} -dc {name} failed: {status}"));
    }
    Ok(tallies)
}

/// After a profiled run: reads `dir/results.jsonl` and the profile, writes
/// `dir/hotspots.json`, and returns the hot spot section and the
/// opportunity list with each task's top 3 functions or sites.
///
/// # Errors
///
/// A missing or unreadable results file or profile.
pub fn post_process(dir: &Path, heap: bool) -> Result<String, String> {
    let (w, attribution) = read_results(dir)?;
    let mut out = String::new();
    let mut tops: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let json = if heap {
        let rec: PathBuf = std::fs::read_dir(dir)
            .map_err(|e| format!("list {}: {e}", dir.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("heaptrack."))
            })
            .ok_or_else(|| format!("no heaptrack recording in {}", dir.display()))?;
        let names = w.into_iter().map(|x| (x.run, x.name)).collect();
        let tallies = attribute_recording(&rec, &names)?;
        out.push_str(&format!(
            "\n------------> Allocation sites per task (heaptrack, top {TOP_N} by bytes and by count; the markers at the allocation windows' edges are in no window and no counter; the innermost frame, inlined frames included, that is a task's do_logic (measured) or of the framework's modules ({}: set-up, tear-down, the executor's sections; the framework's) decides an allocation's owner, and a stack with neither is the framework's when it runs lpg_bench code; the storage wrappers' forwarding methods decide nothing, so what lpg's storage allocates below them is lpg's; the framework's are totalled apart and in no site; lpg's threads' allocations while a framework section runs are counted as the task's here, aside by the counting allocator, rmp #309, #322, #328; allocations whose stack does not pass through Rust's global allocator (libc's own, as opendir's and a thread's start-up, and std's direct System allocations) are invisible to the counting allocator and totalled apart, in no site and no other total, rmp #328)\n",
            FRAMEWORK_MODULES.join(", ")
        ));
        let mut tj = Vec::new();
        for (task, h) in &tallies {
            let by_bytes = top(
                &h.sites.iter().map(|(k, v)| (k.clone(), v.1)).collect(),
                TOP_N,
            );
            let by_count = top(
                &h.sites.iter().map(|(k, v)| (k.clone(), v.0)).collect(),
                TOP_N,
            );
            let _ = writeln!(
                out,
                "  {task}: {} allocations, {} B; framework's, apart: {} allocations, {} B; outside Rust's global allocator (libc's own), apart: {} allocations, {} B",
                h.allocations, h.bytes, h.framework.0, h.framework.1, h.outside.0, h.outside.1
            );
            for (s, b) in &by_bytes {
                let _ = writeln!(out, "    bytes {b:>14}  {s}");
            }
            for (s, c) in &by_count {
                let _ = writeln!(out, "    count {c:>14}  {s}");
            }
            let bolt = phases::crosses_bolt(&h.phases[0]);
            let by_phase: Vec<(String, u64, u64)> = phases::rows(&h.phases[1])
                .into_iter()
                .map(|(p, bytes)| {
                    let n = h.phases[0].iter().find(|(k, _)| k.to_string() == p);
                    (p, bytes, n.map_or(0, |(_, n)| *n))
                })
                .collect();
            if bolt {
                for (p, bytes, n) in &by_phase {
                    let _ = writeln!(out, "    phase {bytes:>14} B in {n} allocations  {p}");
                }
            }
            tops.insert(
                task.clone(),
                by_bytes
                    .iter()
                    .take(3)
                    .map(|(s, b)| format!("{s} ({b} B)"))
                    .collect(),
            );
            let mut j = json!({ "task": task, "allocations": h.allocations, "bytes": h.bytes,
                "framework_allocations": h.framework.0, "framework_bytes": h.framework.1,
                "outside_allocations": h.outside.0, "outside_bytes": h.outside.1,
                "by_bytes": by_bytes, "by_count": by_count });
            if bolt {
                j["bolt_phases"] = json!(by_phase);
            }
            tj.push(j);
        }
        json!({ "type": "hotspots", "profiler": "heap", "tasks": tj })
    } else {
        // A `perf.script` file (an earlier profile, or a test) is read as
        // it is; else the attribution of this process's CPU pass, else a
        // new pass over `perf.data` (rmp #245).
        let script = dir.join("perf.script");
        let a = if script.is_file() {
            let file = std::fs::File::open(&script)
                .map_err(|e| format!("read {}: {e}", script.display()))?;
            let samples = read_perf_script(std::io::BufReader::with_capacity(1 << 20, file))
                .map_err(|e| format!("read {}: {e}", script.display()))?;
            CpuAttribution {
                samples: u64::try_from(samples.samples.len()).unwrap_or(u64::MAX),
                tallies: attribute_cpu(&samples, &w),
            }
        } else if let Some(a) = take_cpu(dir) {
            a
        } else {
            stream_cpu_profile(dir)?;
            take_cpu(dir).ok_or("the CPU pass left no attribution")?
        };
        let tallies = a.tallies;
        out.push_str(&format!(
            "\n------------> Functions per task (perf record --call-graph fp, {} samples, top {TOP_N} by self and inclusive samples; process-wide: a sample of overlapping runs counts in each; {})\n",
            a.samples,
            crate::profile::INLINE_NOTE
        ));
        let mut tj = Vec::new();
        for (task, t) in &tallies {
            let s = top(&t.self_counts, TOP_N);
            let i = top(&t.inclusive, TOP_N);
            let _ = writeln!(out, "  {task}: {} samples", t.samples);
            #[allow(clippy::cast_precision_loss)]
            let pct = |c: u64| 100.0 * c as f64 / t.samples.max(1) as f64;
            for (f, c) in &s {
                let _ = writeln!(out, "    self      {:>5.1} %  {f}", pct(*c));
            }
            for (f, c) in &i {
                let _ = writeln!(out, "    inclusive {:>5.1} %  {f}", pct(*c));
            }
            tops.insert(
                task.clone(),
                s.iter()
                    .take(3)
                    .map(|(f, c)| format!("{f} ({:.1} % self)", pct(*c)))
                    .collect(),
            );
            let mut j = json!({ "task": task, "samples": t.samples, "self": s, "inclusive": i });
            if phases::crosses_bolt(&t.phases) {
                let rows = phases::rows(&t.phases);
                for (p, c) in &rows {
                    let _ = writeln!(out, "    phase     {:>5.1} %  {p}", pct(*c));
                }
                j["bolt_phases"] = json!(rows);
            }
            tj.push(j);
        }
        json!({ "type": "hotspots", "profiler": "cpu", "samples": a.samples,
            "inline_frames": crate::profile::INLINE_NOTE, "tasks": tj })
    };
    let path = dir.join("hotspots.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write {}: {e}", path.display()))?;
    let opps: Vec<(String, u64, Vec<String>)> = attribution
        .iter()
        .filter_map(|l| l.get("opportunities").and_then(Value::as_array))
        .flatten()
        .filter_map(|o| {
            Some((
                o.get("task")?.as_str()?.to_owned(),
                o.get("cost_ns")?.as_u64()?,
                o.get("facts")?
                    .as_array()?
                    .iter()
                    .filter_map(|f| f.as_str().map(str::to_owned))
                    .collect(),
            ))
        })
        .collect();
    out.push_str(&super::render_opportunities(
        &opps,
        &|t| tops.get(t).cloned(),
        "no sample or allocation fell in this task's runs",
    ));
    let _ = writeln!(out, "hot spots: {}", path.display());
    Ok(out)
}
