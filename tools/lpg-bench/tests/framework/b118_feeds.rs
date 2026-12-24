//! rmp #118: graph feeds. Synthetic determinism, `ResetInputs`,
//! exhaustion, the dataset manifest reader, the missing-dataset message
//! and the query maker. The sprint 9 dataset manifests do not exist on
//! this host (`LPG_DATASETS_DIR/prepared/bench` is empty), so the reader
//! is checked on a manifest written here, and the missing case names the
//! prepare command.

use std::path::Path;
use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::feeds::element_maker::Batch;
use lpg_bench::feeds::graph_source::GraphSource;
use lpg_bench::task::TaskError;

use crate::support::{self, Log, Scratch, TEN_ITEMS};

const SYN: &str = "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.nodes=50\n\
synthetic.edges=200\nsynthetic.types=3\nsynthetic.skew=1.0\nbatch.size=7\nsource.forever=false\n";

fn bench(text: &str, seed: u64, datasets: Option<&Path>) -> Benchmark {
    let log = Arc::new(Log::default());
    let mut o = support::opts(seed);
    if let Some(d) = datasets {
        o.datasets_dir = d.to_path_buf();
    }
    Benchmark::from_text(text, &[], &support::registry(&log), o).unwrap()
}

fn all_batches(b: &Benchmark) -> Vec<Batch> {
    let run = b.run_data();
    let mut out = Vec::new();
    loop {
        match run.sources().elements(run).unwrap().next_batch() {
            Ok(x) => out.push(x),
            Err(TaskError::NoMoreData) => return out,
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn synthetic_batches_are_deterministic_by_static_seed() {
    let a = all_batches(&bench(SYN, 1, None));
    let b = all_batches(&bench(SYN, 1, None));
    assert_eq!(a, b);
    let total: usize = a.iter().map(Batch::len).sum();
    assert_eq!(total, 250);
    assert!(
        a[..a.len() - 1].iter().all(|x| x.len() == 7),
        "full batches until the end"
    );
    assert_eq!(a.iter().map(|x| x.nodes.len()).sum::<usize>(), 50);
    // The graph follows the static seed, not the root seed (rmp #207).
    let fixed = format!("{SYN}tasks.static.seed=0x1234\n");
    let c = all_batches(&bench(&fixed, 1, None));
    let d = all_batches(&bench(&fixed, 99, None));
    assert_eq!(c, d, "same static seed, different root seeds: same graph");
    let e = all_batches(&bench(&format!("{SYN}tasks.static.seed=0x1235\n"), 1, None));
    assert_ne!(c, e, "another static seed draws other edges");
}

#[test]
fn reset_inputs_restarts_and_forever_wraps() {
    let b = bench(SYN, 5, None);
    let run = b.run_data();
    let first: Vec<Batch> = (0..3)
        .map(|_| run.sources().elements(run).unwrap().next_batch().unwrap())
        .collect();
    run.reset_inputs();
    let again: Vec<Batch> = (0..3)
        .map(|_| run.sources().elements(run).unwrap().next_batch().unwrap())
        .collect();
    assert_eq!(first, again);
    // source.forever=true restarts at the end instead of exhausting.
    let b = bench(
        &SYN.replace("source.forever=false", "source.forever=true"),
        5,
        None,
    );
    let run = b.run_data();
    let mut n = 0;
    for _ in 0..80 {
        n += run
            .sources()
            .elements(run)
            .unwrap()
            .next_batch()
            .unwrap()
            .len();
    }
    assert!(n > 250);
    assert!(run.sources().elements(run).unwrap().iterations >= 2);
    // Through the algorithm: exhaustion ends `: *`, ResetInputs restarts.
    let (_, _, n) = support::run(
        &format!("{TEN_ITEMS}{{ Pull }} : *\nResetInputs\n{{ Pull }} : *\n"),
        1,
    );
    assert_eq!(n, 20);
}

#[test]
fn missing_dataset_names_the_prepare_command() {
    let empty = Scratch::results("no-datasets");
    let e = GraphSource::open(empty.path(), "snb:quick")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains(
            "run `LPG_DATASETS_FILTER='test(/ldbc_snb_quick_tier/)' .config/datasets-run.sh quick`"
        ),
        "{e}"
    );
    let e = GraphSource::open(empty.path(), "graphalytics:kgs")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("graphalytics_full_tier/)' .config/datasets-run.sh full"),
        "{e}"
    );
    // A run that needs it fails with the same message.
    let text =
        TEN_ITEMS.replace("graph.source=synthetic", "graph.source=portal-base:full") + "Pull\n";
    let mut b = bench(&text, 1, Some(empty.path()));
    let e = b.execute().unwrap_err().to_string();
    assert!(
        e.contains("portal_base_full_tier/)' .config/datasets-run.sh full"),
        "{e}"
    );
    assert!(
        lpg_bench::feeds::graph_source::GraphSource::open(empty.path(), "nope:x")
            .unwrap_err()
            .to_string()
            .contains("unknown dataset")
    );
}

/// Writes a small Graphalytics-shaped dataset and its manifest
/// (`prepared/bench/graphalytics-<graph>.json`) under `root`: a ring of
/// `n` vertices plus chords.
pub fn write_dataset(root: &Path, graph: &str, n: u64) -> (u64, u64) {
    let dir = root.join(format!("merged-{graph}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut v = String::from("id:ID(V)\n");
    for i in 1..=n {
        v.push_str(&format!("{i}\n"));
    }
    let mut e = String::from(":START_ID(V),:END_ID(V),weight:double\n");
    let mut edges = 0;
    for i in 1..=n {
        e.push_str(&format!("{i},{},1.5\n", i % n + 1));
        edges += 1;
        if i % 3 == 0 {
            e.push_str(&format!("{i},{},2.5\n", (i * 7) % n + 1));
            edges += 1;
        }
    }
    std::fs::write(dir.join("v.csv"), v).unwrap();
    std::fs::write(dir.join("e.csv"), e).unwrap();
    let manifest = serde_json::json!({
        "dir": format!("merged-{graph}"),
        "id_type": "integer",
        "tables": [
            {"name": "v", "file": "v.csv", "kind": "nodes", "labels": ["V"], "header": ["id:ID(V)"], "rows": n},
            {"name": "e", "file": "e.csv", "kind": "edges", "type": "E",
             "header": [":START_ID(V)", ":END_ID(V)", "weight:double"], "rows": edges},
        ],
    });
    let m = root.join("prepared/bench");
    std::fs::create_dir_all(&m).unwrap();
    std::fs::write(
        m.join(format!("graphalytics-{graph}.json")),
        manifest.to_string(),
    )
    .unwrap();
    (n, edges)
}

#[test]
fn manifest_dataset_reports_its_counts_and_elements() {
    let root = Scratch::results("datasets-manifest");
    let (n, m) = write_dataset(root.path(), "tiny", 30);
    let g = GraphSource::open(root.path(), "graphalytics:tiny").unwrap();
    assert_eq!((g.nodes, g.edges), (n, m));
    assert!(g.integer_ids);
    let text =
        "print.props=false\ngraph.source=graphalytics:tiny\nbatch.size=8\nsource.forever=false\n";
    let b = bench(text, 1, Some(root.path()));
    let batches = all_batches(&b);
    let nodes: usize = batches.iter().map(|x| x.nodes.len()).sum();
    let edges: usize = batches.iter().map(|x| x.edges.len()).sum();
    assert_eq!((nodes as u64, edges as u64), (n, m));
    // A file named by the manifest and missing names the prepare command.
    std::fs::remove_file(root.path().join("merged-tiny/e.csv")).unwrap();
    let e = GraphSource::open(root.path(), "graphalytics:tiny")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("e.csv is missing; run `LPG_DATASETS_FILTER="),
        "{e}"
    );
}

const TASKS: &str = "# a comment\n\
A: MATCH (n) WHERE n.id = $id RETURN n.id # one node\n\
A: MATCH (n {name: 'x#y'}) RETURN count(n) # expected: rows=1\n\
B: RETURN 1 AS one\n\
B: RETURN 2 AS two\n\
C: RETURN $k AS k\n";

#[test]
fn query_maker_selection_order_reset_and_exhaustion() {
    let entries = lpg_bench::feeds::query_maker::parse_tasks(TASKS).unwrap();
    assert_eq!(entries.len(), 5);
    assert_eq!(
        entries[1].gql, "MATCH (n {name: 'x#y'}) RETURN count(n)",
        "a `#` in a literal is kept"
    );
    assert!(entries[1].expected.is_some());
    assert_eq!(entries[0].line, 2);
    assert_eq!(
        lpg_bench::feeds::query_maker::placeholders(&entries[0].gql),
        vec!["id"]
    );
    let dir = Scratch::results("query-maker");
    std::fs::write(dir.path().join("t.tasks"), TASKS).unwrap();
    std::fs::write(
        dir.path().join("a.jsonl"),
        "{\"id\": 1}\n{\"id\": 2}\n{\"id\": 3}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("c.jsonl"), "{\"k\": \"v\"}\n").unwrap();
    let text = "print.props=false\ntasks.file=t.tasks\ntasks.params.A=a.jsonl\ntasks.params.C=c.jsonl\n\
                tasks.per.category=2\ntask.repeat.count=3\nsource.forever=false\n";
    let seq = |seed: u64| {
        let log = Arc::new(Log::default());
        let mut o = support::opts(seed);
        o.base_dir = dir.path().to_path_buf();
        o.datasets_dir = dir.path().to_path_buf();
        let b = Benchmark::from_text(text, &[], &support::registry(&log), o).unwrap();
        let run = b.run_data();
        let sel: Vec<String> = run
            .sources()
            .queries(run)
            .unwrap()
            .selected()
            .iter()
            .map(|q| format!("{} {}", q.category, q.gql))
            .collect();
        let mut out = Vec::new();
        loop {
            match run.sources().queries(run).unwrap().next_query() {
                Ok(q) => out.push(format!("{} {} {:?}", q.category, q.gql, q.params)),
                Err(TaskError::NoMoreData) => break,
                Err(e) => panic!("{e}"),
            }
        }
        run.reset_inputs();
        let first = run.sources().queries(run).unwrap().next_query().unwrap();
        assert_eq!(
            format!("{} {} {:?}", first.category, first.gql, first.params),
            out[0],
            "reset restarts"
        );
        (sel, out)
    };
    let (sel, a) = seq(7);
    // A: 4 expanded (3 rows + 1), B: 2, C: 1; at most 2 per category.
    assert_eq!(sel.len(), 5, "{sel:?}");
    assert_eq!(sel.iter().filter(|s| s.starts_with("A ")).count(), 2);
    assert_eq!(
        a.len(),
        5 * 3,
        "selected × task.repeat.count, then exhausted"
    );
    assert_eq!(
        seq(7),
        (sel.clone(), a.clone()),
        "same seed, same selection and order"
    );
    // The pure helpers: selection by the static seed, order by the run seed.
    assert_eq!(
        lpg_bench::feeds::query_maker::order(4, 2, 9),
        lpg_bench::feeds::query_maker::order(4, 2, 9)
    );
    let o = lpg_bench::feeds::query_maker::order(4, 2, 9);
    let mut first: Vec<usize> = o[..4].to_vec();
    first.sort_unstable();
    assert_eq!(first, vec![0, 1, 2, 3], "each repetition is a permutation");
    // An unbound placeholder is fatal, naming the line.
    std::fs::write(dir.path().join("bad.tasks"), "C: RETURN $nope\n").unwrap();
    let log = Arc::new(Log::default());
    let mut o = support::opts(1);
    o.base_dir = dir.path().to_path_buf();
    let b = Benchmark::from_text(
        "print.props=false\ntasks.file=bad.tasks\n",
        &[],
        &support::registry(&log),
        o,
    )
    .unwrap();
    let run = b.run_data();
    let e = run.sources().queries(run).err().unwrap().to_string();
    assert!(e.contains("line 1: $nope is bound by no parameter"), "{e}");
}

/// No file under `tools/lpg-bench` holds dataset content: no CSV or JSON
/// Lines file, and the task files hold templates (no parameter values).
#[test]
fn no_dataset_content_in_the_repository() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    stack.push(p);
                }
                continue;
            }
            for ext in [".csv", ".jsonl", ".csv.gz", ".tar", ".zst", ".parquet"] {
                assert!(!name.ends_with(ext), "dataset-like file {}", p.display());
            }
            assert!(
                std::fs::metadata(&p).unwrap().len() < 2_000_000,
                "large file {}",
                p.display()
            );
        }
    }
}
