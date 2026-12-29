//! `lpg-bench external`: one workload on lpg, Neo4j and Memgraph, one
//! database at a time, on this machine and with the same limits (TS-30
//! Benchmark framework, Comparison with other databases; rmp #516,
//! NFR-PERF-002, NFR-PERF-006). `.config/compare3.sh` builds the programs
//! and starts it.
//!
//! A run of one database: bulk load; stored size; then the read iterations,
//! each on a restarted server with the operating system's cache of its files
//! dropped; then the write iterations, so that no read sees a write. The
//! phases of an iteration:
//!
//! * `counts`: the nodes and edges, against what the load must have made;
//! * `check`: every read once, on one connection. Its results are hashed and
//!   compared between the databases. It also warms the caches, so that its
//!   latencies are those of first executions and are reported apart;
//! * `c1`, `c<K>`: the reads, repeated and shuffled, dealt to K connections,
//!   each of which sends an operation when the previous one has ended;
//! * `writes`: the write transactions of this iteration, on one connection,
//!   in the order of the workload; then `counts` again. For BI, daily batches
//!   of LDBC, after which `recheck` compares the result of every read again;
//! * for BI, the phases of [`plan::STAGES`], which make and remove what BI19
//!   and BI20 precompute.
//!
//! Everything goes to `results.jsonl` in a new directory under
//! `LPG_BENCH_RESULTS_DIR/compare3`; [`report`] reads such files.

pub mod plan;
pub mod probe;
pub mod report;
pub mod servers;

use std::collections::BTreeMap;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value as J, json};

use crate::config::Config;
use crate::env::{Environment, RealHost};
use crate::feeds::graph_source::GraphSource;
use crate::{compare, results, seeds};
use plan::{Plan, Sizes, Workload};
use servers::{Dirs, Settings, Target};

const USAGE: &str = "usage:
  lpg-bench external run --workload interactive|bi|micro --database NAME[,NAME]|all [options]
  lpg-bench external run --workload bi15 --database <lpg|neo4j> [options]
  lpg-bench external run --workload driver
  lpg-bench external report DIR...
databases: lpg, lpg-inprocess, neo4j, memgraph; all: these and the cost of the driver
options (defaults depend on the workload):
  --source SPEC        the dataset, e.g. snb:quick
  --iterations N       read and write iterations (3); 4 or more, even, give an A/A comparison
  --params N           parameter sets per read query
  --repeat N           executions of each read in a timed phase
  --writes N           write transactions per iteration; daily batches for bi
  --connections K,...  connections of the concurrent phases
  --skip QUERY,...     queries left out for every database
  --memory SIZE        hard limit of the server (8G)
  --cache SIZE         lpg's memory cap and Neo4j's page cache (4G)
  --timeout SECONDS    limit of one operation
  --server-cpus LIST   (0-11)
  --client-cpus LIST   (12-15)
  --seed HEX           (LPG_BENCH_SEED, or drawn and printed)";

/// The two count operations before the plan's.
const COUNTS: [(&str, &str); 2] = [
    ("nodes", "MATCH (n) RETURN COUNT(*) AS c"),
    ("edges", "MATCH ()-[r]->() RETURN COUNT(*) AS c"),
];

/// The options of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    workload: Workload,
    targets: Vec<Target>,
    source: Option<String>,
    iterations: usize,
    params: usize,
    repeat: usize,
    writes: usize,
    connections: Vec<usize>,
    skip: Vec<String>,
    memory: u64,
    cache: u64,
    timeout: u64,
    server_cpus: String,
    client_cpus: String,
    seed: Option<u64>,
}

/// `512M`, `8G` or bytes.
fn size(s: &str) -> Result<u64, String> {
    let (digits, unit) = match s.strip_suffix(['G', 'M', 'K']) {
        Some(d) => (d, &s[d.len()..]),
        None => (s, ""),
    };
    let n: u64 = digits.parse().map_err(|e| format!("size {s:?}: {e}"))?;
    let shift = match unit {
        "G" => 30,
        "M" => 20,
        "K" => 10,
        _ => 0,
    };
    n.checked_mul(1 << shift)
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("size {s:?} is out of range"))
}

fn count(opt: &str, s: &str, least: usize) -> Result<usize, String> {
    s.parse()
        .ok()
        .filter(|n| *n >= least)
        .ok_or_else(|| format!("{opt} {s:?}: a number from {least} is needed"))
}

impl Options {
    fn parse(args: &[String]) -> Result<Options, String> {
        let mut given: BTreeMap<&str, &str> = BTreeMap::new();
        let mut it = args.iter();
        while let Some(o) = it.next() {
            let name = o
                .strip_prefix("--")
                .ok_or_else(|| format!("unknown argument {o:?}\n{USAGE}"))?;
            let v = it.next().ok_or_else(|| format!("{o} needs a value"))?;
            if given.insert(name, v).is_some() {
                return Err(format!("{o} is given twice"));
            }
        }
        let mut take = |name: &str| given.remove(name);
        let workload = Workload::parse(take("workload").ok_or(USAGE)?)?;
        // Parameter sets, repetitions, writes, connections, timeout: a run of
        // a few minutes per database at the default scale.
        let (params, repeat, writes, connections, timeout) = match workload {
            Workload::Interactive => (20, 5, 200, "8", 60),
            Workload::Bi => (5, 1, 1, "4", 600),
            Workload::Bi15 => (5, 1, 0, "", 600),
            Workload::Micro => (1, 500, 200, "8", 10),
            Workload::Driver => (1, 1000, 0, "8", 10),
        };
        let targets = match (workload, take("database")) {
            (Workload::Driver, None) => vec![Target::Null],
            (Workload::Driver, Some(_)) => {
                return Err("the workload driver has no database".to_owned());
            }
            (_, None) => return Err(format!("--database is missing\n{USAGE}")),
            (_, Some("all")) => Target::ALL.to_vec(),
            (_, Some(list)) => list
                .split(',')
                .map(Target::parse)
                .collect::<Result<_, _>>()?,
        };
        let number = |opt: &str, v: Option<&str>, default: usize, least: usize| {
            v.map_or(Ok(default), |v| count(opt, v, least))
        };
        let words = |v: Option<&str>| -> Vec<String> {
            v.map(|v| v.split(',').map(str::to_owned).collect())
                .unwrap_or_default()
        };
        let o = Options {
            workload,
            targets,
            source: take("source")
                .or(workload.source())
                .filter(|_| workload.source().is_some())
                .map(str::to_owned),
            iterations: number("--iterations", take("iterations"), 3, 1)?,
            params: number("--params", take("params"), params, 1)?,
            repeat: number("--repeat", take("repeat"), repeat, 1)?,
            writes: number("--writes", take("writes"), writes, 0)?,
            connections: take("connections")
                .unwrap_or(connections)
                .split(',')
                .filter(|k| !(k.is_empty() && workload == Workload::Bi15))
                .map(|k| count("--connections", k, 2))
                .collect::<Result<_, _>>()?,
            skip: words(take("skip")),
            memory: size(take("memory").unwrap_or("8G"))?,
            cache: size(take("cache").unwrap_or("4G"))?,
            timeout: number("--timeout", take("timeout"), timeout, 1)? as u64,
            server_cpus: take("server-cpus").unwrap_or("0-11").to_owned(),
            client_cpus: take("client-cpus").unwrap_or("12-15").to_owned(),
            seed: take("seed").map(seeds::parse_seed).transpose()?,
        };
        if let Some(name) = given.keys().next() {
            return Err(format!("unknown option --{name}\n{USAGE}"));
        }
        if o.cache >= o.memory {
            return Err("--cache must be below --memory".to_owned());
        }
        if o.writes > 0 && matches!(workload, Workload::Driver | Workload::Bi15) {
            return Err(format!("the workload {} has no writes", workload.name()));
        }
        if workload == Workload::Bi15 {
            if o.targets.contains(&Target::Memgraph) {
                return Err(
                    "bi15 runs on lpg and neo4j only: Memgraph does not support BI15 without its \
                     MAGE library"
                        .to_owned(),
                );
            }
            if !o.connections.is_empty() {
                return Err("bi15 has one connection: two runs of BI15 at once conflict".to_owned());
            }
        }
        Ok(o)
    }
}

/// The lines of a JSON Lines file.
fn json_lines(path: &Path) -> Result<Vec<J>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    std::io::BufReader::new(f)
        .lines()
        .enumerate()
        .map(|(i, l)| {
            l.map_err(|e| e.to_string())
                .and_then(|l| serde_json::from_str(&l).map_err(|e| e.to_string()))
                .map_err(|e| format!("{} line {}: {e}", path.display(), i + 1))
        })
        .collect()
}

/// The job of one start of a server: the operations of the whole plan, the
/// counts first, so that an operation has the same number everywhere; one
/// that `dialect` has no text for has no step and is in no phase.
fn job(plan: &Plan, target: Target, timeout: Duration, phases: &[J]) -> J {
    let dialect = target.dialect();
    let mut statements: Vec<String> = Vec::new();
    let mut known: BTreeMap<String, usize> = BTreeMap::new();
    let mut id = |text: &str| {
        *known.entry(text.to_owned()).or_insert_with(|| {
            statements.push(text.to_owned());
            statements.len() - 1
        })
    };
    let mut queries: Vec<J> = plan
        .queries
        .iter()
        .map(
            |q| json!({"name": q.name, "columns": q.columns, "ordered": q.ordered, "first": q.first, "sets": q.sets}),
        )
        .collect();
    let mut ops = Vec::new();
    for (name, text) in COUNTS {
        ops.push(json!({
            "q": queries.len(), "mode": "read", "steps": [{"s": id(text), "p": {}}],
            "nodes": 0, "edges": 0,
        }));
        queries.push(json!({"name": name, "columns": [], "ordered": true, "first": 0, "sets": []}));
    }
    for r in &plan.reads {
        let steps: Vec<J> = plan.queries[r.query]
            .text(dialect)
            .iter()
            .map(|t| json!({"s": id(t), "p": r.params}))
            .collect();
        ops.push(json!({
            "q": r.query, "mode": "read", "steps": steps, "nodes": 0, "edges": 0,
        }));
    }
    for w in &plan.writes {
        let of = match dialect {
            plan::Dialect::Gql => &w.gql,
            _ => &w.cypher,
        };
        let steps: Vec<J> = of
            .statements
            .iter()
            .map(|(t, p)| json!({"s": id(t), "p": p}))
            .collect();
        ops.push(json!({
            "q": w.query, "mode": if w.batch { "batch" } else { "tx" }, "steps": steps,
            "nodes": of.creates.0, "edges": of.creates.1,
        }));
    }
    let precompute = plan
        .queries
        .iter()
        .position(|q| q.name == plan::PRECOMPUTE)
        .unwrap_or(0);
    for stage in &plan.stages[dialect as usize] {
        let steps: Vec<J> = stage
            .iter()
            .map(|(t, p)| json!({"s": id(t), "p": p}))
            .collect();
        ops.push(json!({
            "q": precompute, "mode": "batch", "steps": steps, "nodes": 0, "edges": 0,
        }));
    }
    json!({
        "timeout_ms": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        "queries": queries, "statements": statements, "ops": ops, "phases": phases,
    })
}

/// `ops` dealt to `k` lanes in turn.
fn deal(ops: &[usize], k: usize) -> Vec<Vec<usize>> {
    (0..k)
        .map(|lane| ops.iter().copied().skip(lane).step_by(k).collect())
        .collect()
}

fn phase(name: &str, digest: bool, lanes: &[Vec<usize>]) -> J {
    json!({ "name": name, "digest": digest, "lanes": lanes })
}

/// Of `reads`, those that `target` has a text for: their operation numbers.
fn read_ops(plan: &Plan, target: Target, reads: Vec<usize>) -> Vec<usize> {
    reads
        .into_iter()
        .filter(|r| {
            plan.queries[plan.reads[*r].query]
                .text(target.dialect())
                .is_ok()
        })
        .map(|r| r + COUNTS.len())
        .collect()
}

/// The phase `name` of [`plan::STAGES`], if `target` has a statement in it.
fn stage(plan: &Plan, target: Target, name: &str) -> Option<J> {
    let n = plan::STAGES.iter().position(|s| *s == name)?;
    let op = COUNTS.len() + plan.reads.len() + plan.writes.len() + n;
    (!plan.stages[target.dialect() as usize][n].is_empty()).then(|| phase(name, false, &[vec![op]]))
}

/// The phases of read iteration `i`.
fn read_phases(plan: &Plan, target: Target, o: &Options, seed: u64, i: usize) -> Vec<J> {
    let ops = |reads| read_ops(plan, target, reads);
    let mut phases = Vec::new();
    if target != Target::Null {
        phases.push(phase("counts", true, &[(0..COUNTS.len()).collect()]));
    }
    phases.extend(stage(plan, target, "project"));
    phases.push(phase(
        "check",
        true,
        &[ops((0..plan.reads.len()).collect())],
    ));
    for k in std::iter::once(1).chain(o.connections.iter().copied()) {
        let label = format!("compare3/order/{i}/{k}");
        let order = ops(plan.order(seed, &label, o.repeat));
        phases.push(phase(&format!("c{k}"), false, &deal(&order, k)));
    }
    phases
}

/// The phases of write iteration `i`.
fn write_phases(plan: &Plan, target: Target, o: &Options, i: usize) -> Vec<J> {
    let first = COUNTS.len() + plan.reads.len();
    let ops: Vec<usize> = (i * o.writes..((i + 1) * o.writes).min(plan.writes.len()))
        .map(|w| first + w)
        .collect();
    let mut phases = Vec::from_iter(stage(plan, target, "clean"));
    phases.push(phase("writes", false, &[ops]));
    phases.extend(stage(plan, target, "rebuild"));
    if plan.workload == Workload::Bi {
        let reads = read_ops(plan, target, (0..plan.reads.len()).collect());
        phases.push(phase("recheck", true, &[reads]));
    }
    phases.push(phase("counts", true, &[(0..COUNTS.len()).collect()]));
    phases
}

/// The results file of a run, and its work directory, deleted when this is
/// dropped.
struct Run<'a> {
    file: std::fs::File,
    results: PathBuf,
    work: PathBuf,
    dirs: Dirs,
    plan: &'a Plan,
    target: Target,
    settings: &'a Settings,
    /// The nodes and edges that the database must have.
    counts: (i64, i64),
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.work) {
            eprintln!("compare3: {} is left: {e}", self.work.display());
        }
    }
}

impl Run<'_> {
    fn write(&mut self, v: &J) -> Result<(), String> {
        writeln!(self.file, "{v}").map_err(|e| format!("{}: {e}", self.results.display()))
    }

    /// Starts the server on cold caches, runs `phases` and records them.
    fn iteration(&mut self, kind: &str, i: usize, phases: &[J]) -> Result<(), String> {
        compare::evict_os_cache(&self.dirs.data)?;
        let from = Instant::now();
        let server = match self.target {
            Target::LpgInProcess => None,
            t => Some(self.settings.start(t, &self.dirs, false)?),
        };
        let started = from.elapsed().as_secs_f64();
        let samples = self.dirs.scratch.join("samples.jsonl");
        let _ = std::fs::remove_file(&samples);
        let driven = self.settings.drive(
            self.target,
            server.as_ref(),
            &self.dirs,
            job(self.plan, self.target, self.settings.timeout, phases),
            &samples,
        )?;
        self.write(&json!({
            "type": "start", "kind": kind, "iteration": i,
            // In process, opening the database is part of the client's start.
            "start_s": server.as_ref().map(|_| started),
            "server_command": server.as_ref().map(|s| &s.command),
            "client_command": driven.command, "client": driven.client, "probe": driven.probe,
        }))?;
        for (done, used) in &driven.phases {
            let mut p = done.clone();
            p["type"] = "phase".into();
            p["kind"] = kind.into();
            p["iteration"] = i.into();
            p["used"] = used.clone();
            self.write(&p)?;
        }
        let mut samples = json_lines(&samples)?;
        for s in &mut samples {
            self.judge(s)?;
            s["type"] = "sample".into();
            s["kind"] = kind.into();
            s["iteration"] = i.into();
            self.write(s)?;
        }
        if let Some(s) = server {
            s.stop()?;
        }
        Ok(())
    }

    /// Names the query of a sample, and compares its result with the one that
    /// is known without a database.
    ///
    /// # Errors
    ///
    /// The graph does not have the nodes and edges it must have: nothing
    /// measured on it means anything.
    fn judge(&mut self, s: &mut J) -> Result<(), String> {
        let op = s["op"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("a sample without an operation: {s}"))?;
        let reads = self.plan.reads.len();
        let Some(op) = op.checked_sub(COUNTS.len()) else {
            let want = [self.counts.0, self.counts.1][op];
            if s["text"] != format!("i{want}") {
                return Err(format!(
                    "{}: {} is {s}, {want} expected",
                    self.target.name(),
                    COUNTS[op].0
                ));
            }
            s["query"] = COUNTS[op].0.into();
            return Ok(());
        };
        let query = if op < reads {
            let r = &self.plan.reads[op];
            if let (Some(want), Some(got)) = (&r.expect, s["text"].as_str())
                && want != got
            {
                s["error"] = format!("{got}, {want} expected").into();
                s["outcome"] = "wrong".into();
            }
            r.query
        } else {
            // What the database says it changed, also of an operation that
            // failed half way: the counts that follow must agree with it.
            self.counts.0 += s["nodes"].as_i64().unwrap_or(0);
            self.counts.1 += s["edges"].as_i64().unwrap_or(0);
            match self.plan.writes.get(op - reads) {
                Some(w) => w.query,
                None => {
                    s["query"] = plan::PRECOMPUTE.into();
                    return Ok(());
                }
            }
        };
        s["query"] = self.plan.queries[query].name.clone().into();
        Ok(())
    }
}

/// The free memory that a server of `needed` bytes and its client need.
fn check_memory(needed: u64) -> Result<(), String> {
    let text = std::fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
    let available = text
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok())
        .ok_or("/proc/meminfo has no MemAvailable")?
        * 1024;
    let needed = needed + (2 << 30);
    if available < needed {
        return Err(format!(
            "{} MiB of memory are available; the server's limit and 2 GiB for the rest need {}",
            available >> 20,
            needed >> 20
        ));
    }
    Ok(())
}

/// One workload on one database; the directory of its results.
fn run_one(
    o: &Options,
    target: Target,
    plan: &Plan,
    source: Option<&GraphSource>,
    settings: &Settings,
    seed: u64,
    (work_root, results_root): (&Path, &Path),
) -> Result<PathBuf, String> {
    check_memory(settings.memory)?;
    let version = settings.version(target)?;
    let now = results::now_secs();
    let base = format!(
        "{}-{}-{}",
        results::utc_stamp(now),
        o.workload.name(),
        target.name()
    );
    let id = results::claim_dirs(&[results_root, work_root], &base)?;
    let work = work_root.join(&id);
    let results_dir = results_root.join(&id);
    let results = results_dir.join("results.jsonl");
    let dirs = Dirs {
        data: work.join("data"),
        scratch: work.join("scratch"),
    };
    let mut run = Run {
        file: std::fs::File::create(&results)
            .map_err(|e| format!("create {}: {e}", results.display()))?,
        results,
        work,
        dirs,
        plan,
        target,
        settings,
        counts: (0, 0),
    };
    let scratch = |d: &str| run.dirs.scratch.join(d);
    for d in [&run.dirs.data, &scratch("logs"), &scratch("plugins")] {
        std::fs::create_dir_all(d).map_err(|e| format!("create {}: {e}", d.display()))?;
    }
    let config = Config::parse("", &[]).map_err(|e| e.to_string())?;
    let environment = Environment::collect(&RealHost, &config, Some(&run.dirs.data));
    if environment.tmpfs() {
        return Err(format!(
            "{} is on tmpfs: LPG_BENCH_WORK_DIR must be on persistent storage",
            run.work.display()
        ));
    }
    println!("compare3: {id}: results in {}", run.results.display());
    run.write(&json!({
        "type": "header", "format": 1, "run": id, "started": results::utc_iso(now),
        "workload": o.workload.name(), "database": target.name(),
        "source": source.map(|s| &s.name),
        "plan": compare::hash_text(&plan.json().to_string())?,
        // Runs are compared only when these are equal too.
        "settings": {
            "seed": seeds::format_seed(seed), "iterations": o.iterations, "params": o.params,
            "repeat": o.repeat, "writes": o.writes, "connections": o.connections,
            "timeout_s": o.timeout, "memory_bytes": o.memory, "cache_bytes": o.cache,
            "server_cpus": o.server_cpus, "client_cpus": o.client_cpus,
        },
        "version": version, "guarantees": target.guarantees(),
        "indexes": o.workload.indexes(),
        "queries": plan.queries.iter().map(|q| match q.text(target.dialect()) {
            Ok(t) => json!({"name": q.name, "text": t}),
            Err(e) => json!({"name": q.name, "missing": e}),
        }).collect::<Vec<_>>(),
        "notes": plan.notes, "environment": environment.json(),
    }))?;
    if let Some(source) = source {
        let loaded = settings.load(target, o.workload, source, &run.dirs)?;
        let signed = |n: u64| i64::try_from(n).map_err(|e| format!("{n}: {e}"));
        run.counts = (signed(loaded.counts.0)?, signed(loaded.counts.1)?);
        if let Some(p) = stage(plan, target, "build") {
            run.iteration("build", 0, &[p])?;
        }
        let (bytes, parts) = probe::stored(&run.dirs.data)?;
        run.write(&json!({
            "type": "load", "report": loaded.report,
            "stored_bytes": bytes, "stored_parts": parts,
        }))?;
        println!("compare3: {id}: loaded, {} MiB stored", bytes >> 20);
    }
    for i in 0..o.iterations {
        run.iteration("read", i, &read_phases(plan, target, o, seed, i))?;
        println!(
            "compare3: {id}: read iteration {} of {}",
            i + 1,
            o.iterations
        );
    }
    if !plan.writes.is_empty() {
        for i in 0..o.iterations {
            run.iteration("write", i, &write_phases(plan, target, o, i))?;
            println!(
                "compare3: {id}: write iteration {} of {}",
                i + 1,
                o.iterations
            );
        }
    }
    let (bytes, parts) = probe::stored(&run.dirs.data)?;
    // Its presence says that the run is complete.
    run.write(&json!({
        "type": "end", "finished": results::utc_iso(results::now_secs()),
        "stored_bytes": bytes, "stored_parts": parts,
    }))?;
    Ok(results_dir)
}

fn variable(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{name} is not set; start with .config/compare3.sh"))
}

fn run(o: &Options, results_root: &Path) -> Result<Vec<PathBuf>, String> {
    let settings = Settings {
        memory: o.memory,
        cache: o.cache,
        server_cpus: o.server_cpus.clone(),
        client_cpus: o.client_cpus.clone(),
        timeout: Duration::from_secs(o.timeout),
        neo4j_image: variable("LPG_COMPARE_NEO4J_IMAGE")?,
        memgraph_image: variable("LPG_COMPARE_MEMGRAPH_IMAGE")?,
        name: variable("LPG_COMPARE_NAME")?,
        slice: variable("LPG_COMPARE_SLICE").ok(),
        host: variable("LPG_COMPARE_HOST")?.into(),
        inprocess: variable("LPG_COMPARE_INPROCESS")?.into(),
        plugins: matches!(o.workload, Workload::Bi | Workload::Bi15),
        driver: variable("LPG_COMPARE_DRIVER")?.into(),
    };
    let work = PathBuf::from(variable("LPG_BENCH_WORK_DIR")?);
    let datasets = crate::feeds::datasets_dir();
    let seed = o.seed.map_or_else(seeds::root_seed, Ok)?;
    println!("compare3: seed {}", seeds::format_seed(seed));
    let inputs = tempdir(&work, &settings.name)?;
    let source = match (&o.source, o.workload) {
        (Some(spec), _) => Some(GraphSource::open(&datasets, spec).map_err(|e| e.to_string())?),
        (None, Workload::Micro) => Some(plan::layout_source(&inputs.0)?),
        (None, _) => None,
    };
    let sizes = Sizes {
        seed,
        params: o.params,
        writes: o.writes * o.iterations,
    };
    let mut plan = Plan::build(o.workload, source.as_ref(), &datasets, sizes)?;
    plan.skip(&o.skip)?;
    let mut done = Vec::new();
    for target in &o.targets {
        done.push(run_one(
            o,
            *target,
            &plan,
            source.as_ref(),
            &settings,
            seed,
            (&work, results_root),
        )?);
    }
    Ok(done)
}

/// A directory deleted when dropped.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tempdir(root: &Path, name: &str) -> Result<Temporary, String> {
    let dir = root.join(format!("{name}-inputs"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(Temporary(dir))
}

/// The command `lpg-bench external`.
///
/// # Errors
///
/// The exit status and a message: 2 for a wrong command line, 1 for a run
/// that failed or a result that differs without a known cause.
pub fn main(args: &[String], results_root: &Path) -> Result<(), (u8, String)> {
    let fail = |e: String| (1, e);
    let dirs = match args.split_first().map(|(c, rest)| (c.as_str(), rest)) {
        Some(("run", rest)) => {
            let o = Options::parse(rest).map_err(|e| (2, e))?;
            let root = results_root.join("compare3");
            let mut dirs = run(&o, &root).map_err(fail)?;
            if rest.windows(2).any(|w| w == ["--database", "all"]) {
                let driver = ["--workload", "driver"].map(str::to_owned);
                let o = Options {
                    iterations: o.iterations,
                    memory: o.memory,
                    cache: o.cache,
                    server_cpus: o.server_cpus,
                    client_cpus: o.client_cpus,
                    ..Options::parse(&driver).map_err(fail)?
                };
                dirs.extend(run(&o, &root).map_err(fail)?);
            }
            dirs
        }
        Some(("report", rest)) if !rest.is_empty() => rest.iter().map(PathBuf::from).collect(),
        _ => return Err((2, USAGE.to_owned())),
    };
    let known = report::known_differences().map_err(fail)?;
    let runs = dirs
        .iter()
        .map(|d| report::Run::read(&d.join("results.jsonl")))
        .collect::<Result<Vec<_>, _>>()
        .map_err(fail)?;
    let r = report::report(&runs, &known).map_err(fail)?;
    print!("{}", r.text);
    if r.unexplained.is_empty() {
        Ok(())
    } else {
        Err((
            1,
            format!(
                "results that differ or failed without a known cause: {}",
                r.unexplained.join(", ")
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &str) -> Result<Options, String> {
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        Options::parse(&args)
    }

    #[test]
    fn command_line() {
        let o =
            options("--workload interactive --database all --cache 64M --skip IC14,IU1").unwrap();
        assert_eq!(o.targets, Target::ALL);
        assert_eq!((o.memory, o.cache), (8 << 30, 64 << 20));
        assert_eq!(o.source.as_deref(), Some("snb:quick"));
        assert_eq!(o.skip, ["IC14", "IU1"]);
        let o = options("--workload micro --database neo4j,lpg --connections 2,16").unwrap();
        assert_eq!(o.targets, [Target::Neo4j, Target::Lpg]);
        assert_eq!((o.connections, o.source), (vec![2, 16], None));
        assert_eq!(
            options("--workload driver").unwrap().targets,
            [Target::Null]
        );
        let o = options("--workload bi15 --database neo4j").unwrap();
        assert_eq!((o.writes, o.connections), (0, Vec::new()));
        for wrong in [
            "",
            "--workload bi15 --database memgraph",
            "--workload bi15 --database all",
            "--workload bi15 --database neo4j --connections 2",
            "--workload bi15 --database neo4j --writes 1",
            "--workload x --database all",
            "--workload micro",
            "--workload micro --database oracle",
            "--workload micro --database all --iterations 0",
            "--workload micro --database all --cache 8G",
            "--workload micro --database all --colour red",
            "--workload micro --database all --database all",
            "--workload driver --writes 5",
            "--workload micro --database all --memory 1T",
        ] {
            assert!(options(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn operations_are_dealt_in_turn() {
        assert_eq!(deal(&[5, 6, 7, 8, 9], 2), [vec![5, 7, 9], vec![6, 8]]);
        assert_eq!(deal(&[1], 2), [vec![1], vec![]]);
    }

    /// The job of the micro-workload: the same operation numbers for every
    /// target, every operation of a timed phase as often as asked, and each
    /// write in one iteration.
    #[test]
    fn jobs_have_the_same_operations() {
        let o = options("--workload micro --database all --repeat 3 --writes 2 --iterations 2")
            .unwrap();
        let sizes = Sizes {
            seed: 1,
            params: 1,
            writes: 4,
        };
        let plan = Plan::build(Workload::Micro, None, Path::new(""), sizes).unwrap();
        let jobs: Vec<J> = Target::ALL
            .iter()
            .map(|t| {
                job(
                    &plan,
                    *t,
                    Duration::from_secs(1),
                    &read_phases(&plan, *t, &o, 1, 0),
                )
            })
            .collect();
        for j in &jobs {
            assert_eq!(j["ops"].as_array().unwrap().len(), 2 + 8 + 4 + 4);
            assert_eq!(j["phases"], jobs[0]["phases"]);
            let timed = j["phases"][3]["lanes"].as_array().unwrap();
            assert_eq!(timed.len(), 8);
            let mut ops: Vec<u64> = timed
                .iter()
                .flat_map(|l| l.as_array().unwrap())
                .map(|n| n.as_u64().unwrap())
                .collect();
            ops.sort_unstable();
            let want: Vec<u64> = (2..10).flat_map(|n| [n; 3]).collect();
            assert_eq!(ops, want);
        }
        let last = write_phases(&plan, Target::Lpg, &o, 1);
        assert_eq!(last[0]["lanes"], json!([[12, 13]]));
    }

    /// A stage is a phase only where it has a statement, and after its
    /// writes a BI iteration compares every read again.
    #[test]
    fn stages_surround_the_writes() {
        let o = options("--workload bi --database all --iterations 1").unwrap();
        let sizes = Sizes {
            seed: 1,
            params: 1,
            writes: 1,
        };
        let mut plan = Plan::build(Workload::Micro, None, Path::new(""), sizes).unwrap();
        plan.workload = Workload::Bi;
        let step = vec![("X".to_owned(), serde_json::Map::new())];
        plan.stages[plan::Dialect::Gql as usize] =
            [step.clone(), Vec::new(), step.clone(), step.clone()];
        plan.stages[plan::Dialect::Cypher as usize] = [Vec::new(), step.clone(), Vec::new(), step];
        let names = |phases: &[J]| -> Vec<String> {
            phases
                .iter()
                .map(|p| p["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names(&write_phases(&plan, Target::Lpg, &o, 0)),
            ["clean", "writes", "rebuild", "recheck", "counts"]
        );
        assert_eq!(
            names(&write_phases(&plan, Target::Neo4j, &o, 0)),
            ["writes", "rebuild", "recheck", "counts"]
        );
        assert_eq!(
            names(&read_phases(&plan, Target::Neo4j, &o, 1, 0)),
            ["counts", "project", "check", "c1", "c4"]
        );
        // 2 counts, 8 reads, 1 write, then the four stages.
        assert_eq!(
            stage(&plan, Target::Lpg, "build").unwrap()["lanes"],
            json!([[11]])
        );
        assert_eq!(stage(&plan, Target::Neo4j, "build"), None);
    }
}
