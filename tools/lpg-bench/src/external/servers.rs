//! The compared databases: how each is loaded, started, driven and stopped.
//!
//! One runs at a time. lpg runs in a systemd user scope and the others in a
//! container, with the same memory limit, no swap and the same CPUs. A
//! container has the name of this run, uses the host's network on the
//! loopback address (a published port would add docker's proxy to its
//! latency only), writes to a bind mount as this user, and is removed when
//! its [`Server`] is dropped, also after a failure. No image is ever pulled.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value as J, json};

use super::plan::{Dialect, Workload};
use super::probe::{Probe, used};
use crate::feeds::graph_source::{GraphSource, Table, TableKind};

/// The account of the servers, on the loopback address and for one run.
const USER: &str = "neo4j";
const PASSWORD: &str = "lpg-bolt-drivers";
/// The driver's default fetch size.
pub const FETCH: usize = 1000;
/// The longest start, a recovery of a large database included.
const START: Duration = Duration::from_secs(600);
const STOP_SECONDS: &str = "600";

/// A database, or a way to reach it, that a run measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    /// lpg behind its Bolt server (`examples/bolt_host.rs`).
    Lpg,
    /// lpg in the process of the client (`examples/compare3_inprocess.rs`).
    LpgInProcess,
    /// Neo4j Community.
    Neo4j,
    /// Memgraph Community.
    Memgraph,
    /// The driver's null server.
    Null,
}

impl Target {
    /// The compared targets.
    pub const ALL: [Target; 4] = [
        Target::Lpg,
        Target::LpgInProcess,
        Target::Neo4j,
        Target::Memgraph,
    ];

    /// Its name on the command line and in the results.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Target::Lpg => "lpg",
            Target::LpgInProcess => "lpg-inprocess",
            Target::Neo4j => "neo4j",
            Target::Memgraph => "memgraph",
            Target::Null => "null",
        }
    }

    /// Parses a name.
    ///
    /// # Errors
    ///
    /// Another name.
    pub fn parse(s: &str) -> Result<Target, String> {
        Target::ALL
            .into_iter()
            .find(|t| t.name() == s)
            .ok_or_else(|| {
                format!("unknown database {s:?}: lpg, lpg-inprocess, neo4j, memgraph or all")
            })
    }

    /// Its query language.
    #[must_use]
    pub fn dialect(self) -> Dialect {
        match self {
            Target::Lpg | Target::LpgInProcess | Target::Null => Dialect::Gql,
            Target::Neo4j => Dialect::Cypher,
            Target::Memgraph => Dialect::Memgraph,
        }
    }

    fn database(self) -> &'static str {
        match self {
            Target::Lpg | Target::LpgInProcess => "/public/lpg",
            Target::Neo4j => "neo4j",
            Target::Memgraph => "memgraph",
            Target::Null => "null",
        }
    }

    /// When a commit is durable, and the isolation of its transactions, as
    /// configured here.
    #[must_use]
    pub fn guarantees(self) -> J {
        let (durability, isolation) = match self {
            Target::Lpg | Target::LpgInProcess => (
                "a commit returns after its log records are synced (group commit)",
                "serializable (default)",
            ),
            Target::Neo4j => (
                "a commit returns after its transaction log is forced (default)",
                "read committed (default)",
            ),
            Target::Memgraph => (
                "the write-ahead log is synced after every transaction \
                 (--storage-wal-file-flush-every-n-tx=1; the default is every 100000)",
                "snapshot isolation (default)",
            ),
            Target::Null => ("none", "none"),
        };
        json!({ "durability": durability, "isolation": isolation })
    }
}

/// The settings that every database of a comparison shares, and the
/// programs.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The hard memory limit of the server, in bytes.
    pub memory: u64,
    /// lpg's memory cap and Neo4j's page cache, in bytes.
    pub cache: u64,
    /// CPUs of the server, as a list of the kernel.
    pub server_cpus: String,
    /// CPUs of the client.
    pub client_cpus: String,
    /// The limit of one operation.
    pub timeout: Duration,
    /// The images.
    pub neo4j_image: String,
    /// See `neo4j_image`.
    pub memgraph_image: String,
    /// The prefix of this run's containers and scopes.
    pub name: String,
    /// The systemd slice of lpg's scopes, if any.
    pub slice: Option<String>,
    /// `bolt_host`.
    pub host: PathBuf,
    /// `compare3_inprocess`.
    pub inprocess: PathBuf,
    /// `compare3-driver`.
    pub driver: PathBuf,
    /// Whether Neo4j gets APOC and Graph Data Science, which the reference
    /// texts of BI10, BI19 and BI20 call.
    pub plugins: bool,
}

/// Neo4j's heap: three quarters of what its page cache leaves; the rest is
/// the JVM's own memory.
fn heap(s: &Settings) -> Result<u64, String> {
    let heap = s.memory.saturating_sub(s.cache) / 4 * 3;
    if heap < 512 << 20 {
        return Err(format!(
            "a memory limit of {} bytes with a cache of {} leaves Neo4j a heap below 512 MiB",
            s.memory, s.cache
        ));
    }
    Ok(heap)
}

/// Runs a command to its end; its standard output.
fn output(cmd: &mut Command) -> Result<String, String> {
    let what = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{what}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{what} failed ({}): {}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn command(words: &[String]) -> Result<Command, String> {
    let (program, args) = words.split_first().ok_or("an empty command")?;
    let mut c = Command::new(program);
    c.args(args);
    Ok(c)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("a free port: {e}"))
}

/// A child killed when it is dropped before its end.
struct Running {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Running {
    fn start(mut cmd: Command, what: &str) -> Result<Running, String> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{what}: {e}"))?;
        let input = child.stdin.take();
        let output = child
            .stdout
            .take()
            .ok_or_else(|| format!("{what}: no output"))?;
        Ok(Running {
            child,
            input,
            output: BufReader::new(output),
        })
    }

    /// The next line; `None` at the end of the output.
    fn line(&mut self) -> Result<Option<String>, String> {
        let mut l = String::new();
        match self.output.read_line(&mut l) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(l.trim_end().to_owned())),
            Err(e) => Err(format!("read its output: {e}")),
        }
    }

    /// Ends the input and waits for the end; an error for another status
    /// than success.
    fn finish(mut self, what: &str) -> Result<(), String> {
        drop(self.input.take());
        let mut rest = Vec::new();
        let _ = self.output.read_to_end(&mut rest);
        let status = self.child.wait().map_err(|e| format!("{what}: {e}"))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| format!("{what} ended with {status}"))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A container removed when it is dropped.
struct Container(String);

impl Container {
    fn inspect(&self, format: &str) -> Result<String, String> {
        output(Command::new("docker").args(["inspect", "-f", format, &self.0]))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // `-v`: also the anonymous volumes of the image, never a bind mount.
        let _ = output(Command::new("docker").args(["rm", "-f", "-v", &self.0]));
    }
}

enum Host {
    Process(Running),
    Container(Container),
}

/// A running server.
pub struct Server {
    target: Target,
    host: Host,
    /// Where it accepts Bolt connections.
    pub address: String,
    /// The probe of its resources.
    pub probe: Probe,
    /// The command that started it.
    pub command: Vec<String>,
}

impl Server {
    /// Stops the server in order, so that its files are complete.
    ///
    /// # Errors
    ///
    /// It did not stop by itself, or ended with a failure.
    pub fn stop(self) -> Result<(), String> {
        let what = self.target.name();
        match self.host {
            Host::Process(p) => p.finish(what),
            Host::Container(c) => {
                output(Command::new("docker").args(["stop", "-t", STOP_SECONDS, &c.0]))?;
                let end = c.inspect("{{.State.ExitCode}} {{.State.OOMKilled}}")?;
                // 143: ended by the signal of `docker stop`, which a JVM
                // reports so after an orderly shutdown.
                if ["0 false", "143 false"].contains(&end.as_str()) {
                    Ok(())
                } else {
                    Err(format!("{what} ended with status and OOM kill {end}"))
                }
            }
        }
    }
}

/// Waits until `address` answers a Bolt handshake.
fn wait_ready(address: &str, mut alive: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let answers = || -> std::io::Result<bool> {
        let mut s = TcpStream::connect(address)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        // The preamble and one proposal, Bolt 5.2 (Bolt documentation,
        // "Handshake").
        let mut hello = [0u8; 20];
        hello[..8].copy_from_slice(&[0x60, 0x60, 0xB0, 0x17, 0, 0, 2, 5]);
        s.write_all(&hello)?;
        let mut version = [0u8; 4];
        s.read_exact(&mut version)?;
        Ok(version == [0, 0, 2, 5])
    };
    let start = Instant::now();
    loop {
        if answers().unwrap_or(false) {
            return Ok(());
        }
        alive()?;
        if start.elapsed() > START {
            return Err(format!(
                "{address} did not answer a Bolt handshake in {} s",
                START.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The directories of one run.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// The database files; the only ones that count as stored size.
    pub data: PathBuf,
    /// Logs, reports, jobs and rewritten input files.
    pub scratch: PathBuf,
}

/// What a load took: how, its timings, and the nodes and edges it must have
/// made.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The method, the commands and the seconds of each part.
    pub report: J,
    /// Nodes and edges.
    pub counts: (u64, u64),
}

impl Settings {
    /// The words that run a program of lpg with the memory limit and the
    /// CPUs of a server.
    fn scoped(&self, role: &str, program: &Path, args: &[String]) -> Vec<String> {
        let mut c: Vec<String> = ["systemd-run", "--user", "--scope", "-q", "--collect"]
            .map(str::to_owned)
            .to_vec();
        // The end of a scope is not immediate, so no name is used twice.
        static STARTED: AtomicU32 = AtomicU32::new(0);
        let n = STARTED.fetch_add(1, Ordering::Relaxed);
        c.push(format!("--unit={}-{role}-{n}", self.name));
        c.extend(self.slice.iter().map(|s| format!("--slice={s}")));
        c.extend([
            "-p".to_owned(),
            format!("MemoryMax={}", self.memory),
            "-p".to_owned(),
            "MemorySwapMax=0".to_owned(),
            "taskset".to_owned(),
            "-c".to_owned(),
            self.server_cpus.clone(),
            text(program),
        ]);
        c.extend_from_slice(args);
        c
    }

    /// The words that start a container of this run up to its image, with
    /// the limits of a server.
    fn contained(&self, detached: bool, mounts: &[(PathBuf, &str)], env: &[String]) -> Vec<String> {
        let user = format!(
            "{}:{}",
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw()
        );
        let mut c = vec![
            "docker".to_owned(),
            "run".to_owned(),
            if detached { "-d" } else { "--rm" }.to_owned(),
            "--pull=never".to_owned(),
            "--network=host".to_owned(),
            format!("--name={}", self.container()),
            format!("--user={user}"),
            format!("--memory={}", self.memory),
            format!("--memory-swap={}", self.memory),
            format!("--cpuset-cpus={}", self.server_cpus),
        ];
        for (from, to) in mounts {
            c.extend(["-v".to_owned(), format!("{}:{to}", from.display())]);
        }
        for e in env {
            c.extend(["-e".to_owned(), e.clone()]);
        }
        c
    }

    /// The one container name of this run.
    fn container(&self) -> String {
        format!("{}-server", self.name)
    }

    /// The version facts of a target's program.
    ///
    /// # Errors
    ///
    /// The image is not on this machine.
    pub fn version(&self, target: Target) -> Result<J, String> {
        let image = match target {
            Target::Neo4j => &self.neo4j_image,
            Target::Memgraph => &self.memgraph_image,
            _ => return Ok(json!({ "commit": env!("LPG_BENCH_COMMIT") })),
        };
        let id = output(Command::new("docker").args(["image", "inspect", "-f", "{{.Id}}", image]))?;
        Ok(json!({ "image": image, "image_id": id }))
    }

    /// Starts `target` over the database in `dirs`. `loading` starts it as
    /// the bulk load needs it, without limits on a statement.
    ///
    /// # Errors
    ///
    /// The server does not start or answer.
    pub fn start(&self, target: Target, dirs: &Dirs, loading: bool) -> Result<Server, String> {
        let port = free_port()?;
        let address = format!("127.0.0.1:{port}");
        let words = match target {
            Target::Lpg => self.scoped(
                "server",
                &self.host,
                &[
                    text(&dirs.data),
                    "--user".to_owned(),
                    USER.to_owned(),
                    "--password".to_owned(),
                    PASSWORD.to_owned(),
                    "--port".to_owned(),
                    port.to_string(),
                    "--memory".to_owned(),
                    self.cache.to_string(),
                ],
            ),
            Target::Null => self.scoped(
                "server",
                &self.driver,
                &["null-server".to_owned(), FETCH.to_string()],
            ),
            Target::Neo4j => {
                let heap = heap(self)?;
                let mut env = vec![
                    format!("NEO4J_AUTH={USER}/{PASSWORD}"),
                    format!("NEO4J_server_memory_heap_initial__size={heap}"),
                    format!("NEO4J_server_memory_heap_max__size={heap}"),
                    format!("NEO4J_server_memory_pagecache_size={}", self.cache),
                    format!("NEO4J_server_bolt_listen__address={address}"),
                    format!("NEO4J_server_bolt_advertised__address={address}"),
                    "NEO4J_server_http_enabled=false".to_owned(),
                    "NEO4J_server_https_enabled=false".to_owned(),
                    "NEO4J_dbms_usage__report_enabled=false".to_owned(),
                    // The reference statements are Cypher 5.
                    "NEO4J_db_query_default__language=CYPHER_5".to_owned(),
                ];
                let mut mounts = vec![
                    (dirs.data.clone(), "/data"),
                    (dirs.scratch.join("logs"), "/logs"),
                ];
                if self.plugins {
                    // The entry point copies both from the image to /plugins.
                    env.push(r#"NEO4J_PLUGINS=["apoc", "graph-data-science"]"#.to_owned());
                    env.push("NEO4J_dbms_security_procedures_unrestricted=gds.*,apoc.*".to_owned());
                    mounts.push((dirs.scratch.join("plugins"), "/plugins"));
                }
                let mut c = self.contained(true, &mounts, &env);
                c.push(self.neo4j_image.clone());
                c
            }
            Target::Memgraph => {
                let mut mounts = vec![(dirs.data.clone(), "/var/lib/memgraph")];
                if loading {
                    mounts.push((dirs.scratch.join("import"), "/import:ro"));
                }
                let env = [
                    format!("MEMGRAPH_USER={USER}"),
                    format!("MEMGRAPH_PASSWORD={PASSWORD}"),
                ];
                let mut c = self.contained(true, &mounts, &env);
                c.push(self.memgraph_image.clone());
                let seconds = if loading { 0 } else { self.timeout.as_secs() };
                c.extend([
                    "--bolt-address=127.0.0.1".to_owned(),
                    format!("--bolt-port={port}"),
                    "--monitoring-address=127.0.0.1".to_owned(),
                    format!("--monitoring-port={}", free_port()?),
                    "--metrics-address=127.0.0.1".to_owned(),
                    format!("--metrics-port={}", free_port()?),
                    "--data-directory=/var/lib/memgraph".to_owned(),
                    "--telemetry-enabled=false".to_owned(),
                    "--log-file=".to_owned(),
                    "--also-log-to-stderr=true".to_owned(),
                    // Below the hard limit, so that a statement is refused
                    // before the kernel kills the server.
                    format!("--memory-limit={}", (self.memory >> 20) * 95 / 100),
                    format!("--query-execution-timeout-sec={seconds}"),
                    "--storage-wal-enabled=true".to_owned(),
                    "--storage-wal-file-flush-every-n-tx=1".to_owned(),
                    // The snapshot of the load is enough: none starts in the
                    // middle of a phase. Memgraph refuses 0 with a log, so
                    // the interval is its largest, a week.
                    "--storage-snapshot-interval-sec=604800".to_owned(),
                    "--storage-snapshot-on-exit=false".to_owned(),
                ]);
                c
            }
            Target::LpgInProcess => {
                return Err("lpg in process has no server".to_owned());
            }
        };
        if matches!(target, Target::Neo4j | Target::Memgraph) {
            // Named before it is started: a failed start leaves a container.
            let container = Container(self.container());
            output(&mut command(&words)?)?;
            let logs = || {
                Command::new("docker")
                    .args(["logs", "--tail", "40", &container.0])
                    .output()
                    .map(|o| {
                        let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
                        t.push_str(&String::from_utf8_lossy(&o.stderr));
                        t
                    })
                    .unwrap_or_default()
            };
            wait_ready(&address, || {
                match container.inspect("{{.State.Running}}")?.as_str() {
                    "true" => Ok(()),
                    _ => Err(format!("{} ended at its start:\n{}", target.name(), logs())),
                }
            })?;
            let pid = container.inspect("{{.State.Pid}}")?;
            let pid = pid.parse().map_err(|e| format!("pid {pid:?}: {e}"))?;
            return Ok(Server {
                target,
                probe: Probe::new(pid, &dirs.data)?,
                host: Host::Container(container),
                address,
                command: words,
            });
        }
        let mut p = Running::start(command(&words)?, target.name())?;
        let address = loop {
            let line = p
                .line()?
                .ok_or_else(|| format!("{} ended before it listened", target.name()))?;
            if let Some(a) = line.strip_prefix("bolt ") {
                break a.to_owned();
            }
        };
        let pid = p.child.id();
        Ok(Server {
            target,
            host: Host::Process(p),
            address,
            // `systemd-run --scope` and `taskset` replace themselves by the
            // program, so the child is the server.
            probe: Probe::new(pid, &dirs.data)?,
            command: words,
        })
    }

    /// Runs `job` with the client of `target`, whose samples go to the file
    /// `samples`, and probes the server at both ends of every phase.
    ///
    /// # Errors
    ///
    /// The client failed; the operations it failed are in its samples.
    pub fn drive(
        &self,
        target: Target,
        server: Option<&Server>,
        dirs: &Dirs,
        mut job: J,
        samples: &Path,
    ) -> Result<Driven, String> {
        job["address"] = server.map_or(J::Null, |s| J::from(s.address.clone()));
        job["user"] = USER.into();
        job["password"] = PASSWORD.into();
        job["database"] = target.database().into();
        job["fetch_size"] = FETCH.into();
        let path = dirs.scratch.join("job.json");
        std::fs::write(&path, job.to_string())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        let words = match target {
            Target::LpgInProcess => self.scoped(
                "inprocess",
                &self.inprocess,
                &[
                    "run".to_owned(),
                    text(&dirs.data),
                    self.cache.to_string(),
                    text(&path),
                    text(samples),
                ],
            ),
            _ => vec![
                "taskset".to_owned(),
                "-c".to_owned(),
                self.client_cpus.clone(),
                text(&self.driver),
                "run".to_owned(),
                text(&path),
                text(samples),
            ],
        };
        let what = format!("the client of {}", target.name());
        let mut client = Running::start(command(&words)?, &what)?;
        let mut probe = server.map(|s| s.probe.clone());
        let mut driven = Driven {
            client: J::Null,
            command: words,
            probe: J::Null,
            phases: Vec::new(),
        };
        let mut before = None;
        while let Some(line) = client.line()? {
            let v: J =
                serde_json::from_str(&line).map_err(|e| format!("{what} wrote {line:?}: {e}"))?;
            match v["event"].as_str() {
                Some("connected") => {
                    // In process, the client is the server; it is in the
                    // cgroup of its scope only once its program runs.
                    if probe.is_none() {
                        probe = Some(Probe::new(client.child.id(), &dirs.data)?);
                    }
                    driven.client = v;
                }
                Some("ready") => {
                    before = probe.as_ref().map(Probe::read);
                    client
                        .input
                        .as_mut()
                        .ok_or("the client has no input")?
                        .write_all(b"go\n")
                        .map_err(|e| format!("{what}: {e}"))?;
                }
                Some("done") => {
                    let after = probe.as_ref().map(Probe::read);
                    let (Some(before), Some(after)) = (before.take(), after) else {
                        return Err(format!("{what} ended a phase that did not start"));
                    };
                    driven.phases.push((v, used(&before, &after)));
                }
                _ => return Err(format!("{what} wrote {line:?}")),
            }
        }
        driven.probe = probe.map_or(J::Null, |p| p.sources());
        client.finish(&what)?;
        Ok(driven)
    }

    /// Runs `statements` one after another, without a time limit.
    fn setup(&self, server: &Server, dirs: &Dirs, statements: &[String]) -> Result<(), String> {
        let ops: Vec<J> = (0..statements.len())
            .map(|i| json!({"q": 0, "mode": "write", "steps": [{"s": i, "p": {}}]}))
            .collect();
        let job = json!({
            "timeout_ms": 0,
            "queries": [{
                "name": "setup", "columns": [], "ordered": true, "first": 0, "sets": [],
            }],
            "statements": statements,
            "ops": ops,
            "phases": [{
                "name": "setup", "digest": false,
                "lanes": [(0..statements.len()).collect::<Vec<_>>()],
            }],
        });
        let samples = dirs.scratch.join("setup.jsonl");
        let _ = std::fs::remove_file(&samples);
        self.drive(server.target, Some(server), dirs, job, &samples)?;
        for s in super::json_lines(&samples)? {
            if s["outcome"] != "ok" {
                let i = s["op"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .unwrap_or(0);
                return Err(format!("{}: {}", statements[i], s["error"]));
            }
        }
        Ok(())
    }

    /// Creates the database of `target` in `dirs.data` from `source`, with
    /// the indexes of `workload`, by the database's own bulk loader.
    ///
    /// # Errors
    ///
    /// The load fails, or the source has a column that a loader cannot take.
    pub fn load(
        &self,
        target: Target,
        workload: Workload,
        source: &GraphSource,
        dirs: &Dirs,
    ) -> Result<Loaded, String> {
        if !source.integer_ids {
            return Err(format!("{}: the identifiers are not integers", source.name));
        }
        let start = Instant::now();
        let lap = |from: Instant| from.elapsed().as_secs_f64();
        let seconds;
        let method;
        let mut commands = Vec::new();
        let mut counts = (source.nodes, source.edges);
        match target {
            Target::Lpg | Target::LpgInProcess => {
                let tables = |nodes: bool| -> Vec<J> {
                    source
                        .tables
                        .iter()
                        .filter(|t| t.rows > 0)
                        .filter_map(|t| match &t.kind {
                            TableKind::Nodes(l) => nodes.then(|| json!([t.file, l])),
                            TableKind::Edges(ty) => (!nodes).then(|| json!([t.file, ty])),
                        })
                        .collect()
                };
                let load = json!({
                    "dir": source.dir, "integer_ids": source.integer_ids,
                    "nodes": tables(true), "edges": tables(false),
                    "indexes": workload.indexes(),
                });
                let path = dirs.scratch.join("load.json");
                std::fs::write(&path, load.to_string())
                    .map_err(|e| format!("write {}: {e}", path.display()))?;
                let words = self.scoped(
                    "load",
                    &self.inprocess,
                    &[
                        "load".to_owned(),
                        text(&dirs.data),
                        self.cache.to_string(),
                        text(&path),
                        text(&dirs.scratch),
                    ],
                );
                let line = output(&mut command(&words)?)?;
                seconds = serde_json::from_str(&line).map_err(|e| format!("{line:?}: {e}"))?;
                method = "Session::import, fast load, then create_index";
                commands.push(words);
            }
            Target::Neo4j => {
                let (tables, edges) = cypher_tables(workload, source, dirs)?;
                counts.1 = edges;
                let mounts = [
                    (dirs.data.clone(), "/data"),
                    (dirs.scratch.join("logs"), "/logs"),
                    (dirs.scratch.join("import"), "/import:ro"),
                ];
                // The importer needs more memory than a server with a small
                // cache gets: 1 GiB is too little for SF1. `commands` of the
                // report states the limit.
                let importer = Settings {
                    memory: self.memory.max(4 << 30),
                    ..self.clone()
                };
                let mut words = importer.contained(false, &mounts, &[]);
                words.push(self.neo4j_image.clone());
                words.extend(neo4j_import(source, &tables));
                // Removed even when docker itself fails half way.
                let container = Container(self.container());
                output(&mut command(&words)?)?;
                drop(container);
                let import = lap(start);
                let started = Instant::now();
                let server = self.start(target, dirs, true)?;
                let start_s = lap(started);
                let indexed = Instant::now();
                let mut statements: Vec<String> = workload
                    .indexes()
                    .iter()
                    .map(|(l, p)| format!("CREATE INDEX FOR (n:{l}) ON (n.{p})"))
                    .collect();
                statements.push("CALL db.awaitIndexes(36000)".to_owned());
                self.setup(&server, dirs, &statements)?;
                let indexes = lap(indexed);
                commands.push(words);
                commands.push(statements);
                let closed = Instant::now();
                server.stop()?;
                seconds = json!({
                    "import_s": import, "start_s": start_s, "indexes_s": indexes,
                    "close_s": lap(closed),
                });
                method = "neo4j-admin database import full, then CREATE INDEX";
            }
            Target::Memgraph => {
                let (tables, edges) = cypher_tables(workload, source, dirs)?;
                counts.1 = edges;
                let server = self.start(target, dirs, true)?;
                let start_s = lap(start);
                let imported = Instant::now();
                let statements = memgraph_load(&tables)?;
                self.setup(&server, dirs, &statements)?;
                let import = lap(imported);
                let indexed = Instant::now();
                let indexes = memgraph_indexes(workload, &tables);
                self.setup(&server, dirs, &indexes)?;
                let indexes_s = lap(indexed);
                commands.push(statements);
                commands.push(indexes);
                let closed = Instant::now();
                server.stop()?;
                seconds = json!({
                    "start_s": start_s, "import_s": import, "indexes_s": indexes_s,
                    "close_s": lap(closed),
                });
                method = "LOAD CSV in IN_MEMORY_ANALYTICAL mode, then CREATE INDEX and a snapshot";
            }
            Target::Null => return Err("the null server loads nothing".to_owned()),
        }
        Ok(Loaded {
            report: json!({
                "method": method, "seconds": seconds, "commands": commands,
                "total_s": lap(start), "nodes": counts.0, "edges": counts.1,
            }),
            counts,
        })
    }
}

/// What a client did.
#[derive(Debug)]
pub struct Driven {
    /// Its `connected` event: agent, protocol and driver.
    pub client: J,
    /// Its command.
    pub command: Vec<String>,
    /// Where the counters come from.
    pub probe: J,
    /// Each phase: its `done` event and what the server used.
    pub phases: Vec<(J, J)>,
}

/// The tables that the Cypher databases load, linked or rewritten into the
/// `import` directory, and their edges. LDBC's Interactive files, as
/// `lpg-bench` prepares them, have every friendship in both directions,
/// because lpg's translation follows directed edges; the reference Cypher
/// matches `KNOWS` without a direction and needs one edge per friendship.
fn cypher_tables<'a>(
    workload: Workload,
    source: &'a GraphSource,
    dirs: &Dirs,
) -> Result<(Vec<&'a Table>, u64), String> {
    let import = dirs.scratch.join("import");
    match std::fs::remove_dir_all(&import) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("{}: {e}", import.display()));
        }
        _ => {}
    }
    std::fs::create_dir_all(&import).map_err(|e| format!("{}: {e}", import.display()))?;
    let mut edges = 0;
    let mut tables = Vec::new();
    for t in source.tables.iter().filter(|t| t.rows > 0) {
        let (from, to) = (source.dir.join(&t.file), import.join(&t.file));
        let mut rows = t.rows;
        if workload == Workload::Interactive && t.kind == TableKind::Edges("KNOWS".to_owned()) {
            rows = one_way(&from, &to)?;
            if rows * 2 != t.rows {
                return Err(format!(
                    "{}: {rows} of {} rows go from the lower identifier to the higher, half \
                     expected",
                    from.display(),
                    t.rows
                ));
            }
        } else if std::fs::hard_link(&from, &to).is_err() {
            // Another file system: a container cannot follow a symbolic link
            // out of its mount.
            std::fs::copy(&from, &to).map_err(|e| format!("copy {}: {e}", from.display()))?;
        }
        if matches!(t.kind, TableKind::Edges(_)) {
            edges += rows;
        }
        tables.push(t);
    }
    Ok((tables, edges))
}

/// Copies the rows of an edge file whose first identifier is the lower one;
/// their count.
fn one_way(from: &Path, to: &Path) -> Result<u64, String> {
    let at = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let mut r = csv::Reader::from_path(from).map_err(|e| at(from, &e))?;
    let mut w = csv::Writer::from_path(to).map_err(|e| at(to, &e))?;
    let header = r.headers().map_err(|e| at(from, &e))?.clone();
    let column = |name: &str| {
        header
            .iter()
            .position(|h| h.starts_with(name))
            .ok_or_else(|| at(from, &format!("no column {name}")))
    };
    let (start, end) = (column(":START_ID")?, column(":END_ID")?);
    w.write_record(&header).map_err(|e| at(to, &e))?;
    let mut rows = 0;
    for row in r.records() {
        let row = row.map_err(|e| at(from, &e))?;
        let id = |i: usize| row[i].parse::<i64>().map_err(|e| at(from, &e));
        if id(start)? < id(end)? {
            w.write_record(&row).map_err(|e| at(to, &e))?;
            rows += 1;
        }
    }
    w.flush().map_err(|e| at(to, &e))?;
    Ok(rows)
}

/// The import command of Neo4j, which reads the header form of the files as
/// it is. Its options are those of LDBC's own `import.sh` (ldbc_snb_bi @
/// 47dd38b, Apache-2.0).
fn neo4j_import(source: &GraphSource, tables: &[&Table]) -> Vec<String> {
    // The database goes before the options: `--nodes` and `--relationships`
    // take every word after them as a file.
    let mut c: Vec<String> = ["neo4j-admin", "database", "import", "full", "neo4j"]
        .map(str::to_owned)
        .to_vec();
    c.push(format!(
        "--id-type={}",
        if source.integer_ids {
            "integer"
        } else {
            "string"
        }
    ));
    c.push("--ignore-empty-strings=true".to_owned());
    c.push("--bad-tolerance=0".to_owned());
    c.push("--report-file=/logs/import.report".to_owned());
    c.push("--overwrite-destination=true".to_owned());
    for t in tables {
        c.push(match &t.kind {
            TableKind::Nodes(l) => format!("--nodes={}=/import/{}", l.join(":"), t.file),
            TableKind::Edges(ty) => format!("--relationships={ty}=/import/{}", t.file),
        });
    }
    c
}

/// A header field `name:type(group)`: name, type and group.
fn header_field(h: &str) -> (&str, &str, &str) {
    let (name, rest) = h.split_once(':').unwrap_or((h, "string"));
    let (ty, group) = rest
        .strip_suffix(')')
        .and_then(|r| r.split_once('('))
        .unwrap_or((rest, ""));
    (name, ty, group)
}

/// The Memgraph expression of the text `x` as a value of the header type
/// `ty`.
fn memgraph_value(ty: &str, x: &str) -> Result<String, String> {
    if let Some(element) = ty.strip_suffix("[]") {
        return Ok(if element == "string" {
            format!("split({x}, \";\")")
        } else {
            format!(
                "[v IN split({x}, \";\") | {}]",
                memgraph_value(element, "v")?
            )
        });
    }
    let function = match ty {
        "string" => return Ok(x.to_owned()),
        "long" | "int" | "short" | "byte" | "integer" => "toInteger",
        "double" | "float" => "toFloat",
        "boolean" => "toBoolean",
        "date" => "date",
        "localdatetime" => "localDateTime",
        "datetime" => "datetime",
        _ => return Err(format!("no Memgraph conversion for the column type {ty:?}")),
    };
    Ok(format!("{function}({x})"))
}

/// The statements that load the files into Memgraph, nodes first. An
/// endpoint is found by the label that all files of its identifier group
/// share, with an index that exists during the load only.
fn memgraph_load(tables: &[&Table]) -> Result<Vec<String>, String> {
    // Group: its label, the identifier's property and type.
    let mut groups: Vec<(String, Vec<String>, String)> = Vec::new();
    let mut creates = Vec::new();
    let load = |t: &Table| {
        format!(
            "LOAD CSV FROM \"/import/{}\" WITH HEADER NULLIF \"\" AS row",
            t.file
        )
    };
    for t in tables {
        let TableKind::Nodes(labels) = &t.kind else {
            continue;
        };
        let mut properties = Vec::new();
        for h in &t.header {
            let (name, ty, group) = header_field(h);
            let ty = if ty == "ID" {
                match groups.iter_mut().find(|g| g.0 == group) {
                    Some(g) => g.1.retain(|l| labels.contains(l)),
                    None => groups.push((group.to_owned(), labels.clone(), name.to_owned())),
                }
                "long"
            } else {
                ty
            };
            if name.is_empty() {
                return Err(format!("{}: the column {h:?} has no property name", t.file));
            }
            properties.push(format!(
                "`{name}`: {}",
                memgraph_value(ty, &format!("row.`{h}`"))?
            ));
        }
        creates.push(format!(
            "{} CREATE (:{} {{{}}})",
            load(t),
            labels.join(":"),
            properties.join(", ")
        ));
    }
    let mut out = vec!["STORAGE MODE IN_MEMORY_ANALYTICAL".to_owned()];
    out.extend(creates);
    let mut keys = Vec::new();
    for (group, labels, property) in &groups {
        let label = labels
            .first()
            .ok_or_else(|| format!("the files of the identifier group {group:?} share no label"))?;
        keys.push(format!("INDEX ON :{label}({property})"));
    }
    out.extend(keys.iter().map(|k| format!("CREATE {k}")));
    for t in tables {
        let TableKind::Edges(ty) = &t.kind else {
            continue;
        };
        let mut ends = [None, None];
        let mut properties = Vec::new();
        for h in &t.header {
            let (name, kind, group) = header_field(h);
            let end = match kind {
                "START_ID" => 0,
                "END_ID" => 1,
                _ => {
                    properties.push(format!(
                        "`{name}`: {}",
                        memgraph_value(kind, &format!("row.`{h}`"))?
                    ));
                    continue;
                }
            };
            let (_, labels, property) = groups
                .iter()
                .find(|g| g.0 == group)
                .ok_or_else(|| format!("{}: no node file has the group {group:?}", t.file))?;
            ends[end] = Some(format!(
                ":{} {{{property}: toInteger(row.`{h}`)}}",
                labels[0]
            ));
        }
        let [Some(start), Some(end)] = ends else {
            return Err(format!("{}: an edge file without both ends", t.file));
        };
        let properties = if properties.is_empty() {
            String::new()
        } else {
            format!(" {{{}}}", properties.join(", "))
        };
        out.push(format!(
            "{} MATCH (a{start}), (b{end}) CREATE (a)-[:{ty}{properties}]->(b)",
            load(t)
        ));
    }
    out.extend(keys.iter().map(|k| format!("DROP {k}")));
    out.push("STORAGE MODE IN_MEMORY_TRANSACTIONAL".to_owned());
    Ok(out)
}

/// The workload's indexes in Memgraph. The other databases find the nodes of
/// a label by an index they always have; Memgraph needs one per label.
fn memgraph_indexes(workload: Workload, tables: &[&Table]) -> Vec<String> {
    let mut labels: Vec<&String> = tables
        .iter()
        .filter_map(|t| match &t.kind {
            TableKind::Nodes(l) => Some(l),
            TableKind::Edges(_) => None,
        })
        .flatten()
        .collect();
    labels.sort_unstable();
    labels.dedup();
    labels
        .into_iter()
        .map(|l| format!("CREATE INDEX ON :{l}"))
        .chain(
            workload
                .indexes()
                .iter()
                .map(|(l, p)| format!("CREATE INDEX ON :{l}({p})")),
        )
        .chain(["ANALYZE GRAPH".to_owned(), "CREATE SNAPSHOT".to_owned()])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(file: &str, kind: TableKind, header: &[&str]) -> Table {
        Table {
            name: file.to_owned(),
            file: file.to_owned(),
            kind,
            header: header.iter().map(|h| (*h).to_owned()).collect(),
            rows: 1,
        }
    }

    fn nodes(labels: &[&str]) -> TableKind {
        TableKind::Nodes(labels.iter().map(|l| (*l).to_owned()).collect())
    }

    #[test]
    fn header_fields() {
        assert_eq!(header_field("id:ID(Person)"), ("id", "ID", "Person"));
        assert_eq!(header_field(":START_ID(Place)"), ("", "START_ID", "Place"));
        assert_eq!(header_field("speaks:string[]"), ("speaks", "string[]", ""));
        assert_eq!(header_field("name"), ("name", "string", ""));
    }

    #[test]
    fn memgraph_statements() {
        let city = table(
            "city.csv",
            nodes(&["City", "Place"]),
            &["id:ID(Place)", "name:string", "tags:long[]"],
        );
        let country = table(
            "country.csv",
            nodes(&["Place", "Country"]),
            &["id:ID(Place)"],
        );
        let part = table(
            "part.csv",
            TableKind::Edges("IS_PART_OF".to_owned()),
            &[":START_ID(Place)", ":END_ID(Place)", "since:date"],
        );
        let tables = [&city, &country, &part];
        let load = "LOAD CSV FROM \"/import/";
        assert_eq!(
            memgraph_load(&tables).unwrap(),
            [
                "STORAGE MODE IN_MEMORY_ANALYTICAL".to_owned(),
                format!(
                    "{load}city.csv\" WITH HEADER NULLIF \"\" AS row CREATE (:City:Place \
                     {{`id`: toInteger(row.`id:ID(Place)`), `name`: row.`name:string`, `tags`: \
                     [v IN split(row.`tags:long[]`, \";\") | toInteger(v)]}})"
                ),
                format!(
                    "{load}country.csv\" WITH HEADER NULLIF \"\" AS row CREATE (:Place:Country \
                     {{`id`: toInteger(row.`id:ID(Place)`)}})"
                ),
                "CREATE INDEX ON :Place(id)".to_owned(),
                format!(
                    "{load}part.csv\" WITH HEADER NULLIF \"\" AS row MATCH (a:Place {{id: \
                     toInteger(row.`:START_ID(Place)`)}}), (b:Place {{id: \
                     toInteger(row.`:END_ID(Place)`)}}) CREATE (a)-[:IS_PART_OF {{`since`: \
                     date(row.`since:date`)}}]->(b)"
                ),
                "DROP INDEX ON :Place(id)".to_owned(),
                "STORAGE MODE IN_MEMORY_TRANSACTIONAL".to_owned(),
            ]
        );
        let alone = table("x.csv", nodes(&["X"]), &["id:ID(Place)"]);
        assert!(memgraph_load(&[&city, &alone]).is_err());
        assert!(memgraph_value("point", "x").is_err());
    }

    #[test]
    fn every_label_and_property_is_indexed() {
        let n = table("n.csv", nodes(&["N"]), &["id:ID(N)"]);
        assert_eq!(
            memgraph_indexes(Workload::Micro, &[&n]),
            [
                "CREATE INDEX ON :N",
                "CREATE INDEX ON :N(id)",
                "ANALYZE GRAPH",
                "CREATE SNAPSHOT"
            ]
        );
    }

    #[test]
    fn neo4j_reads_the_files_as_they_are() {
        let n = table("n.csv", nodes(&["Place", "City"]), &["id:ID(Place)"]);
        let e = table("e.csv", TableKind::Edges("T".to_owned()), &[]);
        let source = GraphSource {
            name: "x".to_owned(),
            dir: PathBuf::new(),
            integer_ids: true,
            tables: Vec::new(),
            nodes: 0,
            edges: 0,
            params: None,
        };
        let c = neo4j_import(&source, &[&n, &e]);
        assert!(c.contains(&"--id-type=integer".to_owned()));
        assert!(c.contains(&"--nodes=Place:City=/import/n.csv".to_owned()));
        assert!(c.contains(&"--relationships=T=/import/e.csv".to_owned()));
        assert_eq!(c[4], "neo4j", "before the options that take files");
    }

    #[test]
    fn one_direction_of_each_friendship() {
        let dir = std::env::temp_dir().join(format!("lpg-compare3-one-way-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("in.csv"), dir.join("out.csv"));
        std::fs::write(
            &from,
            ":START_ID(P),:END_ID(P),d:long\n1,20,5\n20,1,5\n3,2,6\n2,3,6\n",
        )
        .unwrap();
        let rows = one_way(&from, &to);
        let text = std::fs::read_to_string(&to).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(rows, Ok(2));
        assert_eq!(text, ":START_ID(P),:END_ID(P),d:long\n1,20,5\n2,3,6\n");
    }

    #[test]
    fn the_heap_is_what_the_cache_leaves() {
        let mut s = Settings {
            memory: 8 << 30,
            cache: 4 << 30,
            server_cpus: String::new(),
            client_cpus: String::new(),
            timeout: Duration::ZERO,
            neo4j_image: String::new(),
            memgraph_image: String::new(),
            name: "t".to_owned(),
            slice: Some("s.slice".to_owned()),
            host: PathBuf::new(),
            inprocess: PathBuf::new(),
            driver: PathBuf::new(),
            plugins: false,
        };
        assert_eq!(heap(&s), Ok(3 << 30));
        let words = s.scoped("server", Path::new("p"), &["a".to_owned()]);
        assert!(words.contains(&"--slice=s.slice".to_owned()));
        assert!(words.contains(&format!("MemoryMax={}", 8u64 << 30)));
        assert!(words.ends_with(&["p".to_owned(), "a".to_owned()]));
        s.cache = 8 << 30;
        assert!(heap(&s).is_err());
    }
}
