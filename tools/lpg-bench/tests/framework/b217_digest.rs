//! rmp #217: the typed, parallel graph digest
//! (`lpg_bench::digest::graph_digest_of_jsonl_with`) equals the
//! `serde_json::Value` digest it replaces, kept here as the reference
//! ([`reference`], `tools/lpg-bench/src/digest.rs` at `d2c2ec4`, lpg-bench's
//! own code, MIT), on crafted exports, on their faults and on the exports
//! of the sprint 9 quick datasets, at several worker counts.

use std::collections::HashMap;
use std::io::BufRead as _;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use lpg_bench::digest::{
    DigestBuilder, GraphDigest, float_text, graph_digest_of_jsonl_with, quote,
};
use serde_json::Value as Json;

use super::support::Scratch;

/// The reference: the `Value` reading of `d2c2ec4`, unchanged but for the
/// paths of the items it uses.
mod reference {
    use super::*;
    use std::fmt::Write as _;

    /// The type name and lexical form of a JSON value of a JSON Lines export
    /// (lpg `ops/bulk/jsonl.rs` `to_json`): `None` for a JSON value the export
    /// never writes (null, an integer beyond `i64`, an untagged object).
    fn json_scalar(j: &Json) -> Option<(String, String)> {
        Some(match j {
            Json::Bool(b) => ("BOOLEAN".into(), if *b { "TRUE" } else { "FALSE" }.into()),
            Json::Number(n) => {
                if let Some(i) = n.as_i64() {
                    ("INTEGER".into(), i.to_string())
                } else if n.is_u64() {
                    return None;
                } else {
                    ("FLOAT".into(), float_text(n.as_f64()?))
                }
            }
            Json::String(s) => {
                let mut out = String::new();
                quote(s, '\'', &mut out);
                ("STRING".into(), out)
            }
            Json::Object(m) => match (m.get("$lpg_type"), m.get("$value"), m.len()) {
                (Some(Json::String(t)), Some(Json::String(v)), 2) => (t.clone(), v.clone()),
                _ => return None,
            },
            Json::Null | Json::Array(_) => return None,
        })
    }

    /// Whether a type name is written bare inside a list (lpg
    /// `TypeName::self_describing`).
    fn self_describing(t: &str) -> bool {
        matches!(
            t,
            "BOOLEAN" | "INTEGER" | "FLOAT" | "STRING" | "BYTES" | "RECORD"
        ) || t.starts_with("LIST<")
    }

    /// lpg's `annotated` text, `<type name>:<lexical form>`, of a property
    /// value as a JSON Lines export writes it (module documentation).
    ///
    /// # Errors
    ///
    /// A JSON value the export never writes.
    pub fn annotated(j: &Json) -> Result<String, String> {
        if let Json::Array(items) = j {
            let mut elems = Vec::with_capacity(items.len());
            for i in items {
                elems
                    .push(json_scalar(i).ok_or_else(|| format!("an unexpected list element {i}"))?);
            }
            let ty = match elems.first() {
                Some((first, _)) if first != "NULL" && elems.iter().all(|(t, _)| t == first) => {
                    format!("LIST<{first}>")
                }
                _ => "LIST<ANY>".to_owned(),
            };
            let mut out = format!("{ty}:[");
            for (i, (t, lex)) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if self_describing(t) {
                    out.push_str(lex);
                } else {
                    let _ = write!(out, "{t} ");
                    quote(lex, '\'', &mut out);
                }
            }
            out.push(']');
            return Ok(out);
        }
        let (t, lex) = json_scalar(j).ok_or_else(|| format!("an unexpected property value {j}"))?;
        Ok(format!("{t}:{lex}"))
    }

    fn props_of(o: &serde_json::Map<String, Json>) -> Result<Vec<(String, String)>, String> {
        match o.get("properties") {
            None => Ok(Vec::new()),
            Some(Json::Object(p)) => p
                .iter()
                .map(|(k, v)| Ok((k.clone(), annotated(v)?)))
                .collect(),
            Some(other) => Err(format!("`properties` is not an object: {other}")),
        }
    }

    fn id_of(v: Option<&Json>) -> Result<String, String> {
        match v {
            Some(Json::String(s)) => Ok(s.clone()),
            other => Err(format!("an element id is not a JSON string: {other:?}")),
        }
    }

    /// The sprint 9 digest of the graph exported in JSON Lines to `file`:
    /// nodes in a first pass, edges in a second, so that each edge finds the
    /// content hashes of its endpoints.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or holds a line the export never writes.
    pub fn graph_digest_of_jsonl(file: &Path) -> Result<GraphDigest, String> {
        let open = || {
            std::fs::File::open(file)
                .map(std::io::BufReader::new)
                .map_err(|e| format!("open {}: {e}", file.display()))
        };
        let mut b = DigestBuilder::default();
        let mut hash_of: HashMap<String, u64> = HashMap::new();
        for pass in 0..2 {
            for (n, line) in open()?.lines().enumerate() {
                let line = line.map_err(|e| format!("read {}: {e}", file.display()))?;
                if line.trim().is_empty() {
                    continue;
                }
                let at = |e: String| format!("{} line {}: {e}", file.display(), n + 1);
                let j: Json = serde_json::from_str(&line).map_err(|e| at(e.to_string()))?;
                let o = j.as_object().ok_or_else(|| at("not an object".into()))?;
                match (o.get("type").and_then(Json::as_str), pass) {
                    (Some("node"), 0) => {
                        let labels: Vec<String> = match o.get("labels") {
                            None => Vec::new(),
                            Some(Json::Array(a)) => a
                                .iter()
                                .map(|l| {
                                    l.as_str()
                                        .map(str::to_owned)
                                        .ok_or_else(|| at("a label is not a string".into()))
                                })
                                .collect::<Result<_, _>>()?,
                            Some(_) => return Err(at("`labels` is not an array".into())),
                        };
                        let props = props_of(o).map_err(at)?;
                        let h = b.node(&labels, &props);
                        hash_of.insert(id_of(o.get("id")).map_err(at)?, h);
                    }
                    (Some("relationship"), 1) => {
                        let end_id = |k: &str| {
                            id_of(o.get(k).and_then(|e| e.get("id"))).and_then(|id| {
                                hash_of
                                    .get(&id)
                                    .copied()
                                    .ok_or_else(|| format!("{k} node {id} is not in the export"))
                            })
                        };
                        let (s, e) = (end_id("start").map_err(at)?, end_id("end").map_err(at)?);
                        let ty = o
                            .get("label")
                            .and_then(Json::as_str)
                            .ok_or_else(|| at("an edge without `label`".into()))?;
                        let props = props_of(o).map_err(at)?;
                        b.edge(s, e, ty, &props);
                    }
                    (Some("node" | "relationship"), _) => {}
                    (t, _) => return Err(at(format!("unknown element type {t:?}"))),
                }
            }
        }
        Ok(b.finish())
    }
}

/// The digest at 1, 3 and 16 workers, each equal to the reference's (the
/// same digest, or both an error naming the same line).
fn assert_same(file: &Path) -> Option<GraphDigest> {
    let r = reference::graph_digest_of_jsonl(file);
    for w in [1, 3, 16] {
        let t = graph_digest_of_jsonl_with(file, w);
        match (&r, &t) {
            (Ok(a), Ok(b)) => assert_eq!(a, b, "{} at {w} workers", file.display()),
            (Err(a), Err(b)) => {
                let line = |e: &str| e.split(": ").next().map(str::to_owned);
                assert_eq!(line(a), line(b), "first fault: {a} | {b} ({w} workers)");
            }
            _ => panic!(
                "{} at {w} workers: reference {r:?}, typed {t:?}",
                file.display()
            ),
        }
    }
    r.ok()
}

fn write(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::File::create(&p)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .expect("write the export");
    p
}

/// Every value form the export writes, blank and CRLF lines, duplicate
/// keys, escapes and an edge before its nodes; then a multi-batch export.
#[test]
fn typed_digest_equals_the_value_digest_on_crafted_exports() {
    let s = Scratch::results("b217-crafted");
    let text = concat!(
        r#"{"type":"relationship","id":"e0","label":"R","start":{"id":"n2","labels":["B"]},"end":{"id":"n1"},"properties":{"w":1.5}}"#,
        "\n",
        r#"{"type":"node","id":"n1","labels":["Zeta","alpha","Ünï"],"properties":{"i":-7,"big":9223372036854775807,"f":1.0,"g":-0.0,"h":1e300,"s":"it's \"q\" \\ \u0001 \n é","b":true,"c":false}}"#,
        "\r\n",
        r#"{"type":"node","id":"n2","labels":["B"],"properties":{"d":{"$lpg_type":"DATE","$value":"2025-01-02"},"z":{"$value":"PT1S","$lpg_type":"DURATION"},"li":[1,2,3],"lm":[1,"x",2.5],"ls":["a'b","c"],"lt":[{"$lpg_type":"DATE","$value":"2025-01-02"},{"$lpg_type":"DATE","$value":"2024-12-31"}],"le":[],"lb":[true,false],"dup":1,"dup":"two"}}"#,
        "\n",
        "   \n",
        "\n",
        r#"{"type":"node","id":"n3","properties":{"t":{"$lpg_type":"LOCAL TIME","$value":"10:00"}},"extra":[1,{"a":null}]}"#,
        "\n",
        r#"{"type":"relationship","id":"e1","label":"S","start":{"id":"n1"},"end":{"id":"n3"}}"#,
        "\n",
        r#"{"type":"relationship","id":"e2","label":"S","start":{"id":"n1"},"end":{"id":"n1"},"properties":{"k":"v"}}"#,
    );
    let d = assert_same(&write(s.path(), "crafted.jsonl", text)).expect("a digest");
    assert_eq!((d.nodes, d.edges), (3, 3));

    // About 6 MiB: several 1 MiB batches, edges between node lines.
    let mut big = String::new();
    for i in 0..60_000u64 {
        big += &format!(
            r#"{{"type":"node","id":"n{i}","labels":["L{}"],"properties":{{"k":{i},"s":"name {i}","l":[{i},{}]}}}}"#,
            i % 7,
            i * 3
        );
        big.push('\n');
        if i > 0 && i % 3 == 0 {
            big += &format!(
                r#"{{"type":"relationship","id":"e{i}","label":"T{}","start":{{"id":"n{}"}},"end":{{"id":"n{i}"}},"properties":{{"w":{}.25}}}}"#,
                i % 5,
                i / 2,
                i % 11
            );
            big.push('\n');
        }
    }
    let d = assert_same(&write(s.path(), "big.jsonl", &big)).expect("a digest");
    assert_eq!((d.nodes, d.edges), (60_000, 19_999));
}

/// Lines the export never writes fail both readings at the same first
/// line, also when that line is in a later batch than another fault.
#[test]
fn typed_digest_faults_name_the_first_bad_line() {
    let s = Scratch::results("b217-faults");
    let good = r#"{"type":"node","id":"a","properties":{"x":1}}"#;
    let cases = [
        "{not json",
        "[1,2]",
        r#"{"type":"vertex","id":"b"}"#,
        r#"{"id":"b"}"#,
        r#"{"type":"node","id":"b","labels":[1]}"#,
        r#"{"type":"node","id":"b","labels":"L"}"#,
        r#"{"type":"node","id":7}"#,
        r#"{"type":"node","id":"b","properties":[1]}"#,
        r#"{"type":"node","id":"b","properties":{"x":null}}"#,
        r#"{"type":"node","id":"b","properties":{"x":18446744073709551615}}"#,
        r#"{"type":"node","id":"b","properties":{"x":[[1]]}}"#,
        r#"{"type":"node","id":"b","properties":{"x":{"$lpg_type":"DATE"}}}"#,
        r#"{"type":"node","id":"b","properties":{"x":{"$lpg_type":"DATE","$value":"d","o":1}}}"#,
        r#"{"type":"relationship","id":"e","label":"R","start":{"id":"zz"},"end":{"id":"a"}}"#,
        r#"{"type":"relationship","id":"e","label":"R","start":["a"],"end":{"id":"a"}}"#,
        r#"{"type":"relationship","id":"e","start":{"id":"a"},"end":{"id":"a"}}"#,
        r#"{"type":"node","id":"b"} trailing"#,
    ];
    for (i, bad) in cases.iter().enumerate() {
        let text = format!("{good}\n{bad}\n{good}\n");
        assert!(
            assert_same(&write(s.path(), &format!("f{i}.jsonl"), &text)).is_none(),
            "case {i} {bad} must fail"
        );
    }
    // Two faults in different batches: the first in file order wins.
    let mut text = String::new();
    for i in 0..40_000 {
        text += &format!(
            r#"{{"type":"node","id":"n{i}","properties":{{"pad":"{:0>40}"}}}}"#,
            i
        );
        text.push('\n');
        if i == 30_000 || i == 5_000 {
            text += "{oops\n";
        }
    }
    let f = write(s.path(), "two.jsonl", &text);
    assert!(assert_same(&f).is_none());
    let e = graph_digest_of_jsonl_with(&f, 16).unwrap_err();
    assert!(e.contains("line 5002:"), "{e}");
}

/// The graph names of the sprint 9 quick tier (Graphalytics quick tier:
/// the 14 small official graphs; LDBC SNB and Portal BASE quick tiers).
const QUICK: [&str; 16] = [
    "graphalytics:example-directed",
    "graphalytics:example-undirected",
    "graphalytics:test-bfs-directed",
    "graphalytics:test-bfs-undirected",
    "graphalytics:test-cdlp-directed",
    "graphalytics:test-cdlp-undirected",
    "graphalytics:test-lcc-directed",
    "graphalytics:test-lcc-undirected",
    "graphalytics:test-pr-directed",
    "graphalytics:test-pr-undirected",
    "graphalytics:test-sssp-directed",
    "graphalytics:test-sssp-undirected",
    "graphalytics:test-wcc-directed",
    "graphalytics:test-wcc-undirected",
    "portal-base:quick",
    "snb:quick",
];

/// Each quick dataset, bulk-loaded and exported by lpg, gives the same
/// digest in both readings. Needs the prepared datasets
/// (`LPG_DATASETS_DIR`); a missing one fails the test with its prepare
/// command.
#[test]
fn typed_digest_equals_the_value_digest_on_the_quick_datasets() {
    let datasets = lpg_bench::feeds::datasets_dir();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("runtime");
    for spec in QUICK {
        let src = lpg_bench::feeds::graph_source::GraphSource::open(&datasets, spec)
            .unwrap_or_else(|e| panic!("{spec}: {e}"));
        let db_dir = Scratch::ram(&format!("b217-{}", spec.replace(':', "-")));
        let out = Scratch::results(&format!("b217-x-{}", spec.replace(':', "-")));
        let export = out.path().join("graph.jsonl");
        rt.block_on(async {
            let db = lpg::Database::create(
                db_dir.path(),
                Arc::new(lpg::storage::FsStorage),
                256 << 20,
                lpg_bench::tasks::OWNER,
                lpg::Options::new(Arc::new(lpg_bench::tasks::AllowAll)),
            )
            .await
            .expect("create");
            let s = db
                .session(lpg_bench::tasks::OWNER, None, None)
                .await
                .expect("session");
            let req = src.import_request(
                lpg_bench::tasks::GRAPH,
                lpg::ImportMode::FastLoad,
                out.path(),
                "report.jsonl",
            );
            s.import(req)
                .await
                .unwrap_or_else(|e| panic!("{spec}: {e}"));
            s.export(
                lpg::ExportScope::Graph(lpg_bench::tasks::GRAPH.to_owned()),
                lpg::Format::JsonLines,
                out.path(),
                &["graph.jsonl"],
            )
            .await
            .expect("export");
            drop(s);
            db.close().await.expect("close");
        });
        drop(db_dir);
        let d = assert_same(&export).expect("a digest");
        eprintln!("{spec}: {}", d.text());
    }
}

/// `BulkImport(threads=N)` loads the same graph at 1 and 4 threads, records
/// the count as the figure `threads`, and refuses a bad parameter.
#[test]
fn bulk_import_threads_parameter() {
    let work = Scratch::ram("b217-threads");
    let mut text = super::support::synthetic(20_000, 40_000);
    text.push_str(
        "ResetSystemErase\nCreateDatabase\n{ \"B1\" BulkImport(threads=1) }\nCloseDatabase\n\
         ResetSystemErase\nCreateDatabase\n{ \"B4\" BulkImport(threads=4) }\nCloseDatabase\n\
         RepSumByName\n",
    );
    let r = super::support::bin("threads", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let d: Vec<String> = r
        .log_lines("graph digest after loading ")
        .into_iter()
        .map(|l| {
            l.split_once("unmeasured): ")
                .map(|x| x.1.to_owned())
                .unwrap_or(l)
        })
        .collect();
    assert_eq!(d.len(), 2, "{d:?}");
    assert_eq!(d[0], d[1]);
    assert!(d[0].contains("nodes=20000 edges=40000"), "{}", d[0]);
    // rmp #327: an integral mean per run prints as an integer.
    for n in ["threads 1", "threads 4"] {
        assert!(
            r.stdout.lines().any(
                |l| l.contains("task figures per run") && l.split(", ").any(|f| f.ends_with(n))
            ),
            "{n}\n{}",
            r.all()
        );
    }
    for bad in [
        "BulkImport(threads=0)",
        "BulkImport(4)",
        "BulkImport(thread=2)",
    ] {
        let r = super::support::bin("bad", &format!("{text}{bad}\n"), work.path(), &[], &[]);
        assert!(!r.ok, "{bad} must be refused\n{}", r.all());
    }
}
