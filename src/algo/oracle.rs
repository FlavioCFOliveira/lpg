//! The stream-output oracle of the algorithm entries (rmp #94 acceptance:
//! every entry gives the rows the code before the disk projection gave).
//!
//! Every stream-mode run under test is reduced to a key and a digest:
//!
//! * **Key.** FNV-1a over the entry's stream name, its parameter record
//!   without `concurrency` and `readConcurrency` (every value of either
//!   must give the same rows, FR-ALG-006, FR-ALG-008), its positional arguments and the fingerprint of the
//!   projection it ran on (node identifiers, forward rows and targets,
//!   edge identifiers, property bits, orientation).
//! * **Digest.** FNV-1a over the `Debug` text of the rows, which prints
//!   every float with the shortest digits that read back to the same
//!   value, so equal digests mean bit-equal rows (NaN payloads aside), in
//!   the same order; or over the error's GQLSTATUS.
//!
//! The digests in `testdata/expected/stream_digests.txt` were recorded by
//! the code of commit `57c9f23` (the in-memory projection), with
//! `LPG_ALGO_ORACLE_RECORD=<dir>` set for the algorithm suites, one file
//! per test process, then merged ([`merge`]). A run whose key is in the
//! file must give the same digest; a run whose key is not in it is not
//! checked.
//!
//! A digest only shows that the rows did not change. With
//! `LPG_ALGO_ORACLE_DUMP=<dir>` set, every run also writes what an
//! independent program needs to check the rows themselves (rmp #470):
//!
//! * `<dir>/graph-<hash>.json`, once per stored graph: every node with its
//!   labels and properties and every edge with its type, ends and
//!   properties, read from the storage trees and not from the projection;
//! * `<dir>/runs-<process>.jsonl`, once per key: the key, whether the
//!   digest file holds it, the procedure, the test, the case, the graph's
//!   hash, the positional arguments, the configuration, and the rows or the
//!   error.
//!
//! `docs/evidence/golden-validation/` holds the program that checks them.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{LazyLock, Mutex};

use serde_json::{Value as Json, json};

use super::config::Config;
use super::mem::Mem;
use crate::storage::graph::{Graph, decode_edge, element_of};
use crate::types::Value;
use crate::types::record;

/// FNV-1a, 64 bits.
#[derive(Clone, Copy)]
pub(crate) struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    pub(crate) fn bytes(&mut self, b: &[u8]) {
        for x in b {
            self.0 ^= u64::from(*x);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    pub(crate) fn u64(&mut self, x: u64) {
        self.bytes(&x.to_le_bytes());
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

/// The file of recorded digests.
fn file() -> std::path::PathBuf {
    crate::test_support::algo::expected_dir().join("stream_digests.txt")
}

/// The recorded digests by key: (digest, rows).
static RECORDED: LazyLock<HashMap<u64, (u64, usize)>> = LazyLock::new(|| {
    let Ok(text) = std::fs::read_to_string(file()) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let k = u64::from_str_radix(it.next()?, 16).ok()?;
            let d = u64::from_str_radix(it.next()?, 16).ok()?;
            let n = it.next()?.parse().ok()?;
            Some((k, (d, n)))
        })
        .collect()
});

/// The parameter record of a run, with the key `noSourceNodes` when the call
/// gave an empty `sourceNodes`: it selects no source, while the default, which
/// the record shows as the same empty list, selects every node (rmp #480).
pub(crate) fn shown(cfg: &Config) -> Value {
    let record = cfg.record();
    if !(cfg.given("sourceNodes") && cfg.has("sourceNodes") && cfg.nodes("sourceNodes").is_empty())
    {
        return record;
    }
    let Value::Record(fields) = record else {
        panic!("a configuration is a record");
    };
    let mut fields = fields.to_vec();
    fields.push(("noSourceNodes".into(), Value::Bool(true)));
    Value::Record(fields.into())
}

/// The key of a run (module documentation).
pub(crate) fn key(stream: &str, config: &Value, args: &[Value], fingerprint: u64) -> u64 {
    let mut h = Fnv::default();
    h.bytes(stream.as_bytes());
    if let Value::Record(fields) = config {
        for (k, v) in fields.iter() {
            if &**k != "concurrency" && &**k != "readConcurrency" {
                h.bytes(format!("{k}={v:?};").as_bytes());
            }
        }
    }
    h.bytes(format!("{args:?}").as_bytes());
    h.u64(fingerprint);
    h.finish()
}

/// Records or checks the outcome of the run of key `key` (module
/// documentation): `Ok(rows)` or `Err(GQLSTATUS)`.
///
/// # Panics
///
/// When the digest differs from the recorded one.
pub(crate) fn check(stream: &str, key: u64, outcome: Result<&[Vec<Value>], &str>) {
    // A memory refusal or a stopped statement depends on the cap, the
    // transaction's limit or a timer, which the key does not hold.
    if let Err(code) = outcome
        && (code.starts_with("51N7") || code.starts_with("25N"))
    {
        return;
    }
    let mut h = Fnv::default();
    let n = match outcome {
        Ok(rows) => {
            h.bytes(format!("{rows:?}").as_bytes());
            rows.len()
        }
        Err(code) => {
            h.bytes(b"error ");
            h.bytes(code.as_bytes());
            usize::MAX
        }
    };
    let digest = h.finish();
    if let Some(dir) = std::env::var_os("LPG_ALGO_ORACLE_RECORD") {
        // Another error than a refused argument or value comes from what a
        // test does to the database, not from the call.
        if outcome.is_err_and(|code| !code.starts_with("22")) {
            return;
        }
        let path = std::path::Path::new(&dir).join(format!("{}.txt", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("the oracle record file");
        writeln!(f, "{key:016x} {digest:016x} {n} {stream}").expect("an oracle record");
        return;
    }
    if let Some((want, rows)) = RECORDED.get(&key) {
        assert!(
            *want == digest,
            "{stream}: the rows differ from the recorded rows (key {key:016x}: {n} rows, \
             recorded {rows})"
        );
    }
}

/// The most nodes plus edges of a graph that [`note_graph`] writes; the
/// larger graphs of the memory tests are named by their size only.
const DUMP_LIMIT: usize = 50_000;

/// The hash of the graph the last projection read. Process-wide: a
/// recording runs each test in a process of its own, and a test runs its
/// statements one after the other.
static GRAPH: Mutex<String> = Mutex::new(String::new());

/// The name of the case the test runs ([`case`]).
static CASE: Mutex<String> = Mutex::new(String::new());

/// The directory of the dump (module documentation), if one is asked for.
fn dump_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("LPG_ALGO_ORACLE_DUMP").map(std::path::PathBuf::from)
}

/// Names the case of the runs that follow, for the dump.
pub(crate) fn case(name: &str) {
    name.clone_into(&mut CASE.lock().expect("the case"));
}

/// `v` for the dump: integers, booleans, strings and null as themselves; a
/// float as `{"f": text}` with the shortest digits that read back to it;
/// every other type under a key that names it.
fn json(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(f) => json!({"f": format!("{f:?}")}),
        Value::String(s) => json!(&**s),
        Value::Node(id) => json!({"node": id}),
        Value::Edge(id) => json!({"edge": id}),
        Value::Path(ids) => json!({"path": &**ids}),
        Value::List(xs) => xs.iter().map(json).collect(),
        Value::Record(fields) => {
            let fields: serde_json::Map<String, Json> = fields
                .iter()
                .map(|(k, v)| (k.to_string(), json(v)))
                .collect();
            json!({ "record": fields })
        }
        other => json!({"other": format!("{other:?}")}),
    }
}

/// Writes graph `g`, as `mem`'s transaction reads it, to the dump (module
/// documentation), and keeps its hash for the runs that follow. Does
/// nothing without a dump directory.
///
/// # Panics
///
/// When the graph cannot be read or the file cannot be written.
pub(crate) fn note_graph(mem: &mut Mem<'_>, g: &Graph) {
    let Some(dir) = dump_dir() else { return };
    let mut entries: [Vec<(u64, Vec<u8>)>; 2] = Default::default();
    let mut left = DUMP_LIMIT;
    for (tree, out) in [g.nodes, g.edges].into_iter().zip(&mut entries) {
        let mut lo = Vec::new();
        while left > 0 {
            let next = mem.tx.scan_chunk(tree, &lo, None, left.min(1024), |k, v| {
                out.push((element_of(k).expect("an element key"), v.to_vec()));
                true
            });
            // Refused by the memory limit the test sets: the run is too.
            let Ok(next) = next else {
                *GRAPH.lock().expect("the graph's hash") = "unread".to_string();
                return;
            };
            left = DUMP_LIMIT.saturating_sub(out.len());
            match next {
                Some(k) => lo = k,
                None => break,
            }
        }
    }
    if left == 0 {
        *GRAPH.lock().expect("the graph's hash") = "large".to_string();
        return;
    }
    let name = |id: u64| {
        let (_, name) = mem.tx.engine().token_name(id).expect("a token");
        name
    };
    let props = |ps: &[(u64, Value)]| -> serde_json::Map<String, Json> {
        ps.iter().map(|(k, v)| (name(*k), json(v))).collect()
    };
    let nodes: Vec<Json> = entries[0]
        .iter()
        .map(|(id, v)| {
            let (labels, ps) = record::decode(v).expect("a node record");
            let mut labels: Vec<String> = labels.iter().map(|l| name(*l)).collect();
            labels.sort();
            json!([id, labels, props(&ps)])
        })
        .collect();
    let edges: Vec<Json> = entries[1]
        .iter()
        .map(|(id, v)| {
            let e = decode_edge(v).expect("an edge record");
            json!([id, e.src, e.dst, name(e.ty), props(&e.props)])
        })
        .collect();
    let text = json!({"nodes": nodes, "edges": edges}).to_string();
    let mut h = Fnv::default();
    h.bytes(text.as_bytes());
    let hash = format!("{:016x}", h.finish());
    let path = dir.join(format!("graph-{hash}.json"));
    if !path.exists() {
        let part = dir.join(format!("part-{hash}-{}", std::process::id()));
        std::fs::write(&part, text).expect("the graph file");
        std::fs::rename(&part, &path).expect("the graph file");
    }
    *GRAPH.lock().expect("the graph's hash") = hash;
}

/// Writes one run to the dump (module documentation), once per key.
///
/// # Panics
///
/// When the file cannot be written.
pub(crate) fn dump(
    stream: &str,
    key: u64,
    config: &Value,
    args: &[Value],
    outcome: Result<&[Vec<Value>], &crate::Error>,
) {
    static SEEN: LazyLock<Mutex<HashSet<(u64, String)>>> = LazyLock::new(Default::default);
    let Some(dir) = dump_dir() else { return };
    let graph = GRAPH.lock().expect("the graph's hash").clone();
    let case = CASE.lock().expect("the case").clone();
    if !SEEN.lock().expect("the keys").insert((key, case.clone())) {
        return;
    }
    let (rows, error) = match outcome {
        Ok(rows) => (
            rows.iter()
                .map(|r| r.iter().map(json).collect::<Json>())
                .collect(),
            Json::Null,
        ),
        Err(e) => (Json::Null, json!(e.to_string())),
    };
    let test: Vec<String> = std::env::args().filter(|a| a.contains("::")).collect();
    let line = json!({
        "key": format!("{key:016x}"),
        "proc": stream,
        "test": test.first(),
        "case": case,
        "graph": graph,
        "args": args.iter().map(json).collect::<Json>(),
        "config": json(config),
        "rows": rows,
        "error": error,
        "recorded": RECORDED.contains_key(&key),
    });
    let path = dir.join(format!("runs-{}.jsonl", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("the dump file");
    writeln!(f, "{line}").expect("a dump line");
}

/// Merges the record files of `dir` into the digest file, sorted by key.
///
/// # Panics
///
/// When one key was recorded with two digests (a nondeterministic run).
pub(crate) fn merge(dir: &std::path::Path) {
    let mut all: std::collections::BTreeMap<u64, (u64, String)> = Default::default();
    for e in std::fs::read_dir(dir).expect("the record directory") {
        let text = std::fs::read_to_string(e.expect("an entry").path()).expect("a record file");
        for l in text.lines() {
            let mut it = l.splitn(3, ' ');
            let k = u64::from_str_radix(it.next().expect("key"), 16).expect("key");
            let d = u64::from_str_radix(it.next().expect("digest"), 16).expect("digest");
            let rest = it.next().expect("rest").to_string();
            if let Some((d0, r0)) = all.get(&k) {
                assert!(*d0 == d, "key {k:016x} recorded twice: {r0} / {rest}");
            }
            all.insert(k, (d, rest));
        }
    }
    let mut out = String::new();
    for (k, (d, rest)) in all {
        out.push_str(&format!("{k:016x} {d:016x} {rest}\n"));
    }
    std::fs::write(file(), out).expect("the digest file");
}

/// Merges `LPG_ALGO_ORACLE_MERGE=<dir>` into the digest file (run once,
/// after the recording runs).
#[test]
fn merge_recorded_digests() {
    if let Some(dir) = std::env::var_os("LPG_ALGO_ORACLE_MERGE") {
        merge(std::path::Path::new(&dir));
    }
}
