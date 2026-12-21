//! Sprint 12 batch C, agent c4: the graph digest as lpg writes the export
//! (rmp #268), shared micro preparation (rmp #269), the overlap rule in
//! the micro report (rmp #279) and level readings on shared aggregates
//! (rmp #280).

use std::path::Path;
use std::sync::{Arc, Mutex};

use lpg::{Parameters, Value};
use lpg_bench::Benchmark;
use lpg_bench::digest::{ExportSink, JsonlDigest, SinkStorage, graph_digest_of_jsonl_with};
use lpg_bench::probes::SHARED_OVERLAP;
use lpg_bench::report::{self, Kind};
use lpg_bench::stats::{Levels, Outcome};
use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError};

use crate::support::{self, Scratch};

const P: &str = "print.props=false\nlog.step=0\n";

// ---------------------------------------------------------------------
// rmp #268

/// Runs `gql` statements in a session of `db`.
async fn exec(s: &lpg::Session, gql: &str, params: Parameters) {
    let mut st = s
        .execute(gql, params)
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
    while st
        .next()
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"))
        .is_some()
    {}
}

/// Exports the default graph of `db` into a file and digests the file,
/// and exports it into a digest sink (a location never created); returns
/// both digests.
async fn both_digests(
    db: &lpg::Database,
    files: &Path,
    tag: &str,
) -> (
    lpg_bench::digest::GraphDigest,
    lpg_bench::digest::GraphDigest,
) {
    let s = db
        .session(lpg_bench::tasks::OWNER, None, None)
        .await
        .unwrap();
    let scope = || lpg::ExportScope::Graph(lpg_bench::tasks::GRAPH.to_owned());
    let fdir = files.join(format!("file-{tag}"));
    std::fs::create_dir_all(&fdir).unwrap();
    s.export(scope(), lpg::Format::JsonLines, &fdir, &["graph.jsonl"])
        .await
        .unwrap();
    let from_file = graph_digest_of_jsonl_with(&fdir.join("graph.jsonl"), 1).unwrap();
    // The file also digests at 16 workers and fed in small pieces.
    assert_eq!(
        graph_digest_of_jsonl_with(&fdir.join("graph.jsonl"), 16).unwrap(),
        from_file
    );
    let sdir = files.join(format!("sink-{tag}"));
    let sink = ExportSink::register(&sdir, "graph.jsonl");
    s.export(scope(), lpg::Format::JsonLines, &sdir, &["graph.jsonl"])
        .await
        .unwrap();
    let from_stream = sink.finish().unwrap();
    assert!(!sdir.exists(), "a digest location is never created");
    (from_file, from_stream)
}

/// The digest computed from the export stream, with no file, equals the
/// file-based digest byte for byte on several real lpg graphs: labels
/// (several, none, non-ASCII), properties of every value type the export
/// writes (integers, floats with -0.0 and extremes, booleans, strings
/// with quotes, backslashes, control characters and non-ASCII text,
/// bytes, temporal values and durations, homogeneous and temporal lists;
/// lpg refuses a mixed list as a property value), edges with and without
/// properties, self-loops, parallel edges, and an empty graph. The
/// file-based digest equals the independent `serde_json::Value`
/// reference (`b217_digest.rs`).
#[test]
fn stream_digest_equals_file_digest_on_real_graphs() {
    let work = Scratch::ram("c4-digest");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .unwrap();
    let graphs: Vec<Vec<(&str, Parameters)>> = vec![
        // 0: empty.
        vec![],
        // 1: every value type.
        vec![
            (
                "INSERT (a:Zeta&alpha&Ünï {i: $i, mx: $mx, mn: $mn, f: $f, z: $z, h: $h, \
                 sub: $sub, s: $s, b: TRUE, c: FALSE, bts: $bts, li: [1, 2, 3], ls: ['a''b', 'c'], \
                 lf: $lf, lb: [TRUE, FALSE], d: DATE '2025-01-02', \
                 t: TIME '10:00:00', zt: TIME '10:00:00+01:00', ldt: DATETIME '2025-01-02T10:00:00', \
                 zdt: DATETIME '2025-01-02T10:00:00+01:00', \
                 dur: DURATION 'P1Y2M', dts: DURATION 'PT1H2M3.5S', \
                 ld: [DATE '2025-01-02', DATE '2024-12-31']}), \
                 (b:B {name: 'node b'}), (c), \
                 (a)-[:R {w: $w, k: 'v', n: 7}]->(b), (b)-[:R]->(a), (a)-[:R]->(b), \
                 (a)-[:SELF {x: 'loop'}]->(a), (c)-[:S]->(b)",
                Parameters::from([
                    ("i".to_owned(), Value::Int(-7)),
                    ("mx".to_owned(), Value::Int(i64::MAX)),
                    ("mn".to_owned(), Value::Int(i64::MIN)),
                    ("f".to_owned(), Value::Float(1.0)),
                    ("z".to_owned(), Value::Float(-0.0)),
                    ("h".to_owned(), Value::Float(1e300)),
                    ("sub".to_owned(), Value::Float(5e-324)),
                    (
                        "s".to_owned(),
                        Value::String(Arc::from("it's \"q\" \\ \u{1} \n é \u{FFFE} 日本")),
                    ),
                    (
                        "bts".to_owned(),
                        Value::Bytes(Arc::from(&[0u8, 255, 10][..])),
                    ),
                    (
                        "lf".to_owned(),
                        Value::List(Arc::from(vec![Value::Float(1.5), Value::Float(-0.0)])),
                    ),
                    ("w".to_owned(), Value::Float(1.5)),
                ]),
            ),
            (
                "INSERT (:M {lm: ['x', 'y'], e: '', sp: ' '})",
                Parameters::new(),
            ),
        ],
        // 2: many nodes of a few shapes, chains of edges.
        (0..40)
            .map(|i| {
                (
                    "INSERT (x:N {k: $k, s: $s})-[:T {w: $k}]->(y:N&L {k: $k}), (x)-[:U]->(x)",
                    Parameters::from([
                        ("k".to_owned(), Value::Int(i)),
                        (
                            "s".to_owned(),
                            Value::String(Arc::from(format!("name {i}"))),
                        ),
                    ]),
                )
            })
            .collect(),
    ];
    for (g, stmts) in graphs.into_iter().enumerate() {
        let dir = work.path().join(format!("db{g}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = rt.block_on(async {
            let db = lpg::Database::create(
                &dir,
                SinkStorage::wrap(Arc::new(lpg::storage::FsStorage)),
                64 << 20,
                lpg_bench::tasks::OWNER,
                lpg::Options::new(Arc::new(lpg_bench::tasks::AllowAll)),
            )
            .await
            .unwrap();
            {
                let s = db
                    .session(lpg_bench::tasks::OWNER, None, None)
                    .await
                    .unwrap();
                for (q, p) in stmts {
                    exec(&s, q, p).await;
                }
            }
            let r = both_digests(&db, work.path(), &g.to_string()).await;
            db.close().await.unwrap();
            r
        });
        assert_eq!(a, b, "graph {g}");
        assert_eq!(a.text(), b.text(), "graph {g}");
        match g {
            0 => assert_eq!((a.nodes, a.edges), (0, 0)),
            1 => {
                assert_eq!((a.nodes, a.edges), (4, 5), "{}", a.text());
                assert_eq!(a.labels.get("Ünï"), Some(&1), "{}", a.text());
            }
            _ => assert_eq!((a.nodes, a.edges), (80, 80), "{}", a.text()),
        }
    }
}

/// A crafted export of every form the reading accepts (b217's), and a
/// multi-batch one, digest the same fed in pieces of any size, on any
/// number of workers, as read from the file; so do their first faults.
#[test]
fn stream_digest_is_independent_of_pieces_and_workers() {
    let s = Scratch::results("c4-pieces");
    let small = concat!(
        r#"{"type":"relationship","id":"e0","label":"R","start":{"id":"n2","labels":["B"]},"end":{"id":"n1"},"properties":{"w":1.5}}"#,
        "\n",
        r#"{"type":"node","id":"n1","labels":["Zeta","alpha","Ünï"],"properties":{"i":-7,"f":1.0,"g":-0.0,"s":"it's \"q\" \\ \u0001 é","b":true}}"#,
        "\r\n",
        r#"{"type":"node","id":"n2","labels":["B"],"properties":{"d":{"$lpg_type":"DATE","$value":"2025-01-02"},"lm":[1,"x",2.5],"lt":[{"$lpg_type":"DATE","$value":"2025-01-02"}],"le":[],"dup":1,"dup":"two"}}"#,
        "\n   \n\n",
        r#"{"type":"relationship","id":"e1","label":"S","start":{"id":"n1"},"end":{"id":"n1"}}"#,
    )
    .to_owned();
    let mut big = String::new();
    for i in 0..60_000u64 {
        big += &format!(
            r#"{{"type":"node","id":"n{i}","labels":["L{}"],"properties":{{"k":{i},"s":"name {i}"}}}}"#,
            i % 7
        );
        big.push('\n');
        if i % 3 == 0 {
            // Half the edges name a node that comes later.
            big += &format!(
                r#"{{"type":"relationship","id":"e{i}","label":"T","start":{{"id":"n{}"}},"end":{{"id":"n{i}"}}}}"#,
                (i + (i % 2) * 5) % 60_000
            );
            big.push('\n');
        }
    }
    let faults = [
        // A node fault after an earlier edge fault: the node fault wins.
        format!(
            "{}\n{}\n{}\n",
            r#"{"type":"node","id":"a"}"#,
            r#"{"type":"relationship","id":"e","label":"R","start":{"id":"zz"},"end":{"id":"a"}}"#,
            r#"{"type":"node","id":"b","labels":"L"}"#
        ),
        // Two edge faults: the first line wins, a deferred one included.
        format!(
            "{}\n{}\n{}\n",
            r#"{"type":"relationship","id":"e","label":"R","start":{"id":"later"},"end":{"id":"nope"}}"#,
            r#"{"type":"relationship","id":"f","start":{"id":"a"},"end":{"id":"a"}}"#,
            r#"{"type":"node","id":"a"}"#
        ),
        "{oops\n".to_owned(),
    ];
    let mut cases: Vec<(String, String)> = vec![("small".into(), small), ("big".into(), big)];
    for (i, f) in faults.into_iter().enumerate() {
        cases.push((format!("fault{i}"), f));
    }
    for (name, text) in &cases {
        let file = s.path().join(format!("{name}.jsonl"));
        std::fs::write(&file, text).unwrap();
        let want = graph_digest_of_jsonl_with(&file, 1);
        for workers in [1, 4, 16] {
            for piece in [1usize, 7, 65_536, 1_048_577] {
                if text.len() > 2_000_000 && piece < 7 {
                    continue;
                }
                let mut d = JsonlDigest::new(&file, workers);
                for c in text.as_bytes().chunks(piece) {
                    d.feed(c);
                }
                let got = d.finish();
                match (&want, &got) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "{name} {workers} {piece}"),
                    (Err(a), Err(b)) => assert_eq!(a, b, "{name} {workers} {piece}"),
                    _ => panic!("{name} {workers} {piece}: {want:?} vs {got:?}"),
                }
            }
        }
        match name.as_str() {
            "small" => assert_eq!(want.as_ref().map(|d| (d.nodes, d.edges)), Ok((2, 2))),
            "big" => assert_eq!(
                want.as_ref().map(|d| (d.nodes, d.edges)),
                Ok((60_000, 20_000))
            ),
            "fault0" => assert!(want.as_ref().unwrap_err().contains("line 3:"), "{want:?}"),
            "fault1" => assert!(
                want.as_ref()
                    .unwrap_err()
                    .contains("line 1: start node later"),
                "{want:?}"
            ),
            _ => assert!(want.as_ref().unwrap_err().contains("line 1:"), "{want:?}"),
        }
    }
}

/// A node identifier that appears again, with other content, in a later
/// batch than an edge hashed with its first content cannot be digested as
/// a stream: the digest fails rather than give a value the file reading
/// would not. Inside one batch, the last content counts, as in the file
/// reading. lpg's export writes every identifier once.
#[test]
fn stream_digest_refuses_an_identifier_repeated_after_its_edge() {
    let a1 = r#"{"type":"node","id":"a","properties":{"x":1}}"#;
    let e = r#"{"type":"relationship","id":"e","label":"R","start":{"id":"a"},"end":{"id":"a"}}"#;
    let a2 = r#"{"type":"node","id":"a","properties":{"x":2}}"#;
    // One batch: the file reading's digest.
    let one = format!("{a1}\n{e}\n{a2}\n");
    let s = Scratch::results("c4-dup");
    let f = s.path().join("one.jsonl");
    std::fs::write(&f, &one).unwrap();
    let mut d = JsonlDigest::new(&f, 1);
    d.feed(one.as_bytes());
    assert_eq!(d.finish(), graph_digest_of_jsonl_with(&f, 1));
    // Over 1 MiB of other nodes between: two batches.
    let mut two = format!("{a1}\n{e}\n");
    for i in 0..20_000 {
        two += &format!(
            r#"{{"type":"node","id":"p{i}","properties":{{"pad":"{:0>40}"}}}}"#,
            i
        );
        two.push('\n');
    }
    two += a2;
    two.push('\n');
    for workers in [1, 4] {
        let mut d = JsonlDigest::new(Path::new("dup.jsonl"), workers);
        for c in two.as_bytes().chunks(65_536) {
            d.feed(c);
        }
        let err = d.finish().unwrap_err();
        assert!(err.contains("line 20003: node a appears again"), "{err}");
    }
}

/// A sink that no export reaches (a database whose storage is not a
/// `SinkStorage`) is an error, never an empty digest; an export into an
/// unregistered location of a `SinkStorage` writes its file as before.
#[test]
fn a_sink_no_export_reached_is_an_error() {
    let work = Scratch::ram("c4-nosink");
    let sink = ExportSink::register(&work.path().join("nothing"), "graph.jsonl");
    let e = sink.finish().unwrap_err();
    assert!(e.contains("not a SinkStorage"), "{e}");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .unwrap();
    std::fs::create_dir_all(work.path().join("db")).unwrap();
    rt.block_on(async {
        let db = lpg::Database::create(
            &work.path().join("db"),
            SinkStorage::wrap(Arc::new(lpg::storage::FsStorage)),
            64 << 20,
            lpg_bench::tasks::OWNER,
            lpg::Options::new(Arc::new(lpg_bench::tasks::AllowAll)),
        )
        .await
        .unwrap();
        let s = db
            .session(lpg_bench::tasks::OWNER, None, None)
            .await
            .unwrap();
        exec(&s, "INSERT (:A {x: 1})", Parameters::new()).await;
        let out = work.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        s.export(
            lpg::ExportScope::Graph(lpg_bench::tasks::GRAPH.to_owned()),
            lpg::Format::JsonLines,
            &out,
            &["graph.jsonl"],
        )
        .await
        .unwrap();
        let d = graph_digest_of_jsonl_with(&out.join("graph.jsonl"), 1).unwrap();
        assert_eq!((d.nodes, d.edges), (1, 0));
        drop(s);
        db.close().await.unwrap();
    });
}

// ---------------------------------------------------------------------
// rmp #269

/// Records the names of the `micro-*` directories of the work directory.
#[derive(Clone)]
struct MicroDirs(Arc<Mutex<Vec<Vec<String>>>>);

impl PerfTask for MicroDirs {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let dir = ctx.run.work_dir().expect("a work directory");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("micro-"))
            .collect();
        names.sort();
        self.0.lock().unwrap().push(names);
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// A reusable state (value.encode, mvcc.visible) prepared by one
/// sequence serves the next task of the same name and state parameters
/// at another batch size, rewound (each batch's result check passes); it
/// is dropped when a task of another key prepares, and a state that is
/// not reusable (pool.hit) is released when its sequence ends, as before.
#[test]
fn micro_shares_a_reusable_state_and_releases_it() {
    let work = Scratch::ram("c4-share");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut reg = Registry::builtin();
    let s2 = Arc::clone(&seen);
    reg.register("MicroDirs", move |_| {
        Ok(Box::new(MicroDirs(Arc::clone(&s2))) as Box<dyn PerfTask>)
    });
    let text = format!(
        "{P}warmup.sec=0\nwarm.skip=0\n\
         {{ \"a\" Micro(value.encode props:4 batch:300 warmup:2) MicroDirs }} : 2\n\
         MicroDirs\n\
         {{ \"b\" Micro(value.encode props:4 batch:1200 warmup:2) MicroDirs }} : 2\n\
         MicroDirs\n\
         {{ \"c\" Micro(mvcc.visible keys:500 versions:2 at:1 batch:100 warmup:1) MicroDirs }} : 2\n\
         MicroDirs\n\
         {{ \"d\" Micro(mvcc.visible keys:500 versions:2 at:1 batch:700 warmup:1) MicroDirs }} : 2\n\
         MicroDirs\n\
         {{ \"e\" Micro(pool.hit pages:64 batch:10) MicroDirs }} : 2\n\
         MicroDirs\n\
         {{ \"f\" Micro(pool.hit pages:64 batch:20) MicroDirs }} : 2\n\
         MicroDirs\n"
    );
    let mut b = Benchmark::from_text(&text, &[], &reg, support::opts_in(1, work.path())).unwrap();
    b.execute().unwrap();
    let stats = b.run_data().points().task_stats();
    let bad: Vec<String> = stats
        .iter()
        .filter(|s| s.outcome != Outcome::Ok)
        .map(|s| format!("{}: {:?}", s.name, s.outcome))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
    let recs = |n: &str| -> Vec<u64> {
        stats
            .iter()
            .filter(|s| s.name == n)
            .map(|s| s.records)
            .collect()
    };
    assert_eq!(
        recs("Micro(value.encode props:4 batch:1200 warmup:2)"),
        [1200, 1200]
    );
    assert_eq!(
        recs("Micro(mvcc.visible keys:500 versions:2 at:1 batch:700 warmup:1)"),
        [700, 700]
    );
    let seen = seen.lock().unwrap().clone();
    // Per sequence: two runs inside it, then one after it.
    let groups: Vec<&[Vec<String>]> = seen.chunks(3).collect();
    assert_eq!(groups.len(), 6, "{seen:#?}");
    let one = |g: &[Vec<String>]| -> String {
        assert!(g[0].len() == 1 && g[0] == g[1], "{seen:#?}");
        g[0][0].clone()
    };
    let (a, b2, c, d, e, f) = (
        one(groups[0]),
        one(groups[1]),
        one(groups[2]),
        one(groups[3]),
        one(groups[4]),
        one(groups[5]),
    );
    assert_eq!(a, b2, "value.encode's state served the second batch size");
    assert_eq!(c, d, "mvcc.visible's state served the second batch size");
    assert_ne!(a, c, "another key prepares its own state");
    assert_ne!(e, f, "pool.hit is not reusable: it prepares again");
    // After a reusable sequence, its state stays parked (one directory);
    // it is gone once another key prepares; a state that is not reusable
    // is released when its sequence ends.
    assert_eq!(groups[0][2], std::slice::from_ref(&a), "{seen:#?}");
    assert_eq!(groups[1][2], std::slice::from_ref(&a), "{seen:#?}");
    assert_eq!(groups[2][2], std::slice::from_ref(&c), "{seen:#?}");
    assert!(!groups[2][0].contains(&a), "{seen:#?}");
    assert_eq!(groups[3][2], std::slice::from_ref(&c), "{seen:#?}");
    assert!(!groups[4][0].contains(&c), "{seen:#?}");
    assert!(groups[4][2].is_empty(), "{seen:#?}");
    assert!(groups[5][2].is_empty(), "{seen:#?}");
    // Both batch sizes recorded the same prepared check.
    let checks: Vec<(String, String)> = b
        .run_data()
        .checks()
        .into_iter()
        .filter(|(k, _)| k.starts_with("micro/value.encode"))
        .collect();
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert_eq!(checks[0].1, checks[1].1, "{checks:?}");
    drop(b);
    let left = std::fs::read_dir(work.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("micro-"))
        .count();
    assert_eq!(left, 0, "every state is released when the run ends");
}

// ---------------------------------------------------------------------
// rmp #279

/// A micro file with a concurrent benchmark: the row of its concurrent
/// runs shows no allocation figure, `n/a` with the overlap reason, as the
/// main report does (rmp #271); a serial row keeps its figures.
#[test]
fn micro_report_shows_no_allocation_figure_for_shared_runs() {
    let work = Scratch::ram("c4-micro-shared");
    let text = format!(
        "{P}warmup.sec=0\nwarm.skip=0\n\
         {{ \"serial\" Micro(obs.counter batch:5000) }} : 2\n\
         [ \"par\" Micro(obs.counter batch:7000) ] : 3\n\
         RepMicro\n"
    );
    let r = support::bin("c4-micro-shared", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let row = |name: &str| -> Vec<String> {
        r.stdout
            .lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no row {name}\n{}", r.all()))
            .split(" | ")
            .map(str::to_owned)
            .collect()
    };
    let header: Vec<&str> = "Operation | runs | failed | ops/run | ns/op mean | ns/op sd | cv % | allocs/op | bytes/op | alloc probe ns/op | probe ns | probe % of run | notes"
        .split(" | ")
        .collect();
    let col =
        |cells: &[String], h: &str| cells[header.iter().position(|x| *x == h).unwrap()].clone();
    let par = row("Micro(obs.counter batch:7000)");
    assert_eq!(col(&par, "runs"), "3", "{par:?}");
    assert!(col(&par, "notes").contains("shared"), "{par:?}");
    for h in ["allocs/op", "bytes/op", "alloc probe ns/op"] {
        assert_eq!(col(&par, h), "n/a", "{h}: {par:?}");
    }
    assert_ne!(col(&par, "ns/op mean"), "n/a", "{par:?}");
    let ser = row("Micro(obs.counter batch:5000)");
    for h in ["allocs/op", "bytes/op"] {
        assert_ne!(col(&ser, h), "n/a", "{h}: {ser:?}");
    }
    assert!(
        r.stdout.contains(&format!(
            "Micro(obs.counter batch:7000): allocation counts unavailable: {SHARED_OVERLAP}"
        )),
        "{}",
        r.all()
    );
    // The results file's micro report says the same.
    let rep = r
        .lines
        .iter()
        .find(|l| l["type"] == "micro_report")
        .expect("micro report");
    let jr = rep["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Micro(obs.counter batch:7000)")
        .unwrap();
    assert_eq!(jr["allocs_per_op"]["unavailable"], SHARED_OVERLAP, "{jr}");
}

// ---------------------------------------------------------------------
// rmp #280

/// The cells of the row `name` of a rendered report, by header (as
/// `b259_fidelity.rs` reads them).
fn cell(text: &str, name: &str, col: &str) -> String {
    let header: Vec<String> = text
        .lines()
        .find(|l| l.starts_with("Operation"))
        .unwrap()
        .split("   ")
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    let row = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("no row {name} in {text}"));
    let vals: Vec<String> = row
        .replace(" - ", "   ")
        .split("   ")
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    header
        .into_iter()
        .zip(vals)
        .find(|(h, _)| h == col)
        .unwrap_or_else(|| panic!("no column {col} in {text}"))
        .1
}

/// A commit suite in small: `Seq_4`, the serial sequence each of two
/// concurrent writers runs, aggregates shared runs. Its process-wide
/// deltas stay `n/a` (rmp #271); its level readings, the live heap at
/// each run's start and the resident set at each run's end and start,
/// are the means of its runs' readings (rmp #280).
#[test]
fn shared_aggregates_keep_their_level_readings() {
    let work = Scratch::ram("c4-levels");
    let text = format!(
        "{P}graph.source=synthetic\nsynthetic.nodes=400\nsynthetic.edges=0\nsynthetic.types=1\n\
         synthetic.skew=0\nbatch.size=50\nsource.forever=true\nmemory.cap=64M\ntx.size=10\n\
         ResetSystemErase\nCreateDatabase\n[ \"Writers\" {{ AddNodes }} : 4 ] : 2\nGraphDigest\n\
         CloseDatabase\n"
    );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let all = b.run_data().points().task_stats();
    let seqs: Vec<_> = all.iter().filter(|s| s.name == "Seq_4").cloned().collect();
    assert_eq!(seqs.len(), 2, "two concurrent writers");
    assert!(seqs.iter().all(|s| s.shared && s.outcome == Outcome::Ok));
    let mean = |f: &dyn Fn(&lpg_bench::stats::TaskStats) -> u64| -> String {
        (seqs.iter().map(f).sum::<u64>() / 2).to_string()
    };
    let heap = mean(&|s| s.resources.alloc.as_ref().unwrap().start_bytes);
    let rss = mean(&|s| s.resources.memory.as_ref().unwrap().rss_kib);
    let rss0 = mean(&|s| s.resources.memory.as_ref().unwrap().start_rss_kib);
    let r = report::compute(Kind::SumByName, None, &all);
    let text = report::render(&r, b.run_data());
    assert_eq!(cell(&text, "Seq_4", "avgHeapStart[B]"), heap, "{text}");
    assert_eq!(cell(&text, "Seq_4", "avgRSS[KiB]"), rss, "{text}");
    assert_eq!(cell(&text, "Seq_4", "avgRSSStart[KiB]"), rss0, "{text}");
    for col in [
        "user[ms]",
        "alloc[B]",
        "allocs[#]",
        "freed[B]",
        "avgPeakUp[B]",
        "avgHWMUp[KiB]",
        "vcsw[#]",
    ] {
        assert_eq!(cell(&text, "Seq_4", col), "n/a", "{col}: {text}");
    }
    assert!(text.contains(SHARED_OVERLAP), "{text}");
    // The levels in the report's row, and in its JSON.
    let row = r.rows.iter().find(|x| x.name == "Seq_4").unwrap();
    let l: &Levels = row.levels.as_ref().unwrap();
    assert_eq!(l.runs, 2);
    assert_eq!(l.mean(&l.heap_start).unwrap().to_string(), heap);
    let j = report::json(&r, b.run_data());
    let jr = j["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Seq_4")
        .unwrap();
    assert_eq!(jr["levels"]["runs"], 2, "{jr}");
    assert!(jr["levels"]["rss_kib_sum"].is_u64(), "{jr}");
    // The GraphDigest of this run went through the digest sink.
    let checks = b.run_data().checks();
    assert!(
        checks
            .iter()
            .any(|(k, v)| k.starts_with("graph digest") && v.contains("nodes=")),
        "{checks:?}"
    );
}
