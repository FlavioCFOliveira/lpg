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
//! innermost frame outside the allocator.
//!
//! **Off-CPU stacks** need `perf sched` or `perf trace` tracepoints, which
//! need root unless `kernel.perf_event_paranoid` is -1 and tracefs is
//! readable ([`off_cpu_status`]).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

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

/// The runs of a results file's `task_stat` lines.
#[must_use]
pub fn windows(lines: &[Value]) -> Vec<Window> {
    let mut w: Vec<Window> = lines
        .iter()
        .filter(|l| l.get("type").and_then(Value::as_str) == Some("task_stat"))
        .filter_map(|l| {
            Some(Window {
                run: l.get("run")?.as_u64()?,
                name: l.get("name")?.as_str()?.to_owned(),
                start: l.get("mono_start_ns")?.as_u64()?,
                end: l.get("mono_end_ns")?.as_u64()?,
            })
        })
        .filter(|w| w.end > w.start)
        .collect();
    w.sort_by_key(|x| x.start);
    w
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
    type Ids = BTreeMap<u32, u64>;
    let mut by: BTreeMap<String, (u64, Ids, Ids)> = BTreeMap::new();
    sweep(&items, w, |win, s| {
        let t = by.entry(win.name.clone()).or_default();
        t.0 += 1;
        if let Some(leaf) = s.frames.first() {
            *t.1.entry(*leaf).or_default() += 1;
        }
        let mut seen = std::collections::BTreeSet::new();
        for f in &s.frames {
            if seen.insert(*f) {
                *t.2.entry(*f).or_default() += 1;
            }
        }
    });
    let name = |i: u32| samples.names.get(i as usize).cloned().unwrap_or_default();
    by.into_iter()
        .map(|(task, (n, selfs, incl))| {
            (
                task,
                CpuTally {
                    samples: n,
                    self_counts: selfs.into_iter().map(|(i, c)| (name(i), c)).collect(),
                    inclusive: incl.into_iter().map(|(i, c)| (name(i), c)).collect(),
                },
            )
        })
        .collect()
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
/// runs whose markers enclose it (module documentation). Pure.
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

/// A task's allocations, bytes, and per site id (allocations, bytes).
type SiteTally = (u64, u64, std::collections::HashMap<u32, (u64, u64)>);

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
    // trace index → (ip index, parent).
    let mut traces: Vec<(usize, usize)> = vec![(0, 0)];
    // info index → (size, trace).
    let mut infos: Vec<(u64, usize)> = Vec::new();
    let mut open: BTreeMap<u64, ()> = BTreeMap::new();
    let mut site_of: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    let mut tallies: BTreeMap<&str, SiteTally> = BTreeMap::new();
    let base = marker_base as u64;
    let max_run = names.keys().max().copied().unwrap_or(0);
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
                let mut seen: Vec<&str> = Vec::new();
                for run in open.keys() {
                    let Some(name) = names.get(run) else { continue };
                    if seen.contains(&name.as_str()) {
                        continue;
                    }
                    seen.push(name);
                    let h = tallies.entry(name).or_default();
                    h.0 += 1;
                    h.1 += size;
                    let e = h.2.entry(site).or_default();
                    e.0 += 1;
                    e.1 += size;
                }
            }
            _ => {}
        }
    }
    Ok(tallies
        .into_iter()
        .map(|(task, (allocations, bytes, sites))| {
            (
                task.to_owned(),
                HeapTally {
                    allocations,
                    bytes,
                    sites: sites
                        .into_iter()
                        .map(|(s, v)| (name_of[s as usize].clone(), v))
                        .collect(),
                },
            )
        })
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
    // Only the lines this step reads, one at a time (a long run's results
    // file holds hundreds of megabytes: `results::for_each_line`).
    let mut lines = Vec::new();
    crate::results::for_each_line(&dir.join("results.jsonl"), |l| {
        if matches!(
            l.get("type").and_then(Value::as_str),
            Some("task_stat" | "attribution")
        ) {
            lines.push(l);
        }
        Ok(())
    })?;
    let w = windows(&lines);
    let names: BTreeMap<u64, String> = w.iter().map(|x| (x.run, x.name.clone())).collect();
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
        let tallies = attribute_recording(&rec, &names)?;
        out.push_str(&format!(
            "\n------------> Allocation sites per task (heaptrack, top {TOP_N} by bytes and by count; marker allocations at task boundaries excluded)\n"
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
                "  {task}: {} allocations, {} B",
                h.allocations, h.bytes
            );
            for (s, b) in &by_bytes {
                let _ = writeln!(out, "    bytes {b:>14}  {s}");
            }
            for (s, c) in &by_count {
                let _ = writeln!(out, "    count {c:>14}  {s}");
            }
            tops.insert(
                task.clone(),
                by_bytes
                    .iter()
                    .take(3)
                    .map(|(s, b)| format!("{s} ({b} B)"))
                    .collect(),
            );
            tj.push(
                json!({ "task": task, "allocations": h.allocations, "bytes": h.bytes,
                "by_bytes": by_bytes, "by_count": by_count }),
            );
        }
        json!({ "type": "hotspots", "profiler": "heap", "tasks": tj })
    } else {
        let script = dir.join("perf.script");
        let file =
            std::fs::File::open(&script).map_err(|e| format!("read {}: {e}", script.display()))?;
        let samples = read_perf_script(std::io::BufReader::with_capacity(1 << 20, file))
            .map_err(|e| format!("read {}: {e}", script.display()))?;
        let tallies = attribute_cpu(&samples, &w);
        out.push_str(&format!(
            "\n------------> Functions per task (perf record --call-graph fp, {} samples, top {TOP_N} by self and inclusive samples; process-wide: a sample of overlapping runs counts in each)\n",
            samples.samples.len()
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
            tj.push(json!({ "task": task, "samples": t.samples, "self": s, "inclusive": i }));
        }
        json!({ "type": "hotspots", "profiler": "cpu", "samples": samples.samples.len(), "tasks": tj })
    };
    let path = dir.join("hotspots.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write {}: {e}", path.display()))?;
    let opps: Vec<(String, u64, Vec<String>)> = lines
        .iter()
        .filter(|l| l.get("type").and_then(Value::as_str) == Some("attribution"))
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
