//! rmp #518: the Bolt micro-benchmarks run with their result checks; the
//! endpoint tasks return in every transport what lpg's API returns, and
//! fail on a result that differs, on memory over the bound and on a slow
//! read that proves nothing; the phases of a stack; the throughput metric.

use std::collections::BTreeMap;

use lpg_bench::Benchmark;
use lpg_bench::attrib::hot::{CpuStream, Window, attribute_cpu, attribute_heap, parse_perf_script};
use lpg_bench::attrib::phases::{Phase, Place, Side, crosses_bolt};
use lpg_bench::competition::{Metric, Moments, Sample, significance};
use lpg_bench::stats::Outcome;
use lpg_bench::task::Registry;
use serde_json::json;

use crate::support::{self, Scratch};

#[test]
fn every_micro_benchmark_checks_its_result() {
    let work = Scratch::ram("b518-micro");
    let mut text = String::from("print.props=false\nlog.step=0\nwarmup.sec=0\nwarm.skip=0\n");
    let mut n = 0;
    let mut add = |spec: String| {
        text.push_str(&format!("{{ \"m{n}\" Micro({spec}) }} : 2\n"));
        n += 1;
    };
    for op in ["encode", "decode"] {
        for kind in [
            "null",
            "bool",
            "int",
            "float",
            "string",
            "bytes",
            "list",
            "map",
            "date",
            "local_time",
            "zoned_time",
            "local_datetime",
            "zoned_datetime",
            "duration",
            "point",
            "node",
            "edge",
            "path",
        ] {
            add(format!("bolt.{op} kind:{kind} batch:10"));
        }
    }
    // One byte, a full chunk, one byte more, and reads that end anywhere.
    for bytes in [1, 65_535, 65_536, 200_000] {
        add(format!("bolt.frame bytes:{bytes} batch:3"));
        add(format!("bolt.dechunk bytes:{bytes} batch:3"));
        add(format!("bolt.dechunk bytes:{bytes} read:1000 batch:3"));
    }
    add("bolt.dechunk bytes:300 read:1 batch:3".to_owned());
    add("bolt.handshake batch:5".to_owned());
    add("bolt.connect batch:5".to_owned());
    add("bolt.exchange request:reset batch:20".to_owned());
    add("bolt.exchange request:run batch:20".to_owned());
    text.push_str("RepMicro\n");
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let stats = b.run_data().points().task_stats();
    let micros: Vec<_> = stats
        .iter()
        .filter(|s| s.name.starts_with("Micro("))
        .collect();
    assert_eq!(micros.len(), 2 * n);
    assert!(
        micros
            .iter()
            .all(|s| s.outcome == Outcome::Ok && s.records > 0)
    );
}

/// The statements over the synthetic graph; `Wide` and `Tall` are 10 MB of
/// text. A scan of all 5 000 nodes holds up to 1.3 MB of its own for moments,
/// also without Bolt, so that `Tall` cannot show what a slow reader costs
/// (rmp #524); the 500 rows of `Wide` hold at most 0.5 MB.
fn tasks() -> String {
    format!(
        "Scalars: MATCH (n:N) RETURN n.id AS id, n.id * 5E-1 AS half, 'x' AS x\n\
         Ordered: MATCH (n:N) RETURN n.id AS id ORDER BY id\n\
         Nodes: MATCH (n:N) RETURN n, n.id AS id\n\
         Edges: MATCH (:N)-[e]->(:N) RETURN e\n\
         None: MATCH (n:Absent) RETURN n\n\
         Wide: MATCH (n:N) RETURN n.id AS id, '{}' AS wide LIMIT 500\n\
         Tall: MATCH (n:N) RETURN n.id AS id, '{}' AS wide\n\
         Notes: MATCH (n:BoltNote) RETURN n.id AS id, n.text AS text ORDER BY id\n\
         NoteNodes: MATCH (n:BoltNote) RETURN n\n\
         Now: RETURN CURRENT_TIMESTAMP AS t\n\
         Wrong: MATCH (n:N) RETURN n.id AS id # expected: rows=1\n",
        "w".repeat(20_000),
        "w".repeat(2_000)
    )
}

fn bench(name: &str, transport: &str, body: &str) -> (Scratch, Benchmark) {
    let work = Scratch::ram(name);
    std::fs::write(work.path().join("b.tasks"), tasks()).unwrap();
    let mut o = support::opts_in(1, work.path());
    o.base_dir = work.path().to_path_buf();
    let text = support::synthetic(5_000, 10_000)
        + &format!(
            "bolt.tasks.file=b.tasks\nbolt.transport={transport}\nbolt.connections=2\n\
             CreateDatabase\nBulkImport\nOpenBolt\n{body}"
        );
    let b = Benchmark::from_text(&text, &[], &Registry::builtin(), o).unwrap();
    (work, b)
}

const TRANSPORTS: [&str; 3] = ["inprocess", "memory", "tcp"];

#[test]
fn every_transport_returns_what_the_api_returns() {
    let mut all: Vec<BTreeMap<String, String>> = Vec::new();
    for transport in TRANSPORTS {
        let (_work, mut b) = bench(
            &format!("b518-{transport}"),
            transport,
            "{ BoltQuery(Scalars) } : 3\n{ BoltQuery(Ordered) } : 2\n{ BoltQuery(Nodes) } : 2\n\
             { BoltQuery(Edges) } : 2\n{ BoltQuery(None) } : 2\n\
             [ \"Readers\" { BoltQuery(Scalars) BoltQuery(Nodes) } : 3 ] : 4\n\
             { BoltInsert } : 10\n[ \"Writers\" { BoltInsert } : 5 ] : 4\n\
             { BoltQuery(Notes) } : 2\nBoltQuery(NoteNodes)\n\
             BoltQuery(Tall)\nBoltSlowRead(Wide, rows=50, pause=1ms, bound=2M)\n\
             CheckIntegrity\nCloseBolt\nOpenBolt\nBoltQuery(Notes)\nCloseDatabase\n",
        );
        b.execute().unwrap_or_else(|e| panic!("{transport}: {e}"));
        let stats = b.run_data().points().task_stats();
        for s in &stats {
            assert_eq!(s.outcome, Outcome::Ok, "{transport}: {}", s.name);
        }
        let records = |name: &str| -> Vec<u64> {
            stats
                .iter()
                .filter(|s| s.name == name)
                .map(|s| s.records)
                .collect()
        };
        assert_eq!(records("BoltQuery(Scalars)"), vec![5_000; 15]);
        assert_eq!(records("BoltQuery(Edges)"), vec![10_000; 2]);
        assert_eq!(records("BoltQuery(None)"), vec![0; 2]);
        assert_eq!(records("BoltQuery(Notes)"), vec![30; 3]);
        assert_eq!(records("BoltInsert"), vec![1; 30]);
        // The transport is counted, and only where there is one.
        let mut runs = b.run_data().points().records();
        let (mut counted, mut slow) = (0, 0);
        let mut figures = Vec::new();
        for r in runs.by_ref() {
            let Some(e) = r.extras else { continue };
            let f = e.extras.figures.clone();
            let of = |name: &str| f.get(name).copied();
            // Both ends of every run agree, also right after another run.
            assert_eq!(of("bolt.server.write_bytes"), of("bolt.client.read_bytes"));
            assert_eq!(of("bolt.server.read_bytes"), of("bolt.client.write_bytes"));
            counted += usize::from(of("bolt.client.read_bytes").is_some());
            // Between the reader's stops the bound holds too.
            if r.stats.name.starts_with("BoltSlowRead(") {
                let peak = r.stats.resources.alloc.as_ref().unwrap().peak_above_start();
                assert!(peak <= 2 << 20, "{transport}: a peak of {peak} bytes");
                slow += 1;
            }
            if r.stats.name == "BoltQuery(Nodes)" {
                figures.push(f);
            }
        }
        runs.finish().unwrap();
        assert_eq!(counted > 0, transport != "inprocess", "{transport}");
        assert_eq!(slow, 1, "{transport}");
        let extra = |name: &str| -> Vec<f64> {
            figures
                .iter()
                .filter_map(|f| f.get(name).copied())
                .collect()
        };
        let (sent, got) = (
            extra("bolt.server.write_bytes"),
            extra("bolt.client.read_bytes"),
        );
        if transport == "inprocess" {
            assert!(sent.is_empty() && got.is_empty());
        } else {
            assert_eq!(got.len(), 14, "{transport}");
            // A node takes more than its label and one property.
            assert!(got.iter().all(|b| *b > 5_000.0 * 10.0), "{got:?}");
            assert_eq!(sent, got, "{transport}");
        }
        all.push(
            b.run_data()
                .checks()
                .iter()
                .filter(|(k, _)| k.starts_with("bolt | "))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    }
    // One key per statement and data version, in every transport.
    assert!(all[0].len() >= 8, "{:#?}", all[0]);
    assert_eq!(all[0], all[1]);
    assert_eq!(all[0], all[2]);
}

#[test]
fn a_difference_fails_the_run() {
    let fails = |name: &str, transport: &str, body: &str| -> String {
        let (_work, mut b) = bench(name, transport, body);
        b.execute().unwrap_err().to_string()
    };
    for transport in ["inprocess", "memory"] {
        // Another result than the first, in process.
        let e = fails("b518-now", transport, "BoltQuery(Now)\n");
        assert!(e.contains("changed within the run"), "{transport}: {e}");
        let e = fails("b518-wrong", transport, "BoltQuery(Wrong)\n");
        assert!(e.contains("expected rows=1"), "{transport}: {e}");
    }
    let slow = |params: &str| {
        fails(
            "b518-slow",
            "memory",
            &format!("BoltSlowRead({params}, pause=1ms)\n"),
        )
    };
    let e = slow("Wide, rows=50, bound=16K");
    assert!(e.contains("live heap bytes above the start"), "{e}");
    let e = slow("Wide, rows=50, bound=8M");
    assert!(e.contains("too small to show a bound"), "{e}");
    let e = slow("Scalars, rows=100000, bound=1K");
    assert!(e.contains("0 stops"), "{e}");
    let e = fails("b518-none", "carrier-pigeon", "");
    assert!(e.contains("bolt.transport"), "{e}");
}

#[test]
fn the_phase_of_a_stack_is_that_of_its_innermost_function() {
    let place = |stack: &[&str]| {
        stack
            .iter()
            .fold(Place::default(), |p, f| p.or(Place::of(f)))
            .to_string()
    };
    let worker =
        "<lpg::bolt::server::worker::Worker<lpg_bench::tasks::bolt::Counted>>::run::{closure#0}";
    let reader = "<lpg::bolt::client::Records<lpg_bench::tasks::bolt::Counted>>::next::{closure#0}";
    let cases: [(&[&str], &str); 14] = [
        (
            &["memcpy", "<lpg::bolt::value::Encoder>::value", worker],
            "server: encode",
        ),
        (
            &["<lpg::bolt::packstream::Reader>::data_at", reader],
            "client: decode",
        ),
        (&["lpg::bolt::value::date", reader], "client: decode"),
        (&["lpg::bolt::framing::frame", worker], "server: framing"),
        (
            &[
                "[kernel]",
                "<lpg_bench::tasks::bolt::Counted as tokio::io::async_write::AsyncWrite>::poll_write",
                "<lpg::bolt::server::output::Output<lpg_bench::tasks::bolt::Counted>>::poll_send",
                worker,
            ],
            "server: send",
        ),
        (
            &["<lpg::bolt::client::link::Link<X>>::poll_out", reader],
            "client: send",
        ),
        (
            &["<lpg::bolt::client::link::Link<X>>::fill", reader],
            "client: receive",
        ),
        // The values are lpg's, the phase is that of who makes them.
        (
            &[
                "<lpg::types::Value>::string",
                "<lpg::bolt::packstream::Reader>::data",
                reader,
            ],
            "client: decode",
        ),
        (&["malloc", worker], "server: state machine"),
        (
            &["<lpg::query::exec::Scan>::next", worker],
            "server: engine",
        ),
        // The engine's work for the contents of the elements.
        (
            &[
                "<lpg::storage::btree::Cursor>::seek",
                "lpg::ops::bulk::export::read_contents",
                "<lpg::api::contents::Reader>::read",
                worker,
            ],
            "server: contents",
        ),
        (
            &[
                "<lpg::bolt::handshake::Server>::advance",
                "lpg::bolt::server::shake_hands",
            ],
            "server: handshake",
        ),
        (
            &["murmur3", "<lpg_bench::tasks::bolt::Sum>::data"],
            "benchmark",
        ),
        (&["epoll_wait", "tokio::runtime::park"], "runtime"),
    ];
    for (stack, want) in cases {
        assert_eq!(place(stack), want, "{stack:?}");
    }
    // A name that only starts like a path is not under it.
    assert_eq!(Place::of("lpgx::bolt::server"), Place::default());
}

#[test]
fn samples_and_allocations_are_counted_by_phase() {
    let script = "t 1/1 0.000001:\n\tffff memcpy (/b)\n\tffff <lpg::bolt::value::Encoder>::value (/b)\n\
                  \tffff <lpg::bolt::server::worker::Worker<C>>::run (/b)\n\n\
                  t 1/1 0.000002:\n\tffff <lpg::bolt::packstream::Reader>::data (/b)\n\
                  \tffff <lpg::bolt::client::Client<C>>::run (/b)\n\n\
                  t 1/1 0.000003:\n\tffff epoll_wait (/b)\n\n";
    let samples = parse_perf_script(script);
    assert_eq!(samples.samples.len(), 3);
    let windows = [Window {
        name: "T".into(),
        run: 0,
        start: 0,
        end: 10_000,
    }];
    let by = attribute_cpu(&samples, &windows);
    let mut stream = CpuStream::new(&windows);
    for l in script.lines() {
        stream.line(l);
    }
    assert_eq!(stream.finish().tallies, by);
    let at = |side, phase| Place { side, phase };
    let want: BTreeMap<Place, u64> = [
        (at(Some(Side::Server), Some(Phase::Encode)), 1),
        (at(Some(Side::Client), Some(Phase::Decode)), 1),
        (at(None, None), 1),
    ]
    .into();
    assert_eq!(by["T"].phases, want);
    assert!(crosses_bolt(&want));

    // A heaptrack recording: `encode` (inlined into the worker) allocates
    // 64 bytes twice inside the run's markers and once outside them.
    let base = 1000u64;
    let strings = [
        "/b",
        "__rust_alloc",
        "<lpg::bolt::server::worker::Worker<C>>::run",
        "lpg::bolt::value::encode",
        "lpg_bench::exec::mark",
    ];
    let mut text = String::new();
    for s in strings {
        text.push_str(&format!("s {:x} {s}\n", s.len()));
    }
    text.push_str("i 10 1 2 1 1\ni 20 1 4 1 1 3 1 1\ni 30 1 5 1 1\n");
    // Traces: 1 the worker; 2 the allocator below it; 3 the marker.
    text.push_str("t 2 0\nt 1 1\nt 3 0\n");
    text.push_str(&format!("a 40 2\na {:x} 3\na {:x} 3\n", base, base + 1));
    text.push_str("+ 0\n+ 1\n+ 0\n+ 0\n+ 2\n");
    let names = BTreeMap::from([(0, "T".to_owned())]);
    let out = attribute_heap(&text, &names, usize::try_from(base).unwrap()).unwrap();
    let h = &out["T"];
    let encode = at(Some(Side::Server), Some(Phase::Encode));
    assert_eq!((h.allocations, h.bytes), (2, 128));
    assert_eq!(h.phases[0], BTreeMap::from([(encode, 2)]));
    assert_eq!(h.phases[1], BTreeMap::from([(encode, 128)]));
}

#[test]
fn the_throughput_is_compared_and_higher_is_better() {
    let line = |records: u64| {
        Sample::from_json(&json!({
            "name": "Q", "thread": "0", "run": 0, "start_ns": 0, "elapsed_ns": 2_000_000,
            "outcome": "ok", "records": records, "resources": {},
        }))
        .unwrap()
        .metrics[&Metric::Throughput]
            .clone()
    };
    assert_eq!(line(10), Ok(5_000.0));
    assert!(line(0).is_err());
    assert_eq!(Metric::parse("records_per_s"), Some(Metric::Throughput));
    let of = |xs: [f64; 3]| Moments::of(&xs).unwrap();
    let up = significance(&of([10.0, 11.0, 12.0]), &of([20.0, 21.0, 22.0]));
    let down = significance(&of([20.0, 21.0, 22.0]), &of([10.0, 11.0, 12.0]));
    let v = |c: &lpg_bench::competition::Comparison, m| c.verdict(m);
    assert_eq!(
        v(&up, Metric::Throughput),
        "IMPROVEMENT (higher throughput)"
    );
    assert_eq!(
        v(&down, Metric::Throughput),
        "REGRESSION (lower throughput)"
    );
    assert_eq!(v(&up, Metric::Time), "REGRESSION (higher cost)");
    assert_eq!(
        up.json(Metric::Throughput)["verdict"],
        v(&up, Metric::Throughput)
    );
}

#[test]
fn an_older_lpg_is_built_without_the_bolt_tasks() {
    let work = Scratch::ram("b518-tree");
    let harness = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let tree = work.path().join("lpg");
    let copied = |to: &str| {
        let to = work.path().join(to);
        lpg_bench::compare::copy_harness(harness, &to, &tree).unwrap();
        std::fs::read_to_string(to.join("Cargo.toml")).unwrap()
    };
    std::fs::create_dir_all(tree.join("src/bench")).unwrap();
    assert_eq!(
        lpg_bench::compare::feature_args(&tree),
        ["--no-default-features"]
    );
    // cargo refuses a manifest that names a feature lpg does not have.
    assert!(!copied("old").contains("lpg/bolt"));
    std::fs::write(tree.join("src/bench/bolt.rs"), "").unwrap();
    assert!(lpg_bench::compare::feature_args(&tree).is_empty());
    assert!(copied("new").contains("lpg/bolt"));
}
