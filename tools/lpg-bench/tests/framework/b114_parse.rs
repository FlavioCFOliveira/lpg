//! rmp #114: every grammar construct parses to the expected tree, each
//! malformed case fails naming its line; the ported cases of Lucene's
//! `TestPerfTasksParse` (@ `3d903e3`, Apache-2.0).

use lpg_bench::Benchmark;
use lpg_bench::alg::{self, Node, Rate, Repeat, SeqNode, TaskNode};
use lpg_bench::config::Config;

use crate::support;

fn tree(text: &str) -> Node {
    alg::parse(text, 1).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

fn seq(n: &Node) -> &SeqNode {
    match n {
        Node::Seq(s) => s,
        Node::Task(t) => panic!("expected a sequence, got task {t:?}"),
    }
}

fn task(n: &Node) -> &TaskNode {
    match n {
        Node::Task(t) => t,
        Node::Seq(s) => panic!("expected a task, got sequence {s:?}"),
    }
}

/// The line of a parse error of `text` (first line = 1).
fn err_line(text: &str) -> (usize, String) {
    let e = alg::parse(text, 1).expect_err(text);
    (e.line, e.message)
}

/// Lucene `testParseParallelTaskSequenceRepetition`.
#[test]
fn lucene_parallel_repetition() {
    let t = tree("[ Count ] : 1000");
    let s = seq(&t);
    assert!(s.parallel);
    assert_eq!(s.repeat, Repeat::Count(1000));
    assert_eq!(task(&s.children[0]).name, "Count");
}

/// Lucene `testParseTaskSequenceRepetition`.
#[test]
fn lucene_serial_repetition() {
    let t = tree("{ Count } : 1000");
    let s = seq(&t);
    assert!(!s.parallel);
    assert_eq!(s.repeat, Repeat::Count(1000));
}

#[test]
fn every_construct_parses_to_its_tree() {
    let text = "# a comment line\n\
                { \"Outer\"\n\
                  Count            # trailing comment\n\
                  -CountA\n\
                  CountB(k=v, (nested), 'q)')\n\
                  [ Count ] : 4\n\
                  { Count > : 100\n\
                  { Count } : *\n\
                  { Count } : 2.5s\n\
                  { Count } : 20 : 10/sec\n\
                  { Count } : 5 : 30/min\n\
                  { Count } : 3 : 7\n\
                  Count &\n\
                  { Count } : 2 &-3\n\
                  RepSumByPref Cou\n\
                } : 2\n";
    let t = tree(text);
    let outer = seq(&t);
    assert_eq!(outer.name.as_deref(), Some("Outer"));
    assert_eq!(outer.repeat, Repeat::Count(2));
    assert_eq!(outer.line, 2);
    let c = &outer.children;
    assert_eq!(c.len(), 13);
    let count = task(&c[0]);
    assert_eq!(
        (count.name.as_str(), count.line, count.disable_count),
        ("Count", 3, false)
    );
    assert!(task(&c[1]).disable_count, "`-` disables counting");
    assert_eq!(task(&c[1]).name, "CountA");
    assert_eq!(task(&c[2]).params.as_deref(), Some("k=v, (nested), 'q)'"));
    let par = seq(&c[3]);
    assert!(par.parallel && par.repeat == Repeat::Count(4));
    let nochild = seq(&c[4]);
    assert!(nochild.no_child_stats && nochild.repeat == Repeat::Count(100));
    assert_eq!(seq(&c[5]).repeat, Repeat::Exhaust);
    assert_eq!(seq(&c[6]).repeat, Repeat::Seconds(2.5));
    let r = seq(&c[7]);
    assert_eq!(r.repeat, Repeat::Count(20));
    assert_eq!(
        r.rate,
        Some(Rate {
            count: 10,
            per_minute: false
        })
    );
    assert_eq!(r.rate.unwrap().step_ns(), 100_000_000);
    let m = seq(&c[8]);
    assert_eq!(
        m.rate,
        Some(Rate {
            count: 30,
            per_minute: true
        })
    );
    assert_eq!(m.rate.unwrap().step_ns(), 2_000_000_000);
    assert_eq!(
        seq(&c[9]).rate,
        Some(Rate {
            count: 7,
            per_minute: false
        }),
        "unit defaults to /sec"
    );
    assert_eq!(task(&c[10]).background, Some(0));
    assert_eq!(seq(&c[11]).background, Some(-3));
    let rep = task(&c[12]);
    assert_eq!(
        (rep.name.as_str(), rep.prefix.as_deref()),
        ("RepSumByPref", Some("Cou"))
    );
    assert_eq!(rep.line, 15);
    // Display names as Lucene's `TaskSequence.setSequenceName`.
    assert_eq!(par.display_name(), "Par_4");
    assert_eq!(seq(&c[5]).display_name(), "Seq_Exhaust");
    assert_eq!(r.display_name(), "Seq_20_10/sec");
    assert_eq!(outer.display_name(), "Outer_2");
    assert_eq!(
        seq(&seq(&tree("[ \"Pax\" Count ] : 2 { x }")).children[0]).display_name(),
        "Pax_2_Par"
    );
}

/// `>` sets no-child-statistics on every sequence below it
/// (`TaskSequence.setNoChildReport`).
#[test]
fn no_child_stats_propagates_down() {
    let t = tree("{ { Count } : 2 Count > : 3");
    let s = seq(&t);
    assert!(s.no_child_stats);
    assert!(seq(&s.children[0]).no_child_stats);
}

/// An unnamed single top sequence becomes the root
/// (`Algorithm.java:293-306`); a named one is kept but not collapsed
/// further.
#[test]
fn redundant_top_sequences_collapse() {
    let t = tree("{ { [ Count ] : 3 } }");
    let s = seq(&t);
    assert!(s.parallel && s.repeat == Repeat::Count(3));
    let t = tree("{ \"N\" { Count } : 2 }");
    assert_eq!(seq(&t).name.as_deref(), Some("N"));
}

#[test]
fn programmatic_tree_equals_the_parsed_tree() {
    let parsed = tree("{ \"R\" Count -CountA [ Count ] : 4 } : 3");
    let built = SeqNode::serial()
        .named("R")
        .repeat(Repeat::Count(3))
        .child(TaskNode::new("Count"))
        .child(TaskNode::new("CountA").no_count())
        .child(
            SeqNode::parallel()
                .repeat(Repeat::Count(4))
                .child(TaskNode::new("Count")),
        );
    // Lines differ (the builder has none): compare the rendered trees.
    assert_eq!(alg::render(&parsed), alg::render(&Node::Seq(built.clone())));
    // And both run the same: same record count.
    let log = std::sync::Arc::new(support::Log::default());
    let reg = support::registry(&log);
    let cfg = Config::from_properties([("print.props".to_owned(), "false".to_owned())]).unwrap();
    let mut b = Benchmark::from_tree(cfg, Node::Seq(built), &reg, support::opts(1)).unwrap();
    let n_built = b.execute().unwrap();
    let (_, _, n_text) = support::run("{ \"R\" Count -CountA [ Count ] : 4 } : 3", 1);
    assert_eq!(n_built, n_text);
    // Each of 3 rounds: Count 1, -CountA 0, the parallel sequence 4.
    assert_eq!(n_built, 3 * 5);
}

#[test]
fn malformed_cases_name_their_line() {
    let cases: &[(&str, usize, &str)] = &[
        ("Count\n}\n", 2, "closes no sequence"),
        (
            "{ Count\n]\n",
            2,
            "closes the serial sequence opened on line 1",
        ),
        ("Count\n: 3\n", 2, "`:` is allowed only after"),
        ("\n[ Count ] : *\n", 2, "not allowed for a parallel"),
        ("[ Count\n&\n]\n", 2, "only within a serial"),
        ("{\n&\n}\n", 2, "no task before it"),
        ("{ Count & & }\n", 1, "double `&`"),
        // Regression (rmp #114 FINDING): the line of the `&`, not of the
        // token read ahead for its priority.
        ("{ Count &\n&\n}\n", 2, "double `&`"),
        ("\n\n{ \"open\n", 3, "unterminated quoted name"),
        ("\nCount(a,\nb\n", 2, "no `)`"),
        ("{ Count } : 3 : 5/hour\n", 1, "rate unit"),
        ("{ Count } : 3 : 0\n", 1, "rate"),
        ("{ Count } : 2.5\n", 1, "not a repetition count"),
        ("{ Count } :\n x\n", 2, "expected a repetition count"),
        ("Count\n%\n", 2, "unexpected character"),
        ("Count\n42\n", 2, "unexpected number"),
        ("\n\n{ Count\n\n", 3, "unmatched sequence"),
        ("\nRepSumByPref\n", 2, "needs a prefix word"),
        ("{ \"\" Count }\n", 1, "empty sequence name"),
    ];
    for (text, line, msg) in cases {
        let (l, m) = err_line(text);
        assert_eq!(l, *line, "{text:?}: {m}");
        assert!(m.contains(msg), "{text:?}: {m:?} lacks {msg:?}");
    }
}

/// Errors after the header carry file lines (header lines counted), and
/// build errors (unknown task, refused parameters, `: Ns` on a parallel
/// sequence) and header errors name their line too.
#[test]
fn file_level_errors_name_file_lines() {
    let log = std::sync::Arc::new(support::Log::default());
    let reg = support::registry(&log);
    let build = |text: &str| match Benchmark::from_text(text, &[], &reg, support::opts(1)) {
        Ok(_) => panic!("{text:?} built"),
        Err(e) => e.to_string(),
    };
    let e = build("a=1\nb=2\n\n{ Count\n]\n");
    assert!(e.contains("line 5"), "{e}");
    let e = build("print.props=false\nCount\nNoSuchTask\n");
    assert!(
        e.contains("line 3") && e.contains("unknown task \"NoSuchTask\""),
        "{e}"
    );
    let e = build("print.props=false\n\nCount(1)\n");
    assert!(
        e.contains("line 3") && e.contains("does not support parameters"),
        "{e}"
    );
    let e = build("print.props=false\n[ Count ] : 2s\n");
    assert!(
        e.contains("line 2") && e.contains("serial sequences only"),
        "{e}"
    );
    let e = build("a=1\nnot a property\nb=2\nCount\n");
    assert!(e.contains("line 2"), "{e}");
}

/// Lucene `testParseExamples`: every shipped algorithm file parses and
/// resolves, and lpg accepts every GQL text it can execute (`lpg-bench
/// run --check`, rmp #124).
#[test]
fn every_shipped_algorithm_checks() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("algs");
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "alg") {
                files.push(p);
            }
        }
    }
    assert!(files.len() >= 40, "found {} files", files.len());
    let reg = lpg_bench::task::Registry::builtin();
    for f in &files {
        let r = lpg_bench::check::check_file(f, &[], &reg).unwrap();
        assert!(r.ok(), "{}: {:?} {:?}", f.display(), r.problems, r.unknown);
    }
}

/// rmp #124: `run --check` sends the GQL of task files, `gql=` and
/// `tasks.sample.*` through lpg; a planted `ORDER BY` on a column the
/// statement does not project (42001, GQ14) is reported with its file and
/// line, the projected form passes, and placeholders are bound.
#[test]
fn check_reports_a_gql_bind_error_with_its_line() {
    let dir = support::Scratch::results("b114-check-gql");
    std::fs::write(
        dir.path().join("q.tasks"),
        "# planted\nGood: MATCH (n:N {id: $nodeId}) RETURN n.id AS k ORDER BY k\n\
         Bad: MATCH (n:N) RETURN n.name ORDER BY n.id\n",
    )
    .unwrap();
    let alg = "tasks.file=q.tasks\n\
               tasks.sample.Good=MATCH (n:N) RETURN n.id AS nodeId\n\
               QueryAll\n\
               GqlWrite(gql=MATCH (n:N) SET n.x = 1 RETURN n.id ORDER BY n.name)\n";
    let reg = lpg_bench::task::Registry::builtin();
    let r = lpg_bench::check::check_text(alg, &[], &reg, dir.path());
    let q = dir.path().join("q.tasks");
    assert_eq!(
        r.problems,
        [
            format!(
                "{} line 3: Bad: 42001 feature GQ14 (Complex expressions in sort keys) is not \
                 supported",
                q.display()
            ),
            "line 4: GqlWrite gql=: 42001 feature GQ14 (Complex expressions in sort keys) is \
             not supported"
                .to_owned(),
        ],
        "{r:?}"
    );
    assert_eq!(r.checked, 2, "{r:?}");
    assert!(r.not_checkable.is_empty(), "{r:?}");
}

/// rmp #124: `run --check` reports every placeholder without the
/// parameter source the run would use, with its file, line, category and
/// name: a `QueryMaker` category with neither `tasks.params.*` nor
/// `tasks.sample.*`, a sample that does not return the column, a
/// `GqlWrite` category (run with no parameters) and an SNB category whose
/// operation has no such parameter; sourced placeholders pass.
#[test]
fn check_reports_a_placeholder_without_a_parameter_source() {
    let dir = support::Scratch::results("b114-check-sources");
    std::fs::write(
        dir.path().join("q.tasks"),
        "Sampled: MATCH (n:N {id: $id}) RETURN n.id AS k\n\
         WrongColumn: MATCH (n:N {id: $nodeId}) RETURN n.id AS k\n\
         NoSource: MATCH (n:N {id: $missing}) RETURN n.id AS k\n\
         Fixed: MATCH (n:N) RETURN n.id AS k\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("w.tasks"),
        "Write: MATCH (n:N {id: $wid}) SET n.x = 1\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("s.tasks"),
        "IC1: MATCH (p:Person {id: $personId}) WHERE p.firstName = $firstName RETURN p.id AS k\n\
         IS1: MATCH (p:Person {id: $personId}) WHERE p.x = $planted RETURN p.id AS k\n\
         IU1_tags: MATCH (p:Person {id: $personId}), (t:Tag {id: $tagId}) RETURN p.id AS k\n",
    )
    .unwrap();
    let alg = "tasks.file=q.tasks\n\
               snb.tasks.file=s.tasks\n\
               tasks.sample.Sampled=MATCH (n:N) RETURN n.id AS id\n\
               tasks.sample.WrongColumn=MATCH (n:N) RETURN n.id AS id\n\
               QueryAll\n\
               GqlWrite(category=Write, file=w.tasks)\n\
               SnbOp(IS1)\n";
    let reg = lpg_bench::task::Registry::builtin();
    let r = lpg_bench::check::check_text(alg, &[], &reg, dir.path());
    let q = dir.path().join("q.tasks");
    let s = dir.path().join("s.tasks");
    let w = dir.path().join("w.tasks");
    let (q, s, w) = (q.display(), s.display(), w.display());
    assert_eq!(
        r.problems,
        [
            format!(
                "{q} line 3: NoSource: $missing has no parameter source (set \
                 tasks.params.NoSource or tasks.sample.NoSource)"
            ),
            format!(
                "{w} line 1: Write: $wid has no parameter source (line 6: GqlWrite runs the \
                 statement with no parameters)"
            ),
            format!(
                "{s} line 2: IS1: $planted has no parameter source (the SNB parameters of IS1 \
                 are personId)"
            ),
            format!(
                "{q} line 2: WrongColumn: $nodeId has no parameter source (line 4: \
                 tasks.sample.WrongColumn returns the columns id)"
            ),
        ],
        "{r:?}"
    );
    assert!(r.not_checkable.is_empty(), "{r:?}");
    // A parameter file is a source; its keys (dataset cache) are listed as
    // not checkable. Both sources for one category is a problem.
    let sets = [
        ("tasks.params.NoSource".to_owned(), "p.jsonl".to_owned()),
        ("tasks.params.Sampled".to_owned(), "p.jsonl".to_owned()),
    ];
    let r = lpg_bench::check::check_text(alg, &sets, &reg, dir.path());
    assert_eq!(r.problems.len(), 4, "{r:?}");
    assert_eq!(
        r.problems[0],
        format!(
            "{q} line 1: Sampled: set only one of tasks.params.Sampled and tasks.sample.Sampled"
        )
    );
    assert_eq!(
        r.not_checkable,
        [format!(
            "{q} line 3: NoSource: the keys of tasks.params.NoSource (p.jsonl, in the dataset \
             cache)"
        )],
        "{r:?}"
    );
}
