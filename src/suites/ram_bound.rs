//! The RAM-bound test (TS-30 Memory, design D13, rmp #88): the storage
//! core's memory does not grow with the size of the database.
//!
//! Two databases larger than the memory cap, of sizes N and 4N, run the
//! nine workloads of design D13, in this order:
//!
//! 1. a clean open;
//! 2. a full node scan and a label scan;
//! 3. `Expand` of the hub, a node of degree 10⁶;
//! 4. `point.nodesWithinDistance` with no point index;
//! 5. `check_integrity`;
//! 6. one transaction that updates every node (write-set spill, large
//!    path);
//! 7. a long reader during heavy updates (old versions on disk);
//! 8. an open after a crash (handle dropped, FR-DB-009) with many deleted
//!    and updated entries;
//! 9. a mass delete, garbage collection and a reopen.
//!
//! Each workload runs in a child process of its own, on the database the
//! earlier children left ([`child`]): a fresh process starts every
//! workload from the same state at both sizes, so its peak resident set
//! does not carry the allocator's retained memory or the cache's warm-up
//! from the workloads before it. The parent creates each database
//! directory, samples its space, deletes it at the end, also after a
//! failure, and compares the two sizes. For each workload it asserts that
//! the accountant's peak never exceeds the cap, and that the peak heap of
//! the workload's thread (`allocation-counter`, which counts only the
//! calling thread's allocations; memory handed between threads is not
//! counted at either end, [`crate::storage::memory::handed_off`]) and the
//! process's peak resident set (`VmHWM`, restarted at the workload's start
//! through `/proc/self/clear_refs`) at 4N exceed those at N by at most
//! [`HEAP_TOLERANCE`] and [`HWM_TOLERANCE`]. No time is measured.
//!
//! The children run with `MALLOC_ARENA_MAX=1`. With glibc's default
//! per-thread arenas, memory freed by the engine's threads stays resident
//! in whichever arena it came from, by an amount that depends on how the
//! threads interleave: the same workload 9 on copies of one database gave
//! a `VmHWM` of 53.6, 54.3 and 91.6 MB (rmp #88 FINDING), while the heap of
//! all threads peaked at 37.5 MB at both sizes (heaptrack). One arena makes
//! `VmHWM` follow the memory the process holds; the default arenas' figures
//! are reported in the evidence.
//!
//! The databases live in the directory `LPG_LAB_EXT4` names, on persistent
//! storage with real `fsync` (FsStorage), not in `/tmp/lpgram`: at 4N the
//! data files take gigabytes, which on a RAM-backed `tmpfs` would compete
//! with the memory being measured. The parent reports the peak space of
//! each database directory and of its `tmp/` subdirectory, sampled every
//! 50 ms.
//!
//! The test is `#[ignore]`d, so the default `cargo nextest run -p lpg`
//! does not run it. Its acceptance run uses the release profile, which
//! changes the duration and not what is measured:
//!
//! ```text
//! LPG_LAB_EXT4=/data/tmp/lpg-lab cargo test -p lpg --lib --release \
//!     suites::ram_bound -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `LPG_RAM_BOUND_NODES` replaces the node count of N ([`NODES`]), for a
//! quick trial of the harness; the acceptance run uses the default.
//! `LPG_RAM_BOUND_TRACE` prints the heap of each step of workloads 7 and 9
//! and of each commit of workload 7, for a diagnostic run only (a nested
//! measure inflates the workload's peak). `LPG_RAM_BOUND_EXIT_AFTER_DELETE`
//! ends workload 9's process right after its deletes, with everything still
//! allocated, for a heap profiler's report of what the engine holds (a
//! child run alone then leaves its database for the caller to delete).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::obs::MetricsSink;
use crate::ops::bulk::OnInvalid;
use crate::ops::bulk::model::{EdgeIn, NodeIn, Pos, Report, Sink, Source};
use crate::query::binder::SessionCtx;
use crate::query::exec::{Params, run};
use crate::storage::engine::{Engine, Tuning};
use crate::storage::graph::element_of;
use crate::storage::{FsStorage, Storage};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::tx::cursor::ScanMode;
use crate::tx::{Isolation, Transaction};
use crate::types::{Point, Srid, Value};

/// The memory cap of both databases: 32 MiB, design D13's example.
const CAP: u64 = 32 << 20;
/// Nodes of the database of size N besides the hub and its leaves: with
/// the hub's 10⁶ edges and one edge per node, about 16 times the cap on
/// disk (the sizes are measured and reported).
const NODES: u64 = 2_000_000;
/// The hub's degree, design D13's 10⁶.
const HUB_DEGREE: u64 = 1_000_000;
/// The hub's distinct neighbours; each receives `HUB_DEGREE / LEAVES`
/// parallel edges.
const LEAVES: u64 = 1_000;
/// Generated nodes that take about as much space as the hub's edges and
/// leaves (about 224 bytes per node with its `NEXT` edge, measured in the
/// trial runs): the database of size 4N has `4 n + 3 HUB_NODES` nodes, so
/// that its size is about four times that of N, whose hub is the same.
const HUB_NODES: u64 = 600_000;
/// Nodes deleted by each transaction of the mass deletes (before workload
/// 8, and workload 9). A transaction whose write set spilled spends about
/// 2.5 ms per `delete_node` reading and checking its runs' blocks (rmp #88
/// FINDING, release profile), so a single transaction would make the 4N run
/// last hours; one transaction updating every node is workload 6.
const DELETE_BATCH: u64 = 5_000;
/// Nodes updated by each transaction of workload 7.
const UPDATE_BATCH: u64 = 100_000;
/// The largest excess of a workload's thread peak heap at 4N over N.
/// Fixed before the acceptance run from the trial runs' differences
/// (`docs/evidence/sprint-8/ram-bound.md`): a structure of one byte per
/// node would exceed it at N = 2 · 10⁶ nodes.
const HEAP_TOLERANCE: u64 = 2 << 20;
/// The largest excess of a workload's `VmHWM` at 4N over N, which also
/// counts the background threads, the allocator's retained memory and the
/// stacks.
const HWM_TOLERANCE: u64 = 8 << 20;

/// The variable that names the database directory to a child.
const DB_VAR: &str = "LPG_RAM_BOUND_DB";

/// The test's path, for its children.
const TEST: &str = "suites::ram_bound::ram_does_not_grow_with_the_database_size";

/// A sink that drops every metric: the recording sink keeps every sample,
/// heap that grows with the work done.
struct Null;

impl MetricsSink for Null {
    fn counter(&self, _: &'static str, _: u64) {}
    fn gauge(&self, _: &'static str, _: u64) {}
    fn histogram(&self, _: &'static str, _: u64) {}
}

/// One workload's measurement in one child.
#[derive(Debug, Clone, Copy)]
struct Measure {
    /// The highest accountant peak of the engines the workload used.
    accountant: u64,
    /// The workload thread's peak heap, from the workload's start.
    heap: u64,
    /// The process's `VmHWM` at the workload's end, in bytes.
    hwm: u64,
}

/// The nine workloads, in the order the children run them.
const WORKLOADS: [&str; 9] = [
    "1 clean open",
    "2 node and label scans",
    "3 expand degree 1e6",
    "4 nodesWithinDistance unindexed",
    "5 check_integrity",
    "6 one tx updates every node",
    "7 long reader, heavy updates",
    "8 open after crash",
    "9 mass delete, gc, reopen",
];

#[test]
#[ignore = "RAM-bound laboratory run (rmp #88); needs LPG_LAB_EXT4; see the module documentation"]
fn ram_does_not_grow_with_the_database_size() {
    if let Some(role) = crate::test_support::child::role() {
        child(&role);
        return;
    }
    let base = std::env::var_os("LPG_LAB_EXT4")
        .map(PathBuf::from)
        .expect("LPG_LAB_EXT4 names the persistent ext4 directory of the run");
    let mut runs = BTreeMap::new();
    for factor in [1u64, 4] {
        let dir = tempfile::tempdir_in(&base).expect("run directory");
        let db = dir.path().join("db");
        std::fs::create_dir(&db).expect("database directory");
        let (stop, peak, peak_tmp) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
        );
        let sampler = {
            let (stop, peak, peak_tmp, db) =
                (stop.clone(), peak.clone(), peak_tmp.clone(), db.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    peak.fetch_max(allocated(&db), Ordering::Relaxed);
                    peak_tmp.fetch_max(allocated(&db.join("tmp")), Ordering::Relaxed);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
        };
        let r = std::panic::catch_unwind(|| {
            let mut out = String::new();
            for step in [
                "setup", "w1", "w2", "w3", "w4", "w5", "w6", "w7", "crash", "w8", "w9",
            ] {
                out.push_str(&spawn(&format!("{step}:{factor}"), &db));
            }
            out
        });
        stop.store(true, Ordering::Relaxed);
        sampler.join().expect("sampler");
        println!(
            "RAMSPACE size={factor}N dir={} peak_bytes={} peak_tmp_bytes={}",
            base.display(),
            peak.load(Ordering::Relaxed),
            peak_tmp.load(Ordering::Relaxed)
        );
        // The database is deleted whatever happened.
        drop(dir);
        match r {
            Ok(out) => {
                runs.insert(factor, parse(&out));
            }
            Err(p) => std::panic::resume_unwind(p),
        }
    }
    let (n, n4) = (&runs[&1], &runs[&4]);
    println!(
        "\n| workload | accountant peak N / 4N (B) | heap peak N / 4N (B) | heap 4N − N (B) | VmHWM N / 4N (KiB) | VmHWM 4N − N (KiB) |\n|---|---|---|---|---|---|"
    );
    let mut failures = Vec::new();
    for w in WORKLOADS {
        let (a, b) = (n[w], n4[w]);
        println!(
            "| {w} | {} / {} | {} / {} | {} | {} / {} | {} |",
            a.accountant,
            b.accountant,
            a.heap,
            b.heap,
            b.heap as i64 - a.heap as i64,
            a.hwm >> 10,
            b.hwm >> 10,
            (b.hwm as i64 - a.hwm as i64) / 1024
        );
        if a.accountant > CAP || b.accountant > CAP {
            failures.push(format!("{w}: accountant peak above the cap"));
        }
        if b.heap > a.heap + HEAP_TOLERANCE {
            failures.push(format!("{w}: heap {} at 4N, {} at N", b.heap, a.heap));
        }
        if b.hwm > a.hwm + HWM_TOLERANCE {
            failures.push(format!("{w}: VmHWM {} at 4N, {} at N", b.hwm, a.hwm));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Runs the child of `role` on database `db`, shows its output as it comes
/// (a long run can be followed), and returns its standard output.
///
/// # Panics
///
/// If the child fails.
fn spawn(role: &str, db: &Path) -> String {
    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(crate::test_support::child::ROLE_VAR, role)
        .env(DB_VAR, db)
        .env("MALLOC_ARENA_MAX", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("start the child");
    let mut stdout = String::new();
    let pipe = child.stdout.take().expect("piped stdout");
    for line in std::io::BufRead::lines(std::io::BufReader::new(pipe)) {
        let line = line.expect("child output");
        println!("{line}");
        stdout.push_str(&line);
        stdout.push('\n');
    }
    let status = child.wait().expect("wait for the child");
    assert!(
        status.success() && stdout.contains("1 passed"),
        "child {role} failed: {status:?}"
    );
    stdout
}

/// The measurements a child printed, by workload.
fn parse(stdout: &str) -> BTreeMap<&'static str, Measure> {
    let mut out = BTreeMap::new();
    for line in stdout
        .lines()
        .filter_map(|l| l.split_once("RAMBOUND ").map(|(_, m)| m))
    {
        let (w, rest) = line.split_once(" | ").expect("workload | fields");
        let field = |k: &str| -> u64 {
            rest.split_whitespace()
                .find_map(|f| f.strip_prefix(k))
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("no {k} in {line}"))
        };
        let name = WORKLOADS
            .iter()
            .find(|x| **x == w)
            .unwrap_or_else(|| panic!("unknown workload {w}"));
        out.insert(
            *name,
            Measure {
                accountant: field("accountant="),
                heap: field("heap="),
                hwm: field("hwm="),
            },
        );
    }
    assert_eq!(out.len(), WORKLOADS.len(), "a child skipped a workload");
    out
}

/// The node count of N.
fn nodes_n() -> u64 {
    std::env::var("LPG_RAM_BOUND_NODES").map_or(NODES, |v| v.parse().expect("a node count"))
}

/// The process's `VmHWM` in bytes.
fn hwm() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse::<u64>().ok())
        .expect("VmHWM in KiB")
        * 1024
}

/// Restarts `VmHWM` at the resident set now (`/proc/self/clear_refs`,
/// value 5, Linux 4.0 and later).
fn reset_hwm() {
    std::fs::write("/proc/self/clear_refs", "5").expect("reset VmHWM");
}

/// Bytes allocated on disk under `dir`, recursively.
fn allocated(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => allocated(&e.path()),
            Ok(m) => m.blocks() * 512,
            Err(_) => 0,
        })
        .sum()
}

/// The database of one child: generated nodes `v0..v{n}` with labels `A`
/// and `B` alternately, properties `p` (an integer), `loc` (a Cartesian
/// point on a 1 000-wide grid) and `s` (a 48-byte string), one `NEXT` edge
/// from each node to the next, and the hub `h` with `HUB_DEGREE` `T` edges
/// to the leaves `l0..l{LEAVES}`.
struct Generated {
    nodes: u64,
}

/// The point of node `i`.
fn loc(i: u64) -> Point {
    Point::new(Srid::Cartesian2D, &[(i % 1000) as f64, (i / 1000) as f64]).expect("2D point")
}

impl Source for Generated {
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), crate::Error> {
        let file: std::sync::Arc<str> = std::sync::Arc::from("generated");
        let node = |pos: u64, id: String, label: &str, props: Vec<(String, Value)>| NodeIn {
            file: file.clone(),
            pos: Pos::Ordinal(pos),
            id: Some(id),
            space: String::new(),
            labels: vec![label.to_owned()],
            props,
        };
        f(Ok(node(1, "h".into(), "Hub", Vec::new())))?;
        for j in 0..LEAVES {
            f(Ok(node(2 + j, format!("l{j}"), "Leaf", Vec::new())))?;
        }
        for i in 0..self.nodes {
            let label = if i % 2 == 0 { "A" } else { "B" };
            let props = vec![
                ("p".to_owned(), Value::Int(i as i64)),
                ("loc".to_owned(), Value::Point(Box::new(loc(i)))),
                ("s".to_owned(), Value::String(format!("{i:048}").into())),
            ];
            f(Ok(node(2 + LEAVES + i, format!("v{i}"), label, props)))?;
        }
        Ok(())
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), crate::Error> {
        let file: std::sync::Arc<str> = std::sync::Arc::from("generated");
        let edge = |pos: u64, start: String, end: String, ty: &str| EdgeIn {
            file: file.clone(),
            pos: Pos::Ordinal(pos),
            id: None,
            start: (String::new(), start),
            end: (String::new(), end),
            ty: ty.into(),
            props: Vec::new(),
        };
        for i in 0..HUB_DEGREE {
            f(Ok(edge(1 + i, "h".into(), format!("l{}", i % LEAVES), "T")))?;
        }
        for i in 0..self.nodes.saturating_sub(1) {
            f(Ok(edge(
                1 + HUB_DEGREE + i,
                format!("v{i}"),
                format!("v{}", i + 1),
                "NEXT",
            )))?;
        }
        Ok(())
    }
}

/// The database of one size and the child that works on it.
struct Lab {
    dir: PathBuf,
    nodes: u64,
    factor: u64,
    storage: Arc<dyn Storage>,
}

impl Lab {
    fn open(&self) -> Engine {
        Engine::open_tuned(
            &self.dir,
            self.storage.clone(),
            CAP,
            Arc::new(Null),
            Tuning::default(),
        )
        .expect("open")
    }

    /// Opens the database (not measured), runs workload `name` on it with
    /// `f`, then closes it (not measured).
    fn with_open(&self, name: &str, f: impl FnOnce(&Engine)) {
        let e = self.open();
        e.core().accountant.reset_peak();
        self.measure(name, || {
            f(&e);
            e.accountant().peak()
        });
        e.close().expect("close");
    }

    /// Runs workload `name`: `f` returns the highest accountant peak of
    /// the engines it used, measured from its start.
    fn measure(&self, name: &str, f: impl FnOnce() -> u64) {
        reset_hwm();
        let start = std::time::Instant::now();
        let mut accountant = 0;
        let info = allocation_counter::measure(|| accountant = f());
        // Duration only to plan runs; nothing is asserted on it.
        eprintln!("{name}: {:.1} s", start.elapsed().as_secs_f64());
        let m = Measure {
            accountant,
            heap: info.bytes_max,
            hwm: hwm(),
        };
        assert!(
            m.accountant <= CAP,
            "{name}: accountant peak {}",
            m.accountant
        );
        println!(
            "RAMBOUND {name} | size={}N accountant={} heap={} hwm={}",
            self.factor, m.accountant, m.heap, m.hwm
        );
    }
}

/// Runs `f`, one step of a workload, and prints its duration (to plan
/// runs; nothing is asserted on it) and, in a diagnostic run
/// (`LPG_RAM_BOUND_TRACE`), its own peak heap: a nested measure adds that
/// peak to the workload's, so compared runs do not take it.
fn step<R>(name: &str, f: impl FnOnce() -> R) -> R {
    let start = std::time::Instant::now();
    let mut out = None;
    let heap = if std::env::var_os("LPG_RAM_BOUND_TRACE").is_some() {
        let info = allocation_counter::measure(|| out = Some(f()));
        format!(
            ", heap peak {} B, kept {} B",
            info.bytes_max, info.bytes_current
        )
    } else {
        out = Some(f());
        String::new()
    };
    eprintln!("  {name}: {:.1} s{heap}", start.elapsed().as_secs_f64());
    out.expect("the step ran")
}

/// Runs a query in `tx` and returns its single integer.
fn count(tx: &mut Transaction, text: &str) -> i64 {
    count_with(tx, text, &Params::new())
}

/// [`count`] with parameters.
fn count_with(tx: &mut Transaction, text: &str, params: &Params) -> i64 {
    let mut c = run(
        text,
        tx,
        &SessionCtx::new(crate::test_support::OWNER),
        params,
    )
    .unwrap_or_else(|e| panic!("{text}: {e}"));
    let mut out = None;
    while let Some(b) = c.next_batch(tx).unwrap_or_else(|e| panic!("{text}: {e}")) {
        for r in b.rows() {
            match r {
                [Value::Int(n)] => out = Some(*n),
                other => panic!("{text}: row {other:?}"),
            }
        }
    }
    out.unwrap_or_else(|| panic!("{text}: no row"))
}

/// The generated nodes left: those labelled `A` or `B`.
fn generated(e: &Engine) -> u64 {
    let mut tx = e.begin(Isolation::Snapshot).expect("begin");
    let a = count(&mut tx, "MATCH (n:A) RETURN count(*)");
    let b = count(&mut tx, "MATCH (n:B) RETURN count(*)");
    tx.abort();
    (a + b) as u64
}

/// Calls `f` with every node identifier of graph `g` with label `A` or
/// `B`, read by a snapshot transaction's bulk cursor (one leaf held).
fn each_node(e: &Engine, mut f: impl FnMut(u64, u64)) {
    let mut r = e.begin(Isolation::Snapshot).expect("begin");
    let g = r.graph(DEFAULT_GRAPH_ID).expect("graph");
    let p = e.token_id(TokenKind::PropertyKey, "p").expect("token p");
    let mut c = r
        .cursor(g.nodes, b"", None, ScanMode::Bulk)
        .expect("cursor");
    while let Some((k, v)) = c.next().expect("next") {
        let id = element_of(k).expect("element key");
        let (_, props) = crate::types::record::decode(v).expect("node record");
        if let Some((_, Value::Int(i))) = props.iter().find(|(key, _)| *key == p) {
            f(id, *i as u64);
        }
    }
    drop(c);
    r.abort();
}

/// Updates property `u` to `value` on every generated node whose `p`
/// passes `pick`, in transactions of at most `batch` nodes; returns the
/// count.
fn update(e: &Engine, value: i64, batch: u64, pick: impl Fn(u64) -> bool) -> u64 {
    let u = e.token(TokenKind::PropertyKey, "u").expect("token u");
    let mut done = 0;
    let mut tx = e.begin(Isolation::Snapshot).expect("begin");
    let g = tx.graph(DEFAULT_GRAPH_ID).expect("graph");
    let mut in_tx = 0;
    each_node(e, |id, p| {
        if !pick(p) {
            return;
        }
        tx.set_property(&g, id, u, Value::Int(value))
            .expect("set_property");
        done += 1;
        in_tx += 1;
        if in_tx == batch {
            let full = std::mem::replace(&mut tx, e.begin(Isolation::Snapshot).expect("begin"));
            // A nested measure adds its peak to the enclosing one
            // (`allocation-counter` 0.8.1 `measure`), so it runs only in a
            // diagnostic run, whose workload peaks are not compared.
            if std::env::var_os("LPG_RAM_BOUND_TRACE").is_none() {
                full.commit().expect("commit");
            } else {
                let info = allocation_counter::measure(|| {
                    full.commit().expect("commit");
                });
                eprintln!(
                    "  batch commit: heap peak {} B, kept {} B, accountant {} B",
                    info.bytes_max,
                    info.bytes_current,
                    e.accountant().used()
                );
            }
            in_tx = 0;
        }
    });
    tx.commit().expect("commit");
    done
}

/// Deletes, with their edges, the generated nodes whose `p` passes
/// `pick`, in transactions of at most [`DELETE_BATCH`] nodes; returns the
/// count.
fn delete(e: &Engine, pick: impl Fn(u64) -> bool) -> u64 {
    let mut done = 0;
    let mut tx = e.begin(Isolation::Snapshot).expect("begin");
    let g = tx.graph(DEFAULT_GRAPH_ID).expect("graph");
    let mut in_tx = 0;
    each_node(e, |id, p| {
        if pick(p) {
            assert!(tx.delete_node(&g, id, true).expect("delete_node"));
            done += 1;
            in_tx += 1;
            if in_tx == DELETE_BATCH {
                let full = std::mem::replace(&mut tx, e.begin(Isolation::Snapshot).expect("begin"));
                full.commit().expect("commit");
                in_tx = 0;
            }
        }
    });
    tx.commit().expect("commit");
    done
}

/// The generated nodes deleted before the crash of workload 8.
fn deleted_before_crash(n: u64) -> u64 {
    (0..n).filter(|p| p % 4 == 1).count() as u64
}

/// One child: the step `role`, `<step>:<factor>`, on the database of size
/// `factor` × N in the directory [`DB_VAR`] names.
fn child(role: &str) {
    let (stage, factor) = role.split_once(':').expect("<step>:<factor>");
    let factor: u64 = factor.parse().expect("a size factor");
    // The measured heap leaves out memory one thread allocates and another
    // frees (`storage::memory::handed_off`: cache slots' buffers, committed
    // write-key sets), which the accountant bounds: the thread counter
    // would keep counting it after another thread freed it.
    crate::storage::memory::UNCOUNTED_HANDOFFS.store(true, std::sync::atomic::Ordering::Relaxed);
    let lab = Lab {
        dir: PathBuf::from(std::env::var_os(DB_VAR).expect("the database directory")),
        nodes: nodes_n() * factor + (factor - 1) * HUB_NODES,
        factor,
        storage: Arc::new(FsStorage),
    };
    let n = lab.nodes;
    match stage {
        "setup" => setup(&lab),
        "w1" => {
            let mut engine = None;
            lab.measure(WORKLOADS[0], || {
                let e = lab.open();
                let peak = e.accountant().peak();
                engine = Some(e);
                peak
            });
            engine.expect("engine").close().expect("close");
        }
        "w2" => lab.with_open(WORKLOADS[1], |e| {
            let mut tx = e.begin(Isolation::Snapshot).expect("begin");
            assert_eq!(
                count(&mut tx, "MATCH (n) RETURN count(*)"),
                (n + 1 + LEAVES) as i64
            );
            assert_eq!(
                count(&mut tx, "MATCH (n:A) RETURN count(*)"),
                n.div_ceil(2) as i64
            );
            tx.abort();
        }),
        "w3" => lab.with_open(WORKLOADS[2], |e| {
            let mut tx = e.begin(Isolation::Snapshot).expect("begin");
            assert_eq!(
                count(&mut tx, "MATCH (h:Hub)-[:T]->(x) RETURN count(*)"),
                HUB_DEGREE as i64
            );
            tx.abort();
        }),
        "w4" => lab.with_open(WORKLOADS[3], |e| {
            let want = (0..n)
                .filter(|i| i % 2 == 0)
                .filter(|&i| {
                    let (x, y) = ((i % 1000) as f64, (i / 1000) as f64);
                    x * x + y * y <= 6.25
                })
                .count() as i64;
            let mut tx = e.begin(Isolation::Snapshot).expect("begin");
            assert_eq!(
                count_with(
                    &mut tx,
                    "CALL point.nodesWithinDistance('A', 'loc', $c, $r) YIELD node RETURN count(*)",
                    &Params::from([
                        ("c".to_owned(), Value::Point(Box::new(loc(0)))),
                        ("r".to_owned(), Value::Float(2.5)),
                    ])
                ),
                want
            );
            tx.abort();
        }),
        "w5" => lab.with_open(WORKLOADS[4], |e| {
            assert_eq!(e.check_integrity().expect("check"), Vec::<String>::new());
        }),
        "w6" => lab.with_open(WORKLOADS[5], |e| {
            assert_eq!(update(e, 1, u64::MAX, |_| true), n);
            let mut tx = e.begin(Isolation::Snapshot).expect("begin");
            assert_eq!(
                count(&mut tx, "MATCH (n) WHERE n.u = 1 RETURN count(*)"),
                n as i64
            );
            tx.abort();
        }),
        "w7" => lab.with_open(WORKLOADS[6], |e| {
            let mut reader = e.begin(Isolation::Snapshot).expect("begin");
            let updated = step("updates", || update(e, 2, UPDATE_BATCH, |_| true));
            assert_eq!(updated, n);
            // Every update after the reader's snapshot left the version it
            // reads on disk.
            let old = step("long reader", || {
                count(&mut reader, "MATCH (n) WHERE n.u = 1 RETURN count(*)")
            });
            assert_eq!(old, n as i64);
            reader.abort();
            let mut tx = e.begin(Isolation::Snapshot).expect("begin");
            assert_eq!(
                count(&mut tx, "MATCH (n) WHERE n.u = 2 RETURN count(*)"),
                n as i64
            );
            tx.abort();
        }),
        "crash" => {
            // Many deleted and updated entries, then a crash: the handle is
            // dropped without a close (FR-DB-009). Not measured.
            let e = lab.open();
            assert_eq!(delete(&e, |p| p % 4 == 1), deleted_before_crash(n));
            assert_eq!(
                update(&e, 3, u64::MAX, |p| p % 4 == 2),
                (0..n).filter(|p| p % 4 == 2).count() as u64
            );
            drop(e);
        }
        "w8" => {
            let mut engine = None;
            lab.measure(WORKLOADS[7], || {
                let e = lab.open();
                let peak = e.accountant().peak();
                engine = Some(e);
                peak
            });
            let e = engine.expect("engine");
            assert_eq!(generated(&e), n - deleted_before_crash(n));
            e.close().expect("close");
        }
        "w9" => {
            let left = n - deleted_before_crash(n);
            let e = lab.open();
            // The workload's thread runs every garbage-collection pass: the
            // collector's thread would otherwise share the work by timing,
            // and the thread counter would see a share that varies from run
            // to run (rmp #88 FINDING: 12.8 to 29.1 MB at 4N).
            crate::tx::tests::pause_gc(&e);
            e.core().accountant.reset_peak();
            let mut engine = None;
            lab.measure(WORKLOADS[8], || {
                let gone = step("delete", || delete(&e, |p| p % 2 == 0));
                if std::env::var_os("LPG_RAM_BOUND_EXIT_AFTER_DELETE").is_some() {
                    // Diagnostic: ends the process with everything still
                    // allocated, for a heap profiler's report of what is
                    // held.
                    std::process::exit(0);
                }
                let mut peak = e.accountant().peak();
                let removed = step("gc", || {
                    let mut removed = 0;
                    loop {
                        let pass = crate::tx::gc::pass(e.core()).expect("gc pass");
                        removed += pass.removed;
                        if pass.removed == 0 && pass.trees == 0 {
                            break removed;
                        }
                    }
                });
                eprintln!("  gc removed {removed} entries");
                peak = peak.max(e.accountant().peak());
                // Its teardown frees what the workload allocated before the
                // reopen; the reopen is measured from an empty pool.
                step("close", || e.close().expect("close"));
                let e = step("reopen", || lab.open());
                assert_eq!(step("count", || generated(&e)), left - gone);
                peak = peak.max(e.accountant().peak());
                engine = Some(e);
                peak
            });
            engine.expect("engine").close().expect("close");
        }
        other => panic!("unknown stage {other}"),
    }
}

/// Creates the database and loads it, then closes it cleanly. Not
/// measured.
fn setup(lab: &Lab) {
    let n = lab.nodes;
    let setup = std::time::Instant::now();
    let e = Engine::create_tuned(
        &lab.dir,
        lab.storage.clone(),
        CAP,
        crate::test_support::OWNER,
        Arc::new(Null),
        Tuning::default(),
    )
    .expect("create");
    let storage = e.core().storage.clone();
    let mut report =
        Report::create(&*storage, &lab.dir, "report", OnInvalid::Abort).expect("report");
    let loaded = crate::ops::bulk::fast::load(
        &e,
        DEFAULT_GRAPH_ID,
        &mut Generated { nodes: n },
        &mut report,
    )
    .expect("fast load");
    report.commit().expect("report");
    assert_eq!(loaded, (n + 1 + LEAVES, HUB_DEGREE + n - 1));
    eprintln!("load: {:.1} s", setup.elapsed().as_secs_f64());
    e.close().expect("close");
    println!(
        "RAMSIZE size={}N nodes={n} data_bytes={}",
        lab.factor,
        allocated(&lab.dir)
    );
}
